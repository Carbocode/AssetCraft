//! Hardware-accelerated AVIF and HEIF/HEIC still-image decoding via [`HybridVideoDecoder`].
//!
//! Parses the ISOBMFF `meta` container (`ftyp`, `pitm`, `iinf`/`infe`, `iloc`, `idat`, `iref`,
//! `iprp`/`ipco`/`ipma`, `ispe`, `av1C`, `hvcC`, `irot`, `imir`, `colr` `nclx`, `pixi`, `clap`,
//! `auxC`) in pure safe Rust and routes single-frame `av01` (AVIF) and `hvc1`/`hev1` (HEIF/HEIC)
//! primary items through [`HybridVideoDecoder`].
//!
//! Complex container features that require full image-codec compositing (grids, overlays, alpha
//! auxiliary planes, clean-aperture crops, protected items, or unsupported pixel formats) return a
//! descriptive `Err` so callers can fall back cleanly to `craft::image_codecs`.

use std::collections::HashMap;

use craft::media::isobmff::boxes::{BoxIter, Reader};
use craft::media::isobmff::{Av1Config, FourCc, HevcConfig};
use craft::media::{CodecId, CodecParams};
use craft::video::frame::{ColorTags, VideoFrame};

use crate::{DecoderBackend, HybridVideoDecoder};

const MAX_BOXES: usize = 4096;
const MAX_ITEMS: usize = 4096;
const MAX_PROPERTIES: usize = 4096;
const MAX_EXTENTS: usize = 1024;
const MAX_ITEM_BYTES: usize = 256 << 20;

const ALPHA_URN_MPEG: &str = "urn:mpeg:mpegB:cicp:systems:auxiliary:alpha";
const ALPHA_URN_HEVC: &str = "urn:mpeg:hevc:2015:auxid:1";

/// A still image decoded from an AVIF or HEIF/HEIC container.
#[derive(Clone, Debug)]
pub struct DecodedStillImage {
    /// Decoded planar frame (with `colr` `nclx` tags applied when present).
    pub frame: VideoFrame,
    /// Counter-clockwise rotation in 90-degree increments (`irot & 0x03`: 0, 1, 2, or 3).
    pub rotation: u8,
    /// Optional mirror axis (`imir & 0x01`: `Some(0)` or `Some(1)`).
    pub mirror: Option<u8>,
    /// Backend that actually decoded the frame (hardware or software fallback).
    pub backend: DecoderBackend,
}

/// Decodes a single-image AVIF (`av01`) or HEIF/HEIC (`hvc1`/`hev1`) container using
/// [`HybridVideoDecoder`].
///
/// Returns `Err` for non-AVIF/HEIF inputs, malformed containers, or images requiring software
/// compositing (grid items, alpha auxiliary items, clean-aperture crops, or unsupported pixel
/// formats) so callers can fall back to `craft::image_codecs`.
pub fn decode_avif_or_heif(bytes: &[u8]) -> Result<DecodedStillImage, String> {
    let parsed = parse_still_image_container(bytes)?;

    let params = CodecParams::new(parsed.codec)
        .with_size(parsed.width, parsed.height)
        .with_extradata(parsed.codec_config);

    let mut decoder = HybridVideoDecoder::open(&params, 1)
        .map_err(|err| format!("failed to open still-image decoder: {err}"))?;

    let mut frames = decoder
        .decode(&parsed.item_bytes, 0)
        .map_err(|err| format!("failed to decode still-image bitstream: {err}"))?;
    frames.extend(
        decoder
            .flush()
            .map_err(|err| format!("failed to flush still-image decoder: {err}"))?,
    );

    let backend = decoder.backend();
    let mut frame = frames
        .into_iter()
        .next()
        .ok_or_else(|| "decoder produced no frame for still image".to_string())?;

    if frame.alpha().is_some() {
        return Err("decoded still image contains an alpha plane; use software fallback".into());
    }
    if frame.width() == 0 || frame.height() == 0 {
        return Err("decoded still image has zero dimensions".into());
    }
    if !(8..=12).contains(&frame.bit_depth()) {
        return Err(format!(
            "unsupported decoded bit depth {}; use software fallback",
            frame.bit_depth()
        ));
    }

    if let Some(nclx) = parsed.nclx {
        apply_nclx_tags(&mut frame.color, nclx);
    }

    Ok(DecodedStillImage {
        frame,
        rotation: parsed.rotation,
        mirror: parsed.mirror,
        backend,
    })
}

fn apply_nclx_tags(dst: &mut ColorTags, nclx: ColorTags) {
    if nclx.primaries != 2 {
        dst.primaries = nclx.primaries;
    }
    if nclx.transfer != 2 {
        dst.transfer = nclx.transfer;
    }
    if nclx.matrix != 2 {
        dst.matrix = nclx.matrix;
    }
    dst.full_range = nclx.full_range;
}

#[derive(Debug)]
struct ParsedStillImage {
    codec: CodecId,
    width: u32,
    height: u32,
    codec_config: Vec<u8>,
    item_bytes: Vec<u8>,
    rotation: u8,
    mirror: Option<u8>,
    nclx: Option<ColorTags>,
}

#[derive(Clone, Debug)]
struct ItemInfo {
    item_type: FourCc,
    protection_index: u16,
}

#[derive(Clone, Copy, Debug)]
struct ItemExtent {
    offset: u64,
    length: u64,
}

#[derive(Clone, Debug)]
struct ItemLocation {
    construction_method: u8,
    data_reference_index: u16,
    base_offset: u64,
    extents: Vec<ItemExtent>,
}

#[derive(Clone, Debug)]
enum Property {
    Ispe { width: u32, height: u32 },
    Av1C(Vec<u8>),
    HvcC(Vec<u8>),
    Irot(u8),
    Imir(u8),
    ColrNclx(ColorTags),
    AuxC(String),
    Pixi(Vec<u8>),
    Clap,
    Other,
}

#[derive(Clone, Debug)]
struct ItemReference {
    kind: FourCc,
    from_item_id: u32,
    to_item_ids: Vec<u32>,
}

