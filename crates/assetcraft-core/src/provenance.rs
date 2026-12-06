//! Pure-Rust, read-only, bounds-checked provenance (C2PA Content Credentials & AI generation
//! metadata) extractor and per-asset license/rights domain types.

use crate::formats::Format;
use flate2::read::ZlibDecoder;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Read;

/// Maximum total bytes accepted when reassembling or inspecting a JUMBF / C2PA payload.
const MAX_JUMBF_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
/// Maximum bytes produced when decompressing a single PNG `zTXt` or `iTXt` chunk.
const MAX_PNG_TEXT_DECOMPRESSED_BYTES: usize = 1024 * 1024;
/// Maximum number of container chunks/boxes/segments scanned per file.
const MAX_CONTAINER_ITEMS: usize = 4096;
/// Maximum recursion depth for JUMBF / ISOBMFF nested boxes.
const MAX_BOX_DEPTH: usize = 16;
/// Maximum recursion depth for CBOR values.
const MAX_CBOR_DEPTH: usize = 24;
/// Maximum elements decoded in a single CBOR array or map.
const MAX_CBOR_ITEMS: usize = 4096;
/// Maximum UTF-8 bytes stored in any extracted text field.
const MAX_FIELD_BYTES: usize = 8192;

/// C2PA JUMBF UUID in ISOBMFF (`d8fec3d6-1b0e-483c-9297-5828877ec481`).
pub const C2PA_ISOBMFF_UUID: [u8; 16] = [
    0xd8, 0xfe, 0xc3, 0xd6, 0x1b, 0x0e, 0x48, 0x3c, 0x92, 0x97, 0x58, 0x28, 0x87, 0x7e, 0xc4, 0x81,
];

/// Standard license presets offered by the CLI, MCP, and Desktop UI.
pub const LICENSE_PRESETS: &[&str] = &[
    "Unspecified",
    "CC0-1.0",
    "CC-BY-4.0",
    "CC-BY-SA-4.0",
    "MIT",
    "Apache-2.0",
    "Royalty-Free",
    "Commercial",
    "Proprietary",
    "Custom",
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum C2paStatus {
    #[default]
    None,
    Present,
    AiGenerated,
    Invalid,
}

impl C2paStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Present => "present",
            Self::AiGenerated => "ai_generated",
            Self::Invalid => "invalid",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "present" => Self::Present,
            "ai_generated" => Self::AiGenerated,
            "invalid" => Self::Invalid,
            _ => Self::None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AssetProvenance {
    pub has_c2pa: bool,
    pub c2pa_status: C2paStatus,
    pub c2pa_generator: String,
    pub c2pa_signer: String,
    pub c2pa_title: String,
    pub c2pa_assertions_json: String,
    pub is_ai_generated: bool,
    pub ai_generator: String,
    pub ai_model: String,
    pub ai_prompt: String,
    pub ai_negative_prompt: String,
    pub ai_seed: String,
    pub ai_steps: Option<u32>,
    pub ai_cfg_scale: Option<f32>,
    pub ai_sampler: String,
    pub extracted_at_unix_ms: i64,
}

impl AssetProvenance {
    pub fn is_empty(&self) -> bool {
        !self.has_c2pa
            && self.c2pa_status == C2paStatus::None
            && !self.is_ai_generated
            && self.c2pa_generator.is_empty()
            && self.c2pa_signer.is_empty()
            && self.c2pa_title.is_empty()
            && self.ai_generator.is_empty()
            && self.ai_model.is_empty()
            && self.ai_prompt.is_empty()
            && self.ai_negative_prompt.is_empty()
            && self.ai_seed.is_empty()
            && self.ai_steps.is_none()
            && self.ai_cfg_scale.is_none()
            && self.ai_sampler.is_empty()
    }

    pub fn searchable_text(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        for field in [
            &self.c2pa_generator,
            &self.c2pa_signer,
            &self.c2pa_title,
            &self.ai_generator,
            &self.ai_model,
            &self.ai_prompt,
            &self.ai_sampler,
        ] {
            let trimmed = field.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed);
            }
        }
        parts.join(" ")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetLicense {
    pub license_id: String,
    pub license_url: String,
    pub author_credit: String,
    pub rights_notes: String,
    pub commercial_use: Option<bool>,
    pub updated_at_unix_ms: i64,
}

impl AssetLicense {
    pub fn is_empty(&self) -> bool {
        self.license_id.trim().is_empty()
            && self.license_url.trim().is_empty()
            && self.author_credit.trim().is_empty()
            && self.rights_notes.trim().is_empty()
            && self.commercial_use.is_none()
    }

    pub fn searchable_text(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        for field in [&self.license_id, &self.author_credit, &self.rights_notes] {
            let trimmed = field.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed);
            }
        }
        parts.join(" ")
    }
}

/// Partial update payload for `Catalog::update_asset_license` / `update_assets_license`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LicenseUpdate {
    pub license_id: Option<String>,
    pub license_url: Option<String>,
    pub author_credit: Option<String>,
    pub rights_notes: Option<String>,
    /// `None` leaves `commercial_use` unchanged; `Some(None)` clears it; `Some(Some(v))` sets it.
    pub commercial_use: Option<Option<bool>>,
}

impl LicenseUpdate {
    pub fn is_empty(&self) -> bool {
        self.license_id.is_none()
            && self.license_url.is_none()
            && self.author_credit.is_none()
            && self.rights_notes.is_none()
            && self.commercial_use.is_none()
    }

    pub fn apply_to(&self, current: &mut AssetLicense) {
        if let Some(ref v) = self.license_id {
            current.license_id = sanitize_license_id(v);
        }
        if let Some(ref v) = self.license_url {
            current.license_url = v.trim().to_owned();
        }
        if let Some(ref v) = self.author_credit {
            current.author_credit = v.trim().to_owned();
        }
        if let Some(ref v) = self.rights_notes {
            current.rights_notes = v.trim().to_owned();
        }
        if let Some(v) = self.commercial_use {
            current.commercial_use = v;
        }
    }
}

pub fn sanitize_license_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("unspecified") || trimmed.eq_ignore_ascii_case("none") {
        String::new()
    } else {
        trimmed.to_owned()
    }
}

fn truncate_field(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() <= MAX_FIELD_BYTES {
        return trimmed.to_owned();
    }
    let mut end = MAX_FIELD_BYTES;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end].to_owned()
}

