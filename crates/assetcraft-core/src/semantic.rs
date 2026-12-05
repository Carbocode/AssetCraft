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
            Self::CompactSiglip2 => 0.065,
            Self::MaxEmbeddingGemma2 => 0.42,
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

/// Check whether the requested semantic model profile is installed locally.
pub fn semantic_model_status(profile: SemanticModelProfile) -> SemanticModelStatus {
    let install_dir = primary_semantic_model_dir(profile);
    let specs = profile.file_specs();
    let total_download_bytes: u64 = specs.iter().map(|s| s.bytes).sum();
    let mut installed = false;
    let mut installed_bytes = 0u64;

    if let Some(ref dir) = install_dir {
        let mut all_present = true;
        for spec in specs {
            let path = dir.join(spec.filename);
            if let Ok(meta) = fs::metadata(&path)
                && meta.is_file()
            {
                installed_bytes = installed_bytes.saturating_add(meta.len());
            } else {
                all_present = false;
            }
        }
        installed = all_present;
    }

    SemanticModelStatus {
        profile,
        installed,
        install_dir,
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
    let response = ureq::get(spec.url)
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

/// Pluggable multimodal semantic embedding engine abstraction.
/// Future GPU backends (`burn/wgpu`) or additional models (`Clipstral 1B`) implement this trait.
pub trait SemanticEngine: Send + Sync {
    fn model_id(&self) -> &str;
    fn dim(&self) -> usize;
    fn min_similarity_threshold(&self) -> f32;
    fn supports_long_text(&self) -> bool {
        false
    }
    fn embed_rgb8(&self, rgb: &[u8], width: u32, height: u32) -> Result<Vec<f32>, SemanticError>;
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
}

/// Pure-Rust `rten 0.28` + `tokenizers` multimodal engine supporting both
/// `CompactSiglip2` and `MaxEmbeddingGemma2`, with lazy modular model loading and explicit unload.
pub struct RtenSemanticEngine {
    profile: SemanticModelProfile,
    model_dir: PathBuf,
    eg2_max_soft_tokens: usize,
    vision: Mutex<Option<Model>>,
    text: Mutex<Option<Model>>,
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
        if let Ok(mut guard) = self.tokenizer.lock() {
            *guard = None;
        }
    }

    pub fn is_loaded(&self) -> bool {
        let v = self.vision.lock().map(|g| g.is_some()).unwrap_or(false);
        let t = self.text.lock().map(|g| g.is_some()).unwrap_or(false);
        v || t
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

    fn supports_long_text(&self) -> bool {
        matches!(self.profile, SemanticModelProfile::MaxEmbeddingGemma2)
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

fn eg2_build_image_patches(
    rgb: &[u8],
    width: u32,
    height: u32,
    max_soft_tokens: usize,
) -> (NdTensor<f32, 3>, NdTensor<i32, 3>) {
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
/// (decodable raster formats + PDF first page).
pub fn is_visual_embedding_eligible(format: Format) -> bool {
    format == Format::Pdf || image_codec_for(format).is_some()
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

fn rgba_to_rgb8_white_bg(
    rgba: &[u8],
    width: u32,
    height: u32,
    max_edge: u32,
) -> (Vec<u8>, u32, u32) {
    let mut rgb = Vec::with_capacity((width as usize) * (height as usize) * 3);
    for px in rgba.chunks_exact(4) {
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

fn resize_rgb8_bilinear(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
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
pub const BUILTIN_TAG_VOCABULARY: &[&str] = &[
    "ui",
    "interface",
    "wireframe",
    "mockup",
    "icon",
    "logo",
    "branding",
    "illustration",
    "vector",
    "typography",
    "font",
    "poster",
    "banner",
    "card",
    "dashboard",
    "mobile",
    "web",
    "diagram",
    "chart",
    "blueprint",
    "cad",
    "architecture",
    "interior",
    "landscape",
    "nature",
    "forest",
    "mountain",
    "ocean",
    "sky",
    "sunset",
    "night",
    "city",
    "street",
    "portrait",
    "people",
    "animal",
    "food",
    "product",
    "packaging",
    "fashion",
    "vehicle",
    "technology",
    "hardware",
    "3d",
    "render",
    "mesh",
    "texture",
    "material",
    "wood",
    "metal",
    "stone",
    "fabric",
    "glass",
    "abstract",
    "geometric",
    "gradient",
    "pattern",
    "palette",
    "minimal",
    "dark",
    "light",
    "colorful",
    "monochrome",
    "vintage",
    "sketch",
    "painting",
    "watercolor",
    "photo",
    "screenshot",
    "document",
    "pdf",
    "invoice",
    "note",
    "code",
    "audio",
    "waveform",
    "music",
    "video",
    "animation",
    "map",
];
