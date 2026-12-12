use crate::formats::Format;
use crate::local_file;
use crate::palette::{
    DEFAULT_PALETTE_COLORS, PaletteColor, extract_palette_rgba, extract_svg_palette,
};
use crate::phash::compute_dhash_rgba;
use crate::provenance::{AssetProvenance, extract_provenance_from_bytes};
use craft::image_codecs::{
    DecodeOptions, Format as ImageCodec, Limits, decode_as_with, decode_gif_frames,
    has_unretained_source_data, webp_is_animated,
};
use craft::metadata;
use craft::pdf::interpret::{
    BlendMode, ClipPath, Context as PdfContext, Device as PdfDevice, GlyphDrawMode,
    Image as PdfImage, InterpreterCache, InterpreterSettings, Paint as PdfPaint, PathDrawMode,
    RectExt, SoftMask, TransformExt, font::Glyph as PdfGlyph, hayro_cmap::BfString,
};
use craft::xml::{self, Doctype as XmlDoctype, Event as XmlEvent, Options as XmlOptions};
use kurbo::{Affine, BezPath};
use skrifa::raw::TableProvider;
use skrifa::string::StringId;
use std::io::Read;
use std::path::Path;

const MAX_INDEX_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_NATIVE_TEXT_BYTES: usize = 64 * 1024;

const DECODE_LIMITS: Limits = Limits {
    max_width: 16_384,
    max_height: 16_384,
    max_pixels: 64_000_000,
    max_alloc: 128 * 1024 * 1024,
};

#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
pub struct AssetMeta {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub has_alpha: bool,
    pub is_animated: bool,
    pub is_hdr: bool,
    pub color_space: String,
    pub captured_at: String,
    pub camera_make: String,
    pub camera_model: String,
    pub lens_model: String,
    pub artist: String,
    pub copyright: String,
    pub exif_title: String,
    pub exif_caption: String,
    pub exif_keywords: String,
    pub font_family: String,
    pub font_subfamily: String,
    pub avg_luma: Option<f32>,
    pub avg_cct: Option<f32>,
    pub phash: Option<u64>,
    pub indexed_at_unix_ms: i64,
}

impl AssetMeta {
    pub fn searchable_metadata_text(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        for field in [
            &self.camera_make,
            &self.camera_model,
            &self.lens_model,
            &self.artist,
            &self.copyright,
            &self.exif_title,
            &self.exif_caption,
            &self.exif_keywords,
            &self.font_family,
            &self.font_subfamily,
            &self.color_space,
        ] {
            let trimmed = field.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed);
            }
        }
        parts.join(" ")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
pub struct AssetText {
    pub native_text: String,
    pub ocr_text: String,
}

#[derive(Debug, Clone, Default)]
pub struct ExtractedIndex {
    pub meta: AssetMeta,
    pub colors: Vec<PaletteColor>,
    pub native_text: String,
    pub provenance: AssetProvenance,
}

pub fn extract_asset_index(path: &Path, format: Format) -> std::io::Result<ExtractedIndex> {
    let mut out = ExtractedIndex::default();
    if format == Format::Text {
        return Ok(out);
    }
    let Some(bytes) = read_bounded(path, MAX_INDEX_FILE_BYTES)? else {
        return Ok(out);
    };
    out.provenance = extract_provenance_from_bytes(&bytes, format);

    if format == Format::Svg {
        if let Ok(svg_text) = std::str::from_utf8(&bytes) {
            out.meta.has_alpha = true;
            let (w, h) = parse_svg_dimensions(svg_text);
            out.meta.width = w;
            out.meta.height = h;
            out.colors = extract_svg_palette(svg_text, DEFAULT_PALETTE_COLORS);
            out.native_text = extract_svg_text(svg_text, MAX_NATIVE_TEXT_BYTES);
        }
        return Ok(out);
    }

    if format == Format::Pdf {
        out.native_text = extract_pdf_text(&bytes, MAX_NATIVE_TEXT_BYTES);
        return Ok(out);
    }

    if matches!(format, Format::Ttf | Format::Otf | Format::Ttc) {
        if let Ok(font) = skrifa::FontRef::from_index(&bytes, 0)
            && let Ok(name_table) = font.name()
        {
            out.meta.font_family = read_font_string(&name_table, StringId::TYPOGRAPHIC_FAMILY_NAME)
                .or_else(|| read_font_string(&name_table, StringId::FAMILY_NAME))
                .unwrap_or_default();
            out.meta.font_subfamily =
                read_font_string(&name_table, StringId::TYPOGRAPHIC_SUBFAMILY_NAME)
                    .or_else(|| read_font_string(&name_table, StringId::SUBFAMILY_NAME))
                    .unwrap_or_default();
        }
        return Ok(out);
    }

    // EXIF / IPTC / XMP metadata via craft-metadata
    let md = metadata::extract(&bytes);
    apply_craft_metadata(&mut out.meta, &md);

    // Raster image decode for dimensions, alpha, animation, OkLab palette, and dHash
    if let Some(codec) = image_codec_for(format) {
        out.meta.is_animated = match format {
            Format::Png => has_unretained_source_data(&bytes).unwrap_or_default(),
            Format::WebP => webp_is_animated(&bytes),
            Format::Gif => gif_is_animated(&bytes),
            _ => false,
        };
        if matches!(format, Format::OpenExr | Format::Hdr) {
            out.meta.is_hdr = true;
        }
        let opts = DecodeOptions {
            limits: DECODE_LIMITS,
            ..DecodeOptions::default()
        };
        if let Ok(image) = decode_as_with(codec, &bytes, &opts) {
            let w = image.width();
            let h = image.height();
            if w > 0 && h > 0 {
                out.meta.width = Some(w);
                out.meta.height = Some(h);
            }
            let rgba = image.to_rgba8();
            out.meta.has_alpha = has_real_transparency(&rgba);
            let summary = extract_palette_rgba(w, h, &rgba, DEFAULT_PALETTE_COLORS);
            out.colors = summary.colors;
            out.meta.avg_luma = summary.avg_luma;
            out.meta.avg_cct = summary.avg_cct;
            out.meta.phash = compute_dhash_rgba(w, h, &rgba);
        }
    }

    Ok(out)
}