/// Extract C2PA Content Credentials and AI generation provenance from raw file bytes.
/// Never panics on truncated or malformed input.
pub fn extract_provenance_from_bytes(bytes: &[u8], format: Format) -> AssetProvenance {
    let mut out = AssetProvenance::default();
    if bytes.is_empty() {
        return out;
    }

    let mut text_kv: Vec<(String, String)> = Vec::new();
    let mut raw_text_blobs: Vec<String> = Vec::new();
    let mut jumbf_candidates: Vec<Vec<u8>> = Vec::new();
    let mut saw_invalid_c2pa = false;

    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") || format == Format::Png {
        scan_png(
            bytes,
            &mut jumbf_candidates,
            &mut text_kv,
            &mut raw_text_blobs,
            &mut saw_invalid_c2pa,
        );
    } else if bytes.starts_with(&[0xFF, 0xD8]) || format == Format::Jpeg {
        scan_jpeg(
            bytes,
            &mut jumbf_candidates,
            &mut raw_text_blobs,
            &mut saw_invalid_c2pa,
        );
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
        || format == Format::WebP
    {
        scan_webp(
            bytes,
            &mut jumbf_candidates,
            &mut raw_text_blobs,
            &mut saw_invalid_c2pa,
        );
    } else if is_isobmff_like(bytes, format) {
        scan_isobmff(bytes, 0, &mut jumbf_candidates, &mut saw_invalid_c2pa);
    }

    // 1. Parse any discovered C2PA / JUMBF containers.
    let mut parsed_valid_c2pa = false;
    for candidate in &jumbf_candidates {
        match parse_c2pa_jumbf(candidate, &mut out) {
            JumbfOutcome::Valid => {
                parsed_valid_c2pa = true;
            }
            JumbfOutcome::Invalid => {
                saw_invalid_c2pa = true;
            }
            JumbfOutcome::NotC2pa => {}
        }
    }

    if parsed_valid_c2pa {
        out.has_c2pa = true;
        if out.c2pa_status != C2paStatus::AiGenerated {
            out.c2pa_status = C2paStatus::Present;
        }
    } else if saw_invalid_c2pa {
        out.has_c2pa = true;
        out.c2pa_status = C2paStatus::Invalid;
    }

    // 2. Parse AI generation metadata from PNG key-value text chunks.
    parse_ai_kv_chunks(&text_kv, &mut out);

    // 3. Inspect raw text / XMP / EXIF / COM blobs for IPTC AI assertions or AI prompt params.
    for blob in &raw_text_blobs {
        inspect_raw_text_blob(blob, &mut out);
    }

    // 4. Re-check: if C2PA was present and XMP/assertion indicates AI generation, reflect it.
    if out.c2pa_status == C2paStatus::AiGenerated {
        out.is_ai_generated = true;
    }

    out
}

fn is_isobmff_like(bytes: &[u8], format: Format) -> bool {
    if matches!(
        format,
        Format::Avif | Format::Heif | Format::Mp4 | Format::Mov
    ) {
        return true;
    }
    bytes.len() >= 12 && &bytes[4..8] == b"ftyp"
}

// ---------------------------------------------------------------------------
// PNG scanner
// ---------------------------------------------------------------------------

fn scan_png(
    bytes: &[u8],
    jumbf_out: &mut Vec<Vec<u8>>,
    text_kv: &mut Vec<(String, String)>,
    raw_blobs: &mut Vec<String>,
    saw_invalid_c2pa: &mut bool,
) {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return;
    }
    let mut pos: usize = 8;
    for _ in 0..MAX_CONTAINER_ITEMS {
        let Some(header) = bytes.get(pos..pos.saturating_add(8)) else {
            break;
        };
        if header.len() < 8 {
            break;
        }
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let chunk_type = &header[4..8];
        let Some(data_start) = pos.checked_add(8) else {
            break;
        };
        let Some(data_end) = data_start.checked_add(len) else {
            if chunk_type == b"caBX" {
                *saw_invalid_c2pa = true;
            }
            break;
        };
        let Some(next_pos) = data_end.checked_add(4) else {
            if chunk_type == b"caBX" {
                *saw_invalid_c2pa = true;
            }
            break;
        };
        let Some(data) = bytes.get(data_start..data_end) else {
            if chunk_type == b"caBX" {
                *saw_invalid_c2pa = true;
            }
            break;
        };

        match chunk_type {
            b"caBX" => {
                if data.is_empty() || data.len() > MAX_JUMBF_PAYLOAD_BYTES {
                    *saw_invalid_c2pa = true;
                } else {
                    jumbf_out.push(data.to_vec());
                }
            }
            b"tEXt" => {
                if let Some((k, v)) = parse_png_text(data) {
                    text_kv.push((k, v));
                }
            }
            b"zTXt" => {
                if let Some((k, v)) = parse_png_ztxt(data) {
                    text_kv.push((k, v));
                }
            }
            b"iTXt" => {
                if let Some((k, v)) = parse_png_itxt(data) {
                    if k.eq_ignore_ascii_case("XML:com.adobe.xmp") {
                        raw_blobs.push(v);
                    } else {
                        text_kv.push((k, v));
                    }
                }
            }
            b"eXIf" => {
                if let Some(text) = extract_ascii_runs(data) {
                    raw_blobs.push(text);
                }
            }
            b"IEND" => break,
            _ => {}
        }

        if next_pos > bytes.len() {
            break;
        }
        pos = next_pos;
    }
}

fn parse_png_text(data: &[u8]) -> Option<(String, String)> {
    let nul = data.iter().position(|&b| b == 0)?;
    let key = String::from_utf8_lossy(&data[..nul]).trim().to_owned();
    if key.is_empty() {
        return None;
    }
    let val_bytes = data.get(nul.checked_add(1)?..)?;
    let val = decode_latin1_or_utf8(val_bytes);
    Some((key, val))
}

fn parse_png_ztxt(data: &[u8]) -> Option<(String, String)> {
    let nul = data.iter().position(|&b| b == 0)?;
    let key = String::from_utf8_lossy(&data[..nul]).trim().to_owned();
    let method_idx = nul.checked_add(1)?;
    let &method = data.get(method_idx)?;
    if key.is_empty() || method != 0 {
        return None;
    }
    let compressed = data.get(method_idx.checked_add(1)?..)?;
    let decompressed = decompress_zlib_bounded(compressed, MAX_PNG_TEXT_DECOMPRESSED_BYTES)?;
    Some((key, decode_latin1_or_utf8(&decompressed)))
}

fn parse_png_itxt(data: &[u8]) -> Option<(String, String)> {
    let nul1 = data.iter().position(|&b| b == 0)?;
    let key = String::from_utf8_lossy(&data[..nul1]).trim().to_owned();
    if key.is_empty() {
        return None;
    }
    let comp_flag_idx = nul1.checked_add(1)?;
    let comp_method_idx = nul1.checked_add(2)?;
    let &comp_flag = data.get(comp_flag_idx)?;
    let &comp_method = data.get(comp_method_idx)?;
    let after_flags = nul1.checked_add(3)?;
    let rest = data.get(after_flags..)?;
    // Skip language_tag\0 and translated_keyword\0
    let nul2 = rest.iter().position(|&b| b == 0)?;
    let rest2 = rest.get(nul2.checked_add(1)?..)?;
    let nul3 = rest2.iter().position(|&b| b == 0)?;
    let text_bytes = rest2.get(nul3.checked_add(1)?..)?;

    let text = if comp_flag == 1 {
        if comp_method != 0 {
            return None;
        }
        let decompressed = decompress_zlib_bounded(text_bytes, MAX_PNG_TEXT_DECOMPRESSED_BYTES)?;
        String::from_utf8_lossy(&decompressed).into_owned()
    } else {
        String::from_utf8_lossy(text_bytes).into_owned()
    };
    Some((key, text))
}

