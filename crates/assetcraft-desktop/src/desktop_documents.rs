use assetcraft::Format;
use craft::behavior::{
    PixelSize,
    kurbo::{Affine, BezPath, PathEl, Shape},
};
use craft::browse::thumbs::ThumbError;
use craft::font_catalog::{FontOutline, sfnt};
use craft::host::queue::Cancel;
use craft::image_codecs::{self, ChannelLayout, DecodeOptions, Image, Limits};
use craft::svg::tree::{self, draw::tiny_skia, usvg};
use std::{
    io::{Cursor, Read},
    sync::{Arc, OnceLock},
};

#[path = "desktop_font_woff.rs"]
pub(crate) mod woff;

pub const VIEWER_EDGE: u32 = 2048;
pub const PDF_ZOOM_MIN: f32 = 0.25;
pub const PDF_ZOOM_MAX: f32 = 4.0;
pub const PDF_MAX_RENDER_EDGE: u32 = 4096;
pub const PDF_MAX_RENDER_PIXELS: u64 = 16_000_000;
pub const PDF_PAGE_CACHE_CAPACITY: usize = 6;
const PDF_MAX_PAGE_TEXT_BYTES: usize = 512 << 10;
const PDF_ZOOM_STEPS: &[f32] = &[
    0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0,
];
const PREVIEW_BYTES: usize = 512 << 20;
const RENDER_BUDGET: u64 = 256 << 20;

pub struct StillPreview {
    pub image: Result<Image, ThumbError>,
    pub dimensions: Option<PixelSize>,
    pub properties: Vec<(&'static str, String)>,
}

impl StillPreview {
    pub fn new(image: Result<Image, ThumbError>) -> Self {
        Self {
            image,
            dimensions: None,
            properties: Vec::new(),
        }
    }

