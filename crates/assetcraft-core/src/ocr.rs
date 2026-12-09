use crate::Format;
use crate::local_file;
use codecsls::jpegls::{Decoder as JpegLsDecoder, Interleave};
use craft::image_codecs::{
    ChannelLayout, CodecError, DecodeOptions, Format as ImageCodec, Image, Limits, SampleType,
    decode_as_with,
};
use ocrs::{ImageSource, OcrEngine as OcrsBackend, OcrEngineParams};
use rten::Model;
use sha2::{Digest, Sha256};
use std::error::Error as StdError;
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::NamedTempFile;

pub const OCRS_ENGINE_ID: &str = "ocrs-0.14";
pub const STAGE_METADATA: &str = "metadata";
pub const STAGE_OCR: &str = "ocr";
pub const DEFAULT_BACKGROUND_PDF_MAX_PAGES: usize = 20;
pub const PDF_NATIVE_TEXT_MIN_CHARS: usize = 20;

const MAX_OCR_FILE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_RASTER_EDGE: u32 = 3200;
const MAX_PDF_PAGE_EDGE: u32 = 2200;

const DECODE_LIMITS: Limits = Limits {
    max_width: 32_768,
    max_height: 32_768,
    max_pixels: 128_000_000,
    max_alloc: 512 * 1024 * 1024,
};

#[derive(Debug, Clone, Copy)]
struct ModelFileSpec {
    filename: &'static str,
    alt_rten_filename: &'static str,
    url: &'static str,
    sha256: &'static str,
    approx_bytes: u64,
}

const DETECTION_MODEL: ModelFileSpec = ModelFileSpec {
    filename: "text-detection.onnx",
    alt_rten_filename: "text-detection.rten",
    url: "https://ocrs-models.s3-accelerate.amazonaws.com/text-detection.onnx",
    sha256: "a917b23dbd9524b465df7e922641b3ff2981623df4ded5a0234004ef2fee7cfe",
    approx_bytes: 2_516_582,
};

const RECOGNITION_MODEL: ModelFileSpec = ModelFileSpec {
    filename: "text-recognition.onnx",
    alt_rten_filename: "text-recognition.rten",
    url: "https://ocrs-models.s3-accelerate.amazonaws.com/text-recognition.onnx",
    sha256: "86c145c2edb96c8caed5b1ebb8f44d706408922211451c309c625157dd6061c5",
    approx_bytes: 9_751_756,
};

#[derive(Debug)]
pub enum OcrError {
    ModelsMissing(PathBuf),
    NoCacheDir,
    Io(io::Error),
    Download(String),
    ChecksumMismatch {
        file: String,
        expected: String,
        actual: String,
    },
    Cancelled,
    Decode(String),
    Engine(String),
}

impl fmt::Display for OcrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ModelsMissing(dir) => write!(
                f,
                "OCR models are not installed (expected in {})",
                dir.display()
            ),
            Self::NoCacheDir => f.write_str("could not resolve platform cache directory"),
            Self::Io(err) => err.fmt(f),
            Self::Download(msg) => write!(f, "failed to download OCR model: {msg}"),
            Self::ChecksumMismatch {
                file,
                expected,
                actual,
            } => write!(
                f,
                "OCR model checksum mismatch for {file} (expected {expected}, got {actual})"
            ),
            Self::Cancelled => f.write_str("OCR model download cancelled"),
            Self::Decode(msg) => write!(f, "Could not decode OCR input: {msg}"),
            Self::Engine(msg) => write!(f, "OCR engine error: {msg}"),
        }
    }
}

impl StdError for OcrError {}