fn decompress_zlib_bounded(input: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    let decoder = ZlibDecoder::new(input);
    let mut out = Vec::new();
    let limit = (max_bytes as u64).checked_add(1)?;
    decoder.take(limit).read_to_end(&mut out).ok()?;
    if out.len() > max_bytes {
        out.truncate(max_bytes);
    }
    Some(out)
}

fn decode_latin1_or_utf8(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    }
}

// ---------------------------------------------------------------------------
// JPEG scanner (APP11 JP for C2PA JUMBF, APP1 XMP/EXIF, COM)
// ---------------------------------------------------------------------------

fn scan_jpeg(
    bytes: &[u8],
    jumbf_out: &mut Vec<Vec<u8>>,
    raw_blobs: &mut Vec<String>,
    saw_invalid_c2pa: &mut bool,
) {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return;
    }
    // Group APP11 "JP" segments by box instance `En` and sequence number `Z`.
    let mut jp_boxes: BTreeMap<u16, Vec<(u32, Vec<u8>)>> = BTreeMap::new();
    let mut pos: usize = 2;

    for _ in 0..MAX_CONTAINER_ITEMS {
        let Some(&b0) = bytes.get(pos) else {
            break;
        };
        if b0 != 0xFF {
            break;
        }
        // Skip fill 0xFF bytes.
        let mut mpos = pos;
        while bytes.get(mpos) == Some(&0xFF) {
            let Some(next) = mpos.checked_add(1) else {
                return;
            };
            mpos = next;
        }
        let Some(&marker) = bytes.get(mpos) else {
            break;
        };
        let Some(after_marker) = mpos.checked_add(1) else {
            break;
        };

        // EOI or SOS ends header scanning.
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        // Standalone markers (RST0..7, SOI, TEM).
        if (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
            pos = after_marker;
            continue;
        }

        let Some(len_bytes) = bytes.get(after_marker..after_marker.saturating_add(2)) else {
            break;
        };
        if len_bytes.len() < 2 {
            break;
        }
        let seg_len = u16::from_be_bytes([len_bytes[0], len_bytes[1]]) as usize;
        if seg_len < 2 {
            break;
        }
        let Some(payload_start) = after_marker.checked_add(2) else {
            break;
        };
        let Some(seg_end) = after_marker.checked_add(seg_len) else {
            break;
        };
        let Some(payload) = bytes.get(payload_start..seg_end) else {
            if marker == 0xEB {
                *saw_invalid_c2pa = true;
            }
            break;
        };

        match marker {
            0xEB => {
                // APP11 JPEG XT: "JP" (2) + En (2) + Z (4) + box data
                if payload.starts_with(b"JP") {
                    if payload.len() < 8 {
                        *saw_invalid_c2pa = true;
                    } else {
                        let en = u16::from_be_bytes([payload[2], payload[3]]);
                        let z =
                            u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]);
                        jp_boxes
                            .entry(en)
                            .or_default()
                            .push((z, payload[8..].to_vec()));
                    }
                }
            }
            0xE1 => {
                // APP1: XMP or EXIF
                if let Some(xmp) = payload.strip_prefix(b"http://ns.adobe.com/xap/1.0/\0") {
                    raw_blobs.push(String::from_utf8_lossy(xmp).into_owned());
                } else if payload.starts_with(b"Exif\0\0")
                    && let Some(text) = extract_ascii_runs(payload)
                {
                    raw_blobs.push(text);
                }
            }
            0xFE => {
                // COM comment
                raw_blobs.push(decode_latin1_or_utf8(payload));
            }
            _ => {}
        }

        pos = seg_end;
    }

    // Reassemble APP11 JP boxes in sequence order.
    for (_, mut packets) in jp_boxes {
        packets.sort_by_key(|(z, _)| *z);
        let mut combined = Vec::new();
        let mut overflow = false;
        for (idx, (_z, chunk)) in packets.into_iter().enumerate() {
            let slice = if idx == 0 {
                chunk.as_slice()
            } else {
                // Continuation packets repeat the 8-byte (LBox, TBox) header (or 16-byte with XLBox).
                if chunk.len() >= 8 {
                    let lbox = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    let hdr_len = if lbox == 1 && chunk.len() >= 16 {
                        16
                    } else {
                        8
                    };
                    &chunk[hdr_len..]
                } else {
                    chunk.as_slice()
                }
            };
            if combined.len().saturating_add(slice.len()) > MAX_JUMBF_PAYLOAD_BYTES {
                overflow = true;
                break;
            }
            combined.extend_from_slice(slice);
        }
        if overflow {
            *saw_invalid_c2pa = true;
        } else if !combined.is_empty() {
            jumbf_out.push(combined);
        }
    }
}

// ---------------------------------------------------------------------------
// WebP RIFF scanner
// ---------------------------------------------------------------------------

fn scan_webp(
    bytes: &[u8],
    jumbf_out: &mut Vec<Vec<u8>>,
    raw_blobs: &mut Vec<String>,
    saw_invalid_c2pa: &mut bool,
) {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return;
    }
    let mut pos: usize = 12;
    for _ in 0..MAX_CONTAINER_ITEMS {
        let Some(hdr) = bytes.get(pos..pos.saturating_add(8)) else {
            break;
        };
        if hdr.len() < 8 {
            break;
        }
        let fourcc = &hdr[0..4];
        let size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        let Some(data_start) = pos.checked_add(8) else {
            break;
        };
        let Some(data_end) = data_start.checked_add(size) else {
            if fourcc == b"C2PA" || fourcc == b"JUMB" {
                *saw_invalid_c2pa = true;
            }
            break;
        };
        let Some(data) = bytes.get(data_start..data_end) else {
            if fourcc == b"C2PA" || fourcc == b"JUMB" {
                *saw_invalid_c2pa = true;
            }
            break;
        };

        match fourcc {
            b"C2PA" | b"JUMB" => {
                if data.is_empty() || data.len() > MAX_JUMBF_PAYLOAD_BYTES {
                    *saw_invalid_c2pa = true;
                } else {
                    jumbf_out.push(data.to_vec());
                }
            }
            b"XMP " => {
                raw_blobs.push(String::from_utf8_lossy(data).into_owned());
            }
            b"EXIF" => {
                if let Some(text) = extract_ascii_runs(data) {
                    raw_blobs.push(text);
                }
            }
            _ => {}
        }

        let padded = size.checked_add(size & 1).unwrap_or(size);
        let Some(next) = data_start.checked_add(padded) else {
            break;
        };
        pos = next;
    }
}

// ---------------------------------------------------------------------------
// ISOBMFF / AVIF / HEIF / MP4 scanner
// ---------------------------------------------------------------------------

