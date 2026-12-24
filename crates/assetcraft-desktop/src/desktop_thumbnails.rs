use crate::desktop_documents::{self, StillPreview};
use crate::desktop_text_page::TextPage;
use crate::{desktop_animation::Animation, desktop_models, desktop_video};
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
    ChannelLayout, CodecError, DecodeOptions, Image, Limits, decode_as_with,
};
use craft::theme::{Srgba, TypeRole};
use craft::ui::primitives::textures::{
    Priority, TextureState, ThumbFit, ThumbPaint, ThumbRequest, ThumbnailOptions, Thumbnails,
    fit_rect, thumb_image,
};
use craft::ui::primitives::{ContentPainterCx, IconSpec, PaintShape, TextRun};
use craft::ui::style::{DataColor, UiTokens};
use std::collections::HashMap;
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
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
const MIN_THUMB_BUCKET: u32 = 64;
const MAX_THUMB_BUCKET: u32 = 512;
const RESIZE_DEBOUNCE_MS: u64 = 180;
const RESIZE_EPSILON_PT: f32 = 0.5;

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
            if let Some(pos) = bundles.iter().position(|(key, _)| *key == preview) {
                bundles.remove(pos);
            } else if bundles.len() >= MAX_CACHED_BUNDLES {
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
    drag_thumb: Option<Arc<(u32, u32, Vec<u8>)>>,
    unsupported: bool,
    animated: Option<bool>,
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
        let (source, opened_stat) = match read_asset_source(source_path, format, cancel) {
            Ok(loaded) => loaded,
            Err(ThumbError::Unsupported) => {
                if let Ok(mut originals) = self.originals.lock()
                    && let Some(original) = originals.get_mut(path)
                    && (original.stat.is_none() || original.stat == Some(stat))
                {
                    original.stat = Some(stat);
                    original.unsupported = true;
                }
                return Err(ThumbError::Unsupported);
            }
            Err(error) => return Err(error),
        };
        let edge = request.side.clamp(1, desktop_documents::VIEWER_EDGE);
        if working.is_none() && opened_stat != stat {
            return Err(ThumbError::Cancelled);
        }
        let detected_format = match &source {
            AssetSource::Media(_, format) => Some(*format),
            AssetSource::Blender(_) => Some(Format::Blend),
            AssetSource::Text => Some(Format::Text),
            AssetSource::Image(_, format) => Some(*format),
        };
        let detected_animated = match &source {
            AssetSource::Image(bytes, Format::Png) => Some(png_bytes_is_animated(bytes)),
            AssetSource::Image(bytes, Format::WebP) => Some(webp_bytes_is_animated(bytes)),
            _ => None,
        };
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
            && (original.stat.is_none() || original.stat == Some(stat))
        {
            original.stat = Some(stat);
            if original.format.is_none() {
                original.format = detected_format;
            }
            original.dimensions = preview.dimensions;
            original.properties = preview.properties;
            if let Some(is_animated) = detected_animated {
                original.animated = Some(is_animated);
            }
            if matches!(preview.image, Err(ThumbError::Unsupported)) {
                original.unsupported = true;
                if !original
                    .properties
                    .iter()
                    .any(|(label, _)| *label == "Preview")
                {
                    original
                        .properties
                        .push(("Preview", "Unavailable for this file".to_owned()));
                }
            }
        }
        let image = preview.image?;
        let (width, height) = image.dimensions();
        if width == 0 || height == 0 {
            return Err(ThumbError::Unsupported);
        }
        let (thumb_width, thumb_height, rgba) =
            downscale_rgba(&image, request.side.min(width.max(height)));
        let drag_thumb = downscale_rgba(&image, 96.min(width.max(height)));
        if let Ok(mut originals) = self.originals.lock()
            && let Some(original) = originals.get_mut(path)
        {
            original.drag_thumb = Some(Arc::new(drag_thumb));
        }
        Ok(DecodedThumb {
            width: thumb_width,
            height: thumb_height,
            rgba,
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
            && (original.stat.is_none() || original.stat == Some(stat))
            && original.display_name.as_deref().map_or(path, Path::new) == name
        {
            original.stat = Some(stat);
            if page.is_none() {
                original.unsupported = true;
            }
            original.text_page = page;
        }
        // The A4 page is painted with the active theme when it is visible.
        Err(ThumbError::Unsupported)
    }
}

fn downscale_rgba(image: &Image, max_edge: u32) -> (u32, u32, Vec<u8>) {
    let (width, height) = image.dimensions();
    let converted;
    let (data, channels) = match (image.layout(), image.as_u8()) {
        (ChannelLayout::Rgb, Some(data)) => (data, 3usize),
        (ChannelLayout::Rgba, Some(data)) => (data, 4usize),
        _ => {
            converted = image.to_rgba8();
            (converted.as_slice(), 4usize)
        }
    };
    let max_dim = width.max(height);
    let edge = max_edge.max(1);
    if max_dim <= edge {
        let rgba = if channels == 4 {
            data.to_vec()
        } else {
            let mut out = Vec::with_capacity(width as usize * height as usize * 4);
            for pixel in data.as_chunks::<3>().0 {
                out.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
            }
            out
        };
        return (width, height, rgba);
    }
    let scale = f64::from(edge) / f64::from(max_dim);
    let out_w = ((f64::from(width) * scale).round() as u32).max(1);
    let out_h = ((f64::from(height) * scale).round() as u32).max(1);
    let w = width as usize;
    let h = height as usize;
    let ow = out_w as usize;
    let oh = out_h as usize;
    let mut rgba = Vec::with_capacity(ow * oh * 4);
    for oy in 0..oh {
        let y0 = oy * h / oh;
        let y1 = ((oy + 1) * h / oh).max(y0 + 1).min(h);
        for ox in 0..ow {
            let x0 = ox * w / ow;
            let x1 = ((ox + 1) * w / ow).max(x0 + 1).min(w);
            let count = ((x1 - x0) * (y1 - y0)) as u64;
            if channels == 3 {
                let mut r = 0u64;
                let mut g = 0u64;
                let mut b = 0u64;
                for y in y0..y1 {
                    let row = y * w;
                    for x in x0..x1 {
                        let i = (row + x) * 3;
                        r += u64::from(data[i]);
                        g += u64::from(data[i + 1]);
                        b += u64::from(data[i + 2]);
                    }
                }
                let half = count / 2;
                rgba.push(((r + half) / count) as u8);
                rgba.push(((g + half) / count) as u8);
                rgba.push(((b + half) / count) as u8);
                rgba.push(255);
            } else {
                let mut r = 0u64;
                let mut g = 0u64;
                let mut b = 0u64;
                let mut a = 0u64;
                for y in y0..y1 {
                    let row = y * w;
                    for x in x0..x1 {
                        let i = (row + x) * 4;
                        let alpha = u64::from(data[i + 3]);
                        r += u64::from(data[i]) * alpha;
                        g += u64::from(data[i + 1]) * alpha;
                        b += u64::from(data[i + 2]) * alpha;
                        a += alpha;
                    }
                }
                let out_a = ((a + count / 2) / count) as u8;
                if a > 0 {
                    let half = a / 2;
                    rgba.push(((r + half) / a) as u8);
                    rgba.push(((g + half) / a) as u8);
                    rgba.push(((b + half) / a) as u8);
                    rgba.push(out_a);
                } else {
                    rgba.extend_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
    }
    (out_w, out_h, rgba)
}

pub(crate) enum DetailPreview {
    Still(Box<Image>, Option<String>),
    Streaming(Animation),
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
    let image = decode_image(&bytes, codec, edge, cancel);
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

pub fn decode_poster(path: &Path, format: Format, cancel: &Cancel) -> Result<Image, ThumbError> {
    poster(
        path,
        read_asset_source(path, Some(format), cancel)?.0,
        cancel,
    )
}

/// Active theme colors extracted from `ColorTokens` so native OS drag previews
/// match AssetCraft's in-app selection preview (dark/light mode, accent, syntax colors).
#[derive(Debug, Clone, Copy)]
pub(crate) struct DragPreviewPalette {
    pub(crate) paper: [u8; 4],
    pub(crate) raised: [u8; 4],
    pub(crate) border: [u8; 4],
    pub(crate) frame: [u8; 4],
    pub(crate) text_normal: [u8; 4],
    pub(crate) text_muted: [u8; 4],
    pub(crate) accent_fill: [u8; 4],
    pub(crate) accent_text: [u8; 4],
    pub(crate) syntax: [[u8; 4]; crate::desktop_text_syntax::TONES],
}

impl DragPreviewPalette {
    pub(crate) fn from_colors(colors: &craft::theme::ColorTokens) -> Self {
        let to_rgba = |c: Color32| [c.r(), c.g(), c.b(), 255];
        let token = |value| to_rgba(Color32::from(Srgba::from(value)));
        let syntax_c32 = crate::desktop_text_syntax::palette(colors);
        let syntax = syntax_c32.map(to_rgba);
        Self {
            paper: token(colors.surface.panel),
            raised: token(colors.surface.raised),
            border: token(colors.line.border),
            frame: token(colors.line.frame),
            text_normal: token(colors.text.normal),
            text_muted: token(colors.text.muted),
            accent_fill: token(colors.accent.solid),
            accent_text: token(craft::theme::ensure_contrast(
                colors.text.normal,
                colors.accent.solid,
                4.5,
            )),
            syntax,
        }
    }
}

impl Default for DragPreviewPalette {
    fn default() -> Self {
        Self {
            paper: [32, 35, 42, 255],
            raised: [40, 44, 52, 255],
            border: [74, 80, 94, 255],
            frame: [84, 92, 108, 255],
            text_normal: [224, 228, 236, 255],
            text_muted: [148, 156, 170, 255],
            accent_fill: [59, 130, 246, 255],
            accent_text: [255, 255, 255, 255],
            syntax: [
                [224, 228, 236, 255],
                [148, 156, 170, 255],
                [112, 208, 146, 255],
                [238, 118, 118, 255],
                [206, 142, 236, 255],
                [118, 174, 248, 255],
                [242, 184, 102, 255],
            ],
        }
    }
}

/// Decode a small aspect-preserving RGBA preview (up to `max_edge` px on the longest side)
/// for native OS outbound drag-and-drop icons using AssetCraft's full codec pipeline,
/// including themed A4 text-page thumbnails, folders, and a clean document fallback.
pub(crate) fn decode_drag_icon_rgba(
    path: &Path,
    max_edge: u32,
    palette: &DragPreviewPalette,
) -> Option<(u32, u32, Vec<u8>)> {
    let edge = max_edge.clamp(24, 256);
    if path.is_dir() {
        return Some(rasterize_folder_icon_rgba(edge, palette));
    }
    let cancel = Cancel::new();
    if let Ok((source, _)) = read_asset_source(path, None, &cancel) {
        match source {
            AssetSource::Text => {
                if let Ok(preview) = TextPreview::open(path) {
                    let page = TextPage::first(&preview.text, path);
                    return Some(page.rasterize_rgba(
                        edge,
                        palette.paper,
                        palette.border,
                        &palette.syntax,
                    ));
                }
            }
            AssetSource::Media(file, format) => {
                if let Ok(image) = decode_media(file, format, edge, &cancel).image {
                    let (width, height) = image.dimensions();
                    if width > 0 && height > 0 {
                        return Some(downscale_rgba(&image, edge.min(width.max(height))));
                    }
                }
            }
            AssetSource::Blender(file) => {
                if let Ok(image) = decode_blender(file).image {
                    let (width, height) = image.dimensions();
                    if width > 0 && height > 0 {
                        return Some(downscale_rgba(&image, edge.min(width.max(height))));
                    }
                }
            }
            AssetSource::Image(bytes, format) => {
                if let Ok(image) = decode_still(path, bytes, format, edge, &cancel).image {
                    let (width, height) = image.dimensions();
                    if width > 0 && height > 0 {
                        return Some(downscale_rgba(&image, edge.min(width.max(height))));
                    }
                }
            }
        }
    }
    Some(rasterize_document_icon_rgba(edge, palette))
}

fn lerp_rgba(a: [u8; 4], b: [u8; 4], t: f32) -> [u8; 4] {
    let t = t.clamp(0.0, 1.0);
    [
        (a[0] as f32 * (1.0 - t) + b[0] as f32 * t).round() as u8,
        (a[1] as f32 * (1.0 - t) + b[1] as f32 * t).round() as u8,
        (a[2] as f32 * (1.0 - t) + b[2] as f32 * t).round() as u8,
        255,
    ]
}

fn rasterize_folder_icon_rgba(max_edge: u32, palette: &DragPreviewPalette) -> (u32, u32, Vec<u8>) {
    let width = max_edge.clamp(24, 256);
    let height = ((width as f32 * 0.80).round() as u32).clamp(20, width);
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    let w = width as f32;
    let h = height as f32;

    let tab_right = w * 0.44;
    let tab_bottom = h * 0.24;
    let body_top = h * 0.18;
    let flap_top = h * 0.30;
    let radius = (w * 0.08).max(2.0);

    let back_fill = lerp_rgba(palette.paper, palette.text_muted, 0.28);
    let front_top = lerp_rgba(palette.raised, palette.text_normal, 0.14);
    let front_bot = palette.raised;
    let border = palette.frame;
    let highlight = lerp_rgba(palette.raised, palette.text_normal, 0.26);

    let in_rounded_rect = |px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32| -> bool {
        if px < x0 || px > x1 || py < y0 || py > y1 {
            return false;
        }
        let cx = px.clamp(x0 + r, x1 - r);
        let cy = py.clamp(y0 + r, y1 - r);
        let dx = px - cx;
        let dy = py - cy;
        dx * dx + dy * dy <= r * r
    };

    for y in 0..height {
        for x in 0..width {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let in_tab = in_rounded_rect(px, py, 1.0, 1.0, tab_right, tab_bottom + radius, radius);
            let in_back = in_rounded_rect(px, py, 1.0, body_top, w - 1.0, h - 1.0, radius);
            let in_front = in_rounded_rect(px, py, 1.0, flap_top, w - 1.0, h - 1.0, radius);
            if !(in_tab || in_back || in_front) {
                continue;
            }
            let inner_tab = in_rounded_rect(
                px,
                py,
                2.2,
                2.2,
                tab_right - 1.2,
                tab_bottom + radius,
                (radius - 1.0).max(1.0),
            );
            let inner_back = in_rounded_rect(
                px,
                py,
                2.2,
                body_top + 1.2,
                w - 2.2,
                h - 2.2,
                (radius - 1.0).max(1.0),
            );
            let color = if !(inner_tab || inner_back) {
                border
            } else if in_front {
                if (py - flap_top).abs() < 1.3 {
                    highlight
                } else {
                    let t = ((py - flap_top) / (h - flap_top).max(1.0)).clamp(0.0, 1.0);
                    lerp_rgba(front_top, front_bot, t)
                }
            } else {
                back_fill
            };
            let off = ((y * width + x) as usize) * 4;
            rgba[off..off + 4].copy_from_slice(&color);
        }
    }
    (width, height, rgba)
}

fn rasterize_document_icon_rgba(
    max_edge: u32,
    palette: &DragPreviewPalette,
) -> (u32, u32, Vec<u8>) {
    let height = max_edge.clamp(24, 256);
    let width = ((height as f32 * 0.76).round() as u32).clamp(18, height);
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    let fold = (width / 4).max(6);
    let paper = palette.paper;
    let fold_fill = palette.raised;
    let border = palette.border;
    let line_ink = palette.text_muted;

    for y in 0..height {
        for x in 0..width {
            let from_right = width - 1 - x;
            // Cut off top-right diagonal outside folded dog-ear.
            if y < fold && from_right < fold && x + y > width - 1 {
                continue;
            }
            let is_border = x == 0
                || y == 0
                || x + 1 == width
                || y + 1 == height
                || (y < fold
                    && from_right < fold
                    && (x + y == width - 1 || x + y + 1 == width - 1))
                || (y == fold && x >= width - fold)
                || (x == width - fold && y <= fold);
            let is_fold = y < fold && x >= width - fold && x + y < width;
            let color = if is_border {
                border
            } else if is_fold {
                fold_fill
            } else {
                paper
            };
            let off = ((y * width + x) as usize) * 4;
            rgba[off..off + 4].copy_from_slice(&color);
        }
    }

    // Subtle placeholder document lines inside the sheet.
    let left = (width / 6).max(4);
    let right = width.saturating_sub(left);
    for row in 0..4u32 {
        let y = fold + 8 + row * ((height.saturating_sub(fold + 14)) / 4).max(4);
        if y + 2 >= height {
            break;
        }
        let row_right = if row == 3 {
            left + (right.saturating_sub(left)) * 2 / 3
        } else {
            right
        };
        for x in left..row_right {
            let off = ((y * width + x) as usize) * 4;
            rgba[off..off + 4].copy_from_slice(&line_ink);
        }
    }

    (width, height, rgba)
}

pub(crate) fn decode_detail(
    path: &Path,
    format: Format,
    cancel: &Cancel,
) -> Result<DetailPreview, ThumbError> {
    let source = read_asset_source(path, Some(format), cancel)?.0;
    let mut error = None;
    if let AssetSource::Image(bytes, format) = &source {
        match Animation::prepare(bytes, *format, 768, cancel) {
            Ok(Some(animation)) => return Ok(DetailPreview::Streaming(animation)),
            Ok(None) => {}
            Err(ThumbError::Cancelled) => return Err(ThumbError::Cancelled),
            Err(ThumbError::Failed(s)) => error = Some(s),
            Err(_) => error = Some("Unsupported animation".into()),
        }
    }
    Ok(DetailPreview::Still(
        Box::new(poster(path, source, cancel)?),
        error,
    ))
}

fn poster(path: &Path, source: AssetSource, cancel: &Cancel) -> Result<Image, ThumbError> {
    let preview = match source {
        AssetSource::Media(file, format) => {
            decode_media(file, format, desktop_documents::VIEWER_EDGE, cancel)
        }
        AssetSource::Blender(file) => decode_blender(file),
        AssetSource::Image(bytes, format) => {
            decode_still(path, bytes, format, desktop_documents::VIEWER_EDGE, cancel)
        }
        AssetSource::Text => return Err(ThumbError::Unsupported),
    };
    if cancel.is_cancelled() {
        return Err(ThumbError::Cancelled);
    }
    preview.image.map_err(|error| {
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
    })
}

fn decode_image(
    bytes: &[u8],
    format: craft::image_codecs::Format,
    edge: u32,
    cancel: &Cancel,
) -> Result<Image, ThumbError> {
    if matches!(
        format,
        craft::image_codecs::Format::Avif | craft::image_codecs::Format::Heif
    ) && let Ok(decoded) = assetcraft_hwvideo::still_image::decode_avif_or_heif(bytes)
        && decoded.backend.is_hardware()
        && decoded.mirror.is_none()
        && let Ok(image) =
            desktop_video::poster(&decoded.frame, decoded.rotation, edge.clamp(1, 4096))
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
    orientation: u16,
    pub(crate) image: Option<ColorImage>,
    texture: Option<TextureHandle>,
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
    frame_index: usize,
    last_advance: Instant,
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
            frame_index: 0,
            last_advance: Instant::now(),
        }
    }

    fn clear_playback(&mut self) {
        self.active_path = None;
        self.pending_key = None;
        self.frames.clear();
        self.frame_index = 0;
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
            Some(self.frames[self.frame_index].delay)
        } else {
            Some(current_delay.saturating_sub(elapsed))
        }
    }
}

#[derive(Default)]
struct ResizeDebounceState {
    last_viewport_size: Option<craft::egui::Vec2>,
    hold_until: Option<Instant>,
}

impl ResizeDebounceState {
    fn update(
        &mut self,
        viewport_size: craft::egui::Vec2,
        now: Instant,
    ) -> (bool, Option<Duration>) {
        let changed = self.last_viewport_size.is_some_and(|prev| {
            (prev.x - viewport_size.x).abs() > RESIZE_EPSILON_PT
                || (prev.y - viewport_size.y).abs() > RESIZE_EPSILON_PT
        });
        self.last_viewport_size = Some(viewport_size);
        if changed {
            let wait = Duration::from_millis(RESIZE_DEBOUNCE_MS);
            self.hold_until = Some(now + wait);
            return (true, Some(wait));
        }
        if let Some(until) = self.hold_until {
            if now < until {
                return (true, Some(until.saturating_duration_since(now)));
            }
            self.hold_until = None;
        }
        (false, None)
    }
}

fn power_of_two_thumb_side(raw_side: u32) -> u32 {
    raw_side
        .clamp(MIN_THUMB_BUCKET, MAX_THUMB_BUCKET)
        .next_power_of_two()
}

pub struct Previews {
    decoder: Arc<ImageDecoder>,
    files: FileThumbSource,
    textures: Thumbnails<FileThumbKey>,
    associated_icons: AssociatedIcons,
    hover: Mutex<HoverPreviewState>,
    hover_jobs: JobQueue<u64, HoverDecodeResult>,
    resize: Mutex<ResizeDebounceState>,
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
            resize: Mutex::new(ResizeDebounceState::default()),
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

    pub fn begin_frame(&self, ctx: &Context) {
        self.associated_icons.receive(ctx);
        self.update_resize_hold(ctx);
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
                hover.frames = job.result.frames;
                hover.frame_index = 0;
                hover.last_advance = Instant::now();
                hover.failed_path = None;
            } else {
                hover.failed_path = Some(job.result.path);
                hover.clear_playback();
            }
        }
    }

    fn update_resize_hold(&self, ctx: &Context) {
        let viewport_size = ctx.content_rect().size();
        if !(viewport_size.x.is_finite()
            && viewport_size.y.is_finite()
            && viewport_size.x > 0.0
            && viewport_size.y > 0.0)
        {
            return;
        }
        let Ok(mut resize) = self.resize.lock() else {
            return;
        };
        let (hold, repaint_after) = resize.update(viewport_size, Instant::now());
        self.textures.hold(hold);
        if let Some(wait) = repaint_after {
            ctx.request_repaint_after(wait);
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
            drag_thumb: None,
            unsupported: false,
            animated: None,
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
        let stat_changed = original.stat != stat;
        let managed_changed = original.managed != managed;
        if stat_changed
            || original.format != format
            || managed_changed
            || (name_changed && format == Some(Format::Text))
        {
            let evict_old = (stat_changed || managed_changed)
                .then(|| original.managed.clone())
                .flatten();
            let evict_new = stat_changed.then(|| managed.clone()).flatten();
            *original = Original {
                catalog_row: original.catalog_row,
                display_name: original.display_name.take(),
                stat,
                format,
                managed,
                dimensions: None,
                properties: Vec::new(),
                text_page: None,
                drag_thumb: None,
                unsupported: false,
                animated: None,
            };
            drop(originals);
            if (evict_old.is_some() || evict_new.is_some())
                && let Ok(mut bundles) = self.decoder.bundles.lock()
            {
                bundles.retain(|(key, _)| {
                    evict_old.as_ref() != Some(key) && evict_new.as_ref() != Some(key)
                });
            }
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
        if let Ok(mut resize) = self.resize.lock() {
            resize.hold_until = None;
        }
        self.textures.hold(false);
    }

    /// Return a drag preview RGBA8 buffer for `path` without ever blocking the UI thread on
    /// heavy codecs (e.g. video/VA-API/4K images): reuses the already-decoded thumbnail or
    /// `TextPage` cached in memory by the background thumbnail worker, and renders folders
    /// and documents directly.
    pub(crate) fn cached_drag_icon_rgba(
        &self,
        path: &Path,
        max_edge: u32,
        palette: &DragPreviewPalette,
    ) -> (u32, u32, Vec<u8>) {
        let edge = max_edge.clamp(24, 256);
        if path.is_dir() {
            return rasterize_folder_icon_rgba(edge, palette);
        }
        if let Ok(originals) = self.decoder.originals.lock()
            && let Some(original) = originals.get(path)
        {
            if let Some(thumb) = &original.drag_thumb {
                return (thumb.0, thumb.1, thumb.2.clone());
            }
            if let Some(page) = &original.text_page {
                return page.rasterize_rgba(edge, palette.paper, palette.border, &palette.syntax);
            }
        }
        rasterize_document_icon_rgba(edge, palette)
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
        if surface == PreviewSurface::Grid && self.paint_hover_if_active(cx, rect, path) {
            return true;
        }
        if self.is_unsupported(path) {
            self.paint_fallback_icon(cx, rect, path, self.is_text(path));
            return true;
        }
        if self.is_text(path) {
            self.state(cx, rect, path, surface);
            self.paint_fallback_icon(cx, rect, path, true);
            return true;
        }
        let state = self.state(cx, rect, path, surface);
        if matches!(state, TextureState::Failed { .. } | TextureState::Empty) {
            self.paint_fallback_icon(cx, rect, path, false);
            return true;
        }
        let tint = self.preview_tint(cx, path);
        self.textures.paint(
            cx,
            rect,
            &state,
            &ThumbPaint::default()
                .fit(ThumbFit::Contain)
                .checker(false)
                .tint(DataColor::new(tint)),
        )
    }

    fn associated_icon(&self, path: &Path) -> (Option<Arc<str>>, Option<TextureHandle>) {
        let name = self
            .decoder
            .originals
            .lock()
            .ok()
            .and_then(|originals| originals.get(path)?.display_name.clone());
        let path_name = name.as_deref().map_or(path, Path::new);
        let icon = self.associated_icons.get(path, path_name);
        (name, icon)
    }

    fn paint_fallback_icon(&self, cx: &ContentPainterCx<'_>, rect: Rect, path: &Path, text: bool) {
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let (name, icon) = self.associated_icon(path);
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

    fn preview_tint(&self, cx: &ContentPainterCx<'_>, path: &Path) -> Color32 {
        let format = self
            .decoder
            .originals
            .lock()
            .ok()
            .and_then(|originals| originals.get(path)?.format);
        let tokens = &cx.style_cx().tokens;
        let is_font = format.map_or_else(
            || {
                path.extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| {
                        matches!(
                            ext.to_ascii_lowercase().as_str(),
                            "ttf" | "otf" | "ttc" | "woff" | "woff2"
                        )
                    })
            },
            Format::is_font,
        );
        if is_font {
            return Color32::from(Srgba::from(tokens.color.text.normal));
        }
        let is_audio = format.map_or_else(
            || {
                path.extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| {
                        matches!(
                            ext.to_ascii_lowercase().as_str(),
                            "wav"
                                | "aiff"
                                | "aif"
                                | "flac"
                                | "mp3"
                                | "m4a"
                                | "ogg"
                                | "oga"
                                | "opus"
                                | "aac"
                                | "wma"
                        )
                    })
            },
            Format::is_audio,
        );
        if is_audio {
            return Color32::from(Srgba::from(tokens.color.accent.strong));
        }
        Color32::WHITE
    }

    fn is_unsupported(&self, path: &Path) -> bool {
        self.decoder
            .originals
            .lock()
            .ok()
            .and_then(|originals| originals.get(path).map(|original| original.unsupported))
            .unwrap_or(false)
    }

    fn paint_hover_if_active(&self, cx: &ContentPainterCx<'_>, rect: Rect, path: &Path) -> bool {
        let ctx = cx.painter.ctx();
        if craft::ui::runtime::measure::active(ctx) {
            return false;
        }
        let Some(pointer) = ctx.pointer_hover_pos() else {
            return false;
        };
        if !rect.contains(pointer) || !cx.painter.clip_rect().contains(pointer) {
            return false;
        }
        let (known_format, known_animated) = self
            .decoder
            .originals
            .lock()
            .ok()
            .and_then(|originals| originals.get(path).map(|o| (o.format, o.animated)))
            .unwrap_or((None, None));
        if known_animated == Some(false) || !is_hover_preview_candidate(path, known_format) {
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
        let frame = &mut hover.frames[index];
        if frame.texture.is_none()
            && let Some(pixels) = frame.image.take()
        {
            frame.texture = Some(ctx.load_texture(
                format!("assetcraft-hover-preview-{index}"),
                pixels,
                TextureOptions::LINEAR,
            ));
        }
        let Some(texture) = &frame.texture else {
            return false;
        };
        let orientation = frame.orientation;
        let mut aspect = texture.size_vec2();
        if (5..=8).contains(&orientation) {
            aspect = vec2(aspect.y, aspect.x)
        }
        if aspect.x <= 0. || aspect.y <= 0. {
            return false;
        }
        let target = fit_rect(rect, aspect);
        cx.painter.add(crate::desktop_animation_presentation::quad(
            texture,
            [
                target.left_top(),
                target.right_top(),
                target.right_bottom(),
                target.left_bottom(),
            ],
            orientation,
        ));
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
                (!self.is_text(path) && !self.is_unsupported(path))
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
                let tint = path.map_or(Color32::WHITE, |path| self.preview_tint(cx, path));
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
                    tint,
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
        _surface: PreviewSurface,
    ) -> TextureState {
        let ctx = cx.painter.ctx();
        let mut request =
            ThumbRequest::for_cell(rect.width().max(rect.height()), ctx.pixels_per_point());
        request.side = power_of_two_thumb_side(request.side);
        // Key by the power-of-2 bucket so Grid, Inspector, and Drag share a single cached thumbnail
        // whenever they snap to the same resolution, while distinct buckets never evict each other.
        let key = FileThumbKey {
            path: path.to_path_buf(),
            variant: u64::from(request.side.trailing_zeros()),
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
            | "json"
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
    let converted;
    let (data, channels) = match (image.layout(), image.as_u8()) {
        (ChannelLayout::Rgb, Some(data)) => (data, 3),
        (ChannelLayout::Rgba, Some(data)) => (data, 4),
        _ => {
            converted = image.to_rgba8();
            (converted.as_slice(), 4)
        }
    };
    let edge = HOVER_MAX_EDGE.min(width.max(height));
    let color_image = thumb_image(size, edge, |x, y| {
        let start = (y as usize * width as usize + x as usize) * channels;
        [
            data[start],
            data[start + 1],
            data[start + 2],
            if channels == 4 { data[start + 3] } else { 255 },
        ]
    });
    let bytes = color_image.size[0]
        .checked_mul(color_image.size[1])?
        .checked_mul(4)?;
    Some(HoverFrame {
        orientation: 1,
        image: Some(color_image),
        texture: None,
        delay: clamp_hover_delay(delay_ms),
        bytes,
    })
}

fn webp_bytes_is_animated(bytes: &[u8]) -> bool {
    bytes.get(12..16) == Some(b"VP8X") && bytes.get(20).is_some_and(|v| v & 2 != 0)
}

fn png_bytes_is_animated(bytes: &[u8]) -> bool {
    if bytes.get(..8) != Some(b"\x89PNG\r\n\x1a\n") {
        return false;
    }
    let mut offset = 8usize;
    for _ in 0..16_384 {
        let Some(header) = bytes.get(offset..offset.saturating_add(8)) else {
            return false;
        };
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        match &header[4..8] {
            b"acTL" => return true,
            b"IDAT" | b"IEND" => return false,
            _ => {}
        }
        let Some(next) = offset.checked_add(12).and_then(|o| o.checked_add(len)) else {
            return false;
        };
        offset = next;
    }
    false
}

fn probe_png_animated_file(
    file: &mut File,
    head: &[u8],
    file_len: u64,
    cancel: &Cancel,
) -> Result<bool, ThumbError> {
    if head.get(..8) != Some(b"\x89PNG\r\n\x1a\n") {
        return Ok(false);
    }
    let mut offset: u64 = 8;
    let mut header = [0u8; 8];
    for _ in 0..16_384 {
        if cancel.is_cancelled() {
            return Err(ThumbError::Cancelled);
        }
        if offset.checked_add(8).is_none_or(|end| end > file_len) {
            return Ok(false);
        }
        if let Some(slice) = usize::try_from(offset)
            .ok()
            .and_then(|start| head.get(start..start.checked_add(8)?))
        {
            header.copy_from_slice(slice);
        } else if file.seek(SeekFrom::Start(offset)).is_err()
            || file.read_exact(&mut header).is_err()
        {
            return Ok(false);
        }
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        match &header[4..8] {
            b"acTL" => return Ok(true),
            b"IDAT" | b"IEND" => return Ok(false),
            _ => {}
        }
        let Some(next) = offset.checked_add(12 + u64::from(len)) else {
            return Ok(false);
        };
        offset = next;
    }
    Ok(false)
}

fn record_original_animated(decoder: &ImageDecoder, path: &Path, stat: FileStat, animated: bool) {
    if let Ok(mut originals) = decoder.originals.lock()
        && let Some(original) = originals.get_mut(path)
        && (original.stat.is_none() || original.stat == Some(stat))
    {
        original.stat = Some(stat);
        original.animated = Some(animated);
    }
}

fn decode_hover_video(
    source_path: &Path,
    format: Format,
    cancel: &Cancel,
) -> Result<Vec<HoverFrame>, ThumbError> {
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

fn collect_bounded_animation(
    animation: Animation,
    cancel: &Cancel,
) -> Result<Vec<HoverFrame>, ThumbError> {
    let timeline = &animation.timeline;
    let indices = sample_frame_indices(timeline.timestamps_ns.len(), HOVER_MAX_FRAMES);
    let mut stream = animation.stream()?;
    let mut frames = Vec::with_capacity(indices.len());
    let mut total = 0;
    for (i, &idx) in indices.iter().enumerate() {
        let image = stream.read(idx, cancel)?;
        let end = indices
            .get(i + 1)
            .map_or(timeline.duration_ns, |&j| timeline.timestamps_ns[j]);
        let delay =
            ((end - timeline.timestamps_ns[idx]) / 1_000_000).min(i64::from(u32::MAX)) as u32;
        if let Some(mut frame) = downscale_hover_frame(&image, delay) {
            if total + frame.bytes > HOVER_MAX_MEMORY_BYTES {
                break;
            }
            total += frame.bytes;
            frame.orientation = timeline.orientation;
            frames.push(frame);
        }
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
    let (format, managed, known_animated) = decoder
        .originals
        .lock()
        .ok()
        .and_then(|originals| {
            originals
                .get(path)
                .map(|original| (original.format, original.managed.clone(), original.animated))
        })
        .unwrap_or((None, None, None));
    if known_animated == Some(false) {
        return Ok(Vec::new());
    }
    let working = managed
        .map(|preview| decoder.materialized_bundle(preview, cancel))
        .transpose()?;
    let source_path = working.as_ref().map_or(path, |entry| entry.1.as_path());
    if let Some(video_format) = format.filter(|format| format.is_video()) {
        return decode_hover_video(source_path, video_format, cancel);
    }
    let file_error = |error: std::io::Error| {
        if error.kind() == ErrorKind::NotFound {
            ThumbError::Missing
        } else {
            ThumbError::Failed(error.to_string())
        }
    };
    let mut file = local_file::open_read(source_path).map_err(file_error)?;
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
    let quick_format = format.or_else(|| Format::detect(source_path, &head));
    if let Some(video_format) = quick_format.filter(|format| format.is_video()) {
        drop(file);
        return decode_hover_video(source_path, video_format, cancel);
    }
    if quick_format == Some(Format::WebP) && !webp_bytes_is_animated(&head) {
        record_original_animated(decoder, path, stat, false);
        return Ok(Vec::new());
    }
    if quick_format == Some(Format::Png) {
        if !probe_png_animated_file(&mut file, &head, metadata.len(), cancel)? {
            record_original_animated(decoder, path, stat, false);
            return Ok(Vec::new());
        }
        file.seek(SeekFrom::Start(head.len() as u64))
            .map_err(file_error)?;
    }
    if let Some(detected) = quick_format
        && !matches!(
            detected,
            Format::Gif | Format::WebP | Format::Png | Format::Lottie | Format::DotLottie
        )
        && !(detected == Format::Text
            && format.is_none()
            && source_path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json")))
    {
        return Ok(Vec::new());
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
    let Some(final_format) = format.or_else(|| Format::detect(source_path, &head)) else {
        return Ok(Vec::new());
    };
    if !matches!(
        final_format,
        Format::Gif | Format::WebP | Format::Png | Format::Lottie | Format::DotLottie
    ) {
        return Ok(Vec::new());
    }
    match Animation::prepare(&head, final_format, HOVER_MAX_EDGE, cancel)? {
        Some(animation) => {
            record_original_animated(decoder, path, stat, true);
            collect_bounded_animation(animation, cancel)
        }
        None => {
            record_original_animated(decoder, path, stat, false);
            Ok(Vec::new())
        }
    }
}

#[test]
fn hover_preview_bounds_and_pointer_leave_reset_state() {
    assert!(is_hover_preview_candidate(Path::new("clip.mp4"), None));
    assert!(is_hover_preview_candidate(Path::new("loop.GIF"), None));
    assert!(is_hover_preview_candidate(Path::new("motion.json"), None));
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
        orientation: 1,
        image: Some(ColorImage::new([4, 4], vec![Color32::WHITE; 16])),
        texture: None,
        delay: Duration::from_millis(100),
        bytes: 64,
    };
    state.active_path = Some(PathBuf::from("anim.gif"));
    state.frames = vec![make_frame(), make_frame()];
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
            drag_thumb: None,
            unsupported: false,
            animated: None,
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

#[test]
fn thumbnail_requests_snap_to_power_of_two_buckets() {
    assert_eq!(power_of_two_thumb_side(0), 64);
    assert_eq!(power_of_two_thumb_side(16), 64);
    assert_eq!(power_of_two_thumb_side(64), 64);
    assert_eq!(power_of_two_thumb_side(65), 128);
    assert_eq!(power_of_two_thumb_side(128), 128);
    assert_eq!(power_of_two_thumb_side(144), 256);
    assert_eq!(power_of_two_thumb_side(256), 256);
    assert_eq!(power_of_two_thumb_side(272), 512);
    assert_eq!(power_of_two_thumb_side(1024), 512);
    assert_eq!(power_of_two_thumb_side(u32::MAX), 512);
}

#[test]
fn resize_debounce_holds_only_after_viewport_changes_until_quiet() {
    let mut state = ResizeDebounceState::default();
    let t0 = Instant::now();
    assert_eq!(state.update(vec2(1280.0, 800.0), t0), (false, None));
    assert_eq!(
        state.update(vec2(1280.0, 800.0), t0 + Duration::from_millis(16)),
        (false, None)
    );
    let (hold, wait) = state.update(vec2(1320.0, 800.0), t0 + Duration::from_millis(32));
    assert!(hold);
    assert_eq!(wait, Some(Duration::from_millis(RESIZE_DEBOUNCE_MS)));

    let (still_hold, remaining) =
        state.update(vec2(1320.0, 800.0), t0 + Duration::from_millis(100));
    assert!(still_hold);
    assert!(remaining.is_some_and(|d| d > Duration::ZERO));

    assert_eq!(
        state.update(
            vec2(1320.0, 800.0),
            t0 + Duration::from_millis(32 + RESIZE_DEBOUNCE_MS)
        ),
        (false, None)
    );
}

#[test]
fn animated_png_hover_reaches_last_and_16_bit_falls_back_to_poster() {
    let cancel = Cancel::new();
    let bytes = crate::desktop_apng::fixture(80, true, 8);
    let clip = Animation::prepare(&bytes, Format::Png, 256, &cancel)
        .unwrap()
        .unwrap();
    let frames = collect_bounded_animation(clip, &cancel).unwrap();
    assert_eq!(frames.len(), 24);
    assert_eq!(frames[23].image.as_ref().unwrap().pixels[0].r(), 79);
    assert!(frames.iter().map(|f| f.bytes).sum::<usize>() <= HOVER_MAX_MEMORY_BYTES);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("blob");
    std::fs::write(&path, crate::desktop_apng::fixture(3, true, 16)).unwrap();
    let DetailPreview::Still(image, Some(message)) =
        decode_detail(&path, Format::Png, &cancel).unwrap()
    else {
        panic!("expected a poster")
    };
    assert!(message.contains("16-bit"));
    assert_eq!(image.to_rgba8()[0], 99);
    assert_eq!(
        decode_poster(&path, Format::Png, &cancel)
            .unwrap()
            .to_rgba8()[0],
        99
    );
}

#[test]
fn downscale_rgba_handles_rgb_and_rgba_without_roundtrip() {
    let rgb = Image::from_u8(
        4,
        2,
        ChannelLayout::Rgb,
        vec![
            255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0, // row 0
            255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0, // row 1
        ],
    )
    .unwrap();
    let (w, h, rgba) = downscale_rgba(&rgb, 8);
    assert_eq!((w, h), (4, 2));
    assert_eq!(rgba.len(), 4 * 2 * 4);
    assert_eq!(&rgba[..4], &[255, 0, 0, 255]);

    let (w, h, rgba) = downscale_rgba(&rgb, 2);
    assert_eq!((w, h), (2, 1));
    assert_eq!(rgba.len(), 2 * 4);
    assert_eq!(&rgba[..4], &[128, 128, 0, 255]);

    let rgba_img = Image::from_u8(
        2,
        2,
        ChannelLayout::Rgba,
        vec![
            200, 100, 50, 255, 0, 0, 0, 0, // row 0
            0, 0, 0, 0, 0, 0, 0, 0, // row 1
        ],
    )
    .unwrap();
    let (w, h, out) = downscale_rgba(&rgba_img, 1);
    assert_eq!((w, h), (1, 1));
    // Alpha-weighted average preserves the non-transparent pixel color without black fringing.
    assert_eq!(&out, &[200, 100, 50, 64]);
}

#[test]
fn static_png_and_webp_hover_probe_records_non_animated_without_full_decode() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = Cancel::new();

    // Minimal valid static PNG (IHDR + IDAT + IEND, no acTL).
    let png_path = dir.path().join("static.png");
    let mut png_bytes = Vec::new();
    {
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(
                &mut std::io::Cursor::new(&mut png_bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
    }
    std::fs::write(&png_path, &png_bytes).unwrap();
    assert!(!png_bytes_is_animated(&png_bytes));
    assert!(png_bytes_is_animated(&crate::desktop_apng::fixture(
        2, false, 8
    )));

    let decoder = ImageDecoder::default();
    decoder.originals.lock().unwrap().insert(
        png_path.clone(),
        Original {
            catalog_row: false,
            display_name: None,
            stat: None,
            format: Some(Format::Png),
            managed: None,
            dimensions: None,
            properties: Vec::new(),
            text_page: None,
            drag_thumb: None,
            unsupported: false,
            animated: None,
        },
    );
    let frames = decode_hover_frames(&decoder, &png_path, &cancel).unwrap();
    assert!(frames.is_empty());
    assert_eq!(
        decoder
            .originals
            .lock()
            .unwrap()
            .get(&png_path)
            .unwrap()
            .animated,
        Some(false)
    );

    // Static WebP VP8X header with animation flag (bit 1) cleared vs set.
    let mut static_webp = vec![0u8; 32];
    static_webp[..4].copy_from_slice(b"RIFF");
    static_webp[8..16].copy_from_slice(b"WEBPVP8X");
    static_webp[20] = 0;
    assert!(!webp_bytes_is_animated(&static_webp));
    static_webp[20] = 2;
    assert!(webp_bytes_is_animated(&static_webp));
}

#[test]
fn original_metadata_and_unsupported_cache_when_stat_is_none() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = Cancel::new();

    // Binary file observed as Format::Text with stat: None should mark unsupported on TextPreview failure.
    let bin_path = dir.path().join("binary.txt");
    std::fs::write(&bin_path, [0u8, 1, 2, 3, 0, 255]).unwrap();
    let metadata = std::fs::metadata(&bin_path).unwrap();
    let stat = FileStat {
        len: metadata.len(),
        modified: metadata.modified().ok(),
    };
    let decoder = ImageDecoder::default();
    decoder.originals.lock().unwrap().insert(
        bin_path.clone(),
        Original {
            catalog_row: false,
            display_name: None,
            stat: None,
            format: Some(Format::Text),
            managed: None,
            dimensions: None,
            properties: Vec::new(),
            text_page: None,
            drag_thumb: None,
            unsupported: false,
            animated: None,
        },
    );
    let result = decoder.decode(
        &DecodeRequest {
            key: FileThumbKey {
                path: bin_path.clone(),
                variant: 6,
            },
            side: 64,
            len: stat.len,
            modified: stat.modified,
        },
        &cancel,
    );
    assert!(matches!(result, Err(ThumbError::Unsupported)));
    let originals = decoder.originals.lock().unwrap();
    let orig = originals.get(&bin_path).unwrap();
    assert_eq!(orig.stat, Some(stat));
    assert!(orig.unsupported);
    assert!(orig.text_page.is_none());
}