impl From<io::Error> for OcrError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrModelPaths {
    pub detection: PathBuf,
    pub recognition: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrModelStatus {
    pub installed: bool,
    pub install_dir: Option<PathBuf>,
    pub resolved: Option<OcrModelPaths>,
    pub total_download_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct OcrDownloadProgress {
    pub file_name: String,
    pub file_index: usize,
    pub file_count: usize,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
}

/// Primary install directory following Craft suite policy (`paths::cache_dir("craft")/models/ocrs`),
/// with optional `ASSETCRAFT_OCR_MODEL_DIR` override.
pub fn primary_ocrs_model_dir() -> Option<PathBuf> {
    if let Some(override_dir) = std::env::var_os("ASSETCRAFT_OCR_MODEL_DIR")
        && !override_dir.is_empty()
    {
        return Some(PathBuf::from(override_dir));
    }
    craft::settings::paths::cache_dir("craft").map(|dir| dir.join("models").join("ocrs"))
}

fn candidate_read_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(primary) = primary_ocrs_model_dir() {
        dirs.push(primary);
    }
    if let Some(pdfcraft) = craft::settings::paths::cache_dir("pdfcraft") {
        dirs.push(pdfcraft.join("models").join("ocrs"));
        dirs.push(pdfcraft.join("ocrs"));
        dirs.push(pdfcraft.join("models"));
    }
    for shared in crate::model_folders::ocr_read_dirs() {
        if !dirs.contains(&shared) {
            dirs.push(shared);
        }
    }
    dirs
}

fn find_models_in_dir(dir: &Path) -> Option<OcrModelPaths> {
    let det_onnx = dir.join(DETECTION_MODEL.filename);
    let rec_onnx = dir.join(RECOGNITION_MODEL.filename);
    if det_onnx.is_file() && rec_onnx.is_file() {
        return Some(OcrModelPaths {
            detection: det_onnx,
            recognition: rec_onnx,
        });
    }
    let det_rten = dir.join(DETECTION_MODEL.alt_rten_filename);
    let rec_rten = dir.join(RECOGNITION_MODEL.alt_rten_filename);
    if det_rten.is_file() && rec_rten.is_file() {
        return Some(OcrModelPaths {
            detection: det_rten,
            recognition: rec_rten,
        });
    }
    None
}

/// Check whether `ocrs` models are already installed in the shared Craft cache
/// (or reusable from `PdfCraft`'s cache).
pub fn ocrs_model_status() -> OcrModelStatus {
    let install_dir = primary_ocrs_model_dir();
    let resolved = candidate_read_dirs()
        .into_iter()
        .find_map(|dir| find_models_in_dir(&dir));
    OcrModelStatus {
        installed: resolved.is_some(),
        install_dir,
        resolved,
        total_download_bytes: DETECTION_MODEL.approx_bytes + RECOGNITION_MODEL.approx_bytes,
    }
}

/// Download the official `ocrs` ONNX models into the shared Craft cache directory
/// with explicit progress reporting, cancellation, SHA-256 verification, and atomic persist.
pub fn download_ocrs_models<F>(mut on_progress: F) -> Result<OcrModelPaths, OcrError>
where
    F: FnMut(OcrDownloadProgress) -> bool,
{
    if let Some(existing) = ocrs_model_status().resolved {
        let is_onnx_pair = existing
            .detection
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == DETECTION_MODEL.filename)
            && existing
                .recognition
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == RECOGNITION_MODEL.filename);
        if !is_onnx_pair
            || (verify_file_sha256(&existing.detection, DETECTION_MODEL.sha256).unwrap_or(false)
                && verify_file_sha256(&existing.recognition, RECOGNITION_MODEL.sha256)
                    .unwrap_or(false))
        {
            return Ok(existing);
        }
    }
    let dir = primary_ocrs_model_dir().ok_or(OcrError::NoCacheDir)?;
    fs::create_dir_all(&dir)?;

    let specs = [DETECTION_MODEL, RECOGNITION_MODEL];
    let total_expected: u64 = specs.iter().map(|s| s.approx_bytes).sum();
    let mut completed_before: u64 = 0;

    for (idx, spec) in specs.iter().enumerate() {
        let dest = dir.join(spec.filename);
        if dest.is_file() && verify_file_sha256(&dest, spec.sha256).unwrap_or(false) {
            completed_before += spec.approx_bytes;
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
        completed_before += spec.approx_bytes;
    }

    Ok(OcrModelPaths {
        detection: dir.join(DETECTION_MODEL.filename),
        recognition: dir.join(RECOGNITION_MODEL.filename),
    })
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
) -> Result<(), OcrError>
where
    F: FnMut(OcrDownloadProgress) -> bool,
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
        .map_err(|err| OcrError::Download(err.to_string()))?;
    let mut reader = response.into_body().into_reader();
    let mut temp = NamedTempFile::new_in(dir)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut file_downloaded: u64 = 0;

    loop {
        if !on_progress(OcrDownloadProgress {
            file_name: spec.filename.to_owned(),
            file_index,
            file_count,
            downloaded_bytes: completed_before + file_downloaded,
            total_bytes: total_expected.max(completed_before + file_downloaded),
        }) {
            return Err(OcrError::Cancelled);
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        temp.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        file_downloaded += n as u64;
    }
    temp.as_file().sync_all()?;

    let actual = format_hex_digest(&hasher.finalize());
    if !actual.eq_ignore_ascii_case(spec.sha256) {
        return Err(OcrError::ChecksumMismatch {
            file: spec.filename.to_owned(),
            expected: spec.sha256.to_owned(),
            actual,
        });
    }

    temp.persist(dest).map_err(|err| OcrError::Io(err.error))?;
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

/// Pluggable OCR backend abstraction (`1A`: `OcrsEngine`; future `1C`: `PaddleOcrEngine`).
pub trait OcrEngine: Send + Sync {
    fn engine_id(&self) -> &'static str;
    fn recognize_rgb8(&self, rgb: &[u8], width: u32, height: u32) -> Result<String, OcrError>;
}

/// Pure-Rust `ocrs` + `rten` OCR engine (`1A`).
pub struct OcrsEngine {
    inner: OcrsBackend,
}

impl OcrsEngine {
    pub fn load_default() -> Result<Self, OcrError> {
        let status = ocrs_model_status();
        let paths = status.resolved.ok_or_else(|| {
            OcrError::ModelsMissing(status.install_dir.unwrap_or_else(|| PathBuf::from("ocrs")))
        })?;
        Self::load_from_paths(&paths.detection, &paths.recognition)
    }

    pub fn load_from_paths(detection: &Path, recognition: &Path) -> Result<Self, OcrError> {
        let detection_model =
            Model::load_file(detection).map_err(|err| OcrError::Engine(err.to_string()))?;
        let recognition_model =
            Model::load_file(recognition).map_err(|err| OcrError::Engine(err.to_string()))?;
        let inner = OcrsBackend::new(OcrEngineParams {
            detection_model: Some(detection_model),
            recognition_model: Some(recognition_model),
            ..Default::default()
        })
        .map_err(|err| OcrError::Engine(err.to_string()))?;
        Ok(Self { inner })
    }
}

impl OcrEngine for OcrsEngine {
    fn engine_id(&self) -> &'static str {
        OCRS_ENGINE_ID
    }

    fn recognize_rgb8(&self, rgb: &[u8], width: u32, height: u32) -> Result<String, OcrError> {
        if width == 0 || height == 0 {
            return Ok(String::new());
        }
        let source = ImageSource::from_bytes(rgb, (width, height))
            .map_err(|err| OcrError::Engine(err.to_string()))?;
        let input = self
            .inner
            .prepare_input(source)
            .map_err(|err| OcrError::Engine(err.to_string()))?;
        let word_rects = self
            .inner
            .detect_words(&input)
            .map_err(|err| OcrError::Engine(err.to_string()))?;
        if word_rects.is_empty() {
            return Ok(String::new());
        }
        let line_rects = self.inner.find_text_lines(&input, &word_rects);
        let line_texts = self
            .inner
            .recognize_text(&input, &line_rects)
            .map_err(|err| OcrError::Engine(err.to_string()))?;

        let mut lines = Vec::new();
        for line in line_texts.into_iter().flatten() {
            let text = line.to_string();
            let trimmed = text.trim();
            if trimmed.len() > 1 {
                lines.push(trimmed.to_owned());
            }
        }
        Ok(lines.join("\n"))
    }
}

