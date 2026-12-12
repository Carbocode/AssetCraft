use crate::desktop_documents::{self, StillPreview};
use crate::desktop_text_page::TextPage;
use crate::{desktop_apng, desktop_models, desktop_video};
use assetcraft::{Format, local_file, text_preview::TextPreview};
use craft::behavior::{IconId, PixelSize};
use craft::browse::thumbs::{
    DecodeRequest, DecodedThumb, FileStat, FileThumbKey, FileThumbSource, ThumbDecoder, ThumbError,
};
use craft::color::linear_to_srgb_u8;
use craft::egui::{
    Color32, ColorImage, Context, Pos2, Rect, Stroke, TextureHandle, TextureOptions,
    emath::Rot2,
    epaint::{Mesh, Shape, tessellator::Path as PaintPath},
    vec2,
};
use craft::host::queue::{Cancel, JobQueue, Priority as JobPriority, QueueOptions};
use craft::host::{Host, Wake};
use craft::image_codecs::{
    AnimationFrame, ChannelLayout, CodecError, DecodeOptions, DecodeWarning, Image, Limits,
    decode_as_with, decode_gif_frames, decode_webp_frames, has_unretained_source_data,
    webp_is_animated,
};
use craft::theme::{Srgba, TypeRole};
use craft::ui::primitives::textures::{
    Priority, TextureState, ThumbFit, ThumbPaint, ThumbRequest, ThumbnailOptions, Thumbnails,
    fit_rect, thumb_image,
};
use craft::ui::primitives::{ContentPainterCx, IconSpec, PaintShape, TextRun};
use craft::ui::style::UiTokens;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Cursor, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[path = "desktop_associated_icons.rs"]
mod associated_icons;
use associated_icons::AssociatedIcons;

pub(crate) const HOVER_MAX_FRAMES: usize = 24;
pub(crate) const HOVER_MAX_EDGE: u32 = 256;
pub(crate) const HOVER_MAX_MEMORY_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const HOVER_MIN_FRAME_DELAY_MS: u32 = 66;
pub(crate) const HOVER_MAX_FRAME_DELAY_MS: u32 = 1000;
pub(crate) const HOVER_VIDEO_SAMPLE_FRAMES: usize = 12;
pub(crate) const HOVER_VIDEO_FRAME_DELAY_MS: u32 = 250;
pub(crate) const HOVER_DEBOUNCE_MS: u64 = 120;

const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
const LIMITS: Limits = Limits {
    max_width: 32_768,
    max_height: 32_768,
    max_pixels: 100_000_000,
    max_alloc: 512 * 1024 * 1024,
};

type CachedBundle = std::sync::Arc<(tempfile::TempDir, PathBuf)>;

#[derive(Default)]
struct ImageDecoder {
    originals: Mutex<HashMap<PathBuf, Original>>,
    bundles: Mutex<std::collections::VecDeque<(ManagedPreview, CachedBundle)>>,
}

