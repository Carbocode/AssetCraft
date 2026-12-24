use crate::Format;
use crate::local_file;
use craft::image_codecs::{DecodeOptions, Format as ImageCodec, Limits, decode_as_with};
use rten::{Model, ModelOptions, ValueOrView};
use rten_tensor::prelude::*;
use rten_tensor::{NdTensor, Tensor};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::error::Error as StdError;
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::NamedTempFile;
use tokenizers::Tokenizer;
use uuid::Uuid;

pub const STAGE_SEMANTIC_VISUAL: &str = "semantic_visual";
pub const STAGE_SEMANTIC_TEXT: &str = "semantic_text";
pub const STAGE_SEMANTIC_AUDIO: &str = "semantic_audio";

pub const SIGLIP2_MODEL_ID: &str = "siglip2-base-p16-224-int8";
pub const EMBEDDINGGEMMA2_MODEL_ID: &str = "embeddinggemma2-fp16";

pub const DEFAULT_EG2_SOFT_TOKENS: usize = 140;
pub const MAX_EG2_SOFT_TOKENS: usize = 280;

const MAX_EMBED_FILE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_DECODE_EDGE: u32 = 1024;
const MAX_TEXT_CHARS_LONG: usize = 16_000;
const MAX_TEXT_CHARS_SHORT: usize = 512;

const DECODE_LIMITS: Limits = Limits {
    max_width: 32_768,
    max_height: 32_768,
    max_pixels: 128_000_000,
    max_alloc: 512 * 1024 * 1024,
};

/// User preference for local semantic AI compute acceleration.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum ComputeDevicePreference {
    /// Automatically use the fastest hardware GPU (Discrete GPU, Apple Silicon Metal, or fast
    /// integrated GPU), transparently falling back to CPU (`rten`) otherwise.
    #[default]
    Auto,
    /// Prefer any available hardware GPU (Vulkan/Metal/DX12), falling back to CPU only if GPU
    /// initialization fails.
    Gpu,
    /// Always run on CPU (`rten`), never initializing a GPU device.
    CpuOnly,
}

impl ComputeDevicePreference {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Gpu, Self::CpuOnly];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (GPU)",
            Self::Gpu => "Force GPU",
            Self::CpuOnly => "CPU only",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Gpu => "gpu",
            Self::CpuOnly => "cpu",
        }
    }
}

/// Information about a detected or active compute device (GPU via Burn/wgpu or CPU via `rten`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputeDeviceInfo {
    pub is_gpu: bool,
    pub label: String,
    pub backend: String,
    pub is_discrete: bool,
    pub supports_f16: bool,
    pub auto_recommended: bool,
}

/// Per-modality cosine similarity floors and relative tail cutoff used during hybrid/semantic search.
/// Separating visual (`text <-> image`) and text (`text <-> text`) thresholds prevents anisotropic
/// cross-modal text towers (like SigLIP 2) from returning unrelated documents in the text branch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SemanticThresholds {
    pub min_visual: f32,
    pub min_text: f32,
    pub min_audio: f32,
    pub relative_cutoff: f32,
}

impl SemanticThresholds {
    pub const fn uniform(min_similarity: f32) -> Self {
        Self {
            min_visual: min_similarity,
            min_text: min_similarity,
            min_audio: min_similarity,
            relative_cutoff: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum SemanticModelProfile {
    /// Lightweight CPU-first model: SigLIP 2 Base INT8 (~394 MB download, ~495 MB RAM, 768-dim).
    CompactSiglip2,
    /// High-quality multimodal model: EmbeddingGemma 2 FP16 (~868 MB download, ~1.9 GB RAM with
    /// idle auto-unload, 768-dim, 100+ languages, 8K text context).
    MaxEmbeddingGemma2,
}

impl SemanticModelProfile {
    pub const ALL: [Self; 2] = [Self::CompactSiglip2, Self::MaxEmbeddingGemma2];

    pub fn model_id(self) -> &'static str {
        match self {
            Self::CompactSiglip2 => SIGLIP2_MODEL_ID,
            Self::MaxEmbeddingGemma2 => EMBEDDINGGEMMA2_MODEL_ID,
        }
    }

    pub fn dir_name(self) -> &'static str {
        self.model_id()
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::CompactSiglip2 => "Standard (SigLIP 2 Base INT8)",
            Self::MaxEmbeddingGemma2 => "Max (EmbeddingGemma 2)",
        }
    }

    pub fn dim(self) -> usize {
        768
    }

    pub fn min_similarity_threshold(self) -> f32 {
        match self {
            Self::CompactSiglip2 => 0.085,
            Self::MaxEmbeddingGemma2 => 0.44,
        }
    }

    pub fn similarity_thresholds(self) -> SemanticThresholds {
        match self {
            Self::CompactSiglip2 => SemanticThresholds {
                min_visual: 0.085,
                // SigLIP 2 text-to-text embeddings sit in a narrow high-cosine cone (~0.84-0.95
                // even for unrelated strings), so keep text-branch semantic matches strict and
                // let FTS5 + visual embeddings drive Hybrid results cleanly.
                min_text: 0.965,
                min_audio: 1.0,
                relative_cutoff: 0.78,
            },
            Self::MaxEmbeddingGemma2 => SemanticThresholds {
                min_visual: 0.44,
                min_text: 0.48,
                min_audio: 0.44,
                relative_cutoff: 0.78,
            },
        }
    }

    pub fn from_cli_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "standard" | "compact" | "siglip2" | SIGLIP2_MODEL_ID => Some(Self::CompactSiglip2),
            "max" | "high" | "embeddinggemma2" | "gemma2" | EMBEDDINGGEMMA2_MODEL_ID => {
                Some(Self::MaxEmbeddingGemma2)
            }
            _ => None,
        }
    }

    fn file_specs(self) -> &'static [ModelFileSpec] {
        match self {
            Self::CompactSiglip2 => SIGLIP2_FILES,
            Self::MaxEmbeddingGemma2 => EG2_FILES,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ModelFileSpec {
    filename: &'static str,
    url: &'static str,
    sha256: &'static str,
    bytes: u64,
}

const SIGLIP2_FILES: &[ModelFileSpec] = &[
    ModelFileSpec {
        filename: "vision_model_int8.onnx",
        url: "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/resolve/main/onnx/vision_model_int8.onnx",
        sha256: "0dd31785a2713f1113ef2272472165c69d580473dae38d7b47568ac587795e70",
        bytes: 94_553_333,
    },
    ModelFileSpec {
        filename: "text_model_int8.onnx",
        url: "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/resolve/main/onnx/text_model_int8.onnx",
        sha256: "3a0603d3a00c05a80a6ded4743c16aaac7b1e62cdcc7e362e7ce418659b96400",
        bytes: 283_438_275,
    },
    ModelFileSpec {
        filename: "tokenizer.json",
        url: "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/resolve/main/tokenizer.json",
        sha256: "cb9140fae3ac5122c972d37adf83e1248471a38147ad76f8215c8872c6fd8322",
        bytes: 34_363_039,
    },
];

const EG2_FILES: &[ModelFileSpec] = &[
    ModelFileSpec {
        filename: "vision_encoder_fp16.onnx",
        url: "https://huggingface.co/onnx-community/embeddinggemma-2-ONNX/resolve/main/onnx/vision_encoder_fp16.onnx",
        sha256: "3e2b6d5648a3ae61b572cc3ec0a23b13ebfda3b63e3c9c343c593636392a879c",
        bytes: 112_253,
    },
    ModelFileSpec {
        filename: "vision_encoder_fp16.onnx_data",
        url: "https://huggingface.co/onnx-community/embeddinggemma-2-ONNX/resolve/main/onnx/vision_encoder_fp16.onnx_data",
        sha256: "9f374070808b8b96252f7d04c9c4eae34df60283473fde5a3fbf4d9205495e19",
        bytes: 335_513_088,
    },
    ModelFileSpec {
        filename: "model_fp16.onnx",
        url: "https://huggingface.co/onnx-community/embeddinggemma-2-ONNX/resolve/main/onnx/model_fp16.onnx",
        sha256: "a49e227d7e0e5f4ee606d79879d084264366367bc6318f344ab179e35d4fd6a4",
        bytes: 425_780,
    },
    ModelFileSpec {
        filename: "model_fp16.onnx_data",
        url: "https://huggingface.co/onnx-community/embeddinggemma-2-ONNX/resolve/main/onnx/model_fp16.onnx_data",
        sha256: "b9dbe09415d77c8686ba6e216a244086f4ada1608238c13f2bfaa587ba627207",
        bytes: 542_085_120,
    },
    ModelFileSpec {
        filename: "tokenizer.json",
        url: "https://huggingface.co/onnx-community/embeddinggemma-2-ONNX/resolve/main/tokenizer.json",
        sha256: "4d777ef5bdc1aa36227abdfb77c3e49e7b9c892d16e1b6bda41c393504828be4",
        bytes: 32_170_510,
    },
];

const EG2_AUDIO_FILES: &[ModelFileSpec] = &[
    ModelFileSpec {
        filename: "audio_encoder_fp16.onnx",
        url: "https://huggingface.co/onnx-community/embeddinggemma-2-ONNX/resolve/main/onnx/audio_encoder_fp16.onnx",
        sha256: "06237e04855d57053c3880f70f2575016dec1b1ce22f262fa76c6bd010616799",
        bytes: 211_381,
    },
    ModelFileSpec {
        filename: "audio_encoder_fp16.onnx_data",
        url: "https://huggingface.co/onnx-community/embeddinggemma-2-ONNX/resolve/main/onnx/audio_encoder_fp16.onnx_data",
        sha256: "3a9417444f3cb7bb868525b66859cc1d4b7a00128ea0b111f7aee2843739cd3b",
        bytes: 586_694_912,
    },
];

pub const GEMMA4_AUDIO_SAMPLE_RATE: u32 = 16_000;
pub const GEMMA4_AUDIO_MAX_SAMPLES: usize = 16_000 * 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "lowercase"))]
pub enum EmbeddingModality {
    Visual,
    Text,
    Audio,
}

impl EmbeddingModality {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Visual => "visual",
            Self::Text => "text",
            Self::Audio => "audio",
        }
    }

    pub fn from_db(raw: &str) -> Option<Self> {
        match raw {
            "visual" => Some(Self::Visual),
            "text" => Some(Self::Text),
            "audio" => Some(Self::Audio),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub enum SemanticError {
    ModelsMissing {
        profile: SemanticModelProfile,
        dir: PathBuf,
    },
    NoCacheDir,
    Io(io::Error),
    Download(String),
    ChecksumMismatch {
        file: String,
        expected: String,
        actual: String,
    },
    Cancelled,
    Engine(String),
}

impl fmt::Display for SemanticError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ModelsMissing { profile, dir } => write!(
                f,
                "semantic models for {} are not installed (expected in {})",
                profile.display_name(),
                dir.display()
            ),
            Self::NoCacheDir => f.write_str("could not resolve platform cache directory"),
            Self::Io(err) => err.fmt(f),
            Self::Download(msg) => write!(f, "failed to download semantic model: {msg}"),
            Self::ChecksumMismatch {
                file,
                expected,
                actual,
            } => write!(
                f,
                "semantic model checksum mismatch for {file} (expected {expected}, got {actual})"
            ),
            Self::Cancelled => f.write_str("semantic model download cancelled"),
            Self::Engine(msg) => write!(f, "semantic engine error: {msg}"),
        }
    }
}

impl StdError for SemanticError {}