/// Read up to `max_bytes` from `path`.
/// Returns `Ok(None)` when the regular file intentionally exceeds `max_bytes` (so oversized
/// media files complete indexing with empty inline extraction), and returns `Err(io::Error)`
/// when the file cannot be opened or read so callers preserve the previous successful index.
fn read_bounded(path: &Path, max_bytes: u64) -> std::io::Result<Option<Vec<u8>>> {
    let file = local_file::open_read(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "indexed path is not a regular file",
        ));
    }
    if meta.len() > max_bytes {
        return Ok(None);
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes).read_to_end(&mut buf)?;
    Ok(Some(buf))
}

fn image_codec_for(format: Format) -> Option<ImageCodec> {
    format.codec().filter(|c| c.is_enabled() && c.caps().read)
}

fn has_real_transparency(rgba: &[u8]) -> bool {
    rgba.as_chunks::<4>().0.iter().any(|px| px[3] < 255)
}

fn gif_is_animated(bytes: &[u8]) -> bool {
    let opts = DecodeOptions {
        limits: DECODE_LIMITS,
        ..DecodeOptions::default()
    };
    decode_gif_frames(bytes, &opts).is_ok_and(|frames| frames.len() > 1)
}

fn apply_craft_metadata(meta: &mut AssetMeta, md: &metadata::Metadata) {
    if meta.width.is_none() {
        meta.width = md.width.filter(|&v| v > 0);
    }
    if meta.height.is_none() {
        meta.height = md.height.filter(|&v| v > 0);
    }
    if let Some(dt) = &md.capture_time {
        meta.captured_at = dt.to_iso();
    }
    if let Some(s) = &md.make {
        meta.camera_make = s.trim().to_owned();
    }
    if let Some(s) = &md.model {
        meta.camera_model = s.trim().to_owned();
    }
    if let Some(s) = &md.lens_model {
        meta.lens_model = s.trim().to_owned();
    }
    if let Some(s) = &md.artist {
        meta.artist = s.trim().to_owned();
    }
    if let Some(s) = &md.copyright {
        meta.copyright = s.trim().to_owned();
    }
    if let Some(s) = &md.title {
        meta.exif_title = s.trim().to_owned();
    }
    if let Some(s) = &md.caption {
        meta.exif_caption = s.trim().to_owned();
    }
    if !md.keywords.is_empty() {
        meta.exif_keywords = md.keywords.join(", ");
    }
}

fn read_font_string(table: &skrifa::raw::tables::name::Name<'_>, id: StringId) -> Option<String> {
    table
        .name_record()
        .iter()
        .find(|rec| rec.name_id() == id)
        .and_then(|rec| rec.string(table.string_data()).ok())
        .map(|s| s.chars().collect::<String>().trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    let mut end = s.len().min(max_bytes);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

fn parse_positive_svg_dim(val: f64) -> Option<u32> {
    if val.is_finite() && val > 0.0 && val <= 100_000.0 {
        Some((val.round() as u32).max(1))
    } else {
        None
    }
}

fn parse_svg_dimensions(svg: &str) -> (Option<u32>, Option<u32>) {
    let head = &svg[..floor_char_boundary(svg, 4096)];
    let Some(svg_start) = head.find("<svg") else {
        return (None, None);
    };
    let tag_slice = &head[svg_start..];
    let Some(tag_end) = tag_slice.find('>') else {
        return (None, None);
    };
    let tag = &tag_slice[..tag_end];
    let w = extract_xml_attr(tag, "width").and_then(parse_svg_length);
    let h = extract_xml_attr(tag, "height").and_then(parse_svg_length);
    if w.is_some() && h.is_some() {
        return (w, h);
    }
    if let Some(vb) = extract_xml_attr(tag, "viewBox") {
        let nums: Vec<f64> = vb
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<f64>().ok())
            .collect();
        if nums.len() == 4 {
            return (
                w.or_else(|| parse_positive_svg_dim(nums[2])),
                h.or_else(|| parse_positive_svg_dim(nums[3])),
            );
        }
    }
    (w, h)
}

fn extract_xml_attr<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
    let needle = format!("{attr}=");
    let pos = tag.find(&needle)?;
    let rest = tag[pos + needle.len()..].trim_start();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let after = &rest[1..];
    let end = after.find(quote)?;
    Some(&after[..end])
}