/// Returns true if `format` is eligible for OCR under policy `4A`
/// (decodable raster images + scanned PDFs).
pub fn is_ocr_eligible_format(format: Format) -> bool {
    format == Format::Pdf || image_codec_for(format).is_some()
}

fn image_codec_for(format: Format) -> Option<ImageCodec> {
    format.codec().filter(|c| c.is_enabled() && c.caps().read)
}

/// Extract OCR text from a raster image or scanned/text-less PDF (`4A`).
/// Returns `Ok(None)` when the asset is skipped (e.g., unsupported format or a PDF that
/// already has sufficient `native_text`).
pub fn extract_text_from_asset(
    engine: &dyn OcrEngine,
    path: &Path,
    format: Format,
    native_text: &str,
    max_pdf_pages: usize,
) -> Result<Option<String>, OcrError> {
    if format == Format::Pdf {
        if native_text.chars().filter(|c| !c.is_whitespace()).count() >= PDF_NATIVE_TEXT_MIN_CHARS {
            return Ok(None);
        }
        return extract_text_from_scanned_pdf(engine, path, max_pdf_pages).map(Some);
    }

    let Some(codec) = image_codec_for(format) else {
        return Ok(None);
    };
    let bytes = read_bounded(path, MAX_OCR_FILE_BYTES)?;
    let opts = DecodeOptions {
        limits: DECODE_LIMITS,
        ..DecodeOptions::default()
    };
    let image = match decode_as_with(codec, &bytes, &opts) {
        Ok(image) => image,
        Err(error @ CodecError::Unsupported { .. }) if codec == ImageCodec::JpegLs => {
            decode_interleaved_jpeg_ls(&bytes)?
                .ok_or_else(|| OcrError::Decode(error.to_string()))?
        }
        Err(error) => return Err(OcrError::Decode(error.to_string())),
    };
    let w = image.width();
    let h = image.height();
    if w == 0 || h == 0 {
        return Ok(Some(String::new()));
    }
    let rgba = image.to_rgba8();
    let (rgb, out_w, out_h) = rgba_to_rgb8_white_bg(&rgba, w, h, MAX_RASTER_EDGE);
    let text = engine.recognize_rgb8(&rgb, out_w, out_h)?;
    Ok(Some(text))
}