impl From<io::Error> for SemanticError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticModelStatus {
    pub profile: SemanticModelProfile,
    pub installed: bool,
    pub install_dir: Option<PathBuf>,
    pub total_download_bytes: u64,
    pub installed_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct SemanticDownloadProgress {
    pub file_name: String,
    pub file_index: usize,
    pub file_count: usize,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
}

/// Primary install directory following Craft suite policy
/// (`paths::cache_dir("craft")/models/semantic/<model_id>`),
/// with optional `ASSETCRAFT_SEMANTIC_MODEL_DIR` override.
pub fn primary_semantic_model_dir(profile: SemanticModelProfile) -> Option<PathBuf> {
    if let Some(override_dir) = std::env::var_os("ASSETCRAFT_SEMANTIC_MODEL_DIR")
        && !override_dir.is_empty()
    {
        return Some(PathBuf::from(override_dir).join(profile.dir_name()));
    }
    craft::settings::paths::cache_dir("craft")
        .map(|dir| dir.join("models").join("semantic").join(profile.dir_name()))
}

/// Check whether the requested semantic model profile is installed locally
/// (checking AssetCraft's primary cache directory first, then read-only Craft Launcher shared folders).
pub fn semantic_model_status(profile: SemanticModelProfile) -> SemanticModelStatus {
    let primary_dir = primary_semantic_model_dir(profile);
    let specs = profile.file_specs();
    let total_download_bytes: u64 = specs.iter().map(|s| s.bytes).sum();

    let inspect_managed_dir = |dir: &Path| -> (bool, u64) {
        let mut all_valid = true;
        let mut bytes = 0u64;
        for spec in specs {
            let path = dir.join(spec.filename);
            if let Ok(meta) = fs::metadata(&path)
                && meta.is_file()
                && meta.len() > 0
            {
                bytes = bytes.saturating_add(meta.len());
                if meta.len() != spec.bytes {
                    all_valid = false;
                }
            } else {
                all_valid = false;
            }
        }
        (all_valid, bytes)
    };

    let inspect_shared_dir = |dir: &Path| -> (bool, u64) {
        let mut all_present = true;
        let mut bytes = 0u64;
        for spec in specs {
            let path = dir.join(spec.filename);
            if let Ok(meta) = fs::metadata(&path)
                && meta.is_file()
                && meta.len() > 0
            {
                bytes = bytes.saturating_add(meta.len());
            } else {
                all_present = false;
            }
        }
        (all_present, bytes)
    };

    let mut installed = false;
    let mut installed_bytes = 0u64;
    let mut resolved_dir = primary_dir.clone();

    if let Some(ref dir) = primary_dir {
        let (ok, bytes) = inspect_managed_dir(dir);
        installed = ok;
        installed_bytes = bytes;
    }

    if !installed {
        let primary_canon = primary_dir
            .as_deref()
            .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
        for shared_dir in crate::model_folders::semantic_read_dirs(profile.dir_name()) {
            let shared_canon = fs::canonicalize(&shared_dir).unwrap_or_else(|_| shared_dir.clone());
            if primary_canon.as_deref() == Some(shared_canon.as_path()) {
                continue;
            }
            let (ok, bytes) = inspect_shared_dir(&shared_dir);
            if ok {
                installed = true;
                installed_bytes = bytes;
                resolved_dir = Some(shared_dir);
                break;
            }
        }
    }

    SemanticModelStatus {
        profile,
        installed,
        install_dir: resolved_dir,
        total_download_bytes,
        installed_bytes,
    }
}

/// Download the selected Apache-2.0 semantic model files into the shared Craft cache
/// with explicit progress reporting, cancellation, SHA-256 verification, and atomic persist.
pub fn download_semantic_models<F>(
    profile: SemanticModelProfile,
    mut on_progress: F,
) -> Result<PathBuf, SemanticError>
where
    F: FnMut(SemanticDownloadProgress) -> bool,
{
    let dir = primary_semantic_model_dir(profile).ok_or(SemanticError::NoCacheDir)?;
    fs::create_dir_all(&dir)?;

    let specs = profile.file_specs();
    let total_expected: u64 = specs.iter().map(|s| s.bytes).sum();
    let mut completed_before: u64 = 0;

    for (idx, spec) in specs.iter().enumerate() {
        let dest = dir.join(spec.filename);
        if dest.is_file() && verify_file_sha256(&dest, spec.sha256).unwrap_or(false) {
            completed_before = completed_before.saturating_add(spec.bytes);
            continue;
        }
        download_verified_file(
            spec,
            &dir,
            &dest,
            idx,
            specs.len(),
            completed_before,
            total_expected,
            &mut on_progress,
        )?;
        completed_before = completed_before.saturating_add(spec.bytes);
    }

    Ok(dir)
}

/// Import model files for `profile` from an existing offline local directory after verifying
/// every file's SHA-256 digest and persisting atomically into the shared Craft cache.
pub fn import_semantic_models_from_dir(
    profile: SemanticModelProfile,
    source_dir: &Path,
) -> Result<PathBuf, SemanticError> {
    let dest_dir = primary_semantic_model_dir(profile).ok_or(SemanticError::NoCacheDir)?;
    fs::create_dir_all(&dest_dir)?;

    for spec in profile.file_specs() {
        let src = source_dir.join(spec.filename);
        if !src.is_file() {
            return Err(SemanticError::ModelsMissing {
                profile,
                dir: source_dir.to_path_buf(),
            });
        }
        let mut reader = fs::File::open(&src)?;
        let mut temp = NamedTempFile::new_in(&dest_dir)?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            temp.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
        }
        temp.as_file().sync_all()?;
        let actual = format_hex_digest(&hasher.finalize());
        if !actual.eq_ignore_ascii_case(spec.sha256) {
            return Err(SemanticError::ChecksumMismatch {
                file: spec.filename.to_owned(),
                expected: spec.sha256.to_owned(),
                actual,
            });
        }
        let dest = dest_dir.join(spec.filename);
        temp.persist(&dest)
            .map_err(|err| SemanticError::Io(err.error))?;
    }

    Ok(dest_dir)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticAudioAddonStatus {
    pub installed: bool,
    pub install_dir: Option<PathBuf>,
    pub total_download_bytes: u64,
    pub installed_bytes: u64,
}

fn inspect_audio_addon_dir(dir: &Path, require_exact_size: bool) -> (bool, u64) {
    let mut all_valid = true;
    let mut bytes = 0u64;
    for spec in EG2_AUDIO_FILES {
        let path = dir.join(spec.filename);
        if let Ok(meta) = fs::metadata(&path)
            && meta.is_file()
            && meta.len() > 0
        {
            bytes = bytes.saturating_add(meta.len());
            if require_exact_size && meta.len() != spec.bytes {
                all_valid = false;
            }
        } else {
            all_valid = false;
        }
    }
    (all_valid, bytes)
}

/// Resolve the directory containing the optional EmbeddingGemma 2 audio encoder add-on.
/// Checks AssetCraft's primary cache first, then `extra_dir` (e.g. a shared model folder the
/// base model was loaded from), then read-only Craft Launcher shared folders.
pub(crate) fn resolve_semantic_audio_addon_dir(extra_dir: Option<&Path>) -> Option<(PathBuf, u64)> {
    let primary = primary_semantic_model_dir(SemanticModelProfile::MaxEmbeddingGemma2);
    if let Some(ref dir) = primary {
        let (ok, bytes) = inspect_audio_addon_dir(dir, true);
        if ok {
            return Some((dir.clone(), bytes));
        }
    }
    if let Some(dir) = extra_dir
        && primary.as_deref() != Some(dir)
    {
        let (ok, bytes) = inspect_audio_addon_dir(dir, false);
        if ok {
            return Some((dir.to_path_buf(), bytes));
        }
    }
    let primary_canon = primary
        .as_deref()
        .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
    let extra_canon = extra_dir.map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
    for shared_dir in crate::model_folders::semantic_read_dirs(
        SemanticModelProfile::MaxEmbeddingGemma2.dir_name(),
    ) {
        let shared_canon = fs::canonicalize(&shared_dir).unwrap_or_else(|_| shared_dir.clone());
        if extra_canon.as_deref() == Some(shared_canon.as_path())
            || primary_canon.as_deref() == Some(shared_canon.as_path())
        {
            continue;
        }
        let (ok, bytes) = inspect_audio_addon_dir(&shared_dir, false);
        if ok {
            return Some((shared_dir, bytes));
        }
    }
    None
}

/// Check whether the optional EmbeddingGemma 2 audio encoder add-on is installed locally.
pub fn semantic_audio_addon_status() -> SemanticAudioAddonStatus {
    let primary_dir = primary_semantic_model_dir(SemanticModelProfile::MaxEmbeddingGemma2);
    let total_download_bytes: u64 = EG2_AUDIO_FILES.iter().map(|s| s.bytes).sum();
    if let Some((resolved_dir, installed_bytes)) = resolve_semantic_audio_addon_dir(None) {
        return SemanticAudioAddonStatus {
            installed: true,
            install_dir: Some(resolved_dir),
            total_download_bytes,
            installed_bytes,
        };
    }
    let partial_bytes = primary_dir
        .as_deref()
        .map(|dir| inspect_audio_addon_dir(dir, false).1)
        .unwrap_or(0);
    SemanticAudioAddonStatus {
        installed: false,
        install_dir: primary_dir,
        total_download_bytes,
        installed_bytes: partial_bytes,
    }
}

/// Download the optional EmbeddingGemma 2 audio encoder add-on (~560 MB) with SHA-256 verification.
pub fn download_semantic_audio_addon<F>(mut on_progress: F) -> Result<PathBuf, SemanticError>
where
    F: FnMut(SemanticDownloadProgress) -> bool,
{
    let dir = primary_semantic_model_dir(SemanticModelProfile::MaxEmbeddingGemma2)
        .ok_or(SemanticError::NoCacheDir)?;
    fs::create_dir_all(&dir)?;

    let total_expected: u64 = EG2_AUDIO_FILES.iter().map(|s| s.bytes).sum();
    let mut completed_before: u64 = 0;
    for (idx, spec) in EG2_AUDIO_FILES.iter().enumerate() {
        let dest = dir.join(spec.filename);
        if dest.is_file() && verify_file_sha256(&dest, spec.sha256).unwrap_or(false) {
            completed_before = completed_before.saturating_add(spec.bytes);
            continue;
        }
        download_verified_file(
            spec,
            &dir,
            &dest,
            idx,
            EG2_AUDIO_FILES.len(),
            completed_before,
            total_expected,
            &mut on_progress,
        )?;
        completed_before = completed_before.saturating_add(spec.bytes);
    }
    Ok(dir)
}

/// Import the optional EmbeddingGemma 2 audio encoder add-on from a local directory with SHA-256 verification.
pub fn import_semantic_audio_addon_from_dir(source_dir: &Path) -> Result<PathBuf, SemanticError> {
    let dest_dir = primary_semantic_model_dir(SemanticModelProfile::MaxEmbeddingGemma2)
        .ok_or(SemanticError::NoCacheDir)?;
    fs::create_dir_all(&dest_dir)?;

    for spec in EG2_AUDIO_FILES {
        let src = source_dir.join(spec.filename);
        if !src.is_file() {
            return Err(SemanticError::ModelsMissing {
                profile: SemanticModelProfile::MaxEmbeddingGemma2,
                dir: source_dir.to_path_buf(),
            });
        }
        let mut reader = fs::File::open(&src)?;
        let mut temp = NamedTempFile::new_in(&dest_dir)?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            temp.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
        }
        temp.as_file().sync_all()?;
        let actual = format_hex_digest(&hasher.finalize());
        if !actual.eq_ignore_ascii_case(spec.sha256) {
            return Err(SemanticError::ChecksumMismatch {
                file: spec.filename.to_owned(),
                expected: spec.sha256.to_owned(),
                actual,
            });
        }
        let dest = dest_dir.join(spec.filename);
        temp.persist(&dest)
            .map_err(|err| SemanticError::Io(err.error))?;
    }
    Ok(dest_dir)
}