impl ImageDecoder {
    fn materialized_bundle(
        &self,
        preview: ManagedPreview,
        cancel: &Cancel,
    ) -> Result<CachedBundle, ThumbError> {
        if cancel.is_cancelled() {
            return Err(ThumbError::Cancelled);
        }
        if let Ok(mut bundles) = self.bundles.lock()
            && let Some(pos) = bundles.iter().position(|(key, _)| *key == preview)
            && let Some((key, entry)) = bundles.remove(pos)
        {
            let hit = std::sync::Arc::clone(&entry);
            bundles.push_back((key, entry));
            return Ok(hit);
        }
        if cancel.is_cancelled() {
            return Err(ThumbError::Cancelled);
        }
        let prepared = std::sync::Arc::new(
            futures_executor::block_on(preview.clone().prepare())
                .map_err(|error| ThumbError::Failed(error.to_string()))?,
        );
        if let Ok(mut bundles) = self.bundles.lock() {
            const MAX_CACHED_BUNDLES: usize = 16;
            if bundles.len() >= MAX_CACHED_BUNDLES {
                bundles.pop_front();
            }
            bundles.push_back((preview, std::sync::Arc::clone(&prepared)));
        }
        Ok(prepared)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ManagedPreview {
    pub catalog: PathBuf,
    pub asset: uuid::Uuid,
}

impl ManagedPreview {
    pub async fn prepare(self) -> Result<(tempfile::TempDir, PathBuf), assetcraft::Error> {
        let folder = tempfile::Builder::new()
            .prefix("assetcraft-preview-")
            .tempdir()?;
        let path = assetcraft::Catalog::materialize_managed_preview_at(
            &self.catalog,
            self.asset,
            &folder.path().join("asset"),
        )
        .await?
        .ok_or(assetcraft::Error::InvalidRecord("managed preview files"))?;
        Ok((folder, path))
    }
}

struct Original {
    catalog_row: bool,
    display_name: Option<Arc<str>>,
    stat: Option<FileStat>,
    format: Option<Format>,
    managed: Option<ManagedPreview>,
    dimensions: Option<PixelSize>,
    properties: Vec<(&'static str, String)>,
    text_page: Option<Arc<TextPage>>,
}

impl ThumbDecoder for ImageDecoder {
    fn stat(&self, path: &Path) -> Result<FileStat, ThumbError> {
        if let Some(stat) = self.originals.lock().ok().and_then(|originals| {
            let original = originals.get(path)?;
            original.managed.as_ref()?;
            Some(original.stat)
        }) {
            return stat.ok_or(ThumbError::Missing);
        }
        let metadata = std::fs::metadata(path).map_err(|_| ThumbError::Missing)?;
        Ok(FileStat {
            len: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }

    fn decode(&self, request: &DecodeRequest, cancel: &Cancel) -> Result<DecodedThumb, ThumbError> {
        let path = &request.key.path;
        let (format, managed, display_name) = self
            .originals
            .lock()
            .ok()
            .and_then(|originals| {
                originals.get(path).map(|original| {
                    (
                        original.format,
                        original.managed.clone(),
                        original.display_name.clone(),
                    )
                })
            })
            .unwrap_or_default();
        let working = managed
            .map(|preview| self.materialized_bundle(preview, cancel))
            .transpose()?;
        let source_path = working
            .as_ref()
            .map_or(path.as_path(), |entry| entry.1.as_path());
        let name = display_name.as_deref().map_or(path.as_path(), Path::new);
        let stat = FileStat {
            len: request.len,
            modified: request.modified,
        };
        if format == Some(Format::Text) {
            return self.decode_text_page(path, source_path, name, stat, cancel);
        }
        let (source, opened_stat) = read_asset_source(source_path, format, cancel)?;
        let edge = request.side.clamp(1, desktop_documents::VIEWER_EDGE);
        if working.is_none() && opened_stat != stat {
            return Err(ThumbError::Cancelled);
        }
        let preview = match source {
            AssetSource::Media(file, format) => decode_media(file, format, edge, cancel),
            AssetSource::Blender(file) => decode_blender(file),
            AssetSource::Text => {
                return self.decode_text_page(path, source_path, name, stat, cancel);
            }
            AssetSource::Image(bytes, format) => {
                decode_still(source_path, bytes, format, edge, cancel)
            }
        };
        if cancel.is_cancelled() {
            return Err(ThumbError::Cancelled);
        }
        if let Ok(mut originals) = self.originals.lock()
            && let Some(original) = originals.get_mut(path)
            && original.stat == Some(stat)
        {
            original.dimensions = preview.dimensions;
            original.properties = preview.properties;
            if matches!(preview.image, Err(ThumbError::Unsupported))
                && !original
                    .properties
                    .iter()
                    .any(|(label, _)| *label == "Preview")
            {
                original
                    .properties
                    .push(("Preview", "Unavailable for this file".to_owned()));
            }
        }
        let image = preview.image?;
        let (width, height) = image.dimensions();
        let size = PixelSize::new(width, height);
        let rgba = image.to_rgba8();
        let thumb = thumb_image(size, request.side.min(width.max(height)), |x, y| {
            let start = (y as usize * width as usize + x as usize) * 4;
            [
                rgba[start],
                rgba[start + 1],
                rgba[start + 2],
                rgba[start + 3],
            ]
        });
        Ok(DecodedThumb {
            width: thumb.size[0] as u32,
            height: thumb.size[1] as u32,
            rgba: thumb
                .pixels
                .into_iter()
                .flat_map(|pixel| pixel.to_srgba_unmultiplied())
                .collect(),
        })
    }
}

impl ImageDecoder {
    fn decode_text_page(
        &self,
        path: &Path,
        source: &Path,
        name: &Path,
        stat: FileStat,
        cancel: &Cancel,
    ) -> Result<DecodedThumb, ThumbError> {
        let page = TextPreview::open(source)
            .ok()
            .filter(|_| !cancel.is_cancelled())
            .map(|preview| Arc::new(TextPage::first(&preview.text, name)));
        if cancel.is_cancelled() || self.stat(path)? != stat {
            return Err(ThumbError::Cancelled);
        }
        if let Ok(mut originals) = self.originals.lock()
            && let Some(original) = originals.get_mut(path)
            && original.stat == Some(stat)
            && original.display_name.as_deref().map_or(path, Path::new) == name
        {
            original.text_page = page;
        }
        // The A4 page is painted with the active theme when it is visible.
        Err(ThumbError::Unsupported)
    }
}

pub struct ImagePreview {
    pub image: Image,
    pub animation: Result<Vec<AnimationFrame>, CodecError>,
}

fn decode_still(
    path: &Path,
    bytes: Vec<u8>,
    format: Format,
    edge: u32,
    cancel: &Cancel,
) -> StillPreview {
    if format.is_model() || format.is_cad() {
        return desktop_models::render(path, format, &bytes, edge, cancel);
    }
    let Some(codec) = format.codec() else {
        return desktop_documents::render(
            format,
            bytes,
            LIMITS,
            edge.clamp(1, desktop_documents::VIEWER_EDGE),
            cancel,
        );
    };
    let image = decode_image(&bytes, codec, cancel);
    let dimensions = image.as_ref().ok().map(|image| {
        let (width, height) = image.dimensions();
        PixelSize::new(width, height)
    });
    let mut preview = StillPreview::new(image);
    preview.dimensions = dimensions;
    preview
}

fn decode_media(file: File, format: Format, edge: u32, cancel: &Cancel) -> StillPreview {
    if format.is_audio() {
        crate::desktop_audio::render(file, format, edge, cancel)
    } else {
        desktop_video::render(file, format, edge, cancel)
    }
}

fn decode_blender(file: File) -> StillPreview {
    match assetcraft::blender_preview::thumbnail(file) {
        Ok(Some(image)) => {
            let (width, height) = image.dimensions();
            let mut preview = StillPreview::new(Ok(image));
            preview.dimensions = Some(PixelSize::new(width, height));
            preview
        }
        Ok(None) => {
            let mut preview = StillPreview::new(Err(ThumbError::Unsupported));
            preview.property("Preview", "No preview was saved in this Blender file");
            preview
        }
        Err(error) => StillPreview::new(Err(desktop_documents::failed(error))),
    }
}

pub fn decode_preview(
    path: &Path,
    format: Format,
    cancel: &Cancel,
) -> Result<ImagePreview, ThumbError> {
    let (bytes, format) = match read_asset_source(path, Some(format), cancel)?.0 {
        AssetSource::Media(file, format) => {
            let preview = decode_media(file, format, desktop_documents::VIEWER_EDGE, cancel);
            return Ok(ImagePreview {
                image: preview.image?,
                animation: Ok(Vec::new()),
            });
        }
        AssetSource::Blender(file) => {
            let image = assetcraft::blender_preview::thumbnail(file)
                .map_err(desktop_documents::failed)?
                .ok_or_else(|| {
                    desktop_documents::failed("No preview was saved in this Blender file")
                })?;
            return Ok(ImagePreview {
                image,
                animation: Ok(Vec::new()),
            });
        }
        AssetSource::Image(bytes, format) => (bytes, format),
        AssetSource::Text => return Err(ThumbError::Unsupported),
    };
    if matches!(format, Format::Lottie | Format::DotLottie) {
        match crate::desktop_extra::lottie_frames(&bytes, format, 768, 96 << 20, 360, cancel) {
            Ok(frames) if !frames.is_empty() => {
                return Ok(ImagePreview {
                    image: frames[0].image.clone(),
                    animation: Ok(frames),
                });
            }
            Err(ThumbError::Cancelled) => return Err(ThumbError::Cancelled),
            _ => {}
        }
    }
    let Some(codec) = format.codec() else {
        let preview = decode_still(path, bytes, format, desktop_documents::VIEWER_EDGE, cancel);
        if cancel.is_cancelled() {
            return Err(ThumbError::Cancelled);
        }
        let image = preview.image.map_err(|error| {
            if matches!(error, ThumbError::Unsupported)
                && let Some((_, reason)) = preview
                    .properties
                    .into_iter()
                    .find(|(name, _)| *name == "Preview")
            {
                ThumbError::Failed(reason)
            } else {
                error
            }
        })?;
        return Ok(ImagePreview {
            image,
            animation: Ok(Vec::new()),
        });
    };
    let image = decode_image(&bytes, codec, cancel)?;
    let options = DecodeOptions {
        limits: Limits {
            max_alloc: 128 * 1024 * 1024,
            ..LIMITS
        },
        ..DecodeOptions::default()
    };
    let animation = match format {
        Format::Png => desktop_apng::decode(Cursor::new(&bytes), options.limits, 501, cancel)
            .and_then(|frames| {
                if frames.len() > 500 {
                    return Err(CodecError::LimitExceeded(
                        "Animated PNG preview frame limit".into(),
                    ));
                }
                Ok(frames)
            }),
        Format::Gif => has_unretained_source_data(&bytes).and_then(|animated| {
            if animated {
                decode_gif_frames(&bytes, &options)
            } else {
                Ok(Vec::new())
            }
        }),
        Format::WebP if webp_is_animated(&bytes) => {
            let orientation =
                craft::image_codecs::webp_probe::header(&bytes).map_or(1, |(_, _, value)| value);
            decode_webp_frames(&bytes, &options).and_then(|frames| {
                frames
                    .into_iter()
                    .map(|mut frame| {
                        frame.image = frame.image.oriented(orientation)?;
                        Ok(frame)
                    })
                    .collect()
            })
        }
        _ => Ok(Vec::new()),
    };
    if cancel.is_cancelled() {
        return Err(ThumbError::Cancelled);
    }
    let animation = animation.and_then(|frames| {
        if frames.first().is_some_and(|frame| {
            frame
                .image
                .warnings
                .iter()
                .any(|warning| matches!(warning, DecodeWarning::Truncated { .. }))
        }) {
            return Err(CodecError::Malformed {
                format: codec,
                message: "The animation is incomplete".into(),
            });
        }
        Ok(frames)
    });
    Ok(ImagePreview { image, animation })
}

fn decode_image(
    bytes: &[u8],
    format: craft::image_codecs::Format,
    cancel: &Cancel,
) -> Result<Image, ThumbError> {
    if matches!(
        format,
        craft::image_codecs::Format::Avif | craft::image_codecs::Format::Heif
    ) && let Ok(decoded) = assetcraft_hwvideo::still_image::decode_avif_or_heif(bytes)
        && decoded.backend.is_hardware()
        && decoded.mirror.is_none()
        && let Ok(image) = desktop_video::poster(&decoded.frame, decoded.rotation, 4096)
    {
        if cancel.is_cancelled() {
            return Err(ThumbError::Cancelled);
        }
        return Ok(image);
    }
    let image = decode_as_with(
        format,
        bytes,
        &DecodeOptions {
            limits: LIMITS,
            ..DecodeOptions::default()
        },
    );
    let image = if format == craft::image_codecs::Format::Cineon
        && matches!(image, Err(CodecError::Unsupported { .. }))
        && let Some(image) = desktop_documents::cineon_8bit(bytes, LIMITS)
    {
        image
    } else {
        image
    }
    .map_err(|error| match error {
        CodecError::Unsupported { .. }
            if matches!(
                format,
                craft::image_codecs::Format::Cineon | craft::image_codecs::Format::JpegLs
            ) =>
        {
            ThumbError::Failed(error.to_string())
        }
        CodecError::UnknownFormat | CodecError::Unsupported { .. } => ThumbError::Unsupported,
        error => ThumbError::Failed(error.to_string()),
    })?;
    let image = if matches!(
        format,
        craft::image_codecs::Format::OpenExr | craft::image_codecs::Format::Hdr
    ) {
        hdr_for_display(&image, cancel)?
    } else {
        image
    };
    if cancel.is_cancelled() {
        return Err(ThumbError::Cancelled);
    }
    Ok(image)
}

fn hdr_for_display(image: &Image, cancel: &Cancel) -> Result<Image, ThumbError> {
    let (width, height) = image.dimensions();
    let layout = image.layout();
    let channels = layout.channels();
    let mut rgba = Vec::with_capacity(image.pixel_count() * 4);
    for row in 0..height as usize {
        if cancel.is_cancelled() {
            return Err(ThumbError::Cancelled);
        }
        for column in 0..width as usize {
            let offset = (row * width as usize + column) * channels;
            let sample = |channel| {
                let value = image.sample_normalized(offset + channel);
                if value.is_finite() {
                    value.max(0.0)
                } else {
                    0.0
                }
            };
            let red = sample(0);
            let rgb = if matches!(layout, ChannelLayout::Gray | ChannelLayout::GrayA) {
                [red; 3]
            } else {
                [red, sample(1), sample(2)]
            };
            // Compress highlights into the SDR preview while preserving the RGB ratios.
            let peak = rgb.into_iter().fold(0.0, f32::max);
            rgba.extend(rgb.map(|value| linear_to_srgb_u8(value / (1.0 + peak))));
            let alpha = if layout.has_alpha() {
                sample(channels - 1)
            } else {
                1.0
            };
            rgba.push((alpha.min(1.0) * 255.0).round() as u8);
        }
    }
    Image::from_u8(width, height, ChannelLayout::Rgba, rgba)
        .map_err(|error| ThumbError::Failed(error.to_string()))
}

enum AssetSource {
    Media(File, Format),
    Blender(File),
    Image(Vec<u8>, Format),
    Text,
}

fn read_asset_source(
    path: &Path,
    known_format: Option<Format>,
    cancel: &Cancel,
) -> Result<(AssetSource, FileStat), ThumbError> {
    let file_error = |error: std::io::Error| {
        if error.kind() == ErrorKind::NotFound {
            ThumbError::Missing
        } else {
            ThumbError::Failed(error.to_string())
        }
    };
    let mut file = local_file::open_read(path).map_err(file_error)?;
    let metadata = file.metadata().map_err(file_error)?;
    if !metadata.is_file() {
        return Err(ThumbError::Missing);
    }
    let stat = FileStat {
        len: metadata.len(),
        modified: metadata.modified().ok(),
    };
    let mut head = Vec::with_capacity(craft::sniff::HEAD);
    (&mut file)
        .take((craft::sniff::HEAD + 4) as u64)
        .read_to_end(&mut head)
        .map_err(file_error)?;
    if cancel.is_cancelled() {
        return Err(ThumbError::Cancelled);
    }
    let quick_format = known_format.or_else(|| Format::detect(path, &head));
    if let Some(format) = quick_format.filter(|format| format.is_video() || format.is_audio()) {
        file.seek(SeekFrom::Start(0)).map_err(file_error)?;
        return Ok((AssetSource::Media(file, format), stat));
    }
    if quick_format == Some(Format::Blend) {
        file.seek(SeekFrom::Start(0)).map_err(file_error)?;
        return Ok((AssetSource::Blender(file), stat));
    }
    if quick_format == Some(Format::Text)
        && (known_format.is_some()
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json")))
    {
        return Ok((AssetSource::Text, stat));
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(ThumbError::Failed(
            "Original exceeds the preview read limit".into(),
        ));
    }
    let left = MAX_FILE_BYTES + 1 - head.len() as u64;
    file.take(left).read_to_end(&mut head).map_err(file_error)?;
    if head.len() as u64 > MAX_FILE_BYTES {
        return Err(ThumbError::Failed(
            "Original exceeds the preview read limit".into(),
        ));
    }
    if cancel.is_cancelled() {
        return Err(ThumbError::Cancelled);
    }
    let format = known_format
        .or_else(|| Format::detect(path, &head))
        .ok_or(ThumbError::Unsupported)?;
    Ok((
        if format == Format::Text {
            AssetSource::Text
        } else {
            AssetSource::Image(head, format)
        },
        stat,
    ))
}

#[derive(Clone, Copy)]
pub enum SelectionPreview<'a> {
    File(&'a Path),
    Folder,
    Unavailable,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PreviewSurface {
    Grid,
    Inspector,
    Drag,
}

pub(crate) struct HoverFrame {
    pub(crate) image: ColorImage,
    pub(crate) delay: Duration,
    pub(crate) bytes: usize,
}

struct HoverDecodeResult {
    path: PathBuf,
    frames: Vec<HoverFrame>,
}

struct HoverPreviewState {
    enabled: bool,
    hovered_this_frame: Option<PathBuf>,
    candidate: Option<(PathBuf, Instant)>,
    active_path: Option<PathBuf>,
    failed_path: Option<PathBuf>,
    pending_key: Option<u64>,
    next_key: u64,
    frames: Vec<HoverFrame>,
    total_bytes: usize,
    frame_index: usize,
    last_advance: Instant,
    texture: Option<TextureHandle>,
    uploaded_index: Option<usize>,
}

impl HoverPreviewState {
    fn new(enabled: bool) -> Self {
        Self {
            enabled,
            hovered_this_frame: None,
            candidate: None,
            active_path: None,
            failed_path: None,
            pending_key: None,
            next_key: 0,
            frames: Vec::new(),
            total_bytes: 0,
            frame_index: 0,
            last_advance: Instant::now(),
            texture: None,
            uploaded_index: None,
        }
    }

    fn clear_playback(&mut self) {
        self.active_path = None;
        self.pending_key = None;
        self.frames.clear();
        self.total_bytes = 0;
        self.frame_index = 0;
        self.texture = None;
        self.uploaded_index = None;
    }

    fn stop_all(&mut self) {
        self.clear_playback();
        self.candidate = None;
        self.failed_path = None;
        self.hovered_this_frame = None;
    }

    fn advance_at(&mut self, now: Instant) -> Option<Duration> {
        if self.frames.len() < 2 {
            return None;
        }
        let current_delay = self.frames[self.frame_index].delay;
        let elapsed = now.saturating_duration_since(self.last_advance);
        if elapsed >= current_delay {
            self.frame_index = (self.frame_index + 1) % self.frames.len();
            self.last_advance = now;
            self.uploaded_index = None;
            Some(self.frames[self.frame_index].delay)
        } else {
            Some(current_delay.saturating_sub(elapsed))
        }
    }
}

pub struct Previews {
    decoder: Arc<ImageDecoder>,
    files: FileThumbSource,
    textures: Thumbnails<FileThumbKey>,
    associated_icons: AssociatedIcons,
    hover: Mutex<HoverPreviewState>,
    hover_jobs: JobQueue<u64, HoverDecodeResult>,
}

impl Previews {
    pub fn new(ctx: &Context, host: &Host, wake: Wake, hover_enabled: bool) -> Self {
        let decoder = Arc::new(ImageDecoder::default());
        Self {
            files: FileThumbSource::new(decoder.clone(), None),
            decoder,
            textures: Thumbnails::in_context(ctx, "assetcraft-images", ThumbnailOptions::new()),
            associated_icons: AssociatedIcons::new(host, wake.clone()),
            hover: Mutex::new(HoverPreviewState::new(hover_enabled)),
            hover_jobs: JobQueue::new(
                host.jobs_shared().clone(),
                wake,
                QueueOptions {
                    lanes: 1,
                    name: "Decode hover preview",
                    ..QueueOptions::default()
                },
            ),
        }
    }

    pub fn set_hover_preview_enabled(&self, enabled: bool) {
        if let Ok(mut hover) = self.hover.lock() {
            hover.enabled = enabled;
            if !enabled {
                self.hover_jobs.reprioritize(|_, _| None);
                hover.stop_all();
            }
        }
    }

    pub fn begin_frame(&self) {
        let Ok(mut hover) = self.hover.lock() else {
            return;
        };
        hover.hovered_this_frame = None;
        while let Some(job) = self.hover_jobs.try_recv() {
            if hover.pending_key != Some(job.key) {
                continue;
            }
            hover.pending_key = None;
            if hover.active_path.as_deref() != Some(job.result.path.as_path()) {
                continue;
            }
            if job.result.frames.len() >= 2 {
                hover.total_bytes = job.result.frames.iter().map(|f| f.bytes).sum();
                hover.frames = job.result.frames;
                hover.frame_index = 0;
                hover.last_advance = Instant::now();
                hover.uploaded_index = None;
                hover.failed_path = None;
            } else {
                hover.failed_path = Some(job.result.path);
                hover.clear_playback();
            }
        }
    }

    pub fn end_frame(&self, ctx: &Context, suppressed: bool) {
        let Ok(mut hover) = self.hover.lock() else {
            return;
        };
        if !hover.enabled || suppressed {
            if hover.active_path.is_some()
                || hover.pending_key.is_some()
                || hover.candidate.is_some()
                || !hover.frames.is_empty()
            {
                self.hover_jobs.reprioritize(|_, _| None);
                hover.stop_all();
            }
            return;
        }
        let Some(hovered_path) = hover.hovered_this_frame.take() else {
            if hover.active_path.is_some()
                || hover.pending_key.is_some()
                || hover.candidate.is_some()
                || !hover.frames.is_empty()
                || hover.failed_path.is_some()
            {
                self.hover_jobs.reprioritize(|_, _| None);
                hover.stop_all();
            }
            return;
        };
        if hover.active_path.as_deref() == Some(hovered_path.as_path())
            || hover.failed_path.as_deref() == Some(hovered_path.as_path())
        {
            return;
        }
        let now = Instant::now();
        let debounce = Duration::from_millis(HOVER_DEBOUNCE_MS);
        if let Some((candidate_path, started_at)) = &hover.candidate
            && *candidate_path == hovered_path
        {
            let elapsed = now.saturating_duration_since(*started_at);
            if elapsed < debounce {
                ctx.request_repaint_after(debounce.saturating_sub(elapsed));
                return;
            }
        } else {
            self.hover_jobs.reprioritize(|_, _| None);
            hover.clear_playback();
            hover.failed_path = None;
            hover.candidate = Some((hovered_path, now));
            ctx.request_repaint_after(debounce);
            return;
        }
        self.hover_jobs.reprioritize(|_, _| None);
        hover.clear_playback();
        hover.candidate = None;
        hover.active_path = Some(hovered_path.clone());
        hover.next_key = hover.next_key.wrapping_add(1);
        let key = hover.next_key;
        hover.pending_key = Some(key);
        let decoder = Arc::clone(&self.decoder);
        self.hover_jobs
            .submit(key, JobPriority::VISIBLE, move |cancel| {
                let frames =
                    decode_hover_frames(&decoder, &hovered_path, cancel).unwrap_or_default();
                HoverDecodeResult {
                    path: hovered_path,
                    frames,
                }
            });
    }

    pub fn dimensions(&self, path: &Path) -> Option<PixelSize> {
        self.decoder.originals.lock().ok()?.get(path)?.dimensions
    }

    pub fn properties(&self, path: &Path) -> Vec<(&'static str, String)> {
        self.decoder
            .originals
            .lock()
            .ok()
            .and_then(|originals| {
                originals
                    .get(path)
                    .map(|original| original.properties.clone())
            })
            .unwrap_or_default()
    }

    pub fn observe(&self, path: &Path, stat: Option<FileStat>, format: Option<Format>) {
        self.observe_inner(path, stat, format, None, None);
    }

    pub(super) fn observe_source(
        &self,
        path: &Path,
        display_name: &str,
        stat: Option<FileStat>,
        format: Option<Format>,
        managed: Option<ManagedPreview>,
    ) {
        self.observe_inner(path, stat, format, managed, Some(display_name));
    }

    fn observe_inner(
        &self,
        path: &Path,
        stat: Option<FileStat>,
        format: Option<Format>,
        managed: Option<ManagedPreview>,
        display_name: Option<&str>,
    ) {
        let Ok(mut originals) = self.decoder.originals.lock() else {
            return;
        };
        const MAX_OBSERVED_ORIGINALS: usize = 4096;
        if originals.len() >= MAX_OBSERVED_ORIGINALS
            && originals.len().is_multiple_of(MAX_OBSERVED_ORIGINALS)
            && !originals.contains_key(path)
        {
            originals.retain(|_, original| original.catalog_row);
        }
        let original = originals.entry(path.to_path_buf()).or_insert(Original {
            catalog_row: display_name.is_some(),
            display_name: None,
            stat,
            format,
            managed: managed.clone(),
            dimensions: None,
            properties: Vec::new(),
            text_page: None,
        });
        let name_changed =
            display_name.is_some_and(|name| original.display_name.as_deref() != Some(name));
        if let Some(name) = display_name {
            original.catalog_row = true;
            if name_changed {
                original.display_name = Some(Arc::from(name));
            }
        }
        let format = format.or(original.format);
        if original.stat != stat
            || original.format != format
            || original.managed != managed
            || (name_changed && format == Some(Format::Text))
        {
            *original = Original {
                catalog_row: original.catalog_row,
                display_name: original.display_name.take(),
                stat,
                format,
                managed,
                dimensions: None,
                properties: Vec::new(),
                text_page: None,
            };
            self.files.invalidate(path);
        }
    }

    pub(super) fn retain_catalog_rows(&self, rows: &[super::Row]) {
        let active: std::collections::HashSet<_> =
            rows.iter().map(|row| row.preview_path.as_path()).collect();
        if let Ok(mut originals) = self.decoder.originals.lock() {
            originals
                .retain(|path, original| !original.catalog_row || active.contains(path.as_path()));
        }
    }

    pub fn clear(&self) {
        self.files.clear();
        self.associated_icons.clear();
        self.hover_jobs.reprioritize(|_, _| None);
        if let Ok(mut hover) = self.hover.lock() {
            hover.stop_all();
        }
        if let Ok(mut originals) = self.decoder.originals.lock() {
            originals.clear();
        }
        if let Ok(mut bundles) = self.decoder.bundles.lock() {
            bundles.clear();
        }
    }

    pub fn paint(
        &self,
        cx: &ContentPainterCx<'_>,
        rect: Rect,
        path: &Path,
        surface: PreviewSurface,
    ) -> bool {
        if let Some(page) = self.text_page(path) {
            page.paint(cx, rect);
            return true;
        }
        if self.is_text(path) {
            self.state(cx, rect, path, surface);
            self.paint_fallback_icon(cx, rect, path, true);
            return true;
        }
        if surface == PreviewSurface::Grid && self.paint_hover_if_active(cx, rect, path) {
            return true;
        }
        let state = self.state(cx, rect, path, surface);
        if matches!(state, TextureState::Failed { .. } | TextureState::Empty) {
            self.paint_fallback_icon(cx, rect, path, false);
            return true;
        }
        self.textures.paint(
            cx,
            rect,
            &state,
            &ThumbPaint::default().fit(ThumbFit::Contain).checker(false),
        )
    }

    fn associated_icon(
        &self,
        ctx: &Context,
        path: &Path,
    ) -> (Option<Arc<str>>, Option<TextureHandle>) {
        let name = self
            .decoder
            .originals
            .lock()
            .ok()
            .and_then(|originals| originals.get(path)?.display_name.clone());
        let path_name = name.as_deref().map_or(path, Path::new);
        self.associated_icons.receive(ctx);
        let icon = self.associated_icons.get(path, path_name);
        (name, icon)
    }

    fn paint_fallback_icon(&self, cx: &ContentPainterCx<'_>, rect: Rect, path: &Path, text: bool) {
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let (name, icon) = self.associated_icon(cx.painter.ctx(), path);
        if let Some(icon) = icon {
            let fitted = fit_rect(file_icon_rect(cx, rect), icon.size_vec2());
            cx.painter.image(
                icon.id(),
                fitted,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        } else if text {
            paint_type_icon(cx, rect, IconSpec::svg(IconId::new("text")));
        } else {
            paint_file_icon(cx, rect, name.as_deref().map_or(path, Path::new));
        }
    }

    fn text_page(&self, path: &Path) -> Option<Arc<TextPage>> {
        self.decoder
            .originals
            .lock()
            .ok()?
            .get(path)?
            .text_page
            .clone()
    }

    fn is_text(&self, path: &Path) -> bool {
        let known = self
            .decoder
            .originals
            .lock()
            .ok()
            .and_then(|originals| originals.get(path)?.format);
        known == Some(Format::Text)
    }

    fn paint_hover_if_active(&self, cx: &ContentPainterCx<'_>, rect: Rect, path: &Path) -> bool {
        let ctx = cx.painter.ctx();
        let Some(pointer) = ctx.pointer_hover_pos() else {
            return false;
        };
        if !rect.contains(pointer) || !cx.painter.clip_rect().contains(pointer) {
            return false;
        }
        let known_format = self
            .decoder
            .originals
            .lock()
            .ok()
            .and_then(|originals| originals.get(path).and_then(|o| o.format));
        if !is_hover_preview_candidate(path, known_format) {
            return false;
        }
        let Ok(mut hover) = self.hover.lock() else {
            return false;
        };
        if !hover.enabled {
            return false;
        }
        hover.hovered_this_frame = Some(path.to_path_buf());
        if hover.active_path.as_deref() != Some(path) || hover.frames.len() < 2 {
            return false;
        }
        if let Some(next_wait) = hover.advance_at(Instant::now()) {
            ctx.request_repaint_after(next_wait);
        }
        let index = hover.frame_index;
        let needs_upload = hover.uploaded_index != Some(index) || hover.texture.is_none();
        if needs_upload {
            let pixels = hover.frames[index].image.clone();
            if let Some(texture) = &mut hover.texture {
                texture.set(pixels, TextureOptions::LINEAR);
            } else {
                hover.texture = Some(ctx.load_texture(
                    "assetcraft-hover-preview",
                    pixels,
                    TextureOptions::LINEAR,
                ));
            }
            hover.uploaded_index = Some(index);
        }
        let Some(texture) = &hover.texture else {
            return false;
        };
        let aspect = texture.size_vec2();
        if aspect.x <= 0.0 || aspect.y <= 0.0 {
            return false;
        }
        let target = fit_rect(rect, aspect);
        cx.painter.image(
            texture.id(),
            target,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
        true
    }

    pub fn paint_selection(
        &self,
        cx: &ContentPainterCx<'_>,
        rect: Rect,
        items: [SelectionPreview<'_>; 3],
        count: usize,
        surface: PreviewSurface,
    ) {
        if count == 1 {
            match items[0] {
                SelectionPreview::Folder => {
                    paint_folder_tile(cx, rect);
                    return;
                }
                SelectionPreview::File(path) => {
                    if !self.paint(cx, rect, path, surface) {
                        paint_file_icon(cx, rect, path);
                    }
                    return;
                }
                SelectionPreview::Unavailable => {}
            }
        }
        if count == 0 {
            return;
        }
        let style = cx.style_cx();
        let paper = Color32::from(Srgba::from(style.tokens.color.surface.raised));
        let edge = Color32::from(Srgba::from(style.tokens.color.line.frame));
        let side = rect.size().min_elem();
        if side <= 0.0 {
            return;
        }
        let size = craft::egui::Vec2::splat(side * if count > 1 { 0.72 } else { 0.84 });
        let gap = style.tokens.space.gap.tight.min(size.x / 4.0);
        let offset = side * 0.07;
        let placement: &[(f32, f32, f32)] = match count {
            1 => &[(0.0, 0.0, 0.0)],
            2 => &[(1.0, 0.55, 0.12), (-1.0, -0.55, -0.15)],
            _ => &[(0.9, 0.85, 0.09), (-1.2, 0.0, -0.15), (0.55, -1.25, 0.16)],
        };
        let mut badge_anchor = rect.right_top();
        for (item, &(x, y, angle)) in items.into_iter().zip(placement).rev() {
            let path = match item {
                SelectionPreview::File(path) => Some(path),
                _ => None,
            };
            let center = rect.center() + vec2(x, y) * offset;
            let slot = Rect::from_center_size(center, size).shrink(gap);
            let texture = path.and_then(|path| {
                (!self.is_text(path))
                    .then(|| self.state(cx, slot, path, surface).shown())
                    .flatten()
            });
            let aspect = path
                .and_then(|path| self.dimensions(path))
                .map(|size| vec2(size.width as f32, size.height as f32))
                .or_else(|| texture.as_ref().map(|texture| texture.size_vec2()));
            let picture = aspect.map_or(slot, |aspect| fit_rect(slot, aspect));
            let card = picture.expand(gap);
            let rotation = Rot2::from_angle(angle);
            let corners = [
                card.left_top(),
                card.right_top(),
                card.right_bottom(),
                card.left_bottom(),
            ]
            .map(|corner| center + rotation * (corner - center));
            badge_anchor = corners[1];
            cx.painter.add(Shape::convex_polygon(
                corners.to_vec(),
                paper,
                Stroke::new(style.tokens.stroke.thin, edge),
            ));
            if let Some(texture) = texture {
                let uv = texture.uv();
                let feather = (1.0 / cx.painter.pixels_per_point()).min(picture.size().min_elem());
                let mut outline = PaintPath::default();
                outline.add_line_loop(&[
                    picture.left_top(),
                    picture.right_top(),
                    picture.right_bottom(),
                    picture.left_bottom(),
                ]);
                let mut mesh = Mesh::with_texture(texture.id);
                // A regular textured quad has a hard edge after rotation. Feather the outline
                // by one physical pixel and keep its UVs inside this thumbnail's atlas region.
                outline.fill_with_uv(
                    feather,
                    Color32::WHITE,
                    texture.id,
                    |at| {
                        let xy = (at - picture.min) / picture.size();
                        uv.lerp_inside(
                            xy.clamp(craft::egui::Vec2::ZERO, craft::egui::Vec2::splat(1.0)),
                        )
                    },
                    &mut mesh,
                );
                mesh.rotate(rotation, center);
                cx.data_shapes([Shape::mesh(mesh)]);
            } else {
                let icon = Rect::from_center_size(
                    center,
                    size.min(craft::egui::Vec2::splat(style.tokens.size.icon.md)),
                );
                if let SelectionPreview::File(path) = item {
                    self.paint_fallback_icon(cx, slot, path, self.is_text(path));
                    continue;
                }
                let glyph = match item {
                    SelectionPreview::Folder => IconSpec::svg(IconId::new("folder")),
                    _ => IconSpec::svg(IconId::new("file")),
                };
                cx.with_draw(|draw| draw.icon(icon, &glyph));
            }
        }
        if count > 1 {
            paint_stack_count(cx, rect, badge_anchor, count);
        }
    }

    fn state(
        &self,
        cx: &ContentPainterCx<'_>,
        rect: Rect,
        path: &Path,
        surface: PreviewSurface,
    ) -> TextureState {
        let ctx = cx.painter.ctx();
        let request =
            ThumbRequest::for_cell(rect.width().max(rect.height()), ctx.pixels_per_point());
        // Independent resolutions keep the preview surfaces from invalidating each other's cached thumbnails.
        let variant = match surface {
            PreviewSurface::Grid => 0,
            PreviewSurface::Inspector => 1,
            PreviewSurface::Drag => 2,
        };
        let key = FileThumbKey {
            path: path.to_path_buf(),
            variant,
        };
        self.textures
            .state(ctx, &self.files, &key, &request, Priority::VISIBLE)
    }
}

/// Draws the selection ring over a flat thumbnail: no background, but the selected tile still reads as selected.
pub fn paint_selection_ring(cx: &ContentPainterCx<'_>, rect: Rect) {
    let style = cx.style_cx();
    let tokens = style.tokens;
    let corner = UiTokens::corner(tokens.shape.radius.control);
    let color = Color32::from(Srgba::from(tokens.color.accent.strong));
    cx.painter.rect_stroke(
        rect,
        corner,
        Stroke::new(2.0, color),
        craft::egui::StrokeKind::Inside,
    );
}

/// Paints a folder tile: a raised card with a large folder glyph, so a folder reads as a place rather than as a file with
/// no preview.
pub fn paint_folder_tile(cx: &ContentPainterCx<'_>, rect: Rect) {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let style = cx.style_cx();
    let tokens = style.tokens;
    let side = rect.width().min(rect.height());
    let glyph = (side * 0.55).clamp(tokens.size.icon.lg, tokens.size.thumb.card);
    let icon = Rect::from_center_size(rect.center(), vec2(glyph, glyph));
    cx.with_draw(|draw| draw.icon(icon, &IconSpec::svg(IconId::new("folder"))));
}

/// Paints the type glyph for a file whose preview is unavailable: a category icon for a known extension, the generic
/// file glyph otherwise.
pub fn paint_file_icon(cx: &ContentPainterCx<'_>, rect: Rect, path: &Path) {
    paint_type_icon(cx, rect, file_icon(path));
}

fn paint_type_icon(cx: &ContentPainterCx<'_>, rect: Rect, glyph: IconSpec<'_>) {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let icon = file_icon_rect(cx, rect);
    cx.with_draw(|draw| draw.icon(icon, &glyph));
}

fn file_icon_rect(cx: &ContentPainterCx<'_>, rect: Rect) -> Rect {
    let style = cx.style_cx();
    let side = (rect.width().min(rect.height()) * 0.55)
        .clamp(style.tokens.size.icon.sm, style.tokens.size.icon.lg * 2.0);
    Rect::from_center_size(rect.center(), vec2(side, side))
}

fn file_icon(path: &Path) -> IconSpec<'static> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let icon = match extension.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "tif" | "tiff" | "bmp" | "gif" | "ico" | "tga"
        | "qoi" | "dds" | "exr" | "hdr" | "pnm" | "pcx" | "xpm" | "jp2" | "j2k" | "jpegls"
        | "iff" | "fits" | "dpx" | "cin" | "cineon" | "dcm" | "dicom" | "avif" | "heic"
        | "heif" | "jxl" | "sgi" | "sunraster" | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng"
        | "orf" | "rw2" | "raf" => "image",
        "svg" | "svgz" | "pdf" | "eps" | "ai" => "artboard",
        "mp4" | "mov" | "webm" | "mkv" | "avi" | "mxf" | "mpegts" | "mpg" | "mpeg" | "wmv"
        | "flv" => "play",
        "wav" | "aiff" | "aif" | "flac" | "mp3" | "m4a" | "ogg" | "oga" | "opus" | "aac"
        | "wma" => "solo",
        "ttf" | "otf" | "ttc" | "woff" | "woff2" => "font_variable",
        "glb" | "gltf" | "obj" | "stl" | "ply" | "3mf" | "fbx" | "dae" | "abc" | "usd" | "usda"
        | "usdc" | "usdz" | "mtlx" => "pentagon",
        "dxf" | "dwg" => "ruler",
        "psd" | "psb" | "ora" | "kra" | "xcf" | "pcraft" | "vectorcraft" | "designcraft"
        | "sketch" | "aep" | "aepx" | "lottie" | "dotlottie" => "layers",
        "txt" | "md" | "json" | "csv" | "xml" | "yaml" | "yml" | "toml" | "html" | "css" | "js"
        | "ts" | "rs" | "py" | "sql" | "log" => "text",
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "tbz2" | "xz" | "txz" | "7z" | "rar" | "zst"
        | "lz" | "lzma" | "cab" => "layers",
        "gpl" | "ase" => "palette",
        _ => "file",
    };
    IconSpec::svg(IconId::new(icon))
}

fn paint_stack_count(cx: &ContentPainterCx<'_>, room: Rect, anchor: Pos2, count: usize) {
    let style = cx.style_cx();
    let tokens = &style.tokens;
    let count = count.to_string();
    cx.with_draw(|draw| {
        let run = TextRun::new(&count)
            .role(TypeRole::Caption)
            .color(style.color(tokens.color.text.on_strong));
        let label = draw.layout(&run, f32::INFINITY);
        let height = label.size().y + 2.0 * tokens.space.pad.chip;
        let width = (label.size().x + 2.0 * tokens.space.pad.control).max(height);
        let size = vec2(width, height);
        if width > room.width() || height > room.height() {
            return;
        }
        let center = room.shrink2(size / 2.0).clamp(anchor);
        let badge = Rect::from_center_size(center, size);
        draw.fill(
            &PaintShape::Rect(badge, UiTokens::corner(tokens.shape.radius.pill)),
            style.color(tokens.color.accent.strong),
        );
        draw.galley(badge.center() - label.size() / 2.0, &label);
    });
}

pub(crate) fn is_hover_preview_candidate(path: &Path, format: Option<Format>) -> bool {
    if let Some(format) = format {
        return matches!(
            format,
            Format::Gif | Format::WebP | Format::Png | Format::Lottie | Format::DotLottie
        ) || format.is_video();
    }
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        extension.as_str(),
        "gif"
            | "webp"
            | "png"
            | "apng"
            | "lottie"
            | "dotlottie"
            | "mp4"
            | "mov"
            | "webm"
            | "mkv"
            | "avi"
            | "mxf"
            | "mpegts"
            | "mpg"
            | "mpeg"
            | "wmv"
            | "flv"
    )
}

pub(crate) fn clamp_hover_delay(delay_ms: u32) -> Duration {
    Duration::from_millis(u64::from(
        delay_ms.clamp(HOVER_MIN_FRAME_DELAY_MS, HOVER_MAX_FRAME_DELAY_MS),
    ))
}

pub(crate) fn sample_frame_indices(total: usize, max_frames: usize) -> Vec<usize> {
    if total == 0 || max_frames == 0 {
        return Vec::new();
    }
    if total <= max_frames {
        return (0..total).collect();
    }
    if max_frames == 1 {
        return vec![0];
    }
    (0..max_frames)
        .map(|i| i * (total - 1) / (max_frames - 1))
        .collect()
}

fn downscale_hover_frame(image: &Image, delay_ms: u32) -> Option<HoverFrame> {
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    let size = PixelSize::new(width, height);
    let rgba = image.to_rgba8();
    let edge = HOVER_MAX_EDGE.min(width.max(height));
    let color_image = thumb_image(size, edge, |x, y| {
        let start = (y as usize * width as usize + x as usize) * 4;
        [
            rgba[start],
            rgba[start + 1],
            rgba[start + 2],
            rgba[start + 3],
        ]
    });
    let bytes = color_image.size[0]
        .checked_mul(color_image.size[1])?
        .checked_mul(4)?;
    Some(HoverFrame {
        image: color_image,
        delay: clamp_hover_delay(delay_ms),
        bytes,
    })
}

fn collect_bounded_animation(
    raw_frames: Vec<AnimationFrame>,
    cancel: &Cancel,
) -> Result<Vec<HoverFrame>, ThumbError> {
    if raw_frames.len() < 2 {
        return Ok(Vec::new());
    }
    let indices = sample_frame_indices(raw_frames.len(), HOVER_MAX_FRAMES);
    let mut frames = Vec::with_capacity(indices.len());
    let mut total_bytes = 0usize;
    for idx in indices {
        if cancel.is_cancelled() {
            return Err(ThumbError::Cancelled);
        }
        let raw = &raw_frames[idx];
        let Some(frame) = downscale_hover_frame(&raw.image, raw.delay_ms) else {
            continue;
        };
        if total_bytes.saturating_add(frame.bytes) > HOVER_MAX_MEMORY_BYTES {
            break;
        }
        total_bytes = total_bytes.saturating_add(frame.bytes);
        frames.push(frame);
    }
    Ok(frames)
}

fn decode_hover_frames(
    decoder: &ImageDecoder,
    path: &Path,
    cancel: &Cancel,
) -> Result<Vec<HoverFrame>, ThumbError> {
    if cancel.is_cancelled() {
        return Err(ThumbError::Cancelled);
    }
    let (format, managed) = decoder
        .originals
        .lock()
        .ok()
        .and_then(|originals| {
            originals
                .get(path)
                .map(|original| (original.format, original.managed.clone()))
        })
        .unwrap_or_default();
    let working = managed
        .map(|preview| decoder.materialized_bundle(preview, cancel))
        .transpose()?;
    let source_path = working.as_ref().map_or(path, |entry| entry.1.as_path());
    let png_name = source_path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png") || ext.eq_ignore_ascii_case("apng"));
    if format == Some(Format::Png) || (format.is_none() && png_name) {
        let reader =
            BufReader::new(local_file::open_read(source_path).map_err(desktop_documents::failed)?);
        let limits = Limits {
            max_alloc: 32 << 20,
            ..LIMITS
        };
        let raw = desktop_apng::decode(reader, limits, HOVER_MAX_FRAMES, cancel)
            .map_err(desktop_documents::failed)?;
        return collect_bounded_animation(raw, cancel);
    }
    let (source, _) = read_asset_source(source_path, format, cancel)?;
    match source {
        AssetSource::Media(_file, format) if format.is_video() => {
            use crate::desktop_video::stream::{FrameUpdate, Quality, Video};
            let mut video = Video::open(source_path, format, cancel)?;
            let marks = video.timeline();
            if marks.len() < 2 {
                return Ok(Vec::new());
            }
            let sample_count = HOVER_VIDEO_SAMPLE_FRAMES.min(HOVER_MAX_FRAMES);
            let indices = sample_frame_indices(marks.len(), sample_count);
            let mut frames = Vec::with_capacity(indices.len());
            let mut total_bytes = 0usize;
            for idx in indices {
                if cancel.is_cancelled() {
                    return Err(ThumbError::Cancelled);
                }
                let ts = marks[idx];
                let mut seek = true;
                let decoded = loop {
                    if cancel.is_cancelled() {
                        return Err(ThumbError::Cancelled);
                    }
                    match video.frame(
                        ts,
                        std::mem::take(&mut seek),
                        Quality::Playback(HOVER_MAX_EDGE),
                        cancel,
                        crate::desktop_video::poster,
                    )? {
                        FrameUpdate::Ready(frame) => break frame,
                        FrameUpdate::Pending | FrameUpdate::Progress(_) => {}
                    }
                };
                let Some(image) = decoded else {
                    continue;
                };
                let Some(frame) = downscale_hover_frame(&image, HOVER_VIDEO_FRAME_DELAY_MS) else {
                    continue;
                };
                if total_bytes.saturating_add(frame.bytes) > HOVER_MAX_MEMORY_BYTES {
                    break;
                }
                total_bytes = total_bytes.saturating_add(frame.bytes);
                frames.push(frame);
            }
            Ok(frames)
        }
        AssetSource::Image(bytes, Format::Gif) => {
            let animated = has_unretained_source_data(&bytes)
                .map_err(|e| ThumbError::Failed(e.to_string()))?;
            if !animated {
                return Ok(Vec::new());
            }
            let options = DecodeOptions {
                limits: Limits {
                    max_alloc: 32 * 1024 * 1024,
                    ..LIMITS
                },
                ..DecodeOptions::default()
            };
            let raw = decode_gif_frames(&bytes, &options)
                .map_err(|e| ThumbError::Failed(e.to_string()))?;
            collect_bounded_animation(raw, cancel)
        }
        AssetSource::Image(bytes, Format::WebP) if webp_is_animated(&bytes) => {
            let options = DecodeOptions {
                limits: Limits {
                    max_alloc: 32 * 1024 * 1024,
                    ..LIMITS
                },
                ..DecodeOptions::default()
            };
            let orientation =
                craft::image_codecs::webp_probe::header(&bytes).map_or(1, |(_, _, value)| value);
            let raw = decode_webp_frames(&bytes, &options)
                .and_then(|frames| {
                    frames
                        .into_iter()
                        .map(|mut frame| {
                            frame.image = frame.image.oriented(orientation)?;
                            Ok(frame)
                        })
                        .collect()
                })
                .map_err(|e| ThumbError::Failed(e.to_string()))?;
            collect_bounded_animation(raw, cancel)
        }
        AssetSource::Image(bytes, format @ (Format::Lottie | Format::DotLottie)) => {
            let raw = crate::desktop_extra::lottie_frames(
                &bytes,
                format,
                192,
                HOVER_MAX_MEMORY_BYTES as u64,
                HOVER_MAX_FRAMES,
                cancel,
            )?;
            collect_bounded_animation(raw, cancel)
        }
        _ => Ok(Vec::new()),
    }
}

#[test]
fn hover_preview_bounds_and_pointer_leave_reset_state() {
    assert!(is_hover_preview_candidate(Path::new("clip.mp4"), None));
    assert!(is_hover_preview_candidate(Path::new("loop.GIF"), None));
    assert!(is_hover_preview_candidate(Path::new("anim.webp"), None));
    assert!(is_hover_preview_candidate(
        Path::new("animation.apng"),
        None
    ));
    assert!(!is_hover_preview_candidate(Path::new("still.jpg"), None));
    assert!(is_hover_preview_candidate(
        Path::new("opaque"),
        Some(Format::Mp4)
    ));
    assert!(!is_hover_preview_candidate(
        Path::new("track.mp3"),
        Some(Format::Mp3)
    ));

    // Frame-rate cap and max delay clamping.
    assert_eq!(
        clamp_hover_delay(10),
        Duration::from_millis(u64::from(HOVER_MIN_FRAME_DELAY_MS))
    );
    assert_eq!(clamp_hover_delay(120), Duration::from_millis(120));
    assert_eq!(
        clamp_hover_delay(5000),
        Duration::from_millis(u64::from(HOVER_MAX_FRAME_DELAY_MS))
    );

    // Frame sampling stays bounded by HOVER_MAX_FRAMES and covers first + last frames.
    let sampled = sample_frame_indices(120, HOVER_MAX_FRAMES);
    assert_eq!(sampled.len(), HOVER_MAX_FRAMES);
    assert_eq!(sampled.first().copied(), Some(0));
    assert_eq!(sampled.last().copied(), Some(119));

    // Playback state advances cleanly and clears immediately on stop_all (pointer leave).
    let mut state = HoverPreviewState::new(true);
    let make_frame = || HoverFrame {
        image: ColorImage::new([4, 4], vec![Color32::WHITE; 16]),
        delay: Duration::from_millis(100),
        bytes: 64,
    };
    state.active_path = Some(PathBuf::from("anim.gif"));
    state.frames = vec![make_frame(), make_frame()];
    state.total_bytes = 128;
    let t0 = Instant::now();
    state.last_advance = t0;
    let wait = state.advance_at(t0 + Duration::from_millis(30)).unwrap();
    assert!(wait <= Duration::from_millis(70));
    assert_eq!(state.frame_index, 0);
    let _ = state.advance_at(t0 + Duration::from_millis(120)).unwrap();
    assert_eq!(state.frame_index, 1);

    state.stop_all();
    assert!(state.active_path.is_none());
    assert!(state.frames.is_empty());
    assert_eq!(state.total_bytes, 0);
    assert!(state.texture.is_none());
}

#[test]
fn compound_thumbnail_reads_materialized_dependencies_without_an_originals_folder() {
    let fixture = tempfile::tempdir().unwrap();
    let package = fixture.path().join("Design.assetcraft");
    std::fs::create_dir(&package).unwrap();
    let catalog_path = package.join("catalog.sqlite");
    let source = fixture.path().join("mesh.obj");
    std::fs::write(
        &source,
        b"mtllib material.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nusemtl base\nf 1 2 3\n",
    )
    .unwrap();
    std::fs::write(
        fixture.path().join("material.mtl"),
        b"newmtl base\nKd 0.8 0.1 0.1\n",
    )
    .unwrap();

    let asset = futures_executor::block_on(async {
        let mut catalog = assetcraft::Catalog::create_with_kind(
            &catalog_path,
            "Design",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        catalog.add(&[source]).await.unwrap();
        let asset = catalog.find("").await.unwrap().remove(0);
        catalog.close().await.unwrap();
        asset
    });
    assert!(asset.managed_compound);
    assert!(!package.join("originals").exists());
    std::fs::remove_file(fixture.path().join("material.mtl")).unwrap();
    let preview_key = package.join("virtual.obj");
    let metadata = std::fs::metadata(asset.path).unwrap();
    let stat = FileStat {
        len: metadata.len(),
        modified: metadata.modified().ok(),
    };
    let decoder = ImageDecoder::default();
    decoder.originals.lock().unwrap().insert(
        preview_key.clone(),
        Original {
            catalog_row: true,
            display_name: Some(Arc::from("virtual.obj")),
            stat: Some(stat),
            format: Some(asset.format),
            managed: Some(ManagedPreview {
                catalog: catalog_path,
                asset: asset.id,
            }),
            dimensions: None,
            properties: Vec::new(),
            text_page: None,
        },
    );
    assert_eq!(decoder.stat(&preview_key).unwrap(), stat);
    let thumbnail = decoder
        .decode(
            &DecodeRequest {
                key: FileThumbKey {
                    path: preview_key,
                    variant: 0,
                },
                side: 96,
                len: stat.len,
                modified: stat.modified,
            },
            &Cancel::new(),
        )
        .unwrap();
    assert!(thumbnail.width > 0 && thumbnail.height > 0);
}