fn scan_isobmff(
    bytes: &[u8],
    depth: usize,
    jumbf_out: &mut Vec<Vec<u8>>,
    saw_invalid_c2pa: &mut bool,
) {
    if depth >= MAX_BOX_DEPTH {
        return;
    }
    let mut pos: usize = 0;
    for _ in 0..MAX_CONTAINER_ITEMS {
        let Some(hdr) = bytes.get(pos..pos.saturating_add(8)) else {
            break;
        };
        if hdr.len() < 8 {
            break;
        }
        let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let box_type = &hdr[4..8];

        let (header_len, box_size): (usize, usize) = if size32 == 0 {
            (8, bytes.len().saturating_sub(pos))
        } else if size32 == 1 {
            let Some(ext) = bytes.get(pos.saturating_add(8)..pos.saturating_add(16)) else {
                if box_type == b"uuid" || box_type == b"jumb" {
                    *saw_invalid_c2pa = true;
                }
                break;
            };
            if ext.len() < 8 {
                break;
            }
            let size64 = u64::from_be_bytes([
                ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7],
            ]);
            let Ok(sz) = usize::try_from(size64) else {
                break;
            };
            (16, sz)
        } else {
            (8, size32 as usize)
        };

        if box_size < header_len {
            if box_type == b"uuid" || box_type == b"jumb" {
                *saw_invalid_c2pa = true;
            }
            break;
        }
        let Some(box_end) = pos.checked_add(box_size) else {
            if box_type == b"uuid" || box_type == b"jumb" {
                *saw_invalid_c2pa = true;
            }
            break;
        };
        let Some(payload_start) = pos.checked_add(header_len) else {
            break;
        };
        let Some(payload) = bytes.get(payload_start..box_end) else {
            if box_type == b"uuid" || box_type == b"jumb" {
                *saw_invalid_c2pa = true;
            }
            break;
        };

        match box_type {
            b"uuid" => {
                if payload.len() >= 16 && payload[..16] == C2PA_ISOBMFF_UUID {
                    let rest = &payload[16..];
                    if rest.len() > MAX_JUMBF_PAYLOAD_BYTES || rest.is_empty() {
                        *saw_invalid_c2pa = true;
                    } else if let Some(jumbf_slice) = locate_jumb_in_uuid_payload(rest) {
                        jumbf_out.push(jumbf_slice.to_vec());
                    } else {
                        *saw_invalid_c2pa = true;
                    }
                }
            }
            b"jumb" => {
                let full_box = &bytes[pos..box_end];
                if full_box.len() > MAX_JUMBF_PAYLOAD_BYTES {
                    *saw_invalid_c2pa = true;
                } else {
                    jumbf_out.push(full_box.to_vec());
                }
            }
            b"meta" => {
                // FullBox has 4-byte version/flags before child boxes.
                if let Some(children) = payload.get(4..) {
                    scan_isobmff(children, depth + 1, jumbf_out, saw_invalid_c2pa);
                }
            }
            b"moov" | b"udta" | b"iprp" => {
                scan_isobmff(payload, depth + 1, jumbf_out, saw_invalid_c2pa);
            }
            _ => {}
        }

        pos = box_end;
    }
}