/// Remove only the optional EmbeddingGemma 2 audio encoder files from disk, keeping base models intact.
pub fn delete_semantic_audio_addon() -> Result<(), SemanticError> {
    let dir = primary_semantic_model_dir(SemanticModelProfile::MaxEmbeddingGemma2)
        .ok_or(SemanticError::NoCacheDir)?;
    for spec in EG2_AUDIO_FILES {
        let path = dir.join(spec.filename);
        if path.exists() {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

/// Delete cached model files for `profile` from disk.
pub fn delete_semantic_models(profile: SemanticModelProfile) -> Result<(), SemanticError> {
    let dir = primary_semantic_model_dir(profile).ok_or(SemanticError::NoCacheDir)?;
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn download_verified_file<F>(
    spec: &ModelFileSpec,
    dir: &Path,
    dest: &Path,
    file_index: usize,
    file_count: usize,
    completed_before: u64,
    total_expected: u64,
    on_progress: &mut F,
) -> Result<(), SemanticError>
where
    F: FnMut(SemanticDownloadProgress) -> bool,
{
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_connect(Some(std::time::Duration::from_secs(30)))
            .timeout_recv_response(Some(std::time::Duration::from_secs(30)))
            .timeout_per_read(Some(std::time::Duration::from_secs(30)))
            .build(),
    );
    let response = agent
        .get(spec.url)
        .call()
        .map_err(|err| SemanticError::Download(err.to_string()))?;
    let mut reader = response.into_body().into_reader();
    let mut temp = NamedTempFile::new_in(dir)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut file_downloaded: u64 = 0;

    loop {
        if !on_progress(SemanticDownloadProgress {
            file_name: spec.filename.to_owned(),
            file_index,
            file_count,
            downloaded_bytes: completed_before.saturating_add(file_downloaded),
            total_bytes: total_expected.max(completed_before.saturating_add(file_downloaded)),
        }) {
            return Err(SemanticError::Cancelled);
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        temp.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        file_downloaded = file_downloaded.saturating_add(n as u64);
    }
    temp.as_file().sync_all()?;

    let actual = format_hex_digest(&hasher.finalize());
    if !actual.eq_ignore_ascii_case(spec.sha256) {
        return Err(SemanticError::ChecksumMismatch {
            file: spec.filename.to_owned(),
            expected: spec.sha256.to_owned(),
            actual,
        });
    }

    temp.persist(dest)
        .map_err(|err| SemanticError::Io(err.error))?;
    Ok(())
}

fn verify_file_sha256(path: &Path, expected: &str) -> io::Result<bool> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format_hex_digest(&hasher.finalize()).eq_ignore_ascii_case(expected))
}

fn format_hex_digest(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// A decoded RGB8 visual frame with an optional segment identifier (e.g. `"t=12.5s"` for video).
#[derive(Debug, Clone)]
pub struct VisualFrame {
    pub rgb: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub segment_ref: String,
}

/// Pluggable provider that renders/extracts visual frames from creative assets
/// (implemented in `assetcraft-core` for raster + PDF and extended in `assetcraft-desktop`
/// for SVG, Video keyframes, 3D models, PSD/XCF/RAW, CAD, and Lottie).
pub trait VisualFrameProvider: Send + Sync {
    fn supports_format(&self, format: Format) -> bool;

    /// A prefix carried by the segment references of a new rendition of this format.
    /// Versioned renditions are refreshed as needed and bypass cross-asset byte-hash reuse.
    fn rendition_prefix(&self, _format: Format) -> Option<&'static str> {
        None
    }

    fn extract_frames(
        &self,
        path: &Path,
        format: Format,
    ) -> Result<Vec<VisualFrame>, SemanticError>;
}

/// Default core visual frame provider supporting direct raster codecs and PDF first page.
#[derive(Debug, Default, Clone, Copy)]
pub struct CoreVisualFrameProvider;

impl VisualFrameProvider for CoreVisualFrameProvider {
    fn supports_format(&self, format: Format) -> bool {
        is_visual_embedding_eligible(format)
    }

    fn extract_frames(
        &self,
        path: &Path,
        format: Format,
    ) -> Result<Vec<VisualFrame>, SemanticError> {
        match decode_asset_rgb8_for_embedding(path, format)? {
            Some((rgb, width, height)) => Ok(vec![VisualFrame {
                rgb,
                width,
                height,
                segment_ref: String::new(),
            }]),
            None => Ok(Vec::new()),
        }
    }
}

/// A decoded 16 kHz mono PCM audio segment ready for audio semantic embedding.
#[derive(Debug, Clone)]
pub struct AudioSegment {
    pub pcm_16k_mono: Vec<f32>,
    pub segment_ref: String,
}

/// Pluggable provider that decodes and resamples audio assets into 16 kHz mono PCM.
pub trait AudioPcmProvider: Send + Sync {
    fn supports_format(&self, format: Format) -> bool;
    fn extract_audio(
        &self,
        path: &Path,
        format: Format,
    ) -> Result<Vec<AudioSegment>, SemanticError>;
}

/// Default no-op audio provider for environments without audio decoding wired in.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopAudioProvider;

impl AudioPcmProvider for NoopAudioProvider {
    fn supports_format(&self, _format: Format) -> bool {
        false
    }

    fn extract_audio(
        &self,
        _path: &Path,
        _format: Format,
    ) -> Result<Vec<AudioSegment>, SemanticError> {
        Ok(Vec::new())
    }
}

/// Pluggable multimodal semantic embedding engine abstraction.
/// Future GPU backends (`burn/wgpu`) or additional models (`Clipstral 1B`) implement this trait.
pub trait SemanticEngine: Send + Sync {
    fn model_id(&self) -> &str;
    fn dim(&self) -> usize;
    fn min_similarity_threshold(&self) -> f32;
    fn similarity_thresholds(&self) -> SemanticThresholds {
        SemanticThresholds::uniform(self.min_similarity_threshold())
    }
    fn supports_long_text(&self) -> bool {
        false
    }
    fn supports_audio(&self) -> bool {
        false
    }
    /// Preferred visual batch size for bulk indexing (`1` on CPU, `4..=8` on GPU).
    fn preferred_visual_batch_size(&self) -> usize {
        1
    }
    fn embed_rgb8(&self, rgb: &[u8], width: u32, height: u32) -> Result<Vec<f32>, SemanticError>;
    /// Embed a batch of RGB8 frames. Engines with GPU acceleration override this to amortize
    /// shader dispatch and maximize throughput.
    fn embed_rgb8_batch(
        &self,
        frames: &[(&[u8], u32, u32)],
    ) -> Result<Vec<Vec<f32>>, SemanticError> {
        frames
            .iter()
            .map(|&(rgb, w, h)| self.embed_rgb8(rgb, w, h))
            .collect()
    }
    fn embed_text_query(&self, query: &str) -> Result<Vec<f32>, SemanticError>;
    fn embed_text_document(&self, title: &str, text: &str) -> Result<Vec<f32>, SemanticError> {
        let combined = if title.trim().is_empty() {
            text.to_owned()
        } else if text.trim().is_empty() {
            title.to_owned()
        } else {
            format!("{title} {text}")
        };
        self.embed_text_query(&combined)
    }
    /// Embed a batch of `(title, text)` documents.
    fn embed_text_documents_batch(
        &self,
        docs: &[(&str, &str)],
    ) -> Result<Vec<Vec<f32>>, SemanticError> {
        docs.iter()
            .map(|&(title, text)| self.embed_text_document(title, text))
            .collect()
    }
    fn embed_audio_pcm16k(&self, _pcm_16k: &[f32]) -> Result<Vec<f32>, SemanticError> {
        Err(SemanticError::Engine(
            "audio embeddings are not supported by this model".to_owned(),
        ))
    }
}

/// Pure-Rust `rten 0.28` + `tokenizers` multimodal engine supporting both
/// `CompactSiglip2` and `MaxEmbeddingGemma2`, with lazy modular model loading and explicit unload.
pub struct RtenSemanticEngine {
    profile: SemanticModelProfile,
    model_dir: PathBuf,
    eg2_max_soft_tokens: usize,
    vision: Mutex<Option<Model>>,
    text: Mutex<Option<Model>>,
    audio: Mutex<Option<Model>>,
    tokenizer: Mutex<Option<Tokenizer>>,
}

impl RtenSemanticEngine {
    pub fn open_default(profile: SemanticModelProfile) -> Result<Self, SemanticError> {
        let status = semantic_model_status(profile);
        let dir = status.install_dir.ok_or(SemanticError::NoCacheDir)?;
        if !status.installed {
            return Err(SemanticError::ModelsMissing { profile, dir });
        }
        Self::open_from_dir(profile, dir)
    }

    pub fn open_from_dir(
        profile: SemanticModelProfile,
        model_dir: PathBuf,
    ) -> Result<Self, SemanticError> {
        for spec in profile.file_specs() {
            if !model_dir.join(spec.filename).is_file() {
                return Err(SemanticError::ModelsMissing {
                    profile,
                    dir: model_dir,
                });
            }
        }
        Ok(Self {
            profile,
            model_dir,
            eg2_max_soft_tokens: DEFAULT_EG2_SOFT_TOKENS,
            vision: Mutex::new(None),
            text: Mutex::new(None),
            audio: Mutex::new(None),
            tokenizer: Mutex::new(None),
        })
    }

    pub fn with_eg2_max_soft_tokens(mut self, max_soft_tokens: usize) -> Self {
        self.eg2_max_soft_tokens = match max_soft_tokens {
            0..=70 => 70,
            71..=140 => 140,
            _ => MAX_EG2_SOFT_TOKENS,
        };
        self
    }

    pub fn profile(&self) -> SemanticModelProfile {
        self.profile
    }

    /// Release all loaded ONNX models and tokenizer from RAM.
    pub fn unload(&self) {
        if let Ok(mut guard) = self.vision.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = self.text.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = self.audio.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = self.tokenizer.lock() {
            *guard = None;
        }
    }

    pub fn is_loaded(&self) -> bool {
        let v = self.vision.lock().map(|g| g.is_some()).unwrap_or(false);
        let t = self.text.lock().map(|g| g.is_some()).unwrap_or(false);
        let a = self.audio.lock().map(|g| g.is_some()).unwrap_or(false);
        v || t || a
    }

    /// Returns the loaded state without waiting for model loading or inference.
    /// A busy model slot makes the state unavailable until a later read.
    pub fn try_is_loaded(&self) -> Option<bool> {
        Some(
            self.vision.try_lock().ok()?.is_some()
                || self.text.try_lock().ok()?.is_some()
                || self.audio.try_lock().ok()?.is_some(),
        )
    }

    fn resolve_audio_addon_dir(&self) -> Option<PathBuf> {
        if self.profile != SemanticModelProfile::MaxEmbeddingGemma2 {
            return None;
        }
        resolve_semantic_audio_addon_dir(Some(&self.model_dir)).map(|(dir, _)| dir)
    }

    fn has_audio_addon(&self) -> bool {
        self.resolve_audio_addon_dir().is_some()
    }

    fn with_audio_model<R>(
        &self,
        f: impl FnOnce(&Model) -> Result<R, SemanticError>,
    ) -> Result<R, SemanticError> {
        let Some(audio_dir) = self.resolve_audio_addon_dir() else {
            return Err(SemanticError::Engine(
                "EmbeddingGemma 2 audio encoder add-on is not installed".to_owned(),
            ));
        };
        let mut guard = self
            .audio
            .lock()
            .map_err(|_| SemanticError::Engine("audio model lock poisoned".to_owned()))?;
        if guard.is_none() {
            let loaded = ModelOptions::with_all_ops()
                .load_file(audio_dir.join("audio_encoder_fp16.onnx"))
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            *guard = Some(loaded);
        }
        let model = guard
            .as_ref()
            .ok_or_else(|| SemanticError::Engine("audio model unavailable".to_owned()))?;
        f(model)
    }

    fn with_vision_model<R>(
        &self,
        f: impl FnOnce(&Model) -> Result<R, SemanticError>,
    ) -> Result<R, SemanticError> {
        let mut guard = self
            .vision
            .lock()
            .map_err(|_| SemanticError::Engine("vision model lock poisoned".to_owned()))?;
        if guard.is_none() {
            let file = match self.profile {
                SemanticModelProfile::CompactSiglip2 => "vision_model_int8.onnx",
                SemanticModelProfile::MaxEmbeddingGemma2 => "vision_encoder_fp16.onnx",
            };
            let loaded = ModelOptions::with_all_ops()
                .load_file(self.model_dir.join(file))
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            *guard = Some(loaded);
        }
        let model = guard
            .as_ref()
            .ok_or_else(|| SemanticError::Engine("vision model unavailable".to_owned()))?;
        f(model)
    }

    fn with_text_model<R>(
        &self,
        f: impl FnOnce(&Model) -> Result<R, SemanticError>,
    ) -> Result<R, SemanticError> {
        let mut guard = self
            .text
            .lock()
            .map_err(|_| SemanticError::Engine("text model lock poisoned".to_owned()))?;
        if guard.is_none() {
            let file = match self.profile {
                SemanticModelProfile::CompactSiglip2 => "text_model_int8.onnx",
                SemanticModelProfile::MaxEmbeddingGemma2 => "model_fp16.onnx",
            };
            let loaded = ModelOptions::with_all_ops()
                .load_file(self.model_dir.join(file))
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            *guard = Some(loaded);
        }
        let model = guard
            .as_ref()
            .ok_or_else(|| SemanticError::Engine("text model unavailable".to_owned()))?;
        f(model)
    }

    fn with_tokenizer<R>(
        &self,
        f: impl FnOnce(&Tokenizer) -> Result<R, SemanticError>,
    ) -> Result<R, SemanticError> {
        let mut guard = self
            .tokenizer
            .lock()
            .map_err(|_| SemanticError::Engine("tokenizer lock poisoned".to_owned()))?;
        if guard.is_none() {
            let loaded = Tokenizer::from_file(self.model_dir.join("tokenizer.json"))
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            *guard = Some(loaded);
        }
        let tokenizer = guard
            .as_ref()
            .ok_or_else(|| SemanticError::Engine("tokenizer unavailable".to_owned()))?;
        f(tokenizer)
    }

    fn run_siglip2_image(
        &self,
        rgb: &[u8],
        width: u32,
        height: u32,
    ) -> Result<Vec<f32>, SemanticError> {
        let resized = resize_rgb8_bilinear(rgb, width, height, 224, 224);
        let mut chw = vec![0.0f32; 3 * 224 * 224];
        for y in 0..224usize {
            for x in 0..224usize {
                let src = (y * 224 + x) * 3;
                for c in 0..3usize {
                    chw[c * 224 * 224 + y * 224 + x] =
                        (resized[src + c] as f32 / 255.0 - 0.5) * 2.0;
                }
            }
        }
        let input = NdTensor::from_data([1, 3, 224, 224], chw);
        self.with_vision_model(|model| {
            let in_id = model
                .node_id("pixel_values")
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            let out_id = model
                .node_id("pooler_output")
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            let outputs = model
                .run(
                    vec![(in_id, ValueOrView::from(input.view()))],
                    &[out_id],
                    None,
                )
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            let mut vec: Vec<f32> = outputs[0]
                .as_tensor_view::<f32>()
                .ok_or_else(|| SemanticError::Engine("expected f32 tensor output".to_owned()))?
                .iter()
                .copied()
                .collect();
            l2_normalize(&mut vec);
            Ok(vec)
        })
    }

    fn run_siglip2_text(&self, text: &str) -> Result<Vec<f32>, SemanticError> {
        let clipped: String = text.trim().chars().take(MAX_TEXT_CHARS_SHORT).collect();
        let lower = clipped.to_lowercase();
        let mut ids = self.with_tokenizer(|tok| {
            let encoded = tok
                .encode(lower.as_str(), false)
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            Ok(encoded
                .get_ids()
                .iter()
                .take(63)
                .map(|&id| id as i32)
                .collect::<Vec<_>>())
        })?;
        ids.push(1); // <eos>
        while ids.len() < 64 {
            ids.push(1);
        }
        let input = NdTensor::from_data([1, 64], ids);
        self.with_text_model(|model| {
            let in_id = model
                .node_id("input_ids")
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            let out_id = model
                .node_id("pooler_output")
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            let outputs = model
                .run(
                    vec![(in_id, ValueOrView::from(input.view()))],
                    &[out_id],
                    None,
                )
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            let mut vec: Vec<f32> = outputs[0]
                .as_tensor_view::<f32>()
                .ok_or_else(|| SemanticError::Engine("expected f32 tensor output".to_owned()))?
                .iter()
                .copied()
                .collect();
            l2_normalize(&mut vec);
            Ok(vec)
        })
    }

    fn run_eg2_image(
        &self,
        rgb: &[u8],
        width: u32,
        height: u32,
    ) -> Result<Vec<f32>, SemanticError> {
        let (pix, pos) = eg2_build_image_patches(rgb, width, height, self.eg2_max_soft_tokens);
        let img_feat: Tensor<f32> = self.with_vision_model(|model| {
            let v_pix = model
                .node_id("pixel_values")
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            let v_pos = model
                .node_id("pixel_position_ids")
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            let v_out = model
                .node_id("image_features")
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            let outputs = model
                .run(
                    vec![
                        (v_pix, ValueOrView::from(pix.view())),
                        (v_pos, ValueOrView::from(pos.view())),
                    ],
                    &[v_out],
                    None,
                )
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            Ok(outputs[0]
                .as_tensor_view::<f32>()
                .ok_or_else(|| SemanticError::Engine("expected f32 tensor output".to_owned()))?
                .to_tensor())
        })?;

        let actual_soft = img_feat.shape().first().copied().unwrap_or(0);
        if actual_soft == 0 {
            return Err(SemanticError::Engine(
                "EmbeddingGemma 2 vision encoder returned zero soft tokens".to_owned(),
            ));
        }
        // <bos>=2, <boi>=255999, <image>=258880 * actual_soft, <eoi>=258882, <eos>=1
        let mut ids = Vec::with_capacity(actual_soft + 4);
        ids.push(2i32);
        ids.push(255_999i32);
        ids.resize(ids.len() + actual_soft, 258_880i32);
        ids.push(258_882i32);
        ids.push(1i32);
        let seq_len = ids.len();
        let ids_t = NdTensor::from_data([1, seq_len], ids);
        let mask_t = NdTensor::from_data([1, seq_len], vec![1i32; seq_len]);
        let empty = NdTensor::<f32, 2>::zeros([0, 512]);

        self.with_text_model(|model| {
            run_eg2_backbone(
                model,
                ids_t.view(),
                mask_t.view(),
                ValueOrView::from(img_feat.view()),
                ValueOrView::from(empty.view()),
                ValueOrView::from(empty.view()),
            )
        })
    }

    fn run_eg2_text(&self, prompt: &str) -> Result<Vec<f32>, SemanticError> {
        let clipped: String = prompt.chars().take(MAX_TEXT_CHARS_LONG).collect();
        let mut ids = self.with_tokenizer(|tok| {
            let encoded = tok
                .encode(clipped.as_str(), false)
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            let mut v = Vec::with_capacity(encoded.get_ids().len().min(2046) + 2);
            v.push(2i32); // <bos>
            v.extend(encoded.get_ids().iter().take(2046).map(|&id| id as i32));
            v.push(1i32); // <eos>
            Ok(v)
        })?;
        if ids.len() < 2 {
            ids = vec![2, 1];
        }
        let seq_len = ids.len();
        let ids_t = NdTensor::from_data([1, seq_len], ids);
        let mask_t = NdTensor::from_data([1, seq_len], vec![1i32; seq_len]);
        let empty = NdTensor::<f32, 2>::zeros([0, 512]);

        self.with_text_model(|model| {
            run_eg2_backbone(
                model,
                ids_t.view(),
                mask_t.view(),
                ValueOrView::from(empty.view()),
                ValueOrView::from(empty.view()),
                ValueOrView::from(empty.view()),
            )
        })
    }

    pub(crate) fn extract_eg2_audio_features(
        &self,
        pcm_16k: &[f32],
    ) -> Result<(Vec<f32>, usize), SemanticError> {
        let (mel_flat, num_frames) = compute_gemma4_log_mel_16k(pcm_16k);
        if num_frames == 0 {
            return Err(SemanticError::Engine(
                "audio clip is too short to produce mel frames".to_owned(),
            ));
        }
        let feat_t = NdTensor::from_data([1, num_frames, 128], mel_flat);
        let mask_t = NdTensor::from_data([1, num_frames], vec![1i32; num_frames]);
        self.with_audio_model(|model| {
            let a_feat = model
                .node_id("input_features")
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            let a_mask = model
                .node_id("input_features_mask")
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            let a_out = model
                .node_id("audio_features")
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            let outputs = model
                .run(
                    vec![
                        (a_feat, ValueOrView::from(feat_t.view())),
                        (a_mask, ValueOrView::from(mask_t.view())),
                    ],
                    &[a_out],
                    None,
                )
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            let view = outputs[0].as_tensor_view::<f32>().ok_or_else(|| {
                SemanticError::Engine("expected f32 audio tensor output".to_owned())
            })?;
            let num_tokens = view.shape().first().copied().unwrap_or(0);
            if num_tokens == 0 {
                return Err(SemanticError::Engine(
                    "EmbeddingGemma 2 audio encoder returned zero audio tokens".to_owned(),
                ));
            }
            Ok((view.iter().copied().collect(), num_tokens))
        })
    }

    fn run_eg2_audio(&self, pcm_16k: &[f32]) -> Result<Vec<f32>, SemanticError> {
        let (aud_vec, num_audio_tokens) = self.extract_eg2_audio_features(pcm_16k)?;
        let aud_feat = NdTensor::from_data([num_audio_tokens, 512], aud_vec);
        // <bos>=2, <|audio>=256000, <|audio|>=258881 * N, <audio|>=258883, <eos>=1
        let mut ids = Vec::with_capacity(num_audio_tokens + 4);
        ids.push(2i32);
        ids.push(256_000i32);
        ids.resize(ids.len() + num_audio_tokens, 258_881i32);
        ids.push(258_883i32);
        ids.push(1i32);
        let seq_len = ids.len();
        let ids_t = NdTensor::from_data([1, seq_len], ids);
        let att_mask = NdTensor::from_data([1, seq_len], vec![1i32; seq_len]);
        let empty = NdTensor::<f32, 2>::zeros([0, 512]);

        self.with_text_model(|model| {
            run_eg2_backbone(
                model,
                ids_t.view(),
                att_mask.view(),
                ValueOrView::from(empty.view()),
                ValueOrView::from(empty.view()),
                ValueOrView::from(aud_feat.view()),
            )
        })
    }
}

fn run_eg2_backbone(
    model: &Model,
    ids: rten_tensor::NdTensorView<'_, i32, 2>,
    mask: rten_tensor::NdTensorView<'_, i32, 2>,
    img_feat: ValueOrView<'_>,
    vid_feat: ValueOrView<'_>,
    aud_feat: ValueOrView<'_>,
) -> Result<Vec<f32>, SemanticError> {
    let m_ids = model
        .node_id("input_ids")
        .map_err(|err| SemanticError::Engine(err.to_string()))?;
    let m_mask = model
        .node_id("attention_mask")
        .map_err(|err| SemanticError::Engine(err.to_string()))?;
    let m_img = model
        .node_id("image_features")
        .map_err(|err| SemanticError::Engine(err.to_string()))?;
    let m_vid = model
        .node_id("video_features")
        .map_err(|err| SemanticError::Engine(err.to_string()))?;
    let m_aud = model
        .node_id("audio_features")
        .map_err(|err| SemanticError::Engine(err.to_string()))?;
    let m_out = model
        .node_id("sentence_embedding")
        .map_err(|err| SemanticError::Engine(err.to_string()))?;
    let outputs = model
        .run(
            vec![
                (m_ids, ValueOrView::from(ids)),
                (m_mask, ValueOrView::from(mask)),
                (m_img, img_feat),
                (m_vid, vid_feat),
                (m_aud, aud_feat),
            ],
            &[m_out],
            None,
        )
        .map_err(|err| SemanticError::Engine(err.to_string()))?;
    let mut vec: Vec<f32> = outputs[0]
        .as_tensor_view::<f32>()
        .ok_or_else(|| SemanticError::Engine("expected f32 tensor output".to_owned()))?
        .iter()
        .copied()
        .collect();
    l2_normalize(&mut vec);
    Ok(vec)
}

impl SemanticEngine for RtenSemanticEngine {
    fn model_id(&self) -> &str {
        self.profile.model_id()
    }

    fn dim(&self) -> usize {
        self.profile.dim()
    }

    fn min_similarity_threshold(&self) -> f32 {
        self.profile.min_similarity_threshold()
    }

    fn similarity_thresholds(&self) -> SemanticThresholds {
        self.profile.similarity_thresholds()
    }

    fn supports_long_text(&self) -> bool {
        matches!(self.profile, SemanticModelProfile::MaxEmbeddingGemma2)
    }

    fn supports_audio(&self) -> bool {
        self.has_audio_addon()
    }

    fn embed_audio_pcm16k(&self, pcm_16k: &[f32]) -> Result<Vec<f32>, SemanticError> {
        match self.profile {
            SemanticModelProfile::CompactSiglip2 => Err(SemanticError::Engine(
                "audio embeddings require Max (EmbeddingGemma 2) with the audio add-on".to_owned(),
            )),
            SemanticModelProfile::MaxEmbeddingGemma2 => self.run_eg2_audio(pcm_16k),
        }
    }

    fn embed_rgb8(&self, rgb: &[u8], width: u32, height: u32) -> Result<Vec<f32>, SemanticError> {
        if width == 0 || height == 0 || rgb.len() < (width as usize) * (height as usize) * 3 {
            return Err(SemanticError::Engine(
                "invalid RGB8 image buffer".to_owned(),
            ));
        }
        match self.profile {
            SemanticModelProfile::CompactSiglip2 => self.run_siglip2_image(rgb, width, height),
            SemanticModelProfile::MaxEmbeddingGemma2 => self.run_eg2_image(rgb, width, height),
        }
    }

    fn embed_text_query(&self, query: &str) -> Result<Vec<f32>, SemanticError> {
        match self.profile {
            SemanticModelProfile::CompactSiglip2 => self.run_siglip2_text(query),
            SemanticModelProfile::MaxEmbeddingGemma2 => {
                let prompt = format!("task: search result | query: {}", query.trim());
                self.run_eg2_text(&prompt)
            }
        }
    }

    fn embed_text_document(&self, title: &str, text: &str) -> Result<Vec<f32>, SemanticError> {
        match self.profile {
            SemanticModelProfile::CompactSiglip2 => {
                let combined = if title.trim().is_empty() {
                    text.trim().to_owned()
                } else if text.trim().is_empty() {
                    title.trim().to_owned()
                } else {
                    format!("{} {}", title.trim(), text.trim())
                };
                self.run_siglip2_text(&combined)
            }
            SemanticModelProfile::MaxEmbeddingGemma2 => {
                let t = title.trim();
                let title_field = if t.is_empty() { "none" } else { t };
                let prompt = format!("title: {title_field} | text: {}", text.trim());
                self.run_eg2_text(&prompt)
            }
        }
    }
}

pub(crate) fn eg2_build_image_patches_vec(
    rgb: &[u8],
    width: u32,
    height: u32,
    max_soft_tokens: usize,
) -> (Vec<f32>, Vec<i32>, usize, usize) {
    let w = f64::from(width.max(1));
    let h = f64::from(height.max(1));
    let patch_size = 16usize;
    let pool = 3usize;
    let side_mult = patch_size * pool; // 48
    let max_patches = max_soft_tokens * pool * pool;
    let max_pixels = (max_patches * patch_size * patch_size) as f64;
    let scale = (max_pixels / (w * h)).sqrt().min(1.0);
    let mut tw = ((w * scale) / side_mult as f64).floor().max(1.0) as usize * side_mult;
    let mut th = ((h * scale) / side_mult as f64).floor().max(1.0) as usize * side_mult;
    while (tw / patch_size) * (th / patch_size) > max_patches {
        if tw >= th && tw > side_mult {
            tw -= side_mult;
        } else if th > side_mult {
            th -= side_mult;
        } else {
            break;
        }
    }
    let resized = resize_rgb8_bilinear(rgb, width, height, tw as u32, th as u32);
    let pw = tw / patch_size;
    let ph = th / patch_size;
    let num_patches = pw * ph;

    let mut pixels = Vec::with_capacity(num_patches * patch_size * patch_size * 3);
    let mut pos_ids = Vec::with_capacity(num_patches * 2);
    for py in 0..ph {
        for px in 0..pw {
            pos_ids.push(px as i32);
            pos_ids.push(py as i32);
            for dy in 0..patch_size {
                let sy = py * patch_size + dy;
                for dx in 0..patch_size {
                    let sx = px * patch_size + dx;
                    let idx = (sy * tw + sx) * 3;
                    pixels.push(resized[idx] as f32 / 255.0);
                    pixels.push(resized[idx + 1] as f32 / 255.0);
                    pixels.push(resized[idx + 2] as f32 / 255.0);
                }
            }
        }
    }
    (pixels, pos_ids, pw, ph)
}

fn eg2_build_image_patches(
    rgb: &[u8],
    width: u32,
    height: u32,
    max_soft_tokens: usize,
) -> (NdTensor<f32, 3>, NdTensor<i32, 3>) {
    let (pixels, pos_ids, pw, ph) =
        eg2_build_image_patches_vec(rgb, width, height, max_soft_tokens);
    let num_patches = pw * ph;
    (
        NdTensor::from_data([1, num_patches, 768], pixels),
        NdTensor::from_data([1, num_patches, 2], pos_ids),
    )
}

/// Normalize a float vector to unit L2 norm in place.
pub fn l2_normalize(v: &mut [f32]) {
    let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm.is_finite() && norm > 1e-12 {
        for x in v.iter_mut() {
            *x /= norm;
        }
    }
}

/// Quantized `int8` representation of a unit-normalized embedding vector.
#[derive(Debug, Clone, PartialEq)]
pub struct QuantizedEmbedding {
    pub bytes: Vec<u8>,
    pub scale: f32,
}

impl QuantizedEmbedding {
    pub fn from_f32(raw: &[f32]) -> Self {
        let mut norm = raw.to_vec();
        l2_normalize(&mut norm);
        let max_abs = norm
            .iter()
            .map(|x| x.abs())
            .filter(|x| x.is_finite())
            .fold(0.0f32, f32::max);
        let scale = if max_abs > 1e-12 {
            max_abs / 127.0
        } else {
            1.0
        };
        let bytes = norm
            .iter()
            .map(|&x| {
                let q = if x.is_finite() {
                    (x / scale).round().clamp(-127.0, 127.0) as i8
                } else {
                    0i8
                };
                q as u8
            })
            .collect();
        Self { bytes, scale }
    }

    pub fn dim(&self) -> usize {
        self.bytes.len()
    }
}

/// Pure-Rust auto-vectorized cosine similarity between an `f32` unit query vector
/// and a stored `int8`-quantized embedding (`bytes` = two's-complement `i8`).
pub fn cosine_similarity_f32_i8(query_unit: &[f32], stored_bytes: &[u8], stored_scale: f32) -> f32 {
    if query_unit.len() != stored_bytes.len() || query_unit.is_empty() {
        return 0.0;
    }
    let mut acc = 0.0f32;
    for (&q, &b) in query_unit.iter().zip(stored_bytes.iter()) {
        acc += q * (b as i8 as f32);
    }
    acc * stored_scale
}

/// Pure-Rust integer dot-product cosine similarity between two `int8`-quantized embeddings.
pub fn cosine_similarity_i8_pair(
    a_bytes: &[u8],
    a_scale: f32,
    b_bytes: &[u8],
    b_scale: f32,
) -> f32 {
    if a_bytes.len() != b_bytes.len() || a_bytes.is_empty() {
        return 0.0;
    }
    let mut acc = 0i32;
    for (&a, &b) in a_bytes.iter().zip(b_bytes.iter()) {
        acc += (a as i8 as i32) * (b as i8 as i32);
    }
    (acc as f32) * a_scale * b_scale
}

/// A single stored embedding row loaded into memory for fast linear scanning.
#[derive(Debug, Clone)]
pub struct StoredEmbedding {
    pub asset_id: Uuid,
    pub modality: EmbeddingModality,
    pub segment_index: i64,
    pub segment_ref: String,
    pub vector: Vec<u8>,
    pub scale: f32,
}

/// In-memory pure-Rust vector scan index for one `(library, model_id)`.
#[derive(Debug, Clone, Default)]
pub struct InMemoryVectorIndex {
    pub model_id: String,
    pub entries: Vec<StoredEmbedding>,
}

impl InMemoryVectorIndex {
    pub fn new(model_id: String, entries: Vec<StoredEmbedding>) -> Self {
        Self { model_id, entries }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Rank assets by cosine similarity against a unit-normalized `f32` query vector,
    /// optionally filtering by modality and minimum similarity threshold.
    /// When an asset has multiple segments or modalities, keeps its best score.
    pub fn search_f32(
        &self,
        query_unit: &[f32],
        modality: Option<EmbeddingModality>,
        min_score: f32,
        limit: usize,
    ) -> Vec<(Uuid, f32)> {
        let mut best: HashMap<Uuid, f32> = HashMap::new();
        for entry in &self.entries {
            if let Some(m) = modality
                && entry.modality != m
            {
                continue;
            }
            let score = cosine_similarity_f32_i8(query_unit, &entry.vector, entry.scale);
            if score >= min_score {
                best.entry(entry.asset_id)
                    .and_modify(|prev| {
                        if score > *prev {
                            *prev = score;
                        }
                    })
                    .or_insert(score);
            }
        }
        let mut ranked: Vec<(Uuid, f32)> = best.into_iter().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        if limit > 0 {
            ranked.truncate(limit);
        }
        ranked
    }

    /// Rank assets by similarity to an existing quantized embedding (e.g. "Find similar").
    pub fn search_i8(
        &self,
        query_bytes: &[u8],
        query_scale: f32,
        modality: Option<EmbeddingModality>,
        exclude_asset: Option<Uuid>,
        min_score: f32,
        limit: usize,
    ) -> Vec<(Uuid, f32)> {
        let mut best: HashMap<Uuid, f32> = HashMap::new();
        for entry in &self.entries {
            if exclude_asset == Some(entry.asset_id) {
                continue;
            }
            if let Some(m) = modality
                && entry.modality != m
            {
                continue;
            }
            let score =
                cosine_similarity_i8_pair(query_bytes, query_scale, &entry.vector, entry.scale);
            if score >= min_score {
                best.entry(entry.asset_id)
                    .and_modify(|prev| {
                        if score > *prev {
                            *prev = score;
                        }
                    })
                    .or_insert(score);
            }
        }
        let mut ranked: Vec<(Uuid, f32)> = best.into_iter().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        if limit > 0 {
            ranked.truncate(limit);
        }
        ranked
    }
}

/// Returns true if `format` can be decoded directly into an RGB8 image for visual embeddings
/// in `assetcraft-core` (decodable raster formats + PDF first page).
pub fn is_visual_embedding_eligible(format: Format) -> bool {
    format == Format::Pdf || image_codec_for(format).is_some()
}

/// Returns true if `format` can yield a visual frame via a rich desktop preview provider
/// (raster codecs, PDF, SVG, video keyframes, 3D models, CAD, PSD/XCF/RAW, KTX/DDS, Lottie).
pub fn is_rich_visual_format(format: Format) -> bool {
    is_visual_embedding_eligible(format)
        || format.codec().is_some()
        || format.is_video()
        || format.is_model()
        || format.is_cad()
        || matches!(
            format,
            Format::Svg
                | Format::Svgz
                | Format::Eps
                | Format::Raw
                | Format::Psd
                | Format::Psb
                | Format::Ora
                | Format::Kra
                | Format::Pcraft
                | Format::VectorCraft
                | Format::DesignCraft
                | Format::Xcf
                | Format::Lottie
                | Format::DotLottie
                | Format::Sketch
                | Format::Ktx
                | Format::Ktx2
                | Format::Basis
        )
}

/// Split long document text into overlapping UTF-8-safe segments on natural word/line boundaries.
pub fn chunk_text_segments(
    text: &str,
    max_chars: usize,
    overlap_chars: usize,
    max_segments: usize,
) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() || max_chars == 0 || max_segments == 0 {
        return Vec::new();
    }
    let char_indices: Vec<(usize, char)> = trimmed.char_indices().collect();
    let total_chars = char_indices.len();
    if total_chars <= max_chars || max_segments == 1 {
        let end_byte = if total_chars <= max_chars {
            trimmed.len()
        } else {
            char_indices[max_chars].0
        };
        return vec![trimmed[..end_byte].trim().to_owned()];
    }

    let safe_overlap = overlap_chars.min(max_chars / 2);
    let mut chunks = Vec::new();
    let mut start = 0usize;

    while start < total_chars && chunks.len() < max_segments {
        let ideal_end = (start + max_chars).min(total_chars);
        let end = if ideal_end < total_chars {
            let min_break = start + (max_chars / 2);
            let mut chosen = ideal_end;
            for idx in (min_break..ideal_end).rev() {
                let ch = char_indices[idx].1;
                if ch == '\n' || ch.is_whitespace() {
                    chosen = idx;
                    break;
                }
            }
            if chosen <= start { ideal_end } else { chosen }
        } else {
            total_chars
        };

        let start_byte = char_indices[start].0;
        let end_byte = if end >= total_chars {
            trimmed.len()
        } else {
            char_indices[end].0
        };
        let piece = trimmed[start_byte..end_byte].trim();
        if !piece.is_empty() {
            chunks.push(piece.to_owned());
        }
        if end >= total_chars {
            break;
        }
        let next_start = end.saturating_sub(safe_overlap);
        start = if next_start <= start { end } else { next_start };
    }
    chunks
}

/// Compute 128-bin HTK log-mel spectrogram matching `Gemma4AudioFeatureExtractor`
/// (`16 kHz` mono PCM, semicausal left-pad 160, frame 320, hop 160, 512-pt FFT, `ln(mel + 0.001)`).
/// Returns `(flat_features, num_frames)` with shape `[num_frames, 128]`.
pub fn compute_gemma4_log_mel_16k(pcm_16k: &[f32]) -> (Vec<f32>, usize) {
    const FRAME_LEN: usize = 320;
    const HOP_LEN: usize = 160;
    const FFT_LEN: usize = 512;
    const NUM_BINS: usize = FFT_LEN / 2 + 1; // 257
    const NUM_MELS: usize = 128;
    const LOG_FLOOR: f32 = 0.001;

    if pcm_16k.is_empty() {
        return (Vec::new(), 0);
    }
    let clipped = &pcm_16k[..pcm_16k.len().min(GEMMA4_AUDIO_MAX_SAMPLES)];
    // Semicausal left-pad by `HOP_LEN` (160) zeros so frame 0 centers on sample 0.
    let mut padded = Vec::with_capacity(clipped.len() + HOP_LEN);
    padded.resize(HOP_LEN, 0.0f32);
    padded.extend(clipped.iter().map(|&s| {
        if s.is_finite() {
            s.clamp(-1.0, 1.0)
        } else {
            0.0
        }
    }));
    if padded.len() < FRAME_LEN {
        padded.resize(FRAME_LEN, 0.0f32);
    }

    let num_frames = (padded.len() - FRAME_LEN) / HOP_LEN + 1;
    if num_frames == 0 {
        return (Vec::new(), 0);
    }

    // Periodic Hann window of length 320.
    let mut window = [0.0f32; FRAME_LEN];
    for (n, w) in window.iter_mut().enumerate() {
        let phase = 2.0 * std::f64::consts::PI * (n as f64) / (FRAME_LEN as f64);
        *w = (0.5 - 0.5 * phase.cos()) as f32;
    }

    // Precompute sparse 128-bin HTK mel filterbank (0..8000 Hz, unnormalized).
    let filterbank = build_htk_mel_filterbank(
        NUM_MELS,
        NUM_BINS,
        f64::from(GEMMA4_AUDIO_SAMPLE_RATE),
        0.0,
        f64::from(GEMMA4_AUDIO_SAMPLE_RATE) * 0.5,
    );

    let mut out = Vec::with_capacity(num_frames * NUM_MELS);
    let mut re = [0.0f32; FFT_LEN];
    let mut im = [0.0f32; FFT_LEN];
    let mut mag = [0.0f32; NUM_BINS];

    for frame_idx in 0..num_frames {
        let offset = frame_idx * HOP_LEN;
        re.fill(0.0);
        im.fill(0.0);
        for n in 0..FRAME_LEN {
            re[n] = padded[offset + n] * window[n];
        }
        fft_radix2_512(&mut re, &mut im);
        for k in 0..NUM_BINS {
            mag[k] = (re[k] * re[k] + im[k] * im[k]).sqrt();
        }
        for bin_weights in &filterbank {
            let mut energy = 0.0f32;
            for &(k, weight) in bin_weights {
                energy += mag[k] * weight;
            }
            out.push((energy + LOG_FLOOR).ln());
        }
    }

    (out, num_frames)
}

fn hz_to_htk_mel(hz: f64) -> f64 {
    2595.0 * (1.0 + hz / 700.0).log10()
}

fn htk_mel_to_hz(mel: f64) -> f64 {
    700.0 * (10.0f64.powf(mel / 2595.0) - 1.0)
}

fn build_htk_mel_filterbank(
    num_mels: usize,
    num_bins: usize,
    sample_rate: f64,
    min_hz: f64,
    max_hz: f64,
) -> Vec<Vec<(usize, f32)>> {
    let mel_min = hz_to_htk_mel(min_hz);
    let mel_max = hz_to_htk_mel(max_hz);
    let mut mel_hz = Vec::with_capacity(num_mels + 2);
    for i in 0..(num_mels + 2) {
        let frac = (i as f64) / ((num_mels + 1) as f64);
        mel_hz.push(htk_mel_to_hz(mel_min + frac * (mel_max - mel_min)));
    }
    let fft_len = (num_bins - 1) * 2;
    let bin_hz = sample_rate / (fft_len as f64);

    let mut bank = Vec::with_capacity(num_mels);
    for m in 0..num_mels {
        let left = mel_hz[m];
        let center = mel_hz[m + 1];
        let right = mel_hz[m + 2];
        let mut weights = Vec::new();
        for k in 0..num_bins {
            let freq = (k as f64) * bin_hz;
            let w = if freq > left && freq <= center && center > left {
                (freq - left) / (center - left)
            } else if freq > center && freq < right && right > center {
                (right - freq) / (right - center)
            } else {
                0.0
            };
            if w > 0.0 {
                weights.push((k, w as f32));
            }
        }
        bank.push(weights);
    }
    bank
}

fn fft_radix2_512(re: &mut [f32; 512], im: &mut [f32; 512]) {
    const N: usize = 512;
    // Bit-reversal permutation for N = 512 (9 bits).
    for i in 0..N {
        let j = (i.reverse_bits()) >> (usize::BITS - 9);
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2usize;
    while len <= N {
        let half = len / 2;
        let angle_step = -2.0 * std::f64::consts::PI / (len as f64);
        for start in (0..N).step_by(len) {
            for k in 0..half {
                let angle = angle_step * (k as f64);
                let wr = angle.cos() as f32;
                let wi = angle.sin() as f32;
                let u = start + k;
                let v = start + k + half;
                let tr = wr * re[v] - wi * im[v];
                let ti = wr * im[v] + wi * re[v];
                re[v] = re[u] - tr;
                im[v] = im[u] - ti;
                re[u] += tr;
                im[u] += ti;
            }
        }
        len *= 2;
    }
}

fn image_codec_for(format: Format) -> Option<ImageCodec> {
    match format {
        Format::Png => Some(ImageCodec::Png),
        Format::Jpeg => Some(ImageCodec::Jpeg),
        Format::WebP => Some(ImageCodec::WebP),
        Format::Gif => Some(ImageCodec::Gif),
        Format::Bmp => Some(ImageCodec::Bmp),
        Format::Tiff => Some(ImageCodec::Tiff),
        Format::Tga => Some(ImageCodec::Tga),
        Format::Qoi => Some(ImageCodec::Qoi),
        Format::Ico => Some(ImageCodec::Ico),
        Format::Hdr => Some(ImageCodec::Hdr),
        Format::OpenExr => Some(ImageCodec::OpenExr),
        Format::Pnm => Some(ImageCodec::Pnm),
        _ => None,
    }
}

/// Decode an image file (raster or PDF first page) into an RGB8 buffer bounded to `MAX_DECODE_EDGE`,
/// ready for `SemanticEngine::embed_rgb8`.
pub fn decode_asset_rgb8_for_embedding(
    path: &Path,
    format: Format,
) -> Result<Option<(Vec<u8>, u32, u32)>, SemanticError> {
    if format == Format::Pdf {
        return decode_pdf_first_page_rgb8(path);
    }
    let Some(codec) = image_codec_for(format) else {
        return Ok(None);
    };
    let bytes = read_bounded(path, MAX_EMBED_FILE_BYTES)?;
    let opts = DecodeOptions {
        limits: DECODE_LIMITS,
        ..DecodeOptions::default()
    };
    let image = decode_as_with(codec, &bytes, &opts)
        .map_err(|err| SemanticError::Engine(err.to_string()))?;
    let w = image.width();
    let h = image.height();
    if w == 0 || h == 0 {
        return Ok(None);
    }
    let rgba = image.to_rgba8();
    Ok(Some(rgba_to_rgb8_white_bg(&rgba, w, h, MAX_DECODE_EDGE)))
}

/// Decode an arbitrary external raster image file (auto-sniffed by `Format`) into RGB8
/// for "Search by image…".
pub fn decode_external_image_rgb8(path: &Path) -> Result<(Vec<u8>, u32, u32), SemanticError> {
    let bytes = read_bounded(path, MAX_EMBED_FILE_BYTES)?;
    let mut detector = craft::image_codecs::PrefixDetector::new();
    let codec = match detector.detect(&bytes) {
        craft::image_codecs::Detection::Format(codec) => codec,
        _ => {
            return Err(SemanticError::Engine(
                "unsupported or unrecognized image format".to_owned(),
            ));
        }
    };
    let opts = DecodeOptions {
        limits: DECODE_LIMITS,
        ..DecodeOptions::default()
    };
    let image = decode_as_with(codec, &bytes, &opts)
        .map_err(|err| SemanticError::Engine(err.to_string()))?;
    let w = image.width();
    let h = image.height();
    if w == 0 || h == 0 {
        return Err(SemanticError::Engine(
            "image has zero dimensions".to_owned(),
        ));
    }
    let rgba = image.to_rgba8();
    Ok(rgba_to_rgb8_white_bg(&rgba, w, h, MAX_DECODE_EDGE))
}

fn decode_pdf_first_page_rgb8(path: &Path) -> Result<Option<(Vec<u8>, u32, u32)>, SemanticError> {
    use craft::pdf::{self, interpret::InterpreterSettings, raster, syntax};

    let bytes = read_bounded(path, MAX_EMBED_FILE_BYTES)?;
    let options = pdf::OpenOptions {
        max_input_bytes: MAX_EMBED_FILE_BYTES as usize,
        decode_limits: syntax::DecodeLimits::default()
            .with_max_decoded_stream(64 << 20)
            .with_max_decoded_image(128 << 20)
            .with_max_image_pixels(32_000_000),
    };
    let document = pdf::open_with_options(Arc::new(bytes), None, &options)
        .map_err(|err| SemanticError::Engine(format!("PDF open failed: {err:?}")))?;
    let Some(page) = document.pages().first() else {
        return Ok(None);
    };
    let (width, height) = page.render_dimensions();
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return Ok(None);
    }
    let max_dim = width.max(height);
    let scale = (MAX_DECODE_EDGE as f32 / max_dim).clamp(0.5, 2.0);
    let cache = raster::RenderCache::new();
    let settings = InterpreterSettings {
        preview: true,
        ..Default::default()
    };
    let render_opts = raster::Options {
        scale: [scale; 2],
        background: [255; 4],
        max_coverage: Some(32 << 20),
        ..Default::default()
    };
    let rendered = raster::render(page, &cache, &settings, &render_opts)
        .map_err(|err| SemanticError::Engine(format!("PDF render failed: {err:?}")))?;
    Ok(Some(rgba_to_rgb8_white_bg(
        rendered.bytes(),
        rendered.width,
        rendered.height,
        MAX_DECODE_EDGE,
    )))
}

fn read_bounded(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let file = local_file::open_read(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds semantic embedding size bound",
        ));
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes).read_to_end(&mut buf)?;
    Ok(buf)
}