fn decode_interleaved_jpeg_ls(bytes: &[u8]) -> Result<Option<Image>, OcrError> {
    let decode_error = |error| OcrError::Decode(format!("JPEG-LS: {error}"));
    let decoder = JpegLsDecoder::new(bytes).map_err(decode_error)?;
    let frame = decoder.frame();
    if decoder.interleave() == Interleave::None || frame.components != 3 {
        return Ok(None);
    }
    let sample = if frame.bits_per_sample <= 8 {
        SampleType::U8
    } else {
        SampleType::U16
    };
    DECODE_LIMITS
        .check(frame.width, frame.height, ChannelLayout::Rgb, sample)
        .map_err(|error| OcrError::Decode(error.to_string()))?;
    let mut pixels = decoder.decode().map_err(decode_error)?;
    let source_max = (1_u32 << frame.bits_per_sample) - 1;
    match sample {
        SampleType::U8 if frame.bits_per_sample < 8 => {
            for value in &mut pixels {
                *value = ((u32::from(*value) * 255 + source_max / 2) / source_max) as u8;
            }
        }
        SampleType::U16 => {
            for pair in pixels.chunks_exact_mut(2) {
                let value = u32::from(u16::from_le_bytes([pair[0], pair[1]]));
                let normalized = ((value * 65_535 + source_max / 2) / source_max) as u16;
                pair.copy_from_slice(&normalized.to_ne_bytes());
            }
        }
        _ => {}
    }
    Image::from_raw(
        frame.width,
        frame.height,
        ChannelLayout::Rgb,
        sample,
        pixels,
    )
    .map(Some)
    .map_err(|error| OcrError::Decode(error.to_string()))
}