fn parse_svg_length(raw: &str) -> Option<u32> {
    let trimmed = raw.trim().trim_end_matches("px").trim();
    let val = trimmed.parse::<f64>().ok()?;
    parse_positive_svg_dim(val)
}

fn is_svg_text_tag(local_name: &str) -> bool {
    matches!(
        local_name.to_ascii_lowercase().as_str(),
        "text" | "tspan" | "title" | "desc"
    )
}

fn push_bounded_text_piece(out: &mut String, piece: &str, max_bytes: usize) {
    let trimmed = piece.trim();
    if trimmed.is_empty() || out.len() >= max_bytes {
        return;
    }
    if !out.is_empty() && !out.ends_with([' ', '\n']) {
        out.push(' ');
    }
    for ch in trimmed.chars() {
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }
}

fn extract_svg_text(svg: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    let opts = XmlOptions {
        doctype: XmlDoctype::Ignore,
        unknown_entity: xml::UnknownEntity::Literal,
        ..XmlOptions::default()
    };
    let mut events = opts.events(svg.as_bytes());
    let mut stack: Vec<bool> = Vec::new();
    let mut text_depth = 0usize;
    let mut buf = String::new();
    while let Ok(Some(ev)) = events.next() {
        match ev {
            XmlEvent::Start { name, .. } => {
                let local = name.rsplit_once(':').map_or(name.as_str(), |(_, l)| l);
                let is_text = is_svg_text_tag(local);
                if is_text {
                    text_depth += 1;
                }
                stack.push(is_text);
            }
            XmlEvent::End { .. } => {
                if let Some(was_text) = stack.pop()
                    && was_text
                {
                    text_depth = text_depth.saturating_sub(1);
                    if text_depth == 0 {
                        push_bounded_text_piece(&mut out, &buf, max_bytes);
                        buf.clear();
                    } else if !buf.is_empty() && !buf.ends_with(' ') {
                        buf.push(' ');
                    }
                }
            }
            XmlEvent::Text(t) | XmlEvent::CData(t) if text_depth > 0 && buf.len() < max_bytes => {
                for ch in t.chars() {
                    if buf.len() + ch.len_utf8() > max_bytes {
                        break;
                    }
                    buf.push(ch);
                }
            }
            _ => {}
        }
        if out.len() >= max_bytes {
            break;
        }
    }
    if !buf.is_empty() {
        push_bounded_text_piece(&mut out, &buf, max_bytes);
    }
    out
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

impl PdfDevice<'_> for PdfTextDevice {
    fn set_soft_mask(&mut self, _: Option<SoftMask<'_>>) {}
    fn set_blend_mode(&mut self, _: BlendMode) {}
    fn draw_path(&mut self, _: &BezPath, _: Affine, _: &PdfPaint<'_>, _: &PathDrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'_>>, _: BlendMode) {}
    fn draw_image(&mut self, _: PdfImage<'_, '_>, _: Affine) {}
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
        glyph: &PdfGlyph<'_>,
        transform: Affine,
        glyph_transform: Affine,
        _: &PdfPaint<'_>,
        _: &GlyphDrawMode,
    ) {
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

fn extract_pdf_text(bytes: &[u8], max_bytes: usize) -> String {
    let Ok(pdf) = craft::pdf::open_slice(bytes, None) else {
        return String::new();
    };
    let cache = InterpreterCache::new();
    let settings = InterpreterSettings::default();
    let mut out = String::new();
    for page in pdf.pages().iter().take(64) {
        let remaining = max_bytes.saturating_sub(out.len());
        if remaining == 0 {
            break;
        }
        let mut context = PdfContext::new(
            page.initial_transform(true).to_kurbo(),
            page.crop_box().to_kurbo(),
            &cache,
            page.xref(),
            settings.clone(),
        );
        let mut device = PdfTextDevice::new(remaining);
        if craft::pdf::interpret_page(page, &mut context, &mut device).is_ok() {
            let page_text = device.out.trim();
            if !page_text.is_empty() {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                for ch in page_text.chars() {
                    if out.len() + ch.len_utf8() > max_bytes {
                        break;
                    }
                    out.push(ch);
                }
            }
        }
    }
    out.trim().to_owned()
}