/// Composite RGBA8 over an opaque white background and downscale (preserving aspect ratio)
/// so the longest edge does not exceed `max_edge`.
pub fn rgba_to_rgb8_white_bg(
    rgba: &[u8],
    width: u32,
    height: u32,
    max_edge: u32,
) -> (Vec<u8>, u32, u32) {
    let mut rgb = Vec::with_capacity((width as usize) * (height as usize) * 3);
    for px in rgba.as_chunks::<4>().0 {
        let a = u16::from(px[3]);
        let inv_a = 255 - a;
        rgb.push(((u16::from(px[0]) * a + 255 * inv_a + 127) / 255) as u8);
        rgb.push(((u16::from(px[1]) * a + 255 * inv_a + 127) / 255) as u8);
        rgb.push(((u16::from(px[2]) * a + 255 * inv_a + 127) / 255) as u8);
    }
    let max_dim = width.max(height);
    if max_dim <= max_edge {
        return (rgb, width, height);
    }
    let scale = f64::from(max_edge) / f64::from(max_dim);
    let out_w = ((f64::from(width) * scale).round() as u32).max(1);
    let out_h = ((f64::from(height) * scale).round() as u32).max(1);
    (
        resize_rgb8_bilinear(&rgb, width, height, out_w, out_h),
        out_w,
        out_h,
    )
}