fn extract_text_from_scanned_pdf(
    engine: &dyn OcrEngine,
    path: &Path,
    max_pdf_pages: usize,
) -> Result<String, OcrError> {
    use craft::pdf::{self, interpret::InterpreterSettings, raster, syntax};

    if max_pdf_pages == 0 {
        return Ok(String::new());
    }
    let bytes = read_bounded(path, MAX_OCR_FILE_BYTES)?;
    let options = pdf::OpenOptions {
        max_input_bytes: MAX_OCR_FILE_BYTES as usize,
        decode_limits: syntax::DecodeLimits::default()
            .with_max_decoded_stream(64 << 20)
            .with_max_decoded_image(128 << 20)
            .with_max_image_pixels(32_000_000),
    };
    let document = pdf::open_with_options(Arc::new(bytes), None, &options)
        .map_err(|err| OcrError::Decode(format!("PDF open failed: {err:?}")))?;
    let pages = document.pages();
    let cache = raster::RenderCache::new();
    let settings = InterpreterSettings {
        preview: true,
        ..Default::default()
    };

    let mut page_texts = Vec::new();
    for page in pages.iter().take(max_pdf_pages) {
        let (width, height) = page.render_dimensions();
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            continue;
        }
        let max_dim = width.max(height);
        let scale = (MAX_PDF_PAGE_EDGE as f32 / max_dim).clamp(1e-3, 2.0);
        let render_opts = raster::Options {
            scale: [scale; 2],
            background: [255; 4],
            max_coverage: Some(32 << 20),
            ..Default::default()
        };
        let rendered = raster::render(page, &cache, &settings, &render_opts)
            .map_err(|err| OcrError::Decode(format!("PDF page render failed: {err:?}")))?;
        let (rgb, out_w, out_h) = rgba_to_rgb8_white_bg(
            rendered.bytes(),
            rendered.width,
            rendered.height,
            MAX_PDF_PAGE_EDGE,
        );
        let text = engine.recognize_rgb8(&rgb, out_w, out_h)?;
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            page_texts.push(trimmed.to_owned());
        }
    }
    Ok(page_texts.join("\n\n"))
}

fn read_bounded(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let file = local_file::open_read(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds OCR size bound",
        ));
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes).read_to_end(&mut buf)?;
    Ok(buf)
}

/// Composite RGBA onto a white background (critical for dark text on transparent PNGs)
/// and downscale if either dimension exceeds `max_edge`.
fn rgba_to_rgb8_white_bg(
    rgba: &[u8],
    width: u32,
    height: u32,
    max_edge: u32,
) -> (Vec<u8>, u32, u32) {
    let max_dim = width.max(height);
    if max_dim <= max_edge {
        let mut rgb = Vec::with_capacity((width as usize) * (height as usize) * 3);
        for px in rgba.as_chunks::<4>().0 {
            let a = u16::from(px[3]);
            let inv_a = 255 - a;
            rgb.push(((u16::from(px[0]) * a + 255 * inv_a + 127) / 255) as u8);
            rgb.push(((u16::from(px[1]) * a + 255 * inv_a + 127) / 255) as u8);
            rgb.push(((u16::from(px[2]) * a + 255 * inv_a + 127) / 255) as u8);
        }
        return (rgb, width, height);
    }

    let scale = max_edge as f64 / max_dim as f64;
    let out_w = ((width as f64 * scale).round() as u32).max(1);
    let out_h = ((height as f64 * scale).round() as u32).max(1);
    let mut rgb = Vec::with_capacity((out_w as usize) * (out_h as usize) * 3);
    for y in 0..out_h {
        let src_y = ((y as u64 * height as u64) / out_h as u64).min(height as u64 - 1) as usize;
        for x in 0..out_w {
            let src_x = ((x as u64 * width as u64) / out_w as u64).min(width as u64 - 1) as usize;
            let idx = (src_y * width as usize + src_x) * 4;
            let r = u16::from(rgba[idx]);
            let g = u16::from(rgba[idx + 1]);
            let b = u16::from(rgba[idx + 2]);
            let a = u16::from(rgba[idx + 3]);
            let inv_a = 255 - a;
            rgb.push(((r * a + 255 * inv_a + 127) / 255) as u8);
            rgb.push(((g * a + 255 * inv_a + 127) / 255) as u8);
            rgb.push(((b * a + 255 * inv_a + 127) / 255) as u8);
        }
    }
    (rgb, out_w, out_h)
}