/// Locate the `jumb` superbox inside a C2PA ISOBMFF `uuid` box payload.
/// C2PA BMFF allows either a direct `jumb` box at offset 0 or a 4-byte version/flags +
/// null-terminated purpose string (e.g. `"manifest\0"`) + optional merkle/offset fields before `jumb`.
fn locate_jumb_in_uuid_payload(rest: &[u8]) -> Option<&[u8]> {
    if rest.len() >= 8 && &rest[4..8] == b"jumb" {
        return Some(rest);
    }
    // Check FullBox (4 bytes version/flags) followed directly by `jumb`.
    if rest.len() >= 12 && &rest[8..12] == b"jumb" {
        return Some(&rest[4..]);
    }
    // Bounded search in the first 256 bytes for a valid `jumb` box header.
    let limit = rest.len().min(256);
    for i in 4..limit {
        if rest.get(i..i + 4) == Some(b"jumb") {
            let start = i - 4;
            return Some(&rest[start..]);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// JUMBF / C2PA box parser + minimal pure-Rust CBOR decoder
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JumbfOutcome {
    Valid,
    Invalid,
    NotC2pa,
}

#[derive(Default)]
struct C2paScanState {
    saw_c2pa_marker: bool,
    saw_valid_box: bool,
    saw_structural_error: bool,
    generator: String,
    signer: String,
    title: String,
    ai_generated: bool,
    assertions: Vec<String>,
}

fn parse_c2pa_jumbf(data: &[u8], out: &mut AssetProvenance) -> JumbfOutcome {
    if data.len() < 8 || data.len() > MAX_JUMBF_PAYLOAD_BYTES {
        return JumbfOutcome::Invalid;
    }
    let mut state = C2paScanState::default();
    walk_jumbf_boxes(data, 0, &mut state);

    if state.saw_structural_error {
        return JumbfOutcome::Invalid;
    }
    if !state.saw_c2pa_marker {
        return JumbfOutcome::NotC2pa;
    }
    if !state.saw_valid_box {
        return JumbfOutcome::Invalid;
    }

    if !state.generator.is_empty() && out.c2pa_generator.is_empty() {
        out.c2pa_generator = truncate_field(&state.generator);
    }
    if !state.signer.is_empty() && out.c2pa_signer.is_empty() {
        out.c2pa_signer = truncate_field(&state.signer);
    }
    if !state.title.is_empty() && out.c2pa_title.is_empty() {
        out.c2pa_title = truncate_field(&state.title);
    }
    if state.ai_generated {
        out.c2pa_status = C2paStatus::AiGenerated;
        out.is_ai_generated = true;
    }
    if !state.assertions.is_empty() && out.c2pa_assertions_json.is_empty() {
        state.assertions.sort();
        state.assertions.dedup();
        if let Ok(json_str) = serde_json::to_string(&state.assertions) {
            out.c2pa_assertions_json = truncate_field(&json_str);
        }
    }
    JumbfOutcome::Valid
}

fn walk_jumbf_boxes(data: &[u8], depth: usize, state: &mut C2paScanState) {
    if depth >= MAX_BOX_DEPTH {
        return;
    }
    let mut pos: usize = 0;
    let mut current_label: Option<String> = None;

    for _ in 0..MAX_CONTAINER_ITEMS {
        if pos == data.len() {
            break;
        }
        let Some(hdr) = data.get(pos..pos.saturating_add(8)) else {
            state.saw_structural_error = true;
            break;
        };
        if hdr.len() < 8 {
            state.saw_structural_error = true;
            break;
        }
        let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let box_type = &hdr[4..8];

        let (header_len, box_size): (usize, usize) = if size32 == 0 {
            (8, data.len().saturating_sub(pos))
        } else if size32 == 1 {
            let Some(ext) = data.get(pos.saturating_add(8)..pos.saturating_add(16)) else {
                state.saw_structural_error = true;
                break;
            };
            if ext.len() < 8 {
                state.saw_structural_error = true;
                break;
            }
            let size64 = u64::from_be_bytes([
                ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7],
            ]);
            let Ok(sz) = usize::try_from(size64) else {
                state.saw_structural_error = true;
                break;
            };
            (16, sz)
        } else {
            (8, size32 as usize)
        };

        if box_size < header_len {
            state.saw_structural_error = true;
            break;
        }
        let Some(box_end) = pos.checked_add(box_size) else {
            state.saw_structural_error = true;
            break;
        };
        let Some(payload_start) = pos.checked_add(header_len) else {
            state.saw_structural_error = true;
            break;
        };
        let Some(payload) = data.get(payload_start..box_end) else {
            state.saw_structural_error = true;
            break;
        };

        state.saw_valid_box = true;

        match box_type {
            b"jumb" => {
                walk_jumbf_boxes(payload, depth + 1, state);
            }
            b"jumd" => {
                if payload.len() >= 17 {
                    let uuid = &payload[0..16];
                    let toggles = payload[16];
                    if is_c2pa_jumd_uuid(uuid) {
                        state.saw_c2pa_marker = true;
                    }
                    // Bit 1 (0x02) indicates a null-terminated UTF-8 label follows.
                    if toggles & 0x02 != 0
                        && let Some(label_area) = payload.get(17..)
                    {
                        let end = label_area
                            .iter()
                            .position(|&b| b == 0)
                            .unwrap_or(label_area.len());
                        let label = String::from_utf8_lossy(&label_area[..end])
                            .trim()
                            .to_owned();
                        if !label.is_empty() {
                            if label.starts_with("c2pa") || label.contains("c2pa.") {
                                state.saw_c2pa_marker = true;
                            }
                            if label.starts_with("c2pa.") || label.starts_with("stds.") {
                                state.assertions.push(label.clone());
                            }
                            current_label = Some(label);
                        }
                    }
                } else {
                    state.saw_structural_error = true;
                }
            }
            b"cbor" => {
                if let Some(val) = decode_cbor(payload) {
                    inspect_c2pa_value(&val, current_label.as_deref(), state);
                }
            }
            b"json" => {
                if let Ok(val) = serde_json::from_slice::<Value>(payload) {
                    inspect_c2pa_value(&val, current_label.as_deref(), state);
                }
            }
            b"c2cl" | b"c2as" | b"c2ma" => {
                state.saw_c2pa_marker = true;
                if let Some(val) = decode_cbor(payload) {
                    inspect_c2pa_value(&val, current_label.as_deref(), state);
                } else if let Ok(val) = serde_json::from_slice::<Value>(payload) {
                    inspect_c2pa_value(&val, current_label.as_deref(), state);
                }
            }
            _ => {}
        }

        pos = box_end;
    }
}

fn is_c2pa_jumd_uuid(uuid: &[u8]) -> bool {
    if uuid.len() != 16 {
        return false;
    }
    // C2PA JUMBF type UUIDs start with ASCII "c2pa", "c2ma", "c2cl", "c2as", "c2cs", "c2sh".
    matches!(
        &uuid[0..4],
        b"c2pa" | b"c2ma" | b"c2cl" | b"c2as" | b"c2cs" | b"c2sh"
    )
}

fn inspect_c2pa_value(val: &Value, label: Option<&str>, state: &mut C2paScanState) {
    if let Some(l) = label
        && (l.starts_with("c2pa") || l.starts_with("stds."))
    {
        state.saw_c2pa_marker = true;
    }
    inspect_c2pa_value_rec(val, 0, state);
}

fn inspect_c2pa_value_rec(val: &Value, depth: usize, state: &mut C2paScanState) {
    if depth >= MAX_CBOR_DEPTH {
        return;
    }
    match val {
        Value::String(s) => {
            if contains_ai_digital_source_type(s) {
                state.ai_generated = true;
                state.saw_c2pa_marker = true;
            }
        }
        Value::Array(items) => {
            for item in items.iter().take(MAX_CBOR_ITEMS) {
                inspect_c2pa_value_rec(item, depth + 1, state);
            }
        }
        Value::Object(map) => {
            if state.generator.is_empty() {
                if let Some(Value::String(cg)) = map.get("claim_generator")
                    && !cg.trim().is_empty()
                {
                    state.generator = cg.trim().to_owned();
                    state.saw_c2pa_marker = true;
                } else if let Some(info) = map.get("claim_generator_info")
                    && let Some(name) = extract_claim_generator_info_name(info)
                {
                    state.generator = name;
                    state.saw_c2pa_marker = true;
                }
            }
            if state.title.is_empty() {
                for key in ["dc:title", "title"] {
                    if let Some(Value::String(t)) = map.get(key)
                        && !t.trim().is_empty()
                    {
                        state.title = t.trim().to_owned();
                        break;
                    }
                }
            }
            if state.signer.is_empty() {
                for key in ["issuer", "common_name", "signer", "author"] {
                    if let Some(Value::String(s)) = map.get(key)
                        && !s.trim().is_empty()
                    {
                        state.signer = s.trim().to_owned();
                        break;
                    }
                }
                if state.signer.is_empty()
                    && let Some(Value::Object(sig)) = map.get("signature_info")
                {
                    for key in ["issuer", "common_name"] {
                        if let Some(Value::String(s)) = sig.get(key)
                            && !s.trim().is_empty()
                        {
                            state.signer = s.trim().to_owned();
                            break;
                        }
                    }
                }
            }
            for (k, v) in map {
                if (k == "digitalSourceType" || k == "softwareAgent" || k == "action")
                    && let Value::String(s) = v
                {
                    if contains_ai_digital_source_type(s) {
                        state.ai_generated = true;
                        state.saw_c2pa_marker = true;
                    }
                    if k == "action" && s.starts_with("c2pa.") {
                        state.assertions.push(s.clone());
                        state.saw_c2pa_marker = true;
                    }
                }
                inspect_c2pa_value_rec(v, depth + 1, state);
            }
        }
        _ => {}
    }
}

fn extract_claim_generator_info_name(info: &Value) -> Option<String> {
    match info {
        Value::Object(m) => {
            let name = m.get("name")?.as_str()?.trim();
            if name.is_empty() {
                return None;
            }
            if let Some(ver) = m
                .get("version")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                Some(format!("{name} {ver}"))
            } else {
                Some(name.to_owned())
            }
        }
        Value::Array(arr) => arr.iter().find_map(extract_claim_generator_info_name),
        _ => None,
    }
}

fn contains_ai_digital_source_type(s: &str) -> bool {
    s.contains("trainedAlgorithmicMedia") || s.contains("compositeWithTrainedAlgorithmicMedia")
}

// ---------------------------------------------------------------------------
// Minimal pure-Rust RFC 8949 CBOR decoder -> serde_json::Value
// ---------------------------------------------------------------------------

fn decode_cbor(bytes: &[u8]) -> Option<Value> {
    let mut cursor = 0usize;
    decode_cbor_value(bytes, &mut cursor, 0)
}

fn decode_cbor_uint(bytes: &[u8], cursor: &mut usize, ai: u8) -> Option<u64> {
    match ai {
        0..=23 => Some(u64::from(ai)),
        24 => {
            let &b = bytes.get(*cursor)?;
            *cursor = cursor.checked_add(1)?;
            Some(u64::from(b))
        }
        25 => {
            let slice = bytes.get(*cursor..cursor.checked_add(2)?)?;
            *cursor = cursor.checked_add(2)?;
            Some(u64::from(u16::from_be_bytes([slice[0], slice[1]])))
        }
        26 => {
            let slice = bytes.get(*cursor..cursor.checked_add(4)?)?;
            *cursor = cursor.checked_add(4)?;
            Some(u64::from(u32::from_be_bytes([
                slice[0], slice[1], slice[2], slice[3],
            ])))
        }
        27 => {
            let slice = bytes.get(*cursor..cursor.checked_add(8)?)?;
            *cursor = cursor.checked_add(8)?;
            Some(u64::from_be_bytes([
                slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
            ]))
        }
        _ => None,
    }
}

fn decode_cbor_value(bytes: &[u8], cursor: &mut usize, depth: usize) -> Option<Value> {
    if depth >= MAX_CBOR_DEPTH {
        return None;
    }
    let &ib = bytes.get(*cursor)?;
    *cursor = cursor.checked_add(1)?;
    let major = ib >> 5;
    let ai = ib & 0x1F;

    match major {
        0 => {
            let v = decode_cbor_uint(bytes, cursor, ai)?;
            Some(Value::from(v))
        }
        1 => {
            let v = decode_cbor_uint(bytes, cursor, ai)?;
            let neg = i128::from(v).checked_neg()?.checked_sub(1)?;
            if let Ok(i) = i64::try_from(neg) {
                Some(Value::from(i))
            } else {
                Some(Value::Null)
            }
        }
        2 => {
            // Byte string
            if ai == 31 {
                // Indefinite length byte string: skip chunks safely.
                for _ in 0..MAX_CBOR_ITEMS {
                    if bytes.get(*cursor) == Some(&0xFF) {
                        *cursor = cursor.checked_add(1)?;
                        break;
                    }
                    let _ = decode_cbor_value(bytes, cursor, depth + 1)?;
                }
                Some(Value::Null)
            } else {
                let len = usize::try_from(decode_cbor_uint(bytes, cursor, ai)?).ok()?;
                let end = cursor.checked_add(len)?;
                let slice = bytes.get(*cursor..end)?;
                *cursor = end;
                // Keep short UTF-8-safe summaries only; avoid bloating JSON with binary hashes.
                if slice.len() <= 256
                    && let Ok(s) = std::str::from_utf8(slice)
                {
                    Some(Value::String(s.to_owned()))
                } else {
                    Some(Value::Null)
                }
            }
        }
        3 => {
            // Text string
            if ai == 31 {
                let mut out = String::new();
                for _ in 0..MAX_CBOR_ITEMS {
                    if bytes.get(*cursor) == Some(&0xFF) {
                        *cursor = cursor.checked_add(1)?;
                        break;
                    }
                    if let Value::String(piece) = decode_cbor_value(bytes, cursor, depth + 1)?
                        && out.len().saturating_add(piece.len()) <= MAX_FIELD_BYTES
                    {
                        out.push_str(&piece);
                    }
                }
                Some(Value::String(out))
            } else {
                let len = usize::try_from(decode_cbor_uint(bytes, cursor, ai)?).ok()?;
                let end = cursor.checked_add(len)?;
                let slice = bytes.get(*cursor..end)?;
                *cursor = end;
                Some(Value::String(String::from_utf8_lossy(slice).into_owned()))
            }
        }
        4 => {
            // Array
            let mut arr = Vec::new();
            if ai == 31 {
                for _ in 0..MAX_CBOR_ITEMS {
                    if bytes.get(*cursor) == Some(&0xFF) {
                        *cursor = cursor.checked_add(1)?;
                        break;
                    }
                    arr.push(decode_cbor_value(bytes, cursor, depth + 1)?);
                }
            } else {
                let len = usize::try_from(decode_cbor_uint(bytes, cursor, ai)?).ok()?;
                if len > MAX_CBOR_ITEMS {
                    return None;
                }
                arr.reserve(len);
                for _ in 0..len {
                    arr.push(decode_cbor_value(bytes, cursor, depth + 1)?);
                }
            }
            Some(Value::Array(arr))
        }
        5 => {
            // Map
            let mut map = serde_json::Map::new();
            if ai == 31 {
                for _ in 0..MAX_CBOR_ITEMS {
                    if bytes.get(*cursor) == Some(&0xFF) {
                        *cursor = cursor.checked_add(1)?;
                        break;
                    }
                    let k = decode_cbor_value(bytes, cursor, depth + 1)?;
                    let v = decode_cbor_value(bytes, cursor, depth + 1)?;
                    if let Value::String(ks) = k {
                        map.insert(ks, v);
                    }
                }
            } else {
                let len = usize::try_from(decode_cbor_uint(bytes, cursor, ai)?).ok()?;
                if len > MAX_CBOR_ITEMS {
                    return None;
                }
                for _ in 0..len {
                    let k = decode_cbor_value(bytes, cursor, depth + 1)?;
                    let v = decode_cbor_value(bytes, cursor, depth + 1)?;
                    if let Value::String(ks) = k {
                        map.insert(ks, v);
                    }
                }
            }
            Some(Value::Object(map))
        }
        6 => {
            // Semantic tag: consume tag number and decode tagged item.
            let _tag = decode_cbor_uint(bytes, cursor, ai)?;
            decode_cbor_value(bytes, cursor, depth + 1)
        }
        7 => match ai {
            20 => Some(Value::Bool(false)),
            21 => Some(Value::Bool(true)),
            22 | 23 => Some(Value::Null),
            24 => {
                let _ = bytes.get(*cursor)?;
                *cursor = cursor.checked_add(1)?;
                Some(Value::Null)
            }
            25 => {
                // IEEE 754 float16
                let slice = bytes.get(*cursor..cursor.checked_add(2)?)?;
                *cursor = cursor.checked_add(2)?;
                let bits = u16::from_be_bytes([slice[0], slice[1]]);
                let f = half::f16::from_bits(bits).to_f64();
                Some(serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number))
            }
            26 => {
                // IEEE 754 float32
                let slice = bytes.get(*cursor..cursor.checked_add(4)?)?;
                *cursor = cursor.checked_add(4)?;
                let f = f32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]) as f64;
                Some(serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number))
            }
            27 => {
                // IEEE 754 float64
                let slice = bytes.get(*cursor..cursor.checked_add(8)?)?;
                *cursor = cursor.checked_add(8)?;
                let f = f64::from_be_bytes([
                    slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
                ]);
                Some(serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number))
            }
            _ => None,
        },
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// AI generation metadata parsers (A1111, ComfyUI, InvokeAI, Craft/ArtCraft)
// ---------------------------------------------------------------------------