pub(crate) fn resize_rgb8_bilinear(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    if src_w == dst_w && src_h == dst_h {
        return src.to_vec();
    }
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let mut out = vec![0u8; dw * dh * 3];
    let scale_x = sw as f32 / dw as f32;
    let scale_y = sh as f32 / dh as f32;

    for y in 0..dh {
        let fy = ((y as f32 + 0.5) * scale_y - 0.5).clamp(0.0, (sh.saturating_sub(1)) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh.saturating_sub(1));
        let wy = fy - y0 as f32;

        for x in 0..dw {
            let fx = ((x as f32 + 0.5) * scale_x - 0.5).clamp(0.0, (sw.saturating_sub(1)) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw.saturating_sub(1));
            let wx = fx - x0 as f32;

            let i00 = (y0 * sw + x0) * 3;
            let i10 = (y0 * sw + x1) * 3;
            let i01 = (y1 * sw + x0) * 3;
            let i11 = (y1 * sw + x1) * 3;
            let dst = (y * dw + x) * 3;

            for c in 0..3 {
                let top = src[i00 + c] as f32 * (1.0 - wx) + src[i10 + c] as f32 * wx;
                let bot = src[i01 + c] as f32 * (1.0 - wx) + src[i11 + c] as f32 * wx;
                let val = top * (1.0 - wy) + bot * wy;
                out[dst + c] = val.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// Curated built-in creative/asset vocabulary for zero-shot tag suggestions
/// (used alongside existing library tags).
///
/// NOTE: Whenever entries in this list are added/modified OR a semantic model's weights/tokenizer/`model_id`
/// changes, regenerate the bundled `f16` cache(s) under `crates/assetcraft-core/assets/vocab/` using:
/// `cargo run --release --locked -p assetcraft-core --example export_tag_vocab -- <compact|max> <output.bin>`
pub const BUILTIN_TAG_VOCABULARY: &[&str] = &[
    // UI / UX / Web / Product Design
    "ui",
    "ux",
    "interface",
    "wireframe",
    "mockup",
    "prototype",
    "design system",
    "component",
    "button",
    "navbar",
    "sidebar",
    "modal",
    "dialog",
    "form",
    "input",
    "card",
    "dashboard",
    "analytics",
    "landing page",
    "homepage",
    "mobile",
    "app",
    "ios",
    "android",
    "desktop",
    "web",
    "responsive",
    "dark mode",
    "light mode",
    "glassmorphism",
    "neumorphism",
    "bento grid",
    "onboarding",
    "pricing",
    "checkout",
    "ecommerce",
    "profile",
    "settings",
    "notification",
    "calendar",
    "kanban",
    "chat",
    "social media",
    "feed",
    "hero section",
    // Branding / Graphic Design / Typography
    "icon",
    "icon set",
    "logo",
    "wordmark",
    "monogram",
    "emblem",
    "badge",
    "branding",
    "brand identity",
    "brand guidelines",
    "stationery",
    "business card",
    "letterhead",
    "poster",
    "flyer",
    "brochure",
    "catalog",
    "magazine",
    "editorial",
    "book cover",
    "album cover",
    "banner",
    "billboard",
    "ad",
    "advertisement",
    "infographic",
    "diagram",
    "flowchart",
    "mind map",
    "chart",
    "graph",
    "timeline",
    "presentation",
    "slide",
    "pitch deck",
    "typography",
    "font",
    "typeface",
    "serif",
    "sans serif",
    "monospace",
    "display font",
    "handwritten",
    "script",
    "calligraphy",
    "lettering",
    "packaging",
    "label",
    "sticker",
    "merch",
    // Illustration / Art Styles / Concept Art
    "illustration",
    "vector",
    "flat design",
    "line art",
    "ink",
    "sketch",
    "doodle",
    "drawing",
    "charcoal",
    "pencil",
    "pastel",
    "painting",
    "oil painting",
    "acrylic",
    "watercolor",
    "gouache",
    "digital painting",
    "matte painting",
    "concept art",
    "character design",
    "environment art",
    "prop design",
    "creature design",
    "storyboard",
    "comic",
    "manga",
    "anime",
    "cartoon",
    "chibi",
    "pixel art",
    "sprite",
    "sprite sheet",
    "tileset",
    "isometric",
    "low poly",
    "voxel",
    "cel shaded",
    "stylized",
    "photorealistic",
    "hyperrealistic",
    "surreal",
    "psychedelic",
    "pop art",
    "art deco",
    "art nouveau",
    "bauhaus",
    "brutalist",
    "swiss style",
    "minimal",
    "minimalist",
    "maximalist",
    "collage",
    "papercraft",
    "origami",
    "clay",
    "engraving",
    "woodcut",
    "risograph",
    "halftone",
    "graffiti",
    "street art",
    "tattoo",
    // Genres / Moods / Aesthetics / Colors
    "cyberpunk",
    "steampunk",
    "sci-fi",
    "futuristic",
    "fantasy",
    "medieval",
    "mythology",
    "horror",
    "gothic",
    "noir",
    "retro",
    "vintage",
    "y2k",
    "vaporwave",
    "synthwave",
    "lo-fi",
    "cozy",
    "whimsical",
    "epic",
    "dramatic",
    "moody",
    "calm",
    "serene",
    "energetic",
    "playful",
    "luxury",
    "elegant",
    "industrial",
    "grunge",
    "rustic",
    "organic",
    "abstract",
    "geometric",
    "gradient",
    "pattern",
    "seamless",
    "wallpaper",
    "background",
    "palette",
    "dark",
    "light",
    "colorful",
    "vibrant",
    "pastel colors",
    "monochrome",
    "black and white",
    "neon",
    "warm",
    "cool",
    "earth tones",
    "gold",
    "silver",
    "iridescent",
    "holographic",
    // 3D / VFX / Materials / PBR / CAD
    "3d",
    "render",
    "mesh",
    "wireframe 3d",
    "sculpt",
    "hard surface",
    "rig",
    "uv map",
    "pbr",
    "texture",
    "material",
    "albedo",
    "normal map",
    "roughness",
    "metallic",
    "displacement",
    "ambient occlusion",
    "hdri",
    "environment map",
    "shader",
    "lighting",
    "subsurface",
    "caustics",
    "volumetric",
    "wood",
    "planks",
    "bark",
    "metal",
    "steel",
    "chrome",
    "iron",
    "copper",
    "bronze",
    "brass",
    "rust",
    "stone",
    "granite",
    "marble",
    "slate",
    "concrete",
    "asphalt",
    "brick",
    "tile",
    "terracotta",
    "ceramic",
    "porcelain",
    "plaster",
    "fabric",
    "cloth",
    "cotton",
    "linen",
    "denim",
    "silk",
    "velvet",
    "wool",
    "leather",
    "carbon fiber",
    "plastic",
    "rubber",
    "glass",
    "crystal",
    "diamond",
    "ice",
    "snow",
    "water",
    "ocean waves",
    "sand",
    "soil",
    "mud",
    "grass",
    "moss",
    "foliage",
    "leaves",
    "lava",
    "fire",
    "flame",
    "smoke",
    "fog",
    "mist",
    "explosion",
    "sparks",
    "particles",
    "lightning",
    "laser",
    "glow",
    "blueprint",
    "cad",
    "technical drawing",
    "schematic",
    "floor plan",
    "elevation",
    "cross section",
    // Photography / Lighting / Composition
    "photo",
    "photography",
    "portrait",
    "headshot",
    "selfie",
    "fashion",
    "editorial photo",
    "street photography",
    "documentary",
    "candid",
    "studio",
    "product",
    "product photography",
    "flat lay",
    "still life",
    "food photography",
    "macro",
    "close-up",
    "wide angle",
    "panoramic",
    "aerial",
    "drone",
    "top down",
    "low angle",
    "bokeh",
    "shallow depth of field",
    "long exposure",
    "motion blur",
    "silhouette",
    "reflection",
    "shadow",
    "symmetry",
    "golden hour",
    "blue hour",
    "sunrise",
    "sunset",
    "twilight",
    "night",
    "studio lighting",
    "rim light",
    "backlight",
    "dramatic lighting",
    "soft light",
    "film",
    "analog",
    "film grain",
    "cinematic",
    "screenshot",
    // Nature / Weather / Space
    "landscape",
    "nature",
    "forest",
    "jungle",
    "woods",
    "mountain",
    "valley",
    "canyon",
    "cliff",
    "volcano",
    "desert",
    "dunes",
    "beach",
    "coast",
    "island",
    "ocean",
    "sea",
    "lake",
    "river",
    "waterfall",
    "cave",
    "glacier",
    "meadow",
    "field",
    "garden",
    "park",
    "sky",
    "clouds",
    "storm",
    "rain",
    "rainbow",
    "aurora",
    "stars",
    "moon",
    "sun",
    "space",
    "planet",
    "galaxy",
    "nebula",
    "tree",
    "plant",
    "flower",
    "cactus",
    "mushroom",
    "rock",
    "boulder",
    "pebble",
    // Architecture / Places / Interiors
    "architecture",
    "building",
    "skyscraper",
    "house",
    "cabin",
    "villa",
    "apartment",
    "castle",
    "fortress",
    "cathedral",
    "church",
    "temple",
    "shrine",
    "mosque",
    "ruins",
    "monument",
    "tower",
    "lighthouse",
    "bridge",
    "tunnel",
    "station",
    "airport",
    "harbor",
    "stadium",
    "museum",
    "library",
    "city",
    "skyline",
    "downtown",
    "alley",
    "street",
    "plaza",
    "village",
    "farm",
    "interior",
    "living room",
    "bedroom",
    "kitchen",
    "bathroom",
    "office",
    "workspace",
    "desk",
    "studio room",
    "cafe",
    "restaurant",
    "bar",
    "shop",
    "storefront",
    "warehouse",
    "laboratory",
    "workshop",
    "door",
    "window",
    "stairs",
    "balcony",
    "corridor",
    // Characters / People / Animals
    "people",
    "person",
    "man",
    "woman",
    "child",
    "crowd",
    "athlete",
    "dancer",
    "musician",
    "artist",
    "character",
    "hero",
    "villain",
    "warrior",
    "knight",
    "samurai",
    "ninja",
    "wizard",
    "mage",
    "elf",
    "astronaut",
    "pilot",
    "soldier",
    "cyborg",
    "robot",
    "mech",
    "alien",
    "monster",
    "creature",
    "dragon",
    "ghost",
    "skeleton",
    "animal",
    "wildlife",
    "dog",
    "cat",
    "bird",
    "eagle",
    "owl",
    "horse",
    "wolf",
    "lion",
    "tiger",
    "bear",
    "deer",
    "fox",
    "fish",
    "whale",
    "shark",
    "butterfly",
    "insect",
    "reptile",
    // Objects / Props / Clothing / Furniture / Vehicles / Food
    "furniture",
    "chair",
    "sofa",
    "table",
    "shelf",
    "bed",
    "cabinet",
    "lamp",
    "chandelier",
    "mirror",
    "clock",
    "vase",
    "pottery",
    "bottle",
    "cup",
    "mug",
    "glassware",
    "plate",
    "cutlery",
    "book",
    "notebook",
    "pen",
    "brush",
    "tool",
    "key",
    "lock",
    "chest",
    "crate",
    "barrel",
    "lantern",
    "candle",
    "potion",
    "gem",
    "coin",
    "crown",
    "sculpture",
    "statue",
    "bust",
    "clothing",
    "jacket",
    "coat",
    "dress",
    "shirt",
    "hoodie",
    "pants",
    "shoe",
    "sneaker",
    "boot",
    "hat",
    "helmet",
    "goggles",
    "glasses",
    "sunglasses",
    "mask",
    "armor",
    "protective gear",
    "shield",
    "sword",
    "weapon",
    "bow",
    "backpack",
    "bag",
    "handbag",
    "watch",
    "jewelry",
    "ring",
    "necklace",
    "technology",
    "hardware",
    "computer",
    "laptop",
    "monitor",
    "keyboard",
    "mouse",
    "smartphone",
    "tablet",
    "camera",
    "lens",
    "headphones",
    "microphone",
    "speaker",
    "circuit",
    "microchip",
    "server",
    "machine",
    "gear",
    "engine",
    "vehicle",
    "car",
    "sports car",
    "truck",
    "van",
    "bus",
    "motorcycle",
    "bicycle",
    "scooter",
    "train",
    "tram",
    "airplane",
    "jet",
    "helicopter",
    "spaceship",
    "rocket",
    "satellite",
    "boat",
    "ship",
    "yacht",
    "submarine",
    "food",
    "meal",
    "dish",
    "dessert",
    "cake",
    "pastry",
    "bread",
    "pizza",
    "burger",
    "sushi",
    "pasta",
    "salad",
    "fruit",
    "vegetable",
    "drink",
    "coffee",
    "tea",
    "cocktail",
    "wine",
    "beer",
    // Audio / Music / SFX
    "audio",
    "sound",
    "waveform",
    "music",
    "song",
    "melody",
    "beat",
    "loop",
    "ambient",
    "soundscape",
    "electronic",
    "synth",
    "orchestral",
    "cinematic score",
    "acoustic",
    "guitar",
    "piano",
    "violin",
    "drums",
    "percussion",
    "bass",
    "vocals",
    "voiceover",
    "podcast",
    "sound effect",
    "sfx",
    "foley",
    "whoosh",
    "impact",
    "ui sound",
    "footstep",
    "nature sound",
    "rain sound",
    "wind",
    // Video / Motion / Animation
    "video",
    "footage",
    "clip",
    "b-roll",
    "animation",
    "motion graphics",
    "2d animation",
    "3d animation",
    "lottie",
    "gif",
    "transition",
    "overlay",
    "lower third",
    "title card",
    "intro",
    "outro",
    "vfx",
    "green screen",
    "timelapse",
    "slow motion",
    "glitch",
    "kinetic typography",
    "lut",
    "color grading",
    // Documents / Dev / Maps / Presets
    "document",
    "pdf",
    "report",
    "manual",
    "ebook",
    "datasheet",
    "resume",
    "contract",
    "invoice",
    "receipt",
    "spreadsheet",
    "note",
    "checklist",
    "code",
    "code snippet",
    "terminal",
    "json",
    "markdown",
    "map",
    "world map",
    "topographic",
    "brush set",
    "preset",
    "template",
    "mockup template",
];

const TAG_VOCAB_CACHE_MAGIC: &[u8; 4] = b"ACVB";
const TAG_VOCAB_CACHE_VERSION_F32: u32 = 1;
const TAG_VOCAB_CACHE_VERSION_F16: u32 = 2;
const TAG_VOCAB_CACHE_FILE: &str = "tag_vocab_v1.bin";

/// Encode tag embeddings into a compact binary format (`ACVB` v2, IEEE-754 `f16` per weight,
/// ~50% smaller than `f32` with negligible cosine similarity loss).
pub fn encode_tag_vocab_cache(
    model_id: &str,
    entries: &std::collections::HashMap<String, Vec<f32>>,
) -> Vec<u8> {
    let mut keys: Vec<&String> = entries.keys().collect();
    keys.sort();
    let mut out = Vec::new();
    out.extend_from_slice(TAG_VOCAB_CACHE_MAGIC);
    out.extend_from_slice(&TAG_VOCAB_CACHE_VERSION_F16.to_le_bytes());
    let model_bytes = model_id.as_bytes();
    out.extend_from_slice(&(model_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(model_bytes);
    out.extend_from_slice(&(keys.len() as u32).to_le_bytes());
    for tag in keys {
        let vec = &entries[tag];
        let tag_bytes = tag.as_bytes();
        out.extend_from_slice(&(tag_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(tag_bytes);
        out.extend_from_slice(&(vec.len() as u32).to_le_bytes());
        for &val in vec {
            out.extend_from_slice(&half::f16::from_f32(val).to_le_bytes());
        }
    }
    out
}

/// Decode a tag vocabulary cache (`ACVB` v1 `f32` or v2 `f16`), validating `expected_model_id`
/// and finite vector values.
pub fn decode_tag_vocab_cache(
    bytes: &[u8],
    expected_model_id: &str,
) -> Option<std::collections::HashMap<String, Vec<f32>>> {
    let mut cursor = 0usize;
    let read_exact = |cursor: &mut usize, len: usize| -> Option<&[u8]> {
        let end = cursor.checked_add(len)?;
        let slice = bytes.get(*cursor..end)?;
        *cursor = end;
        Some(slice)
    };
    let read_u32 = |cursor: &mut usize| -> Option<u32> {
        let raw: [u8; 4] = read_exact(cursor, 4)?.try_into().ok()?;
        Some(u32::from_le_bytes(raw))
    };

    if read_exact(&mut cursor, 4)? != TAG_VOCAB_CACHE_MAGIC {
        return None;
    }
    let version = read_u32(&mut cursor)?;
    if version != TAG_VOCAB_CACHE_VERSION_F32 && version != TAG_VOCAB_CACHE_VERSION_F16 {
        return None;
    }
    let model_len = read_u32(&mut cursor)? as usize;
    let model_id = std::str::from_utf8(read_exact(&mut cursor, model_len)?).ok()?;
    if model_id != expected_model_id {
        return None;
    }
    let count = read_u32(&mut cursor)? as usize;
    if count > 20_000 {
        return None;
    }
    let mut map = std::collections::HashMap::with_capacity(count);
    for _ in 0..count {
        let tag_len = read_u32(&mut cursor)? as usize;
        let tag = std::str::from_utf8(read_exact(&mut cursor, tag_len)?).ok()?;
        let dim = read_u32(&mut cursor)? as usize;
        if dim == 0 || dim > 16_384 {
            return None;
        }
        let mut vec = Vec::with_capacity(dim);
        if version == TAG_VOCAB_CACHE_VERSION_F16 {
            for _ in 0..dim {
                let raw: [u8; 2] = read_exact(&mut cursor, 2)?.try_into().ok()?;
                let val = half::f16::from_le_bytes(raw).to_f32();
                if !val.is_finite() {
                    return None;
                }
                vec.push(val);
            }
        } else {
            for _ in 0..dim {
                let raw: [u8; 4] = read_exact(&mut cursor, 4)?.try_into().ok()?;
                let val = f32::from_le_bytes(raw);
                if !val.is_finite() {
                    return None;
                }
                vec.push(val);
            }
        }
        map.insert(tag.to_owned(), vec);
    }
    Some(map)
}

/// Path to the user's on-disk tag vocabulary cache for `profile`.
pub fn tag_vocab_cache_path(profile: SemanticModelProfile) -> Option<PathBuf> {
    primary_semantic_model_dir(profile).map(|dir| dir.join(TAG_VOCAB_CACHE_FILE))
}

/// Return any precomputed built-in tag vocabulary bundled directly with AssetCraft for `profile`.
pub fn bundled_tag_vocab_cache(
    profile: SemanticModelProfile,
) -> std::collections::HashMap<String, Vec<f32>> {
    let bytes: Option<&[u8]> = match profile {
        SemanticModelProfile::CompactSiglip2 => None,
        SemanticModelProfile::MaxEmbeddingGemma2 => {
            Some(include_bytes!("../assets/vocab/embeddinggemma2-fp16.bin"))
        }
    };
    bytes
        .and_then(|raw| decode_tag_vocab_cache(raw, profile.model_id()))
        .unwrap_or_default()
}

/// Load the user's on-disk tag vocabulary cache for `profile` (merged on top of any bundled
/// precomputed built-in vocabulary).
pub fn load_tag_vocab_disk_cache(
    profile: SemanticModelProfile,
    expected_model_id: &str,
) -> std::collections::HashMap<String, Vec<f32>> {
    let mut map = if expected_model_id == profile.model_id() {
        bundled_tag_vocab_cache(profile)
    } else {
        std::collections::HashMap::new()
    };
    if let Some(path) = tag_vocab_cache_path(profile)
        && let Ok(bytes) = fs::read(&path)
        && let Some(disk) = decode_tag_vocab_cache(&bytes, expected_model_id)
    {
        map.extend(disk);
    }
    map
}

/// Atomically persist tag vocabulary vectors to disk for `profile`.
pub fn save_tag_vocab_disk_cache(
    profile: SemanticModelProfile,
    model_id: &str,
    entries: &std::collections::HashMap<String, Vec<f32>>,
) {
    let Some(path) = tag_vocab_cache_path(profile) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("bin.tmp");
    let encoded = encode_tag_vocab_cache(model_id, entries);
    if fs::write(&tmp, encoded).is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
}

/// Compute L2-normalized embeddings for every entry in [`BUILTIN_TAG_VOCABULARY`].
pub fn precompute_builtin_tag_vocabulary(
    engine: &dyn SemanticEngine,
) -> Result<std::collections::HashMap<String, Vec<f32>>, SemanticError> {
    let mut out = std::collections::HashMap::with_capacity(BUILTIN_TAG_VOCABULARY.len());
    for &tag in BUILTIN_TAG_VOCABULARY {
        let mut v = engine.embed_text_query(tag)?;
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 1e-12 {
            for x in &mut v {
                *x /= norm;
            }
        }
        out.insert(tag.to_ascii_lowercase(), v);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, thread, time::Duration};

    #[test]
    fn memory_status_does_not_wait_for_a_model_in_use() {
        let engine = RtenSemanticEngine {
            profile: SemanticModelProfile::MaxEmbeddingGemma2,
            model_dir: PathBuf::new(),
            eg2_max_soft_tokens: DEFAULT_EG2_SOFT_TOKENS,
            vision: Mutex::new(None),
            text: Mutex::new(None),
            audio: Mutex::new(None),
            tokenizer: Mutex::new(None),
        };
        thread::scope(|scope| {
            let vision = engine.vision.lock().unwrap();
            let (send, receive) = mpsc::channel();
            let engine = &engine;
            scope.spawn(move || {
                send.send(engine.try_is_loaded()).unwrap();
            });
            let while_busy = receive.recv_timeout(Duration::from_secs(2));
            drop(vision);
            assert_eq!(while_busy.unwrap(), None);
            assert_eq!(engine.try_is_loaded(), Some(false));
        });
    }

    #[test]
    fn builtin_tag_vocabulary_is_broad_trimmed_and_deduplicated() {
        assert!(
            BUILTIN_TAG_VOCABULARY.len() >= 450,
            "expected rich vocabulary, got {}",
            BUILTIN_TAG_VOCABULARY.len()
        );
        let mut seen = std::collections::HashSet::new();
        for &tag in BUILTIN_TAG_VOCABULARY {
            assert!(!tag.is_empty() && tag == tag.trim(), "bad tag: {tag:?}");
            assert!(
                seen.insert(tag.to_ascii_lowercase()),
                "duplicate tag in BUILTIN_TAG_VOCABULARY: {tag:?}"
            );
        }
    }

    #[test]
    fn tag_vocab_f16_cache_round_trips_and_validates_model_id() {
        let mut entries = std::collections::HashMap::new();
        entries.insert("portrait".to_owned(), vec![0.6, 0.8]);
        entries.insert("landscape".to_owned(), vec![1.0, 0.0]);

        let encoded = encode_tag_vocab_cache("embeddinggemma2-fp16", &entries);
        let decoded =
            decode_tag_vocab_cache(&encoded, "embeddinggemma2-fp16").expect("valid f16 cache");
        assert_eq!(decoded.len(), 2);
        for (k, expected) in &entries {
            let actual = &decoded[k];
            assert_eq!(actual.len(), expected.len());
            for (a, b) in actual.iter().zip(expected.iter()) {
                assert!((a - b).abs() < 1e-3, "{k}: {a} vs {b}");
            }
        }
        assert!(decode_tag_vocab_cache(&encoded, "other-model").is_none());
        assert!(decode_tag_vocab_cache(&encoded[..8], "embeddinggemma2-fp16").is_none());
    }

    #[test]
    fn bundled_eg2_tag_vocab_covers_every_builtin_tag() {
        let bundled = bundled_tag_vocab_cache(SemanticModelProfile::MaxEmbeddingGemma2);
        assert_eq!(bundled.len(), BUILTIN_TAG_VOCABULARY.len());
        for &tag in BUILTIN_TAG_VOCABULARY {
            let vec = bundled
                .get(&tag.to_ascii_lowercase())
                .unwrap_or_else(|| panic!("missing bundled tag {tag:?}"));
            assert!(!vec.is_empty());
        }
    }
}