    pub(crate) fn property(&mut self, name: &'static str, value: impl Into<String>) {
        self.properties.push((name, value.into()));
    }
}

pub fn render(
    format: Format,
    bytes: Vec<u8>,
    limits: Limits,
    edge: u32,
    cancel: &Cancel,
) -> StillPreview {
    match format {
        Format::Svg | Format::Svgz => svg(&bytes, edge, cancel).unwrap_or_else(failed_preview),
        Format::Pdf => pdf(bytes, edge, cancel).unwrap_or_else(failed_preview),
        Format::Eps => eps(&bytes, limits).unwrap_or_else(failed_preview),
        Format::Raw => raw(&bytes, limits, edge),
        Format::Ttf | Format::Otf | Format::Ttc => font(&bytes),
        Format::Woff | Format::Woff2 => match woff::decode(&bytes) {
            Some(sfnt) => font(&sfnt),
            None => failed_preview(failed("Invalid or unsupported web font")),
        },
        Format::Psd | Format::Psb => psd(bytes, limits, edge).unwrap_or_else(failed_preview),
        Format::Ora | Format::Kra | Format::Pcraft | Format::DesignCraft | Format::VectorCraft => {
            StillPreview::new(saved_image(format, &bytes, limits))
        }
        Format::Xcf
        | Format::Gpl
        | Format::MaterialX
        | Format::Sketch
        | Format::Lottie
        | Format::DotLottie
        | Format::Aep
        | Format::Aepx
        | Format::Ktx
        | Format::Ktx2
        | Format::Basis => crate::desktop_extra::render(format, &bytes, limits, edge, cancel),
        _ => StillPreview::new(Err(ThumbError::Unsupported)),
    }
}

pub(crate) fn failed(error: impl std::fmt::Display) -> ThumbError {
    ThumbError::Failed(error.to_string())
}

fn failed_preview(error: ThumbError) -> StillPreview {
    StillPreview::new(Err(error))
}

pub(crate) fn embedded(bytes: &[u8], limits: Limits) -> Result<Image, ThumbError> {
    image_codecs::decode_with(
        bytes,
        &DecodeOptions {
            limits,
            ..Default::default()
        },
    )
    .map_err(failed)
}

pub(crate) fn rgba(width: u32, height: u32, data: Vec<u8>) -> Result<Image, ThumbError> {
    Image::from_u8(width, height, ChannelLayout::Rgba, data).map_err(failed)
}

pub(crate) fn cineon_8bit(
    bytes: &[u8],
    limits: Limits,
) -> Option<Result<Image, image_codecs::CodecError>> {
    let word = |offset| {
        Some(u32::from_be_bytes(
            bytes.get(offset..offset + 4)?.try_into().ok()?,
        ))
    };
    if word(0)? != 0x802a_5fd7 || bytes.get(198) != Some(&8) {
        return None;
    }
    let &[interleave, packing, sign, sense] = bytes.get(680..684)? else {
        return None;
    };
    if interleave != 0 || sign != 0 || sense != 0 {
        return None;
    }
    let channels = *bytes.get(193)?;
    let layout = match channels {
        1 => ChannelLayout::Gray,
        3 => ChannelLayout::Rgb,
        _ => return None,
    };
    let (width, height) = (word(200)?, word(204)?);
    for channel in 1..usize::from(channels) {
        let relative = channel * 28;
        if *bytes.get(198 + relative)? != 8
            || word(200 + relative)? != width
            || word(204 + relative)? != height
        {
            return None;
        }
    }
    if width == 0 || height == 0 {
        return None;
    }
    if let Err(error) = limits.check(width, height, layout, image_codecs::SampleType::U8) {
        return Some(Err(error));
    }
    let offset = word(4)? as usize;
    if offset < 692 {
        return None;
    }
    let row = (width as usize).checked_mul(usize::from(channels))?;
    let stride = row.checked_add(word(684)? as usize)?;
    if stride == 0 {
        return None;
    }
    let data_end = offset.checked_add(stride.checked_mul(height as usize)?)?;
    // Some 8-bit writers retain packing 5 in the header but write tight RGB payloads.
    let tail = word(688)? as usize;
    let packed_bytes =
        matches!(packing, 0..=2) || packing == 5 && data_end.checked_add(tail)? == bytes.len();
    if !packed_bytes {
        return None;
    }
    let data = bytes.get(offset..data_end)?;
    let pixels = data
        .chunks_exact(stride)
        .flat_map(|line| line[..row].iter().copied())
        .collect();
    let orientation = *[1, 2, 4, 3, 5, 6, 8, 7].get(usize::from(bytes[192]))?;
    Some(
        Image::from_u8(width, height, layout, pixels).and_then(|image| image.oriented(orientation)),
    )
}

pub(crate) fn straight_rgba(
    width: u32,
    height: u32,
    mut data: Vec<u8>,
) -> Result<Image, ThumbError> {
    for pixel in data.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if (1..255).contains(&alpha) {
            for color in &mut pixel[..3] {
                *color = ((u32::from(*color) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    rgba(width, height, data)
}

fn svg(bytes: &[u8], edge: u32, cancel: &Cancel) -> Result<StillPreview, ThumbError> {
    static SYSTEM_FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    let limits = tree::Limits {
        bytes: 64 << 20,
        depth: 64,
        tree_depth: 64,
        allow_dtd: false,
        xml_nodes: 500_000,
        embedded_bytes: 32 << 20,
        embedded_raster_pixels: 32_000_000,
        ..Default::default()
    };
    let source = craft::svg::svgz::text(bytes, limits.bytes).map_err(failed)?;
    let checked = tree::preflight(&source, &limits).map_err(failed)?;
    let images = tree::ValidatedImageResolver::new(limits);
    let fonts = SYSTEM_FONTS.get_or_init(|| {
        let mut database = usvg::fontdb::Database::new();
        database.load_system_fonts();
        Arc::new(database)
    });
    let options = usvg::Options {
        fontdb: Arc::clone(fonts),
        ..Default::default()
    };
    let drawing = images.parse_preflight(checked, options).map_err(failed)?;
    if cancel.is_cancelled() {
        return Err(ThumbError::Cancelled);
    }
    let size = drawing.size();
    let max_dim = size.width().max(size.height());
    if !size.width().is_finite() || !size.height().is_finite() || max_dim <= 0.0 {
        return Err(ThumbError::Unsupported);
    }
    let scale = (edge as f32 / max_dim).min(2.0);
    let width = (size.width() * scale).ceil().max(1.0) as u32;
    let height = (size.height() * scale).ceil().max(1.0) as u32;
    let pixmap = tree::draw::render(
        &drawing,
        tiny_skia::Transform::from_scale(scale, scale),
        width,
        height,
        0,
        RENDER_BUDGET,
    )
    .map_err(|error| failed(format!("SVG render limit: {error:?}")))?;
    let mut preview = StillPreview::new(straight_rgba(width, height, pixmap.take()));
    preview.property(
        "Document size",
        format!("{:.2} × {:.2} px", size.width(), size.height()),
    );
    let usage = images.usage();
    if usage.invalid_raster_images
        + usage.raster_limit_images
        + usage.invalid_svg_images
        + usage.svg_limit_images
        > 0
    {
        preview.property("Preview", "Some embedded images were omitted");
    }
    Ok(preview)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PdfRotation {
    #[default]
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl PdfRotation {
    pub fn rotate_cw(self) -> Self {
        match self {
            Self::Deg0 => Self::Deg90,
            Self::Deg90 => Self::Deg180,
            Self::Deg180 => Self::Deg270,
            Self::Deg270 => Self::Deg0,
        }
    }

    pub fn rotate_ccw(self) -> Self {
        match self {
            Self::Deg0 => Self::Deg270,
            Self::Deg90 => Self::Deg0,
            Self::Deg180 => Self::Deg90,
            Self::Deg270 => Self::Deg180,
        }
    }

    pub fn degrees(self) -> u16 {
        match self {
            Self::Deg0 => 0,
            Self::Deg90 => 90,
            Self::Deg180 => 180,
            Self::Deg270 => 270,
        }
    }

    pub fn swaps_axes(self) -> bool {
        matches!(self, Self::Deg90 | Self::Deg270)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PdfZoomMode {
    FitWidth,
    FitPage,
    Custom(f32),
}

pub fn clamp_pdf_zoom(zoom: f32) -> f32 {
    if !zoom.is_finite() {
        return 1.0;
    }
    zoom.clamp(PDF_ZOOM_MIN, PDF_ZOOM_MAX)
}

pub fn pdf_zoom_step_in(current: f32) -> f32 {
    let current = clamp_pdf_zoom(current);
    PDF_ZOOM_STEPS
        .iter()
        .copied()
        .find(|&step| step > current + 0.005)
        .unwrap_or(PDF_ZOOM_MAX)
}

pub fn pdf_zoom_step_out(current: f32) -> f32 {
    let current = clamp_pdf_zoom(current);
    PDF_ZOOM_STEPS
        .iter()
        .rev()
        .copied()
        .find(|&step| step < current - 0.005)
        .unwrap_or(PDF_ZOOM_MIN)
}

pub fn effective_pdf_zoom(
    mode: PdfZoomMode,
    page_size_pt: (f32, f32),
    rotation: PdfRotation,
    viewport_size: (f32, f32),
) -> f32 {
    match mode {
        PdfZoomMode::Custom(zoom) => clamp_pdf_zoom(zoom),
        PdfZoomMode::FitWidth | PdfZoomMode::FitPage => {
            let (pw, ph) = if rotation.swaps_axes() {
                (page_size_pt.1, page_size_pt.0)
            } else {
                page_size_pt
            };
            let (vw, vh) = viewport_size;
            if !pw.is_finite()
                || !ph.is_finite()
                || !vw.is_finite()
                || !vh.is_finite()
                || pw <= 0.0
                || ph <= 0.0
                || vw <= 0.0
                || vh <= 0.0
            {
                return 1.0;
            }
            let fit_w = vw / pw;
            let raw = match mode {
                PdfZoomMode::FitWidth => fit_w,
                PdfZoomMode::FitPage => fit_w.min(vh / ph),
                PdfZoomMode::Custom(zoom) => zoom,
            };
            clamp_pdf_zoom(raw)
        }
    }
}

pub fn bounded_pdf_render_scale(
    page_width_pt: f32,
    page_height_pt: f32,
    desired_scale: f32,
) -> Option<(f32, u32, u32)> {
    if !page_width_pt.is_finite()
        || !page_height_pt.is_finite()
        || !desired_scale.is_finite()
        || page_width_pt <= 0.0
        || page_height_pt <= 0.0
        || desired_scale <= 0.0
    {
        return None;
    }
    let max_dim = page_width_pt.max(page_height_pt);
    let edge_cap = PDF_MAX_RENDER_EDGE as f32 / max_dim;
    let area_pt = f64::from(page_width_pt) * f64::from(page_height_pt);
    if !area_pt.is_finite() || area_pt <= 0.0 {
        return None;
    }
    let pixel_cap = (PDF_MAX_RENDER_PIXELS as f64 / area_pt).sqrt() as f32;
    let scale = desired_scale.min(edge_cap).min(pixel_cap);
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let width = (page_width_pt * scale)
        .round()
        .clamp(1.0, PDF_MAX_RENDER_EDGE as f32) as u32;
    let height = (page_height_pt * scale)
        .round()
        .clamp(1.0, PDF_MAX_RENDER_EDGE as f32) as u32;
    Some((scale, width, height))
}

pub fn rotate_rgba_image(image: Image, rotation: PdfRotation) -> Result<Image, ThumbError> {
    if rotation == PdfRotation::Deg0 {
        return Ok(image);
    }
    let (w, h) = image.dimensions();
    let w_usize = w as usize;
    let h_usize = h as usize;
    let src = image.to_rgba8();
    let pixel_count = w_usize
        .checked_mul(h_usize)
        .ok_or_else(|| failed("Rotated PDF image dimensions overflow"))?;
    let byte_len = pixel_count
        .checked_mul(4)
        .ok_or_else(|| failed("Rotated PDF image buffer size overflow"))?;
    if src.len() < byte_len {
        return Err(failed("Unexpected RGBA buffer size for PDF rotation"));
    }
    let mut dst = vec![0u8; byte_len];
    let (new_w, new_h) = match rotation {
        PdfRotation::Deg0 => (w, h),
        PdfRotation::Deg90 | PdfRotation::Deg270 => (h, w),
        PdfRotation::Deg180 => (w, h),
    };
    let new_w_usize = new_w as usize;
    for y in 0..h_usize {
        for x in 0..w_usize {
            let (dx, dy) = match rotation {
                PdfRotation::Deg0 => (x, y),
                PdfRotation::Deg90 => (h_usize - 1 - y, x),
                PdfRotation::Deg180 => (w_usize - 1 - x, h_usize - 1 - y),
                PdfRotation::Deg270 => (y, w_usize - 1 - x),
            };
            let src_idx = (y * w_usize + x) * 4;
            let dst_idx = (dy * new_w_usize + dx) * 4;
            dst[dst_idx..dst_idx + 4].copy_from_slice(&src[src_idx..src_idx + 4]);
        }
    }
    rgba(new_w, new_h, dst)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PdfRenderKey {
    pub page_index: usize,
    pub scale_percent: u16,
    pub rotation: PdfRotation,
}

pub struct PdfPageCache<T> {
    capacity: usize,
    entries: Vec<(PdfRenderKey, T)>,
}

impl<T> PdfPageCache<T> {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: Vec::new(),
        }
    }

    pub fn get(&mut self, key: &PdfRenderKey) -> Option<&T> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let last = self.entries.len() - 1;
        if pos != last {
            let item = self.entries.remove(pos);
            self.entries.push(item);
        }
        self.entries.last().map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, key: &PdfRenderKey) -> Option<&mut T> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let last = self.entries.len() - 1;
        if pos != last {
            let item = self.entries.remove(pos);
            self.entries.push(item);
        }
        self.entries.last_mut().map(|(_, v)| v)
    }

    pub fn get_any_for_page_mut(&mut self, page_index: usize) -> Option<(PdfRenderKey, &mut T)> {
        let pos = self
            .entries
            .iter()
            .rposition(|(k, _)| k.page_index == page_index)?;
        let (key, value) = &mut self.entries[pos];
        Some((*key, value))
    }

    pub fn insert(&mut self, key: PdfRenderKey, value: T) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
            self.entries.remove(pos);
        } else if self.entries.len() >= self.capacity {
            self.entries.remove(0);
        }
        self.entries.push((key, value));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfSearchMatch {
    pub page_index: usize,
}

pub struct RenderedPdfPage {
    pub image: Image,
    pub truncated: bool,
}

pub struct PdfDocument {
    pdf: craft::pdf::syntax::Pdf,
    page_sizes: Vec<(f32, f32)>,
}

fn pdf_open_options() -> craft::pdf::OpenOptions {
    craft::pdf::OpenOptions {
        max_input_bytes: PREVIEW_BYTES,
        decode_limits: craft::pdf::syntax::DecodeLimits::default()
            .with_max_decoded_stream(128 << 20)
            .with_max_decoded_image(256 << 20)
            .with_max_image_pixels(64_000_000),
    }
}

fn render_pdf_page_with_scale(
    page: &craft::pdf::syntax::page::Page<'_>,
    scale: f32,
    cancel: &Cancel,
) -> Result<(Image, bool), ThumbError> {
    use craft::pdf::{interpret::InterpreterSettings, raster};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    };

    let options = raster::Options {
        scale: [scale; 2],
        background: [255; 4],
        max_coverage: Some(32 << 20),
        ..Default::default()
    };
    let flag = Arc::new(AtomicBool::new(cancel.is_cancelled()));
    let settings = InterpreterSettings {
        preview: true,
        cancelled: Some(Arc::clone(&flag)),
        ..Default::default()
    };
    let rendered = std::thread::scope(|scope| {
        // Craft's queue exposes a cancellation query, while the PDF rasterizer reads an atomic flag.
        let (finished, monitor) = mpsc::channel::<()>();
        scope.spawn(move || {
            while !cancel.is_cancelled() {
                match monitor.recv_timeout(std::time::Duration::from_millis(10)) {
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    _ => return,
                }
            }
            flag.store(true, Ordering::Relaxed);
        });
        let result = raster::render(page, &raster::RenderCache::new(), &settings, &options);
        drop(finished);
        result
    });
    if cancel.is_cancelled() {
        return Err(ThumbError::Cancelled);
    }
    let rendered = rendered.map_err(failed)?;
    let truncated =
        rendered.diagnostics.content_truncated || rendered.diagnostics.image_decode_failed;
    let image = straight_rgba(rendered.width, rendered.height, rendered.bytes().to_vec())?;
    Ok((image, truncated))
}

impl PdfDocument {
    pub fn open_bytes(bytes: Vec<u8>, cancel: &Cancel) -> Result<Self, ThumbError> {
        let options = pdf_open_options();
        let flag = cancel.clone();
        let cancellation = craft::pdf::syntax::Cancellation::new(move || flag.is_cancelled());
        let pdf = craft::pdf::open_with_options_and_cancel(
            Arc::new(bytes),
            None,
            &options,
            &cancellation,
        )
        .map_err(|error| {
            if cancel.is_cancelled() {
                ThumbError::Cancelled
            } else {
                failed(error)
            }
        })?;
        let page_sizes = pdf
            .pages()
            .iter()
            .map(craft::pdf::syntax::page::Page::render_dimensions)
            .collect();
        Ok(Self { pdf, page_sizes })
    }

    pub fn open_path(path: &std::path::Path, cancel: &Cancel) -> Result<Self, ThumbError> {
        let mut file = assetcraft::local_file::open_read(path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ThumbError::Missing
            } else {
                failed(error)
            }
        })?;
        let mut bytes = Vec::new();
        file.by_ref()
            .take(PREVIEW_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(failed)?;
        if bytes.len() > PREVIEW_BYTES {
            return Err(failed("PDF document exceeds the preview size limit"));
        }
        if cancel.is_cancelled() {
            return Err(ThumbError::Cancelled);
        }
        Self::open_bytes(bytes, cancel)
    }

    pub fn page_count(&self) -> usize {
        self.page_sizes.len()
    }

    pub fn page_size(&self, page_index: usize) -> Option<(f32, f32)> {
        self.page_sizes.get(page_index).copied()
    }

    pub fn render_page(
        &self,
        page_index: usize,
        desired_scale: f32,
        rotation: PdfRotation,
        cancel: &Cancel,
    ) -> Result<RenderedPdfPage, ThumbError> {
        if cancel.is_cancelled() {
            return Err(ThumbError::Cancelled);
        }
        let page = self
            .pdf
            .pages()
            .get(page_index)
            .ok_or_else(|| failed("PDF page index out of range"))?;
        let (width, height) = page.render_dimensions();
        let (scale, _, _) = bounded_pdf_render_scale(width, height, desired_scale)
            .ok_or(ThumbError::Unsupported)?;
        let (image, truncated) = render_pdf_page_with_scale(page, scale, cancel)?;
        let image = rotate_rgba_image(image, rotation)?;
        Ok(RenderedPdfPage { image, truncated })
    }

    pub fn extract_page_text(
        &self,
        page_index: usize,
        cancel: &Cancel,
    ) -> Result<String, ThumbError> {
        if cancel.is_cancelled() {
            return Err(ThumbError::Cancelled);
        }
        let page = self
            .pdf
            .pages()
            .get(page_index)
            .ok_or_else(|| failed("PDF page index out of range"))?;
        let cache = craft::pdf::interpret::InterpreterCache::new();
        Ok(extract_single_pdf_page_text(
            page,
            &cache,
            PDF_MAX_PAGE_TEXT_BYTES,
        ))
    }

    pub fn search_text(
        &self,
        query: &str,
        cancel: &Cancel,
    ) -> Result<Vec<PdfSearchMatch>, ThumbError> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let cache = craft::pdf::interpret::InterpreterCache::new();
        let mut matches = Vec::new();
        for (page_index, page) in self.pdf.pages().iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(ThumbError::Cancelled);
            }
            let text = extract_single_pdf_page_text(page, &cache, PDF_MAX_PAGE_TEXT_BYTES);
            if text.is_empty() {
                continue;
            }
            let haystack = text.to_lowercase();
            let mut offset = 0usize;
            while let Some(found) = haystack[offset..].find(&needle) {
                let abs_offset = offset + found;
                matches.push(PdfSearchMatch { page_index });
                offset = abs_offset + needle.len();
            }
        }
        Ok(matches)
    }
}

struct PdfTextDevice {
    out: String,
    max_bytes: usize,
    last_baseline_y: Option<f64>,
    last_x_end: Option<f64>,
    marked_depth: usize,
    actual_text_depth: Option<usize>,
}

impl PdfTextDevice {
    fn new(max_bytes: usize) -> Self {
        Self {
            out: String::new(),
            max_bytes,
            last_baseline_y: None,
            last_x_end: None,
            marked_depth: 0,
            actual_text_depth: None,
        }
    }

