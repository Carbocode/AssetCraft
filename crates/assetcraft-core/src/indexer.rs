use crate::formats::Format;
use crate::local_file;
use crate::palette::{
    DEFAULT_PALETTE_COLORS, PaletteColor, extract_palette_rgba, extract_svg_palette,
};
use crate::phash::compute_dhash_rgba;
use craft::image_codecs::{
    DecodeOptions, Format as ImageCodec, Limits, decode_as_with, decode_gif_frames,
    webp_is_animated,
};
use craft::metadata;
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
}

pub fn extract_asset_index(path: &Path, format: Format) -> ExtractedIndex {
    let mut out = ExtractedIndex::default();
    let Ok(bytes) = read_bounded(path, MAX_INDEX_FILE_BYTES) else {
        return out;
    };

    if format == Format::Svg {
        if let Ok(svg_text) = std::str::from_utf8(&bytes) {
            out.meta.has_alpha = true;
            let (w, h) = parse_svg_dimensions(svg_text);
            out.meta.width = w;
            out.meta.height = h;
            out.colors = extract_svg_palette(svg_text, DEFAULT_PALETTE_COLORS);
            out.native_text = extract_svg_text(svg_text, MAX_NATIVE_TEXT_BYTES);
        }
        return out;
    }

    if format == Format::Pdf {
        out.native_text = extract_pdf_text(&bytes, MAX_NATIVE_TEXT_BYTES);
        return out;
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
        return out;
    }

    // EXIF / IPTC / XMP metadata via craft-metadata
    let md = metadata::extract(&bytes);
    apply_craft_metadata(&mut out.meta, &md);

    // Raster image decode for dimensions, alpha, animation, OkLab palette, and dHash
    if let Some(codec) = image_codec_for(format) {
        if format == Format::WebP {
            out.meta.is_animated = webp_is_animated(&bytes);
        } else if format == Format::Gif {
            out.meta.is_animated = gif_is_animated(&bytes);
        }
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

    out
}

fn read_bounded(path: &Path, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    let file = local_file::open_read(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds indexing bound",
        ));
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes).read_to_end(&mut buf)?;
    Ok(buf)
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

fn has_real_transparency(rgba: &[u8]) -> bool {
    rgba.chunks_exact(4).any(|px| px[3] < 255)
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

fn parse_svg_dimensions(svg: &str) -> (Option<u32>, Option<u32>) {
    let head = &svg[..svg.len().min(4096)];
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
        if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
            return (
                w.or(Some(nums[2].round() as u32)),
                h.or(Some(nums[3].round() as u32)),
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
    if val.is_finite() && val > 0.0 && val <= 100_000.0 {
        Some(val.round() as u32)
    } else {
        None
    }
}

fn extract_svg_text(svg: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    let mut rest = svg;
    while !rest.is_empty() && out.len() < max_bytes {
        let next_tag = ["<text", "<tspan", "<title", "<desc"]
            .into_iter()
            .filter_map(|t| rest.find(t).map(|idx| (idx, t)))
            .min_by_key(|(idx, _)| *idx);
        let Some((idx, tag_name)) = next_tag else {
            break;
        };
        let after_open = &rest[idx + tag_name.len()..];
        let Some(gt) = after_open.find('>') else {
            break;
        };
        let content_start = &after_open[gt + 1..];
        let close_tag = format!("</{}", &tag_name[1..]);
        let Some(close_idx) = content_start.find(&close_tag) else {
            rest = content_start;
            continue;
        };
        let inner = strip_xml_tags(&content_start[..close_idx]);
        let trimmed = inner.trim();
        if !trimmed.is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            let remaining = max_bytes.saturating_sub(out.len());
            for ch in trimmed.chars() {
                if out.len() + ch.len_utf8() > max_bytes || remaining == 0 {
                    break;
                }
                out.push(ch);
            }
        }
        rest = &content_start[close_idx + close_tag.len()..];
    }
    out
}

fn strip_xml_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn extract_pdf_text(bytes: &[u8], max_bytes: usize) -> String {
    let Ok(pdf) = craft::pdf::open_slice(bytes, None) else {
        return String::new();
    };
    let mut out = String::new();
    for page in pdf.pages().iter().take(64) {
        if out.len() >= max_bytes {
            break;
        }
        let mut ops = page.typed_operations();
        while let Some(op) = ops.next() {
            use craft::pdf::syntax::content::ops::TypedInstruction;
            match op {
                TypedInstruction::ShowText(st) => {
                    append_pdf_bytes(&mut out, st.0.as_ref(), max_bytes);
                }
                TypedInstruction::ShowTexts(sts) => {
                    for item in sts.0.iter::<craft::pdf::syntax::object::Object<'_>>() {
                        if let craft::pdf::syntax::object::Object::String(s) = item {
                            append_pdf_bytes(&mut out, s.as_ref(), max_bytes);
                        }
                    }
                }
                TypedInstruction::NextLineAndShowText(st) => {
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                    append_pdf_bytes(&mut out, st.0.as_ref(), max_bytes);
                }
                TypedInstruction::ShowTextWithParameters(st) => {
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                    append_pdf_bytes(&mut out, st.2.as_ref(), max_bytes);
                }
                _ => {}
            }
            if out.len() >= max_bytes {
                break;
            }
        }
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
    }
    out.trim().to_owned()
}

fn append_pdf_bytes(out: &mut String, raw: &[u8], max_bytes: usize) {
    if out.len() >= max_bytes {
        return;
    }
    let decoded = if raw.starts_with(&[0xfe, 0xff]) && raw.len() >= 4 {
        let units: Vec<u16> = raw[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        raw.iter()
            .map(|&b| {
                if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    ' '
                }
            })
            .collect()
    };
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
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