fn is_still_image_brand(brand: FourCc) -> bool {
    matches!(
        &brand.0,
        b"avif"
            | b"avis"
            | b"heic"
            | b"heix"
            | b"hevc"
            | b"hevx"
            | b"mif1"
            | b"msf1"
            | b"miaf"
            | b"heif"
    )
}

fn parse_ftyp(payload: &[u8]) -> Result<bool, String> {
    let mut r = Reader::labeled(payload, "ftyp");
    let major = r.fourcc().map_err(|e| format!("invalid ftyp box: {e}"))?;
    let _minor = r.u32().map_err(|e| format!("invalid ftyp box: {e}"))?;
    if is_still_image_brand(major) {
        return Ok(true);
    }
    while r.remaining() >= 4 {
        let compat = r.fourcc().map_err(|e| format!("invalid ftyp box: {e}"))?;
        if is_still_image_brand(compat) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn parse_still_image_container(bytes: &[u8]) -> Result<ParsedStillImage, String> {
    let mut saw_ftyp = false;
    let mut brand_ok = false;
    let mut meta_payload: Option<&[u8]> = None;

    for (count, box_res) in BoxIter::new(bytes).enumerate() {
        if count >= MAX_BOXES {
            return Err("ISOBMFF container exceeds top-level box limit".into());
        }
        let b = box_res.map_err(|e| format!("invalid top-level ISOBMFF box: {e}"))?;
        if b.kind == b"ftyp" {
            saw_ftyp = true;
            brand_ok = parse_ftyp(b.payload)?;
        } else if b.kind == b"meta" && meta_payload.is_none() {
            meta_payload = Some(b.payload);
        }
    }

    if !saw_ftyp || !brand_ok {
        return Err("not an AVIF or HEIF still-image container".into());
    }
    let meta = meta_payload.ok_or_else(|| "missing top-level meta box".to_string())?;
    parse_meta_box(bytes, meta)
}

fn parse_meta_box(file_bytes: &[u8], meta_payload: &[u8]) -> Result<ParsedStillImage, String> {
    let mut r = Reader::labeled(meta_payload, "meta");
    let (version, _flags) = r
        .full_header()
        .map_err(|e| format!("invalid meta full-box header: {e}"))?;
    if version != 0 {
        return Err(format!("unsupported meta box version {version}"));
    }

    let mut primary_id: Option<u32> = None;
    let mut items: HashMap<u32, ItemInfo> = HashMap::new();
    let mut locations: HashMap<u32, ItemLocation> = HashMap::new();
    let mut idat_payload: Option<&[u8]> = None;
    let mut properties: Vec<Property> = Vec::new();
    let mut associations: HashMap<u32, Vec<usize>> = HashMap::new();
    let mut references: Vec<ItemReference> = Vec::new();

    let mut total_extents = 0usize;
    for (count, box_res) in BoxIter::new(r.rest()).enumerate() {
        if count >= MAX_BOXES {
            return Err("meta box exceeds child box limit".into());
        }
        let b = box_res.map_err(|e| format!("invalid box inside meta: {e}"))?;
        match &b.kind.0 {
            b"hdlr" => parse_hdlr(b.payload)?,
            b"pitm" => primary_id = Some(parse_pitm(b.payload)?),
            b"iinf" => parse_iinf(b.payload, &mut items)?,
            b"iloc" => parse_iloc(b.payload, &mut locations, &mut total_extents)?,
            b"idat" => idat_payload = Some(b.payload),
            b"iprp" => parse_iprp(b.payload, &mut properties, &mut associations)?,
            b"iref" => parse_iref(b.payload, &mut references)?,
            _ => {}
        }
    }

    let primary_id = primary_id.ok_or_else(|| "missing primary item (pitm) box".to_string())?;
    let primary_info = items
        .get(&primary_id)
        .ok_or_else(|| format!("primary item {primary_id} not found in iinf"))?;

    if primary_info.protection_index != 0 {
        return Err("protected/encrypted primary item requires software fallback".into());
    }

    let codec = match &primary_info.item_type.0 {
        b"av01" => CodecId::Av1,
        b"hvc1" | b"hev1" => CodecId::Hevc,
        b"grid" => return Err("grid image requires software fallback".into()),
        b"iovl" => return Err("image overlay (iovl) requires software fallback".into()),
        b"iden" => return Err("derived identity (iden) image requires software fallback".into()),
        _ => {
            return Err(format!(
                "unsupported primary item type '{}'; use software fallback",
                primary_info.item_type
            ));
        }
    };

    // Reject if the primary item has an alpha auxiliary item or premultiplied alpha reference.
    if has_alpha_auxiliary(primary_id, &references, &properties, &associations) {
        return Err("image with alpha auxiliary item requires software fallback".into());
    }

    // Collect properties associated with the primary item.
    let mut ispe: Option<(u32, u32)> = None;
    let mut av1c: Option<Vec<u8>> = None;
    let mut hvcc: Option<Vec<u8>> = None;
    let mut rotation: u8 = 0;
    let mut mirror: Option<u8> = None;
    let mut nclx: Option<ColorTags> = None;

    if let Some(prop_indices) = associations.get(&primary_id) {
        for &idx in prop_indices {
            let Some(prop) = idx.checked_sub(1).and_then(|i| properties.get(i)) else {
                return Err(format!(
                    "item property index {idx} out of range (ipco has {} entries)",
                    properties.len()
                ));
            };
            match prop {
                Property::Ispe { width, height } => ispe = Some((*width, *height)),
                Property::Av1C(data) => av1c = Some(data.clone()),
                Property::HvcC(data) => hvcc = Some(data.clone()),
                Property::Irot(angle) => rotation = *angle,
                Property::Imir(axis) => mirror = Some(*axis),
                Property::ColrNclx(tags) => nclx = Some(*tags),
                Property::Clap => {
                    return Err("clean aperture (clap) crop requires software fallback".into());
                }
                Property::Pixi(bits) => validate_pixi(bits)?,
                Property::AuxC(_) | Property::Other => {}
            }
        }
    }

    let (width, height) =
        ispe.ok_or_else(|| "missing image spatial extents (ispe) property".to_string())?;
    if width == 0 || height == 0 {
        return Err(format!(
            "invalid ispe dimensions {width}x{height} for primary item"
        ));
    }

    let codec_config = match codec {
        CodecId::Av1 => {
            let cfg_bytes =
                av1c.ok_or_else(|| "missing av1C property for av01 primary item".to_string())?;
            validate_av1_config(&cfg_bytes)?;
            cfg_bytes
        }
        CodecId::Hevc => {
            let cfg_bytes =
                hvcc.ok_or_else(|| "missing hvcC property for HEVC primary item".to_string())?;
            validate_hevc_config(&cfg_bytes)?;
            cfg_bytes
        }
        _ => unreachable!(),
    };

    let loc = locations
        .get(&primary_id)
        .ok_or_else(|| format!("primary item {primary_id} not found in iloc"))?;
    let item_bytes = extract_item_bytes(file_bytes, idat_payload, loc)?;
    if item_bytes.is_empty() {
        return Err("primary item payload is empty".into());
    }

    Ok(ParsedStillImage {
        codec,
        width,
        height,
        codec_config,
        item_bytes,
        rotation,
        mirror,
        nclx,
    })
}

fn has_alpha_auxiliary(
    primary_id: u32,
    references: &[ItemReference],
    properties: &[Property],
    associations: &HashMap<u32, Vec<usize>>,
) -> bool {
    for iref in references {
        if iref.kind == b"prem" && iref.from_item_id == primary_id {
            return true;
        }
        if iref.kind == b"auxl"
            && iref.to_item_ids.contains(&primary_id)
            && let Some(prop_indices) = associations.get(&iref.from_item_id)
        {
            for &idx in prop_indices {
                if let Some(Property::AuxC(urn)) =
                    idx.checked_sub(1).and_then(|i| properties.get(i))
                    && (urn == ALPHA_URN_MPEG || urn == ALPHA_URN_HEVC)
                {
                    return true;
                }
            }
        }
    }
    false
}

fn validate_pixi(bits_per_channel: &[u8]) -> Result<(), String> {
    if !matches!(bits_per_channel.len(), 1 | 3) {
        return Err(format!(
            "unsupported pixel channel count {} in pixi; use software fallback",
            bits_per_channel.len()
        ));
    }
    if bits_per_channel.iter().any(|&b| !(8..=12).contains(&b)) {
        return Err(format!(
            "unsupported bit depth in pixi ({bits_per_channel:?}); use software fallback"
        ));
    }
    Ok(())
}

fn validate_av1_config(bytes: &[u8]) -> Result<(), String> {
    let cfg = Av1Config::parse(bytes).map_err(|e| format!("invalid av1C configuration: {e}"))?;
    if cfg.twelve_bit {
        return Err("12-bit AV1 still image requires software fallback".into());
    }
    Ok(())
}

fn validate_hevc_config(bytes: &[u8]) -> Result<(), String> {
    let cfg = HevcConfig::parse(bytes).map_err(|e| format!("invalid hvcC configuration: {e}"))?;
    if cfg.bit_depth_luma > 10 || cfg.bit_depth_chroma > 10 {
        return Err(format!(
            "unsupported HEVC bit depth ({}/{}) requires software fallback",
            cfg.bit_depth_luma, cfg.bit_depth_chroma
        ));
    }
    Ok(())
}

fn parse_hdlr(payload: &[u8]) -> Result<(), String> {
    let mut r = Reader::labeled(payload, "hdlr");
    let (_version, _flags) = r
        .full_header()
        .map_err(|e| format!("invalid hdlr box: {e}"))?;
    let _pre_defined = r.u32().map_err(|e| format!("invalid hdlr box: {e}"))?;
    let handler_type = r.fourcc().map_err(|e| format!("invalid hdlr box: {e}"))?;
    if handler_type != b"pict" {
        return Err(format!(
            "meta handler '{handler_type}' is not 'pict'; use software fallback"
        ));
    }
    Ok(())
}

fn parse_pitm(payload: &[u8]) -> Result<u32, String> {
    let mut r = Reader::labeled(payload, "pitm");
    let (version, _flags) = r
        .full_header()
        .map_err(|e| format!("invalid pitm box: {e}"))?;
    if version == 0 {
        r.u16()
            .map(u32::from)
            .map_err(|e| format!("invalid pitm v0 box: {e}"))
    } else {
        r.u32().map_err(|e| format!("invalid pitm v1 box: {e}"))
    }
}

fn parse_iinf(payload: &[u8], items: &mut HashMap<u32, ItemInfo>) -> Result<(), String> {
    let mut r = Reader::labeled(payload, "iinf");
    let (version, _flags) = r
        .full_header()
        .map_err(|e| format!("invalid iinf box: {e}"))?;
    let entry_count = if version == 0 {
        usize::from(r.u16().map_err(|e| format!("invalid iinf v0 count: {e}"))?)
    } else {
        usize::try_from(r.u32().map_err(|e| format!("invalid iinf v1 count: {e}"))?)
            .map_err(|_| "iinf entry count overflow".to_string())?
    };
    if entry_count > MAX_ITEMS {
        return Err(format!("iinf entry count {entry_count} exceeds limit"));
    }

    for (count, box_res) in BoxIter::new(r.rest()).enumerate() {
        if count >= MAX_ITEMS {
            return Err("iinf contains too many infe boxes".into());
        }
        let b = box_res.map_err(|e| format!("invalid infe box in iinf: {e}"))?;
        if b.kind != b"infe" {
            continue;
        }
        let mut ir = Reader::labeled(b.payload, "infe");
        let (infe_ver, _infe_flags) = ir
            .full_header()
            .map_err(|e| format!("invalid infe header: {e}"))?;
        let (item_id, protection_index, item_type) = match infe_ver {
            2 => {
                let id = u32::from(ir.u16().map_err(|e| format!("invalid infe v2 id: {e}"))?);
                let prot = ir.u16().map_err(|e| format!("invalid infe v2 prot: {e}"))?;
                let ty = ir
                    .fourcc()
                    .map_err(|e| format!("invalid infe v2 type: {e}"))?;
                (id, prot, ty)
            }
            3 => {
                let id = ir.u32().map_err(|e| format!("invalid infe v3 id: {e}"))?;
                let prot = ir.u16().map_err(|e| format!("invalid infe v3 prot: {e}"))?;
                let ty = ir
                    .fourcc()
                    .map_err(|e| format!("invalid infe v3 type: {e}"))?;
                (id, prot, ty)
            }
            _ => continue,
        };
        items.insert(
            item_id,
            ItemInfo {
                item_type,
                protection_index,
            },
        );
    }
    Ok(())
}

fn read_sized_u64(r: &mut Reader<'_>, size: u8) -> Result<u64, String> {
    match size {
        0 => Ok(0),
        4 => r
            .u32()
            .map(u64::from)
            .map_err(|e| format!("invalid 4-byte iloc field: {e}")),
        8 => r
            .u64()
            .map_err(|e| format!("invalid 8-byte iloc field: {e}")),
        _ => Err(format!("invalid iloc field size {size}")),
    }
}

fn parse_iloc(
    payload: &[u8],
    locations: &mut HashMap<u32, ItemLocation>,
    total_extents: &mut usize,
) -> Result<(), String> {
    let mut r = Reader::labeled(payload, "iloc");
    let (version, _flags) = r
        .full_header()
        .map_err(|e| format!("invalid iloc box: {e}"))?;
    if version > 2 {
        return Err(format!("unsupported iloc version {version}"));
    }

    let b0 = r.u8().map_err(|e| format!("invalid iloc sizes: {e}"))?;
    let b1 = r.u8().map_err(|e| format!("invalid iloc sizes: {e}"))?;
    let offset_size = b0 >> 4;
    let length_size = b0 & 0x0F;
    let base_offset_size = b1 >> 4;
    let index_size = if version == 1 || version == 2 {
        b1 & 0x0F
    } else {
        0
    };

    for size in [offset_size, length_size, base_offset_size, index_size] {
        if !matches!(size, 0 | 4 | 8) {
            return Err(format!("invalid iloc field size {size}"));
        }
    }

    let item_count = if version < 2 {
        usize::from(r.u16().map_err(|e| format!("invalid iloc count: {e}"))?)
    } else {
        usize::try_from(r.u32().map_err(|e| format!("invalid iloc v2 count: {e}"))?)
            .map_err(|_| "iloc item count overflow".to_string())?
    };
    if item_count > MAX_ITEMS {
        return Err(format!("iloc item count {item_count} exceeds limit"));
    }

    for _ in 0..item_count {
        let item_id = if version < 2 {
            u32::from(r.u16().map_err(|e| format!("invalid iloc item_id: {e}"))?)
        } else {
            r.u32()
                .map_err(|e| format!("invalid iloc v2 item_id: {e}"))?
        };
        let construction_method = if version == 1 || version == 2 {
            (r.u16()
                .map_err(|e| format!("invalid iloc construction_method: {e}"))?
                & 0x000F) as u8
        } else {
            0
        };
        let data_reference_index = r
            .u16()
            .map_err(|e| format!("invalid iloc data_reference_index: {e}"))?;
        let base_offset = read_sized_u64(&mut r, base_offset_size)?;
        let extent_count = usize::from(
            r.u16()
                .map_err(|e| format!("invalid iloc extent_count: {e}"))?,
        );
        *total_extents = total_extents
            .checked_add(extent_count)
            .filter(|&count| count <= MAX_EXTENTS)
            .ok_or_else(|| format!("iloc extent count {extent_count} exceeds metadata limit"))?;

        let mut extents = Vec::with_capacity(extent_count);
        for _ in 0..extent_count {
            if (version == 1 || version == 2) && index_size > 0 {
                let _extent_index = read_sized_u64(&mut r, index_size)?;
            }
            let offset = read_sized_u64(&mut r, offset_size)?;
            let length = read_sized_u64(&mut r, length_size)?;
            extents.push(ItemExtent { offset, length });
        }

        if !locations.contains_key(&item_id) && locations.len() >= MAX_ITEMS {
            return Err("iloc cumulative item count exceeds limit".into());
        }
        locations.insert(
            item_id,
            ItemLocation {
                construction_method,
                data_reference_index,
                base_offset,
                extents,
            },
        );
    }
    Ok(())
}

fn extract_item_bytes(
    file_bytes: &[u8],
    idat_payload: Option<&[u8]>,
    loc: &ItemLocation,
) -> Result<Vec<u8>, String> {
    if loc.data_reference_index != 0 {
        return Err("external data reference in iloc is not supported".into());
    }

    let source: &[u8] = match loc.construction_method {
        0 => file_bytes,
        1 => {
            idat_payload.ok_or_else(|| "iloc references idat but no idat box exists".to_string())?
        }
        2 => {
            return Err(
                "iloc construction_method=2 (item offset) requires software fallback".into(),
            );
        }
        other => return Err(format!("unsupported iloc construction_method {other}")),
    };

    let mut total_len = 0usize;
    let mut ranges = Vec::with_capacity(loc.extents.len());
    for ext in &loc.extents {
        let start_u64 = loc
            .base_offset
            .checked_add(ext.offset)
            .ok_or_else(|| "iloc extent offset overflow".to_string())?;
        let start = usize::try_from(start_u64)
            .map_err(|_| "iloc extent offset exceeds usize".to_string())?;
        if start > source.len() {
            return Err("iloc extent starts past end of data".into());
        }
        let end = if ext.length == 0 {
            source.len()
        } else {
            let len = usize::try_from(ext.length)
                .map_err(|_| "iloc extent length exceeds usize".to_string())?;
            start
                .checked_add(len)
                .ok_or_else(|| "iloc extent end overflow".to_string())?
        };
        if end > source.len() {
            return Err("iloc extent runs past end of data".into());
        }
        total_len = total_len
            .checked_add(end - start)
            .ok_or_else(|| "item size overflow".to_string())?;
        if total_len > MAX_ITEM_BYTES {
            return Err(format!(
                "primary item size {total_len} exceeds safety limit"
            ));
        }
        ranges.push(start..end);
    }

    let mut out = Vec::with_capacity(total_len);
    for range in ranges {
        out.extend_from_slice(&source[range]);
    }
    Ok(out)
}

fn parse_iprp(
    payload: &[u8],
    properties: &mut Vec<Property>,
    associations: &mut HashMap<u32, Vec<usize>>,
) -> Result<(), String> {
    for (count, box_res) in BoxIter::new(payload).enumerate() {
        if count >= MAX_BOXES {
            return Err("iprp exceeds child box limit".into());
        }
        let b = box_res.map_err(|e| format!("invalid box inside iprp: {e}"))?;
        match &b.kind.0 {
            b"ipco" => parse_ipco(b.payload, properties)?,
            b"ipma" => parse_ipma(b.payload, associations)?,
            _ => {}
        }
    }
    Ok(())
}

fn parse_ipco(payload: &[u8], properties: &mut Vec<Property>) -> Result<(), String> {
    for (count, box_res) in BoxIter::new(payload).enumerate() {
        if count >= MAX_PROPERTIES {
            return Err("ipco exceeds property count limit".into());
        }
        let b = box_res.map_err(|e| format!("invalid property box inside ipco: {e}"))?;
        let prop = match &b.kind.0 {
            b"ispe" => {
                let mut r = Reader::labeled(b.payload, "ispe");
                let (_version, _flags) = r
                    .full_header()
                    .map_err(|e| format!("invalid ispe box: {e}"))?;
                let width = r.u32().map_err(|e| format!("invalid ispe width: {e}"))?;
                let height = r.u32().map_err(|e| format!("invalid ispe height: {e}"))?;
                Property::Ispe { width, height }
            }
            b"av1C" => Property::Av1C(b.payload.to_vec()),
            b"hvcC" => Property::HvcC(b.payload.to_vec()),
            b"irot" => {
                let mut r = Reader::labeled(b.payload, "irot");
                let byte = r.u8().map_err(|e| format!("invalid irot box: {e}"))?;
                Property::Irot(byte & 0x03)
            }
            b"imir" => {
                let mut r = Reader::labeled(b.payload, "imir");
                let byte = r.u8().map_err(|e| format!("invalid imir box: {e}"))?;
                Property::Imir(byte & 0x01)
            }
            b"colr" => parse_colr_property(b.payload)?,
            b"auxC" => Property::AuxC(parse_auxc(b.payload)?),
            b"pixi" => Property::Pixi(parse_pixi(b.payload)?),
            b"clap" => Property::Clap,
            _ => Property::Other,
        };
        properties.push(prop);
    }
    Ok(())
}

fn parse_colr_property(payload: &[u8]) -> Result<Property, String> {
    let mut r = Reader::labeled(payload, "colr");
    let colour_type = r.fourcc().map_err(|e| format!("invalid colr box: {e}"))?;
    if colour_type != b"nclx" {
        return Ok(Property::Other);
    }
    let primaries_u16 = r
        .u16()
        .map_err(|e| format!("invalid colr nclx primaries: {e}"))?;
    let transfer_u16 = r
        .u16()
        .map_err(|e| format!("invalid colr nclx transfer: {e}"))?;
    let matrix_u16 = r
        .u16()
        .map_err(|e| format!("invalid colr nclx matrix: {e}"))?;
    let full_range_byte = r
        .u8()
        .map_err(|e| format!("invalid colr nclx full_range: {e}"))?;

    let primaries = u8::try_from(primaries_u16).unwrap_or(2);
    let transfer = u8::try_from(transfer_u16).unwrap_or(2);
    let matrix = u8::try_from(matrix_u16).unwrap_or(2);
    let full_range = (full_range_byte & 0x80) != 0;

    Ok(Property::ColrNclx(ColorTags {
        primaries,
        transfer,
        matrix,
        full_range,
    }))
}

fn parse_auxc(payload: &[u8]) -> Result<String, String> {
    let mut r = Reader::labeled(payload, "auxC");
    let (_version, _flags) = r
        .full_header()
        .map_err(|e| format!("invalid auxC box: {e}"))?;
    let rest = r.rest();
    let nul_pos = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    let urn = std::str::from_utf8(&rest[..nul_pos])
        .map_err(|_| "invalid UTF-8 in auxC URN".to_string())?;
    Ok(urn.to_string())
}

fn parse_pixi(payload: &[u8]) -> Result<Vec<u8>, String> {
    let mut r = Reader::labeled(payload, "pixi");
    let (_version, _flags) = r
        .full_header()
        .map_err(|e| format!("invalid pixi box: {e}"))?;
    let num_channels = usize::from(r.u8().map_err(|e| format!("invalid pixi count: {e}"))?);
    let bits = r
        .bytes(num_channels)
        .map_err(|e| format!("invalid pixi channel depths: {e}"))?;
    Ok(bits.to_vec())
}

fn parse_ipma(payload: &[u8], associations: &mut HashMap<u32, Vec<usize>>) -> Result<(), String> {
    let mut r = Reader::labeled(payload, "ipma");
    let (version, flags) = r
        .full_header()
        .map_err(|e| format!("invalid ipma box: {e}"))?;
    let entry_count = usize::try_from(r.u32().map_err(|e| format!("invalid ipma count: {e}"))?)
        .map_err(|_| "ipma entry count overflow".to_string())?;
    if entry_count > MAX_ITEMS {
        return Err(format!("ipma entry count {entry_count} exceeds limit"));
    }

    let large_index = (flags & 1) != 0;
    for _ in 0..entry_count {
        let item_id = if version < 1 {
            u32::from(r.u16().map_err(|e| format!("invalid ipma item_id: {e}"))?)
        } else {
            r.u32()
                .map_err(|e| format!("invalid ipma v1 item_id: {e}"))?
        };
        let assoc_count = usize::from(
            r.u8()
                .map_err(|e| format!("invalid ipma association_count: {e}"))?,
        );
        if !associations.contains_key(&item_id) && associations.len() >= MAX_ITEMS {
            return Err("ipma cumulative item count exceeds limit".into());
        }
        let entry = associations.entry(item_id).or_default();
        for _ in 0..assoc_count {
            let prop_idx = if large_index {
                usize::from(
                    r.u16()
                        .map_err(|e| format!("invalid ipma property index: {e}"))?
                        & 0x7FFF,
                )
            } else {
                usize::from(
                    r.u8()
                        .map_err(|e| format!("invalid ipma property index: {e}"))?
                        & 0x7F,
                )
            };
            if prop_idx != 0 {
                if entry.len() >= 256 {
                    return Err("ipma property association count exceeds limit".into());
                }
                entry.push(prop_idx);
            }
        }
    }
    Ok(())
}

fn parse_iref(payload: &[u8], references: &mut Vec<ItemReference>) -> Result<(), String> {
    let mut r = Reader::labeled(payload, "iref");
    let (version, _flags) = r
        .full_header()
        .map_err(|e| format!("invalid iref box: {e}"))?;

    for (count, box_res) in BoxIter::new(r.rest()).enumerate() {
        if count >= MAX_ITEMS {
            return Err("iref exceeds reference box limit".into());
        }
        let b = box_res.map_err(|e| format!("invalid box inside iref: {e}"))?;
        let mut rr = Reader::labeled(b.payload, "iref entry");
        let from_item_id = if version == 0 {
            u32::from(
                rr.u16()
                    .map_err(|e| format!("invalid iref from_item_id: {e}"))?,
            )
        } else {
            rr.u32()
                .map_err(|e| format!("invalid iref v1 from_item_id: {e}"))?
        };
        let ref_count = usize::from(
            rr.u16()
                .map_err(|e| format!("invalid iref reference_count: {e}"))?,
        );
        let id_bytes = if version == 0 { 2 } else { 4 };
        rr.check_count(ref_count, id_bytes)
            .map_err(|e| format!("truncated iref to_item_ids: {e}"))?;

        let mut to_item_ids = Vec::with_capacity(ref_count);
        for _ in 0..ref_count {
            let to_id = if version == 0 {
                u32::from(
                    rr.u16()
                        .map_err(|e| format!("invalid iref to_item_id: {e}"))?,
                )
            } else {
                rr.u32()
                    .map_err(|e| format!("invalid iref v1 to_item_id: {e}"))?
            };
            to_item_ids.push(to_id);
        }

        references.push(ItemReference {
            kind: b.kind,
            from_item_id,
            to_item_ids,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft::media::isobmff::HevcNalArray;
    use craft::video::av1::{
        Encoder as Av1Encoder, EncoderConfig as Av1EncoderConfig, Frame as Av1Frame,
    };

    fn make_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let len = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(len as usize);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    fn make_full_box(kind: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
        let mut body = Vec::with_capacity(4 + payload.len());
        let vf = (u32::from(version) << 24) | (flags & 0x00FF_FFFF);
        body.extend_from_slice(&vf.to_be_bytes());
        body.extend_from_slice(payload);
        make_box(kind, &body)
    }

    fn make_ftyp(major: &[u8; 4], compat: &[&[u8; 4]]) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(major);
        payload.extend_from_slice(&0u32.to_be_bytes());
        for c in compat {
            payload.extend_from_slice(*c);
        }
        make_box(b"ftyp", &payload)
    }

    fn make_hdlr_pict() -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&0u32.to_be_bytes()); // pre_defined
        payload.extend_from_slice(b"pict");
        payload.extend_from_slice(&[0u8; 12]); // reserved
        payload.push(0); // name
        make_full_box(b"hdlr", 0, 0, &payload)
    }

    fn make_pitm_v0(id: u16) -> Vec<u8> {
        make_full_box(b"pitm", 0, 0, &id.to_be_bytes())
    }

    fn make_infe_v2(id: u16, item_type: &[u8; 4]) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&id.to_be_bytes());
        payload.extend_from_slice(&0u16.to_be_bytes()); // protection_index
        payload.extend_from_slice(item_type);
        payload.push(0); // item_name
        make_full_box(b"infe", 2, 0, &payload)
    }

    fn make_iinf_v0(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&(entries.len() as u16).to_be_bytes());
        for e in entries {
            payload.extend_from_slice(e);
        }
        make_full_box(b"iinf", 0, 0, &payload)
    }

    fn make_ispe(width: u32, height: u32) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&width.to_be_bytes());
        payload.extend_from_slice(&height.to_be_bytes());
        make_full_box(b"ispe", 0, 0, &payload)
    }

    fn make_nclx(primaries: u16, transfer: u16, matrix: u16, full_range: bool) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(b"nclx");
        payload.extend_from_slice(&primaries.to_be_bytes());
        payload.extend_from_slice(&transfer.to_be_bytes());
        payload.extend_from_slice(&matrix.to_be_bytes());
        payload.push(if full_range { 0x80 } else { 0x00 });
        make_box(b"colr", &payload)
    }

    fn make_ipma_v0(entries: &[(u16, &[u8])]) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        for &(item_id, props) in entries {
            payload.extend_from_slice(&item_id.to_be_bytes());
            payload.push(props.len() as u8);
            payload.extend_from_slice(props);
        }
        make_full_box(b"ipma", 0, 0, &payload)
    }

    fn make_iloc_v1_idat(item_id: u16, offset: u32, length: u32) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.push(0x44); // offset_size=4, length_size=4
        payload.push(0x00); // base_offset_size=0, index_size=0
        payload.extend_from_slice(&1u16.to_be_bytes()); // item_count=1
        payload.extend_from_slice(&item_id.to_be_bytes());
        payload.extend_from_slice(&1u16.to_be_bytes()); // construction_method=1 (idat)
        payload.extend_from_slice(&0u16.to_be_bytes()); // data_reference_index=0
        payload.extend_from_slice(&1u16.to_be_bytes()); // extent_count=1
        payload.extend_from_slice(&offset.to_be_bytes());
        payload.extend_from_slice(&length.to_be_bytes());
        make_full_box(b"iloc", 1, 0, &payload)
    }

    fn make_iloc_v0_file(item_id: u16, offset: u32, length: u32) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.push(0x44); // offset_size=4, length_size=4
        payload.push(0x00); // base_offset_size=0
        payload.extend_from_slice(&1u16.to_be_bytes()); // item_count=1
        payload.extend_from_slice(&item_id.to_be_bytes());
        payload.extend_from_slice(&0u16.to_be_bytes()); // data_reference_index=0
        payload.extend_from_slice(&1u16.to_be_bytes()); // extent_count=1
        payload.extend_from_slice(&offset.to_be_bytes());
        payload.extend_from_slice(&length.to_be_bytes());
        make_full_box(b"iloc", 0, 0, &payload)
    }

    fn default_av1c_bytes() -> Vec<u8> {
        Av1Config {
            seq_profile: 0,
            seq_level_idx_0: 0,
            seq_tier_0: false,
            high_bitdepth: false,
            twelve_bit: false,
            monochrome: false,
            chroma_subsampling_x: true,
            chroma_subsampling_y: true,
            chroma_sample_position: 0,
            initial_presentation_delay_minus_one: None,
            config_obus: Vec::new(),
        }
        .to_bytes()
    }

    fn minimal_hvcc_bytes() -> Vec<u8> {
        HevcConfig {
            general_profile_idc: 1,
            general_level_idc: 93,
            chroma_format_idc: 1,
            bit_depth_luma: 8,
            bit_depth_chroma: 8,
            length_size: 4,
            arrays: vec![HevcNalArray {
                completeness: true,
                nal_type: 33,
                nalus: vec![vec![0x42, 0x01, 0x01]],
            }],
            ..Default::default()
        }
        .to_bytes()
    }

    fn build_avif_with_idat(
        item_bytes: &[u8],
        width: u32,
        height: u32,
        extra_props: &[Vec<u8>],
        extra_meta_boxes: &[Vec<u8>],
    ) -> Vec<u8> {
        let mut props = vec![
            make_ispe(width, height),
            make_box(b"av1C", &default_av1c_bytes()),
        ];
        props.extend_from_slice(extra_props);

        let mut ipco_body = Vec::new();
        for p in &props {
            ipco_body.extend_from_slice(p);
        }
        let prop_indices: Vec<u8> = (1..=props.len() as u8).collect();
        let mut iprp_body = make_box(b"ipco", &ipco_body);
        iprp_body.extend_from_slice(&make_ipma_v0(&[(1, &prop_indices)]));

        let mut meta_children = Vec::new();
        meta_children.extend_from_slice(&make_hdlr_pict());
        meta_children.extend_from_slice(&make_pitm_v0(1));
        meta_children.extend_from_slice(&make_iinf_v0(&[make_infe_v2(1, b"av01")]));
        meta_children.extend_from_slice(&make_iloc_v1_idat(1, 0, item_bytes.len() as u32));
        meta_children.extend_from_slice(&make_box(b"iprp", &iprp_body));
        meta_children.extend_from_slice(&make_box(b"idat", item_bytes));
        for extra in extra_meta_boxes {
            meta_children.extend_from_slice(extra);
        }

        let mut file = make_ftyp(b"avif", &[b"mif1", b"miaf"]);
        file.extend_from_slice(&make_full_box(b"meta", 0, 0, &meta_children));
        file
    }

    #[test]
    fn parses_av1c_irot_imir_and_nclx_properties() {
        let payload = [0x12u8, 0x34, 0x56, 0x78];
        let extra_props = vec![
            make_box(b"irot", &[0x03]), // 270 deg CCW
            make_box(b"imir", &[0x01]), // axis 1
            make_nclx(1, 13, 1, true),  // BT.709 / sRGB / BT.709 / full range
        ];
        let avif = build_avif_with_idat(&payload, 64, 48, &extra_props, &[]);

        let parsed = parse_still_image_container(&avif).expect("should parse synthetic AVIF");
        assert_eq!(parsed.codec, CodecId::Av1);
        assert_eq!((parsed.width, parsed.height), (64, 48));
        assert_eq!(parsed.codec_config, default_av1c_bytes());
        assert_eq!(parsed.item_bytes, payload);
        assert_eq!(parsed.rotation, 3);
        assert_eq!(parsed.mirror, Some(1));
        assert_eq!(
            parsed.nclx,
            Some(ColorTags {
                primaries: 1,
                transfer: 13,
                matrix: 1,
                full_range: true,
            })
        );
    }

    #[test]
    fn parses_heic_hvcc_with_mdat_file_offset() {
        let hvcc = minimal_hvcc_bytes();
        let hevc_payload = [0x00u8, 0x00, 0x00, 0x02, 0x26, 0x01];

        let mut ipco_body = make_ispe(320, 240);
        ipco_body.extend_from_slice(&make_box(b"hvcC", &hvcc));
        ipco_body.extend_from_slice(&make_box(b"irot", &[0x01]));
        let mut iprp_body = make_box(b"ipco", &ipco_body);
        iprp_body.extend_from_slice(&make_ipma_v0(&[(1, &[1, 2, 3])]));

        let ftyp = make_ftyp(b"heic", &[b"mif1"]);
        // Build meta once with a placeholder offset to compute exact mdat payload offset.
        let build_meta = |offset: u32| {
            let mut children = Vec::new();
            children.extend_from_slice(&make_hdlr_pict());
            children.extend_from_slice(&make_pitm_v0(1));
            children.extend_from_slice(&make_iinf_v0(&[make_infe_v2(1, b"hvc1")]));
            children.extend_from_slice(&make_iloc_v0_file(1, offset, hevc_payload.len() as u32));
            children.extend_from_slice(&make_box(b"iprp", &iprp_body));
            make_full_box(b"meta", 0, 0, &children)
        };
        let meta_placeholder = build_meta(0);
        let mdat_payload_offset = (ftyp.len() + meta_placeholder.len() + 8) as u32;
        let meta = build_meta(mdat_payload_offset);
        assert_eq!(meta.len(), meta_placeholder.len());

        let mut file = ftyp;
        file.extend_from_slice(&meta);
        file.extend_from_slice(&make_box(b"mdat", &hevc_payload));

        let parsed = parse_still_image_container(&file).expect("should parse synthetic HEIC");
        assert_eq!(parsed.codec, CodecId::Hevc);
        assert_eq!((parsed.width, parsed.height), (320, 240));
        assert_eq!(parsed.codec_config, hvcc);
        assert_eq!(parsed.item_bytes, hevc_payload);
        assert_eq!(parsed.rotation, 1);
        assert_eq!(parsed.mirror, None);
    }

    #[test]
    fn rejects_grid_items_for_software_fallback() {
        let mut meta_children = Vec::new();
        meta_children.extend_from_slice(&make_hdlr_pict());
        meta_children.extend_from_slice(&make_pitm_v0(1));
        meta_children.extend_from_slice(&make_iinf_v0(&[make_infe_v2(1, b"grid")]));

        let mut file = make_ftyp(b"heic", &[b"mif1"]);
        file.extend_from_slice(&make_full_box(b"meta", 0, 0, &meta_children));

        let err = decode_avif_or_heif(&file).expect_err("grid image must be rejected");
        assert!(err.contains("grid"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_alpha_auxiliary_items_for_software_fallback() {
        let mut auxc_payload = Vec::new();
        auxc_payload.extend_from_slice(ALPHA_URN_MPEG.as_bytes());
        auxc_payload.push(0);
        let auxc_box = make_full_box(b"auxC", 0, 0, &auxc_payload);

        let mut ipco_body = make_ispe(64, 64);
        ipco_body.extend_from_slice(&make_box(b"av1C", &default_av1c_bytes()));
        ipco_body.extend_from_slice(&auxc_box);
        let mut iprp_body = make_box(b"ipco", &ipco_body);
        // Item 1 (primary) gets ispe+av1C; item 2 (alpha) gets auxC (index 3).
        iprp_body.extend_from_slice(&make_ipma_v0(&[(1, &[1, 2]), (2, &[3])]));

        // iref: auxl from item 2 -> item 1
        let mut auxl_payload = Vec::new();
        auxl_payload.extend_from_slice(&2u16.to_be_bytes());
        auxl_payload.extend_from_slice(&1u16.to_be_bytes());
        auxl_payload.extend_from_slice(&1u16.to_be_bytes());
        let iref = make_full_box(b"iref", 0, 0, &make_box(b"auxl", &auxl_payload));

        let mut meta_children = Vec::new();
        meta_children.extend_from_slice(&make_hdlr_pict());
        meta_children.extend_from_slice(&make_pitm_v0(1));
        meta_children.extend_from_slice(&make_iinf_v0(&[
            make_infe_v2(1, b"av01"),
            make_infe_v2(2, b"av01"),
        ]));
        meta_children.extend_from_slice(&make_iloc_v1_idat(1, 0, 4));
        meta_children.extend_from_slice(&make_box(b"iprp", &iprp_body));
        meta_children.extend_from_slice(&iref);
        meta_children.extend_from_slice(&make_box(b"idat", &[1, 2, 3, 4]));

        let mut file = make_ftyp(b"avif", &[b"mif1"]);
        file.extend_from_slice(&make_full_box(b"meta", 0, 0, &meta_children));

        let err = decode_avif_or_heif(&file).expect_err("alpha image must be rejected");
        assert!(err.contains("alpha"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_clap_crop_and_four_channel_pixi() {
        let clap = make_box(b"clap", &[0u8; 32]);
        let avif_clap = build_avif_with_idat(&[1, 2, 3, 4], 64, 64, &[clap], &[]);
        let err = decode_avif_or_heif(&avif_clap).expect_err("clap image must be rejected");
        assert!(err.contains("clap"), "unexpected error: {err}");

        let pixi_rgba = make_full_box(b"pixi", 0, 0, &[4, 8, 8, 8, 8]);
        let avif_pixi = build_avif_with_idat(&[1, 2, 3, 4], 64, 64, &[pixi_rgba], &[]);
        let err = decode_avif_or_heif(&avif_pixi).expect_err("4-channel pixi must be rejected");
        assert!(err.contains("pixi"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_non_avif_or_truncated_input_without_panicking() {
        assert!(decode_avif_or_heif(&[]).is_err());
        assert!(decode_avif_or_heif(b"not an isobmff file").is_err());
        let mp4 = make_ftyp(b"isom", &[b"mp41"]);
        assert!(decode_avif_or_heif(&mp4).is_err());
    }

    #[test]
    fn decodes_synthetic_avif_end_to_end() {
        let (width, height) = (128u32, 128u32);
        let mut enc = Av1Encoder::new(Av1EncoderConfig::new(width, height, 30, 1))
            .expect("AV1 encoder should initialize");

        let y = vec![120u16; (width * height) as usize];
        let u = vec![128u16; ((width / 2) * (height / 2)) as usize];
        let v = vec![128u16; ((width / 2) * (height / 2)) as usize];
        let frame = Av1Frame {
            y: &y,
            u: &u,
            v: &v,
            y_stride: width as usize,
            uv_stride: (width / 2) as usize,
        };
        let pkt = enc
            .encode(&frame)
            .expect("AV1 keyframe encode should succeed");

        let extra_props = vec![
            make_box(b"irot", &[0x02]), // 180 deg
            make_box(b"imir", &[0x00]), // axis 0
            make_nclx(1, 13, 1, true),
        ];
        let avif = build_avif_with_idat(&pkt.data, width, height, &extra_props, &[]);

        let decoded = decode_avif_or_heif(&avif).expect("synthetic AVIF should decode");
        assert_eq!(
            (decoded.frame.width(), decoded.frame.height()),
            (width, height)
        );
        assert_eq!(decoded.rotation, 2);
        assert_eq!(decoded.mirror, Some(0));
        assert_eq!(
            decoded.frame.color,
            ColorTags {
                primaries: 1,
                transfer: 13,
                matrix: 1,
                full_range: true,
            }
        );

        let mid_y = decoded.frame.planes()[0]
            .row_u8(height / 2)
            .map(|r| r[(width / 2) as usize] as u16)
            .or_else(|| {
                decoded.frame.planes()[0]
                    .row_u16(height / 2)
                    .map(|r| r[(width / 2) as usize])
            })
            .expect("decoded luma sample");
        assert!(
            mid_y.abs_diff(120) <= 4,
            "expected luma near 120, got {mid_y} (backend: {})",
            decoded.backend.label()
        );
    }
}