fn parse_ai_kv_chunks(chunks: &[(String, String)], out: &mut AssetProvenance) {
    for (key, value) in chunks {
        let lower = key.to_ascii_lowercase();
        if lower == "parameters" {
            parse_a1111_parameters(value, out);
        } else if lower == "prompt" {
            parse_comfyui_prompt_json(value, out);
        } else if lower == "workflow" {
            // ComfyUI workflow JSON confirms ComfyUI even when `prompt` chunk is omitted.
            if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(value)
                && obj.contains_key("nodes")
            {
                out.is_ai_generated = true;
                if out.ai_generator.is_empty() {
                    out.ai_generator = "ComfyUI".to_owned();
                }
            }
        } else if lower == "invokeai_metadata" || lower == "sd-metadata" {
            parse_invokeai_json(value, out);
        } else if lower == "craft:ai"
            || lower == "artcraft"
            || lower == "artcraft_metadata"
            || lower == "craft_ai_metadata"
        {
            parse_craft_ai_json(value, out);
        }
    }
}

fn inspect_raw_text_blob(blob: &str, out: &mut AssetProvenance) {
    if contains_ai_digital_source_type(blob) {
        out.is_ai_generated = true;
        if out.has_c2pa && out.c2pa_status == C2paStatus::Present {
            out.c2pa_status = C2paStatus::AiGenerated;
        }
    }
    if out.ai_prompt.is_empty() && blob.contains("Steps:") && blob.contains("Sampler:") {
        parse_a1111_parameters(blob, out);
    }
    if out.ai_generator.is_empty()
        && let Some(json_start) = blob.find('{')
        && let Some(json_end) = blob.rfind('}')
        && json_end > json_start
    {
        let slice = &blob[json_start..=json_end];
        if slice.contains("\"class_type\"") {
            parse_comfyui_prompt_json(slice, out);
        } else if slice.contains("\"invokeai\"") || slice.contains("\"positive_prompt\"") {
            parse_invokeai_json(slice, out);
        } else if slice.contains("\"artcraft\"") || slice.contains("\"craft_ai\"") {
            parse_craft_ai_json(slice, out);
        }
    }
}