    fn push_str_bounded(&mut self, text: &str) {
        for ch in text.chars() {
            if self.out.len() + ch.len_utf8() > self.max_bytes {
                break;
            }
            self.out.push(ch);
        }
    }
}

impl craft::pdf::interpret::Device<'_> for PdfTextDevice {
    fn set_soft_mask(&mut self, _: Option<craft::pdf::interpret::SoftMask<'_>>) {}
    fn set_blend_mode(&mut self, _: craft::pdf::interpret::BlendMode) {}
    fn draw_path(
        &mut self,
        _: &BezPath,
        _: Affine,
        _: &craft::pdf::interpret::Paint<'_>,
        _: &craft::pdf::interpret::PathDrawMode,
    ) {
    }
    fn push_clip_path(&mut self, _: &craft::pdf::interpret::ClipPath) {}
    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<craft::pdf::interpret::SoftMask<'_>>,
        _: craft::pdf::interpret::BlendMode,
    ) {
    }
    fn draw_image(&mut self, _: craft::pdf::interpret::Image<'_, '_>, _: Affine) {}
    fn pop_clip_path(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn begin_marked_content(&mut self, _: &[u8], _: Option<i32>) {
        self.marked_depth += 1;
    }

    fn actual_text(&mut self, text: &[u8]) {
        if self.actual_text_depth.is_none() && self.out.len() < self.max_bytes {
            let decoded = decode_pdf_actual_text(text);
            let trimmed = decoded.trim();
            if !trimmed.is_empty() {
                if !self.out.is_empty() && !self.out.ends_with([' ', '\n']) {
                    self.push_str_bounded(" ");
                }
                self.push_str_bounded(trimmed);
            }
            self.actual_text_depth = Some(self.marked_depth);
        }
    }

    fn end_marked_content(&mut self) {
        if self.actual_text_depth == Some(self.marked_depth) {
            self.actual_text_depth = None;
        }
        self.marked_depth = self.marked_depth.saturating_sub(1);
    }

    fn draw_glyph(
        &mut self,
        glyph: &craft::pdf::interpret::font::Glyph<'_>,
        transform: Affine,
        glyph_transform: Affine,
        _: &craft::pdf::interpret::Paint<'_>,
        _: &craft::pdf::interpret::GlyphDrawMode,
    ) {
        use craft::pdf::interpret::{font::Glyph as PdfGlyph, hayro_cmap::BfString};
        if self.actual_text_depth.is_some() || self.out.len() >= self.max_bytes {
            return;
        }
        let Some(unicode) = glyph.as_unicode() else {
            return;
        };

        let combined = transform * glyph_transform;
        let origin = combined.translation();
        let coeffs = combined.as_coeffs();
        let font_scale = (coeffs[0].hypot(coeffs[1]))
            .max(coeffs[2].hypot(coeffs[3]))
            .max(1.0);
        let y = origin.y;
        let x = origin.x;

        if let Some(prev_y) = self.last_baseline_y {
            if (y - prev_y).abs() > (font_scale * 0.45).max(2.0) {
                if !self.out.is_empty() && !self.out.ends_with('\n') {
                    self.push_str_bounded("\n");
                }
                self.last_x_end = None;
            } else if let Some(prev_x) = self.last_x_end
                && (x - prev_x) > (font_scale * 0.22).max(1.5)
                && !self.out.is_empty()
                && !self.out.ends_with([' ', '\n'])
            {
                self.push_str_bounded(" ");
            }
        }
        self.last_baseline_y = Some(y);
        let advance = match glyph {
            PdfGlyph::Outline(g) => g.advance_width().unwrap_or(0.5) as f64 * font_scale,
            PdfGlyph::Type3(g) => g.advance_width().unwrap_or(0.5) as f64 * font_scale,
        };
        self.last_x_end = Some(x + advance.max(0.0));

        match unicode {
            BfString::Char(ch) => {
                if !ch.is_control() || ch == '\t' || ch == '\n' {
                    let mut buf = [0u8; 4];
                    self.push_str_bounded(ch.encode_utf8(&mut buf));
                }
            }
            BfString::String(s) => {
                for ch in s.chars() {
                    if !ch.is_control() || ch == '\t' || ch == '\n' {
                        let mut buf = [0u8; 4];
                        self.push_str_bounded(ch.encode_utf8(&mut buf));
                    }
                }
            }
        }
    }
}

fn decode_pdf_actual_text(raw: &[u8]) -> String {
    if raw.starts_with(&[0xfe, 0xff]) && raw.len() >= 4 {
        let units: Vec<u16> = raw[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect();
        String::from_utf16_lossy(&units)
    } else if raw.starts_with(&[0xef, 0xbb, 0xbf]) {
        String::from_utf8_lossy(&raw[3..]).into_owned()
    } else {
        raw.iter().map(|&b| b as char).collect()
    }
}

fn extract_single_pdf_page_text<'a>(
    page: &'a craft::pdf::syntax::page::Page<'a>,
    cache: &craft::pdf::interpret::InterpreterCache<'a>,
    max_bytes: usize,
) -> String {
    use craft::pdf::interpret::{
        Context as PdfContext, InterpreterSettings, RectExt, TransformExt,
    };
    let mut context = PdfContext::new(
        page.initial_transform(true).to_kurbo(),
        page.crop_box().to_kurbo(),
        cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    let mut device = PdfTextDevice::new(max_bytes);
    if craft::pdf::interpret_page(page, &mut context, &mut device).is_ok() {
        device.out.trim().to_owned()
    } else {
        String::new()
    }
}

fn pdf(bytes: Vec<u8>, edge: u32, cancel: &Cancel) -> Result<StillPreview, ThumbError> {
    let document = PdfDocument::open_bytes(bytes, cancel)?;
    let mut preview = StillPreview::new(Err(ThumbError::Unsupported));
    preview.property("Pages", document.page_count().to_string());
    if let Some((width, height)) = document.page_size(0) {
        preview.property("First page size", format!("{width:.2} × {height:.2} pt"));
        let max_dim = width.max(height);
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return Ok(preview);
        }
        let scale = (edge as f32 / max_dim).min(2.0);
        if let Some(page) = document.pdf.pages().first() {
            preview.image =
                render_pdf_page_with_scale(page, scale, cancel).map(|(image, truncated)| {
                    if truncated {
                        preview.property("Preview", "Some PDF content was omitted");
                    }
                    image
                });
        }
    }
    Ok(preview)
}

fn epsi_over_limit(postscript: &[u8], limits: Limits) -> bool {
    postscript
        .split(|&byte| matches!(byte, b'\n' | b'\r'))
        .find_map(|line| line.strip_prefix(b"%%BeginPreview:"))
        .and_then(|line| {
            let text = String::from_utf8_lossy(line);
            let mut numbers = text.split_whitespace().map(str::parse::<u32>);
            Some((numbers.next()?.ok()?, numbers.next()?.ok()?))
        })
        .is_some_and(|(width, height)| {
            width > limits.max_width
                || height > limits.max_height
                || u64::from(width) * u64::from(height) > limits.max_pixels
        })
}

fn eps(bytes: &[u8], limits: Limits) -> Result<StillPreview, ThumbError> {
    let sections = craft::eps::sections(bytes).map_err(failed)?;
    let image = if let Some(tiff) = sections.tiff {
        embedded(tiff, limits)
    } else if epsi_over_limit(sections.postscript, limits) {
        Err(failed(
            "Embedded EPS bitmap exceeds the preview pixel limit",
        ))
    } else if let Some(bitmap) = craft::eps::epsi(sections.postscript) {
        Image::from_u8(
            bitmap.width,
            bitmap.height,
            ChannelLayout::Gray,
            bitmap.gray,
        )
        .map_err(failed)
    } else {
        eps_rgb_image(sections.postscript, limits).ok_or(ThumbError::Unsupported)
    };
    let mut preview = StillPreview::new(image);
    let comments = craft::eps::Comments::read(sections.postscript);
    if matches!(preview.image, Err(ThumbError::Unsupported)) {
        preview.property(
            "Preview",
            "This EPS has no supported embedded preview or raster payload",
        );
    }
    if let Some([x0, y0, x1, y1]) = comments.hires_bounding_box.or(comments.bounding_box) {
        preview.property(
            "Bounding box",
            format!("{:.2} × {:.2} pt", x1 - x0, y1 - y0),
        );
    }
    Ok(preview)
}

// Extract the uncompressed DirectClass RGB payload written by ImageMagick.
// PostScript operators are never evaluated.
fn eps_rgb_image(postscript: &[u8], limits: Limits) -> Option<Image> {
    const IMAGE: &[u8] = b"\nDisplayImage\n";
    let preamble = &postscript[..postscript.len().min(128 << 10)];
    if !preamble
        .split(|&byte| byte == b'\n')
        .take(24)
        .any(|line| line.trim_ascii() == b"%%Creator: (ImageMagick)")
    {
        return None;
    }
    let start = preamble
        .windows(IMAGE.len())
        .position(|part| part == IMAGE)?
        + IMAGE.len();
    let mut lines = postscript[start..].split(|&byte| byte == b'\n');
    // Translation, scale and text size precede the raster dimensions.
    let mut size = std::str::from_utf8(lines.nth(3)?)
        .ok()?
        .split_ascii_whitespace();
    let width = size.next()?.parse::<u32>().ok()?;
    let height = size.next()?.parse::<u32>().ok()?;
    if size.next().is_some()
        || lines.next()?.trim_ascii() != b"0"
        || lines.next()?.trim_ascii() != b"0"
    {
        return None;
    }
    limits
        .check(
            width,
            height,
            ChannelLayout::Rgb,
            image_codecs::SampleType::U8,
        )
        .ok()?;
    let count = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(3)?;
    if count > (postscript.len() - start) / 2 {
        return None;
    }
    let mut encoded = lines
        .take_while(|line| line.trim_ascii() != b"end")
        .flatten()
        .copied()
        .filter(|byte| !byte.is_ascii_whitespace());
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(count).ok()?;
    for _ in 0..count {
        let high = char::from(encoded.next()?).to_digit(16)?;
        let low = char::from(encoded.next()?).to_digit(16)?;
        pixels.push((high * 16 + low) as u8);
    }
    if encoded.next().is_some() {
        return None;
    }
    Image::from_u8(width, height, ChannelLayout::Rgb, pixels).ok()
}

fn raw(bytes: &[u8], limits: Limits, edge: u32) -> StillPreview {
    let image = craft::raw::embedded_preview_covering(bytes, edge)
        .ok_or(ThumbError::Unsupported)
        .and_then(|data| embedded(&data, limits));
    let mut preview = StillPreview::new(image);
    if let Ok(info) = craft::raw::probe_info(bytes) {
        preview.property(
            "Sensor size",
            format!("{} × {} px", info.width, info.height),
        );
        preview.property("Sensor bit depth", info.bits.to_string());
        let model = [info.camera.make, info.camera.model]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        if !model.is_empty() {
            preview.property("Camera", model);
        }
    }
    if let Some(format) = craft::raw::probe(bytes) {
        preview.property("RAW format", format!("{format:?}"));
    }
    preview
}

fn font(bytes: &[u8]) -> StillPreview {
    let faces = sfnt::read_faces_bytes(bytes);
    let Some(face) = faces.first() else {
        return StillPreview::new(Err(ThumbError::Unsupported));
    };
    let mut preview = StillPreview::new(specimen(bytes, face.index));
    preview.property("Font family", face.family.clone());
    preview.property("Font style", face.style.clone());
    preview.property("Font faces", faces.len().to_string());
    preview
}

fn specimen(bytes: &[u8], index: u32) -> Result<Image, ThumbError> {
    let face = FontOutline::from_bytes(bytes, index, &[]).map_err(failed)?;
    let em = f32::from(face.metrics().units_per_em).max(1.0);
    let scale = 90.0 / em;
    let mut pixmap =
        tiny_skia::Pixmap::new(780, 164).ok_or_else(|| failed("Font preview allocation failed"))?;
    let mut paint = tiny_skia::Paint {
        anti_alias: true,
        ..Default::default()
    };
    paint.set_color_rgba8(255, 255, 255, 255);
    let mut left = 28.0;
    let mut drawn = false;
    for character in "AaBb0123漢あ가ЖΩأक".chars() {
        let Some(glyph) = face.glyph_for(character) else {
            continue;
        };
        let Ok(outline) = face.outline(glyph) else {
            continue;
        };
        let bounds = outline.bounding_box();
        let width = (bounds.width() as f32 * scale).max(1.0);
        if left + width >= 752.0 {
            break;
        }
        let mut path = tiny_skia::PathBuilder::new();
        for element in outline.elements() {
            match *element {
                PathEl::MoveTo(p) => path.move_to(p.x as f32, p.y as f32),
                PathEl::LineTo(p) => path.line_to(p.x as f32, p.y as f32),
                PathEl::QuadTo(a, b) => {
                    path.quad_to(a.x as f32, a.y as f32, b.x as f32, b.y as f32)
                }
                PathEl::CurveTo(a, b, c) => path.cubic_to(
                    a.x as f32, a.y as f32, b.x as f32, b.y as f32, c.x as f32, c.y as f32,
                ),
                PathEl::ClosePath => path.close(),
            }
        }
        if let Some(path) = path.finish() {
            let transform = tiny_skia::Transform::from_row(
                scale,
                0.0,
                0.0,
                -scale,
                left - bounds.x0 as f32 * scale,
                119.0,
            );
            pixmap.fill_path(&path, &paint, tiny_skia::FillRule::Winding, transform, None);
            left += width + 15.0;
            drawn = true;
        }
    }
    if !drawn {
        return Err(ThumbError::Unsupported);
    }
    let width = pixmap.width();
    let height = pixmap.height();
    let mut data = pixmap.take();
    // tiny_skia outputs premultiplied RGBA; restore straight white RGB for the
    // alpha mask so downscaling and GPU theme tinting stay halo-free.
    for pixel in data.as_chunks_mut::<4>().0 {
        if pixel[3] > 0 {
            pixel[0] = 255;
            pixel[1] = 255;
            pixel[2] = 255;
        }
    }
    rgba(width, height, data)
}

fn psd(bytes: Vec<u8>, limits: Limits, edge: u32) -> Result<StillPreview, ThumbError> {
    let document =
        craft::psd::PsdFile::from_source(craft::psd::source::Source::new(bytes)).map_err(failed)?;
    let width = document.header.width;
    let height = document.header.height;
    let pixels = u64::from(width).checked_mul(u64::from(height));
    let decoded_bytes = pixels
        .and_then(|px| px.checked_mul(u64::from(document.header.channels)))
        .and_then(|bytes| bytes.checked_mul(u64::from(document.header.depth.div_ceil(8))));
    let within_limits = pixels.is_some_and(|px| px <= limits.max_pixels)
        && decoded_bytes.is_some_and(|bytes| bytes <= limits.max_alloc);
    let image = if document.has_real_merged_data() == Some(false) {
        Err(ThumbError::Unsupported)
    } else if pixels.is_some_and(|px| px <= limits.max_pixels)
        && let Some(preview) = document.merged_preview(edge).map_err(failed)?
    {
        rgba(preview.width, preview.height, preview.rgba)
    } else if !within_limits {
        Err(failed("The merged PSD image exceeds the preview limit"))
    } else if document.header.depth == 32 {
        let rgba_bytes = u64::from(width) * u64::from(height) * 4;
        let budget = limits.max_alloc.saturating_sub(rgba_bytes);
        let preview = document.composite_f32_within(budget).map_err(failed)?;
        let data = preview
            .data
            .into_iter()
            .flat_map(|pixel| pixel.map(|sample| (sample.clamp(0.0, 1.0) * 255.0).round() as u8))
            .collect();
        rgba(preview.width, preview.height, data)
    } else {
        let preview = document.composite_rgba8().map_err(failed)?;
        rgba(preview.width, preview.height, preview.data)
    };
    let mut preview = StillPreview::new(image);
    preview.dimensions = Some(PixelSize::new(width, height));
    Ok(preview)
}

fn saved_image(format: Format, bytes: &[u8], limits: Limits) -> Result<Image, ThumbError> {
    let data = match format {
        Format::Ora => {
            return zip_preview(
                bytes,
                &["mergedimage.png", "Thumbnails/thumbnail.png"],
                limits,
            );
        }
        Format::Kra => return zip_preview(bytes, &["mergedimage.png", "preview.png"], limits),
        Format::Pcraft => {
            use craft::pcraft_format::{COMPOSITE, FULL_COMPOSITE, THUMB};
            return zip_preview(bytes, &[COMPOSITE, FULL_COMPOSITE, THUMB], limits);
        }
        Format::DesignCraft => craft::designcraft_format::read_preview(Cursor::new(bytes)),
        Format::VectorCraft => vectorcraft(bytes)?,
        _ => None,
    };
    embedded(&data.ok_or(ThumbError::Unsupported)?, limits)
}

pub(crate) fn zip_preview(
    bytes: &[u8],
    names: &[&str],
    limits: Limits,
) -> Result<Image, ThumbError> {
    let mut archive = craft::zip::Archive::open(
        bytes,
        craft::zip::Limits {
            max_entries: 100_000,
            max_total_bytes: PREVIEW_BYTES as u64,
        },
    )
    .map_err(failed)?;
    if archive.has_duplicate_names() {
        return Err(failed("The document contains duplicate ZIP entries"));
    }
    let mut last_error = ThumbError::Unsupported;
    for name in names {
        match archive.read(name, PREVIEW_BYTES as u64).map_err(failed) {
            Ok(Some(data)) => match embedded(&data, limits) {
                Ok(image) => return Ok(image),
                Err(error) => last_error = error,
            },
            Ok(None) => {}
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

fn vectorcraft(bytes: &[u8]) -> Result<Option<Vec<u8>>, ThumbError> {
    use craft::vectorcraft_format::{Head, is_compressed, split_tail};
    let mut expanded = Vec::new();
    let bytes = if is_compressed(bytes) {
        flate2::read::GzDecoder::new(bytes)
            .take(PREVIEW_BYTES as u64 + 1)
            .read_to_end(&mut expanded)
            .map_err(failed)?;
        if expanded.len() > PREVIEW_BYTES {
            return Err(failed("VectorCraft document exceeds the preview limit"));
        }
        expanded.as_slice()
    } else {
        bytes
    };
    let (json, tail) = split_tail(bytes);
    let head: Head = serde_json::from_slice(json).map_err(failed)?;
    Ok(head
        .preview
        .and_then(|image| image.bytes_at_most(tail, PREVIEW_BYTES as u64)))
}