/// Parse Automatic1111 / Forge / SD.Next `parameters` block.
pub fn parse_a1111_parameters(raw: &str, out: &mut AssetProvenance) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    if lines.is_empty() {
        return;
    }

    // Locate the key-value parameter line (usually the last line containing "Steps:").
    let param_line_idx = lines.iter().rposition(|line| {
        line.contains("Steps:") && (line.contains("Sampler:") || line.contains("Seed:"))
    });
    let Some(param_idx) = param_line_idx else {
        return;
    };

    out.is_ai_generated = true;
    if out.ai_generator.is_empty() {
        if trimmed.contains("Forge") {
            out.ai_generator = "Forge".to_owned();
        } else {
            out.ai_generator = "Automatic1111".to_owned();
        }
    }

    let before_params = lines[..param_idx].join("\n");
    if let Some(neg_pos) = before_params.find("Negative prompt:") {
        let pos_part = before_params[..neg_pos].trim();
        let neg_part = before_params[neg_pos + "Negative prompt:".len()..].trim();
        if !pos_part.is_empty() && out.ai_prompt.is_empty() {
            out.ai_prompt = truncate_field(pos_part);
        }
        if !neg_part.is_empty() && out.ai_negative_prompt.is_empty() {
            out.ai_negative_prompt = truncate_field(neg_part);
        }
    } else if !before_params.trim().is_empty() && out.ai_prompt.is_empty() {
        out.ai_prompt = truncate_field(&before_params);
    }

    let param_line = lines[param_idx];
    for pair in split_a1111_pairs(param_line) {
        let Some((k, v)) = pair.split_once(':') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim().trim_matches('"');
        match key.as_str() {
            "steps" => {
                if out.ai_steps.is_none() {
                    out.ai_steps = val.parse::<u32>().ok();
                }
            }
            "sampler" => {
                if out.ai_sampler.is_empty() && !val.is_empty() {
                    out.ai_sampler = truncate_field(val);
                }
            }
            "cfg scale" => {
                if out.ai_cfg_scale.is_none()
                    && let Ok(f) = val.parse::<f32>()
                    && f.is_finite()
                {
                    out.ai_cfg_scale = Some(f);
                }
            }
            "seed" => {
                if out.ai_seed.is_empty() && !val.is_empty() {
                    out.ai_seed = truncate_field(val);
                }
            }
            "model" if out.ai_model.is_empty() && !val.is_empty() => {
                out.ai_model = truncate_field(val);
            }
            _ => {}
        }
    }
}

fn split_a1111_pairs(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                out.push(&line[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start < line.len() {
        out.push(&line[start..]);
    }
    out
}

/// Parse ComfyUI `prompt` JSON graph.
pub fn parse_comfyui_prompt_json(raw: &str, out: &mut AssetProvenance) {
    let Ok(Value::Object(nodes)) = serde_json::from_str::<Value>(raw) else {
        return;
    };
    let mut looks_like_comfy = false;
    let mut pos_ref: Option<String> = None;
    let mut neg_ref: Option<String> = None;
    let mut clip_texts: Vec<(String, String)> = Vec::new();

    for (node_id, node_val) in &nodes {
        let Some(obj) = node_val.as_object() else {
            continue;
        };
        let Some(class_type) = obj.get("class_type").and_then(Value::as_str) else {
            continue;
        };
        looks_like_comfy = true;
        let Some(inputs) = obj.get("inputs").and_then(Value::as_object) else {
            continue;
        };

        if class_type.contains("KSampler") || class_type == "SamplerCustom" {
            if out.ai_seed.is_empty()
                && let Some(seed_val) = inputs.get("seed").or_else(|| inputs.get("noise_seed"))
            {
                if let Some(n) = seed_val.as_i64() {
                    out.ai_seed = n.to_string();
                } else if let Some(n) = seed_val.as_u64() {
                    out.ai_seed = n.to_string();
                } else if let Some(s) = seed_val.as_str() {
                    out.ai_seed = truncate_field(s);
                }
            }
            if out.ai_steps.is_none()
                && let Some(steps) = inputs.get("steps").and_then(Value::as_u64)
            {
                out.ai_steps = u32::try_from(steps).ok();
            }
            if out.ai_cfg_scale.is_none()
                && let Some(cfg) = inputs.get("cfg").and_then(Value::as_f64)
                && cfg.is_finite()
            {
                out.ai_cfg_scale = Some(cfg as f32);
            }
            if out.ai_sampler.is_empty()
                && let Some(sampler) = inputs.get("sampler_name").and_then(Value::as_str)
            {
                out.ai_sampler = truncate_field(sampler);
            }
            if pos_ref.is_none() {
                pos_ref = extract_comfy_node_ref(inputs.get("positive"));
            }
            if neg_ref.is_none() {
                neg_ref = extract_comfy_node_ref(inputs.get("negative"));
            }
        } else if class_type.contains("CheckpointLoader") || class_type == "UNETLoader" {
            if out.ai_model.is_empty()
                && let Some(model) = inputs
                    .get("ckpt_name")
                    .or_else(|| inputs.get("unet_name"))
                    .and_then(Value::as_str)
            {
                out.ai_model = truncate_field(model);
            }
        } else if class_type.contains("CLIPTextEncode")
            && let Some(text) = inputs.get("text").and_then(Value::as_str)
        {
            clip_texts.push((node_id.clone(), text.trim().to_owned()));
        }
    }

    if !looks_like_comfy {
        return;
    }
    out.is_ai_generated = true;
    if out.ai_generator.is_empty() {
        out.ai_generator = "ComfyUI".to_owned();
    }

    if let Some(ref pid) = pos_ref
        && out.ai_prompt.is_empty()
        && let Some((_, text)) = clip_texts.iter().find(|(id, _)| id == pid)
        && !text.is_empty()
    {
        out.ai_prompt = truncate_field(text);
    }
    if let Some(ref nid) = neg_ref
        && out.ai_negative_prompt.is_empty()
        && let Some((_, text)) = clip_texts.iter().find(|(id, _)| id == nid)
        && !text.is_empty()
    {
        out.ai_negative_prompt = truncate_field(text);
    }
    // Fallback if KSampler didn't link directly to CLIPTextEncode.
    if out.ai_prompt.is_empty()
        && let Some((_, text)) = clip_texts.first()
        && !text.is_empty()
    {
        out.ai_prompt = truncate_field(text);
    }
}

fn extract_comfy_node_ref(val: Option<&Value>) -> Option<String> {
    let arr = val?.as_array()?;
    let first = arr.first()?;
    if let Some(s) = first.as_str() {
        Some(s.to_owned())
    } else {
        first.as_u64().map(|n| n.to_string())
    }
}

/// Parse InvokeAI `invokeai_metadata` JSON.
pub fn parse_invokeai_json(raw: &str, out: &mut AssetProvenance) {
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(raw) else {
        return;
    };
    out.is_ai_generated = true;
    if out.ai_generator.is_empty() {
        out.ai_generator = "InvokeAI".to_owned();
    }
    if out.ai_prompt.is_empty()
        && let Some(p) = obj
            .get("positive_prompt")
            .or_else(|| obj.get("prompt"))
            .and_then(Value::as_str)
    {
        out.ai_prompt = truncate_field(p);
    }
    if out.ai_negative_prompt.is_empty()
        && let Some(n) = obj.get("negative_prompt").and_then(Value::as_str)
    {
        out.ai_negative_prompt = truncate_field(n);
    }
    if out.ai_seed.is_empty()
        && let Some(s) = obj.get("seed")
    {
        if let Some(n) = s.as_i64() {
            out.ai_seed = n.to_string();
        } else if let Some(n) = s.as_u64() {
            out.ai_seed = n.to_string();
        } else if let Some(st) = s.as_str() {
            out.ai_seed = truncate_field(st);
        }
    }
    if out.ai_steps.is_none()
        && let Some(steps) = obj.get("steps").and_then(Value::as_u64)
    {
        out.ai_steps = u32::try_from(steps).ok();
    }
    if out.ai_cfg_scale.is_none()
        && let Some(cfg) = obj.get("cfg_scale").and_then(Value::as_f64)
        && cfg.is_finite()
    {
        out.ai_cfg_scale = Some(cfg as f32);
    }
    if out.ai_sampler.is_empty()
        && let Some(sampler) = obj
            .get("scheduler")
            .or_else(|| obj.get("sampler"))
            .and_then(Value::as_str)
    {
        out.ai_sampler = truncate_field(sampler);
    }
    if out.ai_model.is_empty() {
        if let Some(name) = obj
            .get("model")
            .and_then(Value::as_object)
            .and_then(|m| m.get("name").or_else(|| m.get("model_name")))
            .and_then(Value::as_str)
        {
            out.ai_model = truncate_field(name);
        } else if let Some(name) = obj.get("model_name").and_then(Value::as_str) {
            out.ai_model = truncate_field(name);
        }
    }
}

/// Parse Craft / ArtCraft AI generation JSON chunk.
pub fn parse_craft_ai_json(raw: &str, out: &mut AssetProvenance) {
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(raw) else {
        return;
    };
    out.is_ai_generated = true;
    if out.ai_generator.is_empty() {
        let generator = obj
            .get("generator")
            .or_else(|| obj.get("app"))
            .and_then(Value::as_str)
            .unwrap_or("ArtCraft");
        out.ai_generator = truncate_field(generator);
    }
    if out.ai_model.is_empty()
        && let Some(m) = obj.get("model").and_then(Value::as_str)
    {
        out.ai_model = truncate_field(m);
    }
    if out.ai_prompt.is_empty()
        && let Some(p) = obj.get("prompt").and_then(Value::as_str)
    {
        out.ai_prompt = truncate_field(p);
    }
    if out.ai_negative_prompt.is_empty()
        && let Some(n) = obj.get("negative_prompt").and_then(Value::as_str)
    {
        out.ai_negative_prompt = truncate_field(n);
    }
    if out.ai_seed.is_empty()
        && let Some(s) = obj.get("seed")
    {
        if let Some(n) = s.as_i64() {
            out.ai_seed = n.to_string();
        } else if let Some(n) = s.as_u64() {
            out.ai_seed = n.to_string();
        } else if let Some(st) = s.as_str() {
            out.ai_seed = truncate_field(st);
        }
    }
    if out.ai_steps.is_none()
        && let Some(steps) = obj.get("steps").and_then(Value::as_u64)
    {
        out.ai_steps = u32::try_from(steps).ok();
    }
    if out.ai_cfg_scale.is_none()
        && let Some(cfg) = obj
            .get("cfg_scale")
            .or_else(|| obj.get("cfg"))
            .and_then(Value::as_f64)
        && cfg.is_finite()
    {
        out.ai_cfg_scale = Some(cfg as f32);
    }
    if out.ai_sampler.is_empty()
        && let Some(sampler) = obj.get("sampler").and_then(Value::as_str)
    {
        out.ai_sampler = truncate_field(sampler);
    }
}

/// Extract printable UTF-8/ASCII runs from binary EXIF blobs for fallback inspection.
fn extract_ascii_runs(data: &[u8]) -> Option<String> {
    let mut out = String::new();
    let mut current = String::new();
    for &b in data.iter().take(65_536) {
        if (0x20..=0x7E).contains(&b) || b == b'\n' || b == b'\t' {
            current.push(b as char);
        } else {
            if current.len() >= 12 {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&current);
                if out.len() >= MAX_FIELD_BYTES {
                    break;
                }
            }
            current.clear();
        }
    }
    if current.len() >= 12 && out.len() < MAX_FIELD_BYTES {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&current);
    }
    if out.is_empty() { None } else { Some(out) }
}
