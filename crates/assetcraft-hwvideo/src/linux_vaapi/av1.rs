//! Stateless AV1 hardware decoder over `libva.so.2` (`VADecPictureParameterBufferAV1` +
//! `VASliceParameterBufferAV1`).
//!
//! Supports AV1 Main Profile (Profile 0: 8-bit NV12 and 10-bit P010, 4:2:0) on AMD (`radeonsi`)
//! and Intel (`iHD`) GPUs without any compile-time `libva-devel` headers or `bindgen`.

use crate::PlaybackFrame;

use craft::media::isobmff;
use craft::video::av1::decode::SequenceHeader;
use craft::video::frame::ColorTags;

use crate::bitstream::StreamSpec;

use super::va::{Param, VA_INVALID_SURFACE, VA_PROFILE_AV1_PROFILE0, VaSession};

const SURFACE_POOL_SIZE: usize = 10;

#[repr(C)]
#[derive(Clone, Copy)]
struct VaSegmentationStructAv1 {
    segment_info_fields: u32,
    feature_data: [[i16; 8]; 8],
    feature_mask: [u8; 8],
    va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaFilmGrainStructAv1 {
    film_grain_info_fields: u32,
    grain_seed: u16,
    num_y_points: u8,
    point_y_value: [u8; 14],
    point_y_scaling: [u8; 14],
    num_cb_points: u8,
    point_cb_value: [u8; 10],
    point_cb_scaling: [u8; 10],
    num_cr_points: u8,
    point_cr_value: [u8; 10],
    point_cr_scaling: [u8; 10],
    ar_coeffs_y: [i8; 24],
    ar_coeffs_cb: [i8; 25],
    ar_coeffs_cr: [i8; 25],
    cb_mult: u8,
    cb_luma_mult: u8,
    cb_offset: u16,
    cr_mult: u8,
    cr_luma_mult: u8,
    cr_offset: u16,
    va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaWarpedMotionParamsAv1 {
    wmtype: u32,
    wmmat: [i32; 8],
    invalid: u8,
    va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaDecPictureParameterBufferAv1 {
    profile: u8,
    order_hint_bits_minus_1: u8,
    bit_depth_idx: u8,
    matrix_coefficients: u8,
    seq_info_fields: u32,
    current_frame: u32,
    current_display_picture: u32,
    anchor_frames_num: u8,
    anchor_frames_list: usize,
    frame_width_minus1: u16,
    frame_height_minus1: u16,
    output_frame_width_in_tiles_minus_1: u16,
    output_frame_height_in_tiles_minus_1: u16,
    ref_frame_map: [u32; 8],
    ref_frame_idx: [u8; 7],
    primary_ref_frame: u8,
    order_hint: u8,
    seg_info: VaSegmentationStructAv1,
    film_grain_info: VaFilmGrainStructAv1,
    tile_cols: u8,
    tile_rows: u8,
    width_in_sbs_minus_1: [u16; 63],
    height_in_sbs_minus_1: [u16; 63],
    tile_count_minus_1: u16,
    context_update_tile_id: u16,
    pic_info_fields: u32,
    superres_scale_denominator: u8,
    interp_filter: u8,
    filter_level: [u8; 2],
    filter_level_u: u8,
    filter_level_v: u8,
    loop_filter_info_fields: u8,
    ref_deltas: [i8; 8],
    mode_deltas: [i8; 2],
    base_qindex: u8,
    y_dc_delta_q: i8,
    u_dc_delta_q: i8,
    u_ac_delta_q: i8,
    v_dc_delta_q: i8,
    v_ac_delta_q: i8,
    qmatrix_fields: u16,
    mode_control_fields: u32,
    cdef_damping_minus_3: u8,
    cdef_bits: u8,
    cdef_y_strengths: [u8; 8],
    cdef_uv_strengths: [u8; 8],
    loop_restoration_fields: u16,
    wm: [VaWarpedMotionParamsAv1; 7],
    va_reserved: [u32; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaSliceParameterBufferAv1 {
    slice_data_size: u32,
    slice_data_offset: u32,
    slice_data_flag: u32,
    tile_row: u16,
    tile_column: u16,
    tg_start: u16,
    tg_end: u16,
    anchor_frame_idx: u8,
    tile_idx_in_tile_list: u16,
    va_reserved: [u32; 4],
}

struct Av1BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> Av1BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bits(&mut self, n: usize) -> Option<u32> {
        if n == 0 {
            return Some(0);
        }
        if n > 32 || self.bit_pos.checked_add(n)? > self.data.len().checked_mul(8)? {
            return None;
        }
        let mut out = 0u32;
        for _ in 0..n {
            let byte = self.data[self.bit_pos / 8];
            let bit = (byte >> (7 - (self.bit_pos % 8))) & 1;
            out = (out << 1) | u32::from(bit);
            self.bit_pos += 1;
        }
        Some(out)
    }

    fn read_bit(&mut self) -> Option<bool> {
        Some(self.read_bits(1)? != 0)
    }

    fn read_su(&mut self, n: usize) -> Option<i32> {
        let mut v = self.read_bits(n)? as i32;
        let sign_mask = 1i32 << (n - 1);
        if (v & sign_mask) != 0 {
            v -= 2 * sign_mask;
        }
        Some(v)
    }

    fn read_ns(&mut self, n: u32) -> Option<u32> {
        if n <= 1 {
            return Some(0);
        }
        let w = 32 - n.leading_zeros();
        let m = (1u32 << w) - n;
        let v = self.read_bits((w - 1) as usize)?;
        if v < m {
            Some(v)
        } else {
            let extra = self.read_bits(1)?;
            Some((v << 1) - m + extra)
        }
    }

    fn byte_align(&mut self) {
        let rem = self.bit_pos % 8;
        if rem != 0 {
            self.bit_pos += 8 - rem;
        }
    }

    fn byte_pos(&self) -> usize {
        self.bit_pos / 8
    }
}

#[derive(Clone, Copy)]
struct RefSlotMeta {
    surface_idx: usize,
    width: u32,
    height: u32,
    order_hint: u8,
    seg_info: VaSegmentationStructAv1,
    film_grain_info: VaFilmGrainStructAv1,
    wm: [VaWarpedMotionParamsAv1; 7],
}

struct PendingFrame {
    pic_param: VaDecPictureParameterBufferAv1,
    target_surface_idx: usize,
    width: u32,
    height: u32,
    order_hint: u8,
    show_frame: bool,
    refresh_frame_flags: u8,
    tile_cols: u16,
    tile_rows: u16,
    tile_size_bytes: usize,
    tiles: Vec<(VaSliceParameterBufferAv1, Vec<u8>)>,
}

pub struct Av1VaapiDecoder {
    session: Option<VaSession>,
    seq: Option<SequenceHeader>,
    refs: [Option<RefSlotMeta>; 8],
    pending: Option<PendingFrame>,
    color: ColorTags,
}

impl Av1VaapiDecoder {
    pub fn reset(&mut self) {
        self.refs = [None; 8];
        self.pending = None;
    }

    pub fn new(spec: &StreamSpec) -> Result<Self, String> {
        if !matches!(spec.bit_depth, 8 | 10) {
            return Err(format!(
                "VA-API AV1 supports 8-bit and 10-bit 4:2:0 (got {}-bit)",
                spec.bit_depth
            ));
        }
        if !super::va::supported_codecs().contains(&crate::bitstream::HwCodec::Av1) {
            return Err("VA-API AV1 not supported by local DRM render node".into());
        }

        let mut dec = Self {
            session: None,
            seq: None,
            refs: [None; 8],
            pending: None,
            color: spec.color,
        };

        let config_obus = isobmff::Av1Config::parse(&spec.extradata)
            .map(|c| c.config_obus)
            .unwrap_or_else(|_| spec.extradata.clone());
        for (obu_type, payload) in iter_obus(&config_obus) {
            if obu_type == 1 {
                let seq = SequenceHeader::parse(payload)
                    .map_err(|e| format!("AV1 sequence header parse failed: {e}"))?;
                dec.validate_seq(&seq)?;
                dec.seq = Some(seq);
            }
        }
        if let Some(seq) = dec.seq.clone() {
            dec.ensure_session(&seq)?;
        }
        Ok(dec)
    }

    fn validate_seq(&self, seq: &SequenceHeader) -> Result<(), String> {
        if seq.profile != 0
            || seq.color.mono_chrome
            || seq.color.subsampling_x != 1
            || seq.color.subsampling_y != 1
            || !matches!(seq.color.bit_depth, 8 | 10)
            || seq.frame_id_numbers_present
        {
            return Err("VA-API AV1 requires Profile 0 8/10-bit 4:2:0".into());
        }
        Ok(())
    }

    fn ensure_session(&mut self, seq: &SequenceHeader) -> Result<(), String> {
        let bd = seq.color.bit_depth;
        let w = seq.max_frame_width;
        let h = seq.max_frame_height;
        let needs_new = match &self.session {
            Some(s) => s.width() != w || s.height() != h || s.bit_depth() != bd,
            None => true,
        };
        if needs_new {
            self.session = Some(VaSession::new(
                VA_PROFILE_AV1_PROFILE0,
                w,
                h,
                bd,
                SURFACE_POOL_SIZE,
            )?);
            self.refs = [None; 8];
        }
        Ok(())
    }

    fn alloc_free_surface(&self) -> Result<usize, String> {
        let count = self
            .session
            .as_ref()
            .ok_or("VA-API AV1 session missing")?
            .surface_count();
        for idx in 0..count {
            if !self.refs.iter().flatten().any(|r| r.surface_idx == idx) {
                return Ok(idx);
            }
        }
        Err("no free VA-API surface in AV1 pool".into())
    }

    pub fn decode_packet(&mut self, packet: &[u8], pts: i64) -> Result<Vec<PlaybackFrame>, String> {
        let mut out = Vec::new();
        for (obu_type, payload) in iter_obus(packet) {
            match obu_type {
                1 => {
                    let seq = SequenceHeader::parse(payload)
                        .map_err(|e| format!("AV1 sequence header parse failed: {e}"))?;
                    self.validate_seq(&seq)?;
                    self.ensure_session(&seq)?;
                    self.color = ColorTags {
                        primaries: seq.color.color_primaries,
                        transfer: seq.color.transfer_characteristics,
                        matrix: seq.color.matrix_coefficients,
                        full_range: seq.color.color_range,
                    };
                    self.seq = Some(seq);
                }
                3 => {
                    // OBU_FRAME_HEADER
                    if let Some(frame) = self.parse_frame_header(payload, false, pts)? {
                        out.push(frame);
                    }
                }
                4 => {
                    // OBU_TILE_GROUP
                    if let Some(frame) = self.parse_tile_group(payload, pts)? {
                        out.push(frame);
                    }
                }
                6 => {
                    // OBU_FRAME (frame header + tile group combined)
                    if let Some(frame) = self.parse_frame_header(payload, true, pts)? {
                        out.push(frame);
                    }
                }
                _ => {}
            }
        }
        Ok(out)
    }

    fn parse_frame_header(
        &mut self,
        payload: &[u8],
        has_tile_group: bool,
        pts: i64,
    ) -> Result<Option<PlaybackFrame>, String> {
        let seq = self
            .seq
            .clone()
            .ok_or("AV1 frame header before sequence header")?;
        self.ensure_session(&seq)?;

        let mut br = Av1BitReader::new(payload);
        let mut show_existing_frame = false;
        let frame_type: u32;
        let show_frame: bool;
        let mut showable_frame = false;
        let mut error_resilient_mode = false;

        if seq.reduced_still_picture_header {
            frame_type = 0; // KEY_FRAME
            show_frame = true;
        } else {
            show_existing_frame = br.read_bit().ok_or("truncated show_existing_frame")?;
            if show_existing_frame {
                let idx = br.read_bits(3).ok_or("truncated frame_to_show_map_idx")? as usize;
                let slot = self.refs[idx].ok_or("AV1 show_existing_frame referenced empty slot")?;
                let session = self.session.as_mut().ok_or("VA-API session missing")?;
                let frame = session.readback_surface(
                    slot.surface_idx,
                    slot.width,
                    slot.height,
                    self.color,
                    pts,
                )?;
                return Ok(Some(frame));
            }
            const AV1_KEY_FRAME: u32 = 0;
            const AV1_INTRA_ONLY_FRAME: u32 = 2;
            const AV1_SWITCH_FRAME: u32 = 3;
            frame_type = br.read_bits(2).ok_or("truncated frame_type")?;
            show_frame = br.read_bit().ok_or("truncated show_frame")?;
            if !show_frame {
                showable_frame = br.read_bit().ok_or("truncated showable_frame")?;
            } else {
                showable_frame = frame_type != AV1_KEY_FRAME;
            }
            error_resilient_mode =
                if frame_type == AV1_SWITCH_FRAME || (frame_type == AV1_KEY_FRAME && show_frame) {
                    true
                } else {
                    br.read_bit().ok_or("truncated error_resilient_mode")?
                };
            let _ = AV1_INTRA_ONLY_FRAME;
        }

        let _ = show_existing_frame;
        let frame_is_intra = frame_type == 0 || frame_type == 2;
        let disable_cdf_update = br.read_bit().ok_or("truncated disable_cdf_update")?;
        let allow_screen_content_tools = if seq.seq_force_screen_content_tools == 2 {
            br.read_bit()
                .ok_or("truncated allow_screen_content_tools")?
        } else {
            seq.seq_force_screen_content_tools != 0
        };
        let force_integer_mv = if allow_screen_content_tools {
            if seq.seq_force_integer_mv == 2 {
                br.read_bit().ok_or("truncated force_integer_mv")?
            } else {
                seq.seq_force_integer_mv != 0
            }
        } else {
            false
        } || frame_is_intra;

        let frame_size_override = if frame_type == 3 {
            true
        } else if seq.reduced_still_picture_header {
            false
        } else {
            br.read_bit().ok_or("truncated frame_size_override_flag")?
        };
        let order_hint = if seq.enable_order_hint {
            br.read_bits(seq.order_hint_bits as usize)
                .ok_or("truncated order_hint")? as u8
        } else {
            0
        };
        let primary_ref_frame = if frame_is_intra || error_resilient_mode {
            7u8
        } else {
            br.read_bits(3).ok_or("truncated primary_ref_frame")? as u8
        };

        let refresh_frame_flags = if frame_type == 3 || (frame_type == 0 && show_frame) {
            0xffu8
        } else {
            br.read_bits(8).ok_or("truncated refresh_frame_flags")? as u8
        };

        if (!frame_is_intra || refresh_frame_flags != 0xff)
            && error_resilient_mode
            && seq.enable_order_hint
        {
            for _ in 0..8 {
                let _ = br.read_bits(seq.order_hint_bits as usize);
            }
        }

        let mut ref_frame_idx = [0u8; 7];
        let mut allow_intrabc = false;
        let mut allow_high_precision_mv = false;
        let mut interp_filter = 0u8;
        let mut is_motion_mode_switchable = false;
        let mut use_ref_frame_mvs = false;
        let width: u32;
        let height: u32;
        let mut use_superres = false;
        let mut superres_denom = 8u8;

        if frame_is_intra {
            (width, height, use_superres, superres_denom) =
                parse_av1_frame_size(&mut br, &seq, frame_size_override)?;
            parse_av1_render_size(&mut br)?;
            if allow_screen_content_tools && !use_superres {
                allow_intrabc = br.read_bit().ok_or("truncated allow_intrabc")?;
            }
        } else {
            let frame_refs_short_signaling = if !seq.enable_order_hint {
                false
            } else {
                br.read_bit()
                    .ok_or("truncated frame_refs_short_signaling")?
            };
            if frame_refs_short_signaling {
                let last_frame_idx = br.read_bits(3).ok_or("truncated last_frame_idx")? as u8;
                let gold_frame_idx = br.read_bits(3).ok_or("truncated gold_frame_idx")? as u8;
                ref_frame_idx = compute_av1_short_ref_frames(
                    &self.refs,
                    order_hint,
                    seq.order_hint_bits,
                    last_frame_idx,
                    gold_frame_idx,
                );
            } else {
                for slot in &mut ref_frame_idx {
                    *slot = br.read_bits(3).ok_or("truncated ref_frame_idx")? as u8;
                }
            }
            let mut found_dims = None;
            if frame_size_override && !error_resilient_mode {
                for &idx in &ref_frame_idx {
                    if br.read_bit().ok_or("truncated found_ref")? {
                        if let Some(r) = self.refs[idx as usize] {
                            found_dims = Some((r.width, r.height));
                        }
                        break;
                    }
                }
            }
            if let Some((w, h)) = found_dims {
                width = w;
                height = h;
                if seq.enable_superres && br.read_bit().ok_or("truncated use_superres")? {
                    use_superres = true;
                    superres_denom = br.read_bits(3).ok_or("truncated coded_denom")? as u8 + 9;
                }
            } else {
                (width, height, use_superres, superres_denom) =
                    parse_av1_frame_size(&mut br, &seq, frame_size_override)?;
                parse_av1_render_size(&mut br)?;
            }

            allow_high_precision_mv = if force_integer_mv {
                false
            } else {
                br.read_bit().ok_or("truncated allow_high_precision_mv")?
            };
            interp_filter = if br.read_bit().ok_or("truncated is_filter_switchable")? {
                4
            } else {
                br.read_bits(2).ok_or("truncated interp_filter")? as u8
            };
            is_motion_mode_switchable =
                br.read_bit().ok_or("truncated is_motion_mode_switchable")?;
            if !error_resilient_mode && seq.enable_ref_frame_mvs {
                use_ref_frame_mvs = br.read_bit().ok_or("truncated use_ref_frame_mvs")?;
            }
        }

        let disable_frame_end_update_cdf = if seq.reduced_still_picture_header || disable_cdf_update
        {
            true
        } else {
            br.read_bit()
                .ok_or("truncated disable_frame_end_update_cdf")?
        };

        let (
            tile_cols,
            tile_rows,
            uniform_tile_spacing,
            width_in_sbs_m1,
            height_in_sbs_m1,
            context_update_tile_id,
            tile_size_bytes,
        ) = parse_av1_tile_info(&mut br, &seq, width, height)?;

        // Quantization params.
        let base_qindex = br.read_bits(8).ok_or("truncated base_q_idx")? as u8;
        let y_dc_delta_q = read_av1_delta_q(&mut br)?;
        let (u_dc_delta_q, u_ac_delta_q, v_dc_delta_q, v_ac_delta_q) = {
            let diff_uv = if seq.color.separate_uv_delta_q {
                br.read_bit().ok_or("truncated diff_uv_delta")?
            } else {
                false
            };
            let u_dc = read_av1_delta_q(&mut br)?;
            let u_ac = read_av1_delta_q(&mut br)?;
            if diff_uv {
                (
                    u_dc,
                    u_ac,
                    read_av1_delta_q(&mut br)?,
                    read_av1_delta_q(&mut br)?,
                )
            } else {
                (u_dc, u_ac, u_dc, u_ac)
            }
        };
        let using_qmatrix = br.read_bit().ok_or("truncated using_qmatrix")?;
        let (qm_y, qm_u, qm_v) = if using_qmatrix {
            (
                br.read_bits(4).ok_or("truncated qm_y")? as u16,
                br.read_bits(4).ok_or("truncated qm_u")? as u16,
                br.read_bits(4).ok_or("truncated qm_v")? as u16,
            )
        } else {
            (15, 15, 15)
        };

        // Segmentation params.
        let prev_seg = if primary_ref_frame < 7 {
            self.refs[ref_frame_idx[primary_ref_frame as usize] as usize].map(|r| r.seg_info)
        } else {
            None
        };
        let seg_info = parse_av1_segmentation(&mut br, primary_ref_frame, prev_seg)?;

        // Delta Q & Delta LF params.
        let mut delta_q_present = false;
        let mut delta_q_res = 0u32;
        if base_qindex > 0 {
            delta_q_present = br.read_bit().ok_or("truncated delta_q_present")?;
            if delta_q_present {
                delta_q_res = br.read_bits(2).ok_or("truncated delta_q_res")?;
            }
        }
        let mut delta_lf_present = false;
        let mut delta_lf_res = 0u32;
        let mut delta_lf_multi = false;
        if delta_q_present && !allow_intrabc {
            delta_lf_present = br.read_bit().ok_or("truncated delta_lf_present")?;
            if delta_lf_present {
                delta_lf_res = br.read_bits(2).ok_or("truncated delta_lf_res")?;
                delta_lf_multi = br.read_bit().ok_or("truncated delta_lf_multi")?;
            }
        }

        let coded_lossless = base_qindex == 0
            && y_dc_delta_q == 0
            && u_dc_delta_q == 0
            && u_ac_delta_q == 0
            && v_dc_delta_q == 0
            && v_ac_delta_q == 0;
        let all_lossless = coded_lossless && !use_superres;

        // Loop filter params.
        let mut filter_level = [0u8; 2];
        let mut filter_level_u = 0u8;
        let mut filter_level_v = 0u8;
        let mut sharpness_level = 0u8;
        let mut lf_delta_enabled = false;
        let mut lf_delta_update = false;
        let mut ref_deltas: [i8; 8] = [1, 0, 0, 0, 0, -1, -1, -1];
        let mut mode_deltas: [i8; 2] = [0, 0];
        if !(coded_lossless || allow_intrabc) {
            filter_level[0] = br.read_bits(6).ok_or("truncated lf0")? as u8;
            filter_level[1] = br.read_bits(6).ok_or("truncated lf1")? as u8;
            if filter_level[0] > 0 || filter_level[1] > 0 {
                filter_level_u = br.read_bits(6).ok_or("truncated lfu")? as u8;
                filter_level_v = br.read_bits(6).ok_or("truncated lfv")? as u8;
            }
            sharpness_level = br.read_bits(3).ok_or("truncated lf_sharpness")? as u8;
            lf_delta_enabled = br.read_bit().ok_or("truncated lf_delta_enabled")?;
            if lf_delta_enabled {
                lf_delta_update = br.read_bit().ok_or("truncated lf_delta_update")?;
                if lf_delta_update {
                    for d in &mut ref_deltas {
                        if br.read_bit().ok_or("truncated update_ref_delta")? {
                            *d = br.read_su(7).ok_or("truncated ref_delta")? as i8;
                        }
                    }
                    for d in &mut mode_deltas {
                        if br.read_bit().ok_or("truncated update_mode_delta")? {
                            *d = br.read_su(7).ok_or("truncated mode_delta")? as i8;
                        }
                    }
                }
            }
        }

        // CDEF params.
        let mut cdef_damping_minus_3 = 0u8;
        let mut cdef_bits = 0u8;
        let mut cdef_y = [0u8; 8];
        let mut cdef_uv = [0u8; 8];
        if !(coded_lossless || allow_intrabc || !seq.enable_cdef) {
            cdef_damping_minus_3 = br.read_bits(2).ok_or("truncated cdef_damping")? as u8;
            cdef_bits = br.read_bits(2).ok_or("truncated cdef_bits")? as u8;
            let count = 1usize << cdef_bits;
            for i in 0..count {
                let y_pri = br.read_bits(4).ok_or("truncated cdef_y_pri")? as u8;
                let y_sec = br.read_bits(2).ok_or("truncated cdef_y_sec")? as u8;
                cdef_y[i] = (y_pri << 2) | y_sec;
                let uv_pri = br.read_bits(4).ok_or("truncated cdef_uv_pri")? as u8;
                let uv_sec = br.read_bits(2).ok_or("truncated cdef_uv_sec")? as u8;
                cdef_uv[i] = (uv_pri << 2) | uv_sec;
            }
        }

        // Loop restoration params.
        let mut lr_fields = 0u16;
        if !(all_lossless || allow_intrabc || !seq.enable_restoration) {
            let mut uses_lr = false;
            let mut uses_chroma_lr = false;
            let mut types = [0u16; 3];
            for (i, t) in types.iter_mut().enumerate() {
                let raw = br.read_bits(2).ok_or("truncated lr_type")? as u16;
                *t = raw;
                if raw != 0 {
                    uses_lr = true;
                    if i > 0 {
                        uses_chroma_lr = true;
                    }
                }
            }
            let mut lr_unit_shift = 0u16;
            let mut lr_uv_shift = 0u16;
            if uses_lr {
                if seq.use_128x128_superblock {
                    lr_unit_shift = u16::from(br.read_bit().ok_or("truncated lr_unit_shift")?) + 1;
                } else {
                    lr_unit_shift = u16::from(br.read_bit().ok_or("truncated lr_unit_shift")?);
                    if lr_unit_shift != 0 {
                        lr_unit_shift += u16::from(br.read_bit().ok_or("truncated lr_unit_extra")?);
                    }
                }
                if uses_chroma_lr {
                    lr_uv_shift = u16::from(br.read_bit().ok_or("truncated lr_uv_shift")?);
                }
            }
            lr_fields = (types[0] & 3)
                | ((types[1] & 3) << 2)
                | ((types[2] & 3) << 4)
                | ((lr_unit_shift & 3) << 6)
                | ((lr_uv_shift & 1) << 8);
        }

        // TX mode.
        let tx_mode = if coded_lossless {
            0u32
        } else if br.read_bit().ok_or("truncated tx_mode_select")? {
            2u32
        } else {
            1u32
        };

        let reference_select = if frame_is_intra {
            false
        } else {
            br.read_bit().ok_or("truncated reference_select")?
        };
        let skip_mode_present = false;
        let allow_warped_motion =
            if frame_is_intra || error_resilient_mode || !seq.enable_warped_motion {
                false
            } else {
                br.read_bit().ok_or("truncated allow_warped_motion")?
            };
        let reduced_tx_set = br.read_bit().ok_or("truncated reduced_tx_set")?;

        // Global motion params.
        let prev_wm = if primary_ref_frame < 7 {
            self.refs[ref_frame_idx[primary_ref_frame as usize] as usize].map(|r| r.wm)
        } else {
            None
        };
        let wm =
            parse_av1_global_motion(&mut br, frame_is_intra, allow_high_precision_mv, prev_wm)?;

        // Film grain params.
        let film_grain_info = if seq.film_grain_params_present && (show_frame || showable_frame) {
            parse_av1_film_grain(&mut br, frame_type, &self.refs, seq.color.mono_chrome)?
        } else {
            // SAFETY: Plain C struct where zero-initialization is valid.
            unsafe { std::mem::zeroed() }
        };

        let target_surface_idx = self.alloc_free_surface()?;
        let curr_surface_id = self
            .session
            .as_ref()
            .ok_or("VA-API session missing")?
            .surface_id(target_surface_idx);
        let mut ref_frame_map = [VA_INVALID_SURFACE; 8];
        {
            let session = self.session.as_ref().ok_or("VA-API session missing")?;
            for (slot, dst) in self.refs.iter().zip(ref_frame_map.iter_mut()) {
                if let Some(meta) = slot {
                    *dst = session.surface_id(meta.surface_idx);
                }
            }
        }

        let seq_info_fields: u32 = u32::from(seq.still_picture)
            | (u32::from(seq.use_128x128_superblock) << 1)
            | (u32::from(seq.enable_filter_intra) << 2)
            | (u32::from(seq.enable_intra_edge_filter) << 3)
            | (u32::from(seq.enable_interintra_compound) << 4)
            | (u32::from(seq.enable_masked_compound) << 5)
            | (u32::from(seq.enable_dual_filter) << 6)
            | (u32::from(seq.enable_order_hint) << 7)
            | (u32::from(seq.enable_jnt_comp) << 8)
            | (u32::from(seq.enable_cdef) << 9)
            | (u32::from(seq.color.mono_chrome) << 10)
            | (u32::from(seq.color.color_range) << 11)
            | (u32::from(seq.color.subsampling_x) << 12)
            | (u32::from(seq.color.subsampling_y) << 13)
            | (u32::from(seq.film_grain_params_present) << 15);

        let pic_info_fields: u32 = (frame_type & 3)
            | (u32::from(show_frame) << 2)
            | (u32::from(showable_frame) << 3)
            | (u32::from(error_resilient_mode) << 4)
            | (u32::from(disable_cdf_update) << 5)
            | (u32::from(allow_screen_content_tools) << 6)
            | (u32::from(force_integer_mv) << 7)
            | (u32::from(allow_intrabc) << 8)
            | (u32::from(use_superres) << 9)
            | (u32::from(allow_high_precision_mv) << 10)
            | (u32::from(is_motion_mode_switchable) << 11)
            | (u32::from(use_ref_frame_mvs) << 12)
            | (u32::from(disable_frame_end_update_cdf) << 13)
            | (u32::from(uniform_tile_spacing) << 14)
            | (u32::from(allow_warped_motion) << 15);

        let mut pic_param: VaDecPictureParameterBufferAv1 =
            // SAFETY: Plain C struct where zero-initialization is valid.
            unsafe { std::mem::zeroed() };
        pic_param.profile = seq.profile;
        pic_param.order_hint_bits_minus_1 = seq.order_hint_bits.saturating_sub(1) as u8;
        pic_param.bit_depth_idx = if seq.color.bit_depth > 8 { 1 } else { 0 };
        pic_param.matrix_coefficients = seq.color.matrix_coefficients;
        pic_param.seq_info_fields = seq_info_fields;
        pic_param.current_frame = curr_surface_id;
        pic_param.current_display_picture = curr_surface_id;
        pic_param.anchor_frames_list = 0;
        pic_param.frame_width_minus1 = width.saturating_sub(1) as u16;
        pic_param.frame_height_minus1 = height.saturating_sub(1) as u16;
        pic_param.ref_frame_map = ref_frame_map;
        pic_param.ref_frame_idx = ref_frame_idx;
        pic_param.primary_ref_frame = primary_ref_frame;
        pic_param.order_hint = order_hint;
        pic_param.seg_info = seg_info;
        pic_param.film_grain_info = film_grain_info;
        pic_param.tile_cols = tile_cols as u8;
        pic_param.tile_rows = tile_rows as u8;
        pic_param.width_in_sbs_minus_1 = width_in_sbs_m1;
        pic_param.height_in_sbs_minus_1 = height_in_sbs_m1;
        pic_param.tile_count_minus_1 = tile_cols.saturating_mul(tile_rows).saturating_sub(1);
        pic_param.context_update_tile_id = context_update_tile_id;
        pic_param.pic_info_fields = pic_info_fields;
        pic_param.superres_scale_denominator = superres_denom;
        pic_param.interp_filter = interp_filter;
        pic_param.filter_level = filter_level;
        pic_param.filter_level_u = filter_level_u;
        pic_param.filter_level_v = filter_level_v;
        pic_param.loop_filter_info_fields = (sharpness_level & 7)
            | (u8::from(lf_delta_enabled) << 3)
            | (u8::from(lf_delta_update) << 4);
        pic_param.ref_deltas = ref_deltas;
        pic_param.mode_deltas = mode_deltas;
        pic_param.base_qindex = base_qindex;
        pic_param.y_dc_delta_q = y_dc_delta_q;
        pic_param.u_dc_delta_q = u_dc_delta_q;
        pic_param.u_ac_delta_q = u_ac_delta_q;
        pic_param.v_dc_delta_q = v_dc_delta_q;
        pic_param.v_ac_delta_q = v_ac_delta_q;
        pic_param.qmatrix_fields = u16::from(using_qmatrix)
            | ((qm_y & 0xf) << 1)
            | ((qm_u & 0xf) << 5)
            | ((qm_v & 0xf) << 9);
        pic_param.mode_control_fields = u32::from(delta_q_present)
            | ((delta_q_res & 3) << 1)
            | (u32::from(delta_lf_present) << 3)
            | ((delta_lf_res & 3) << 4)
            | (u32::from(delta_lf_multi) << 6)
            | ((tx_mode & 3) << 7)
            | (u32::from(reference_select) << 9)
            | (u32::from(reduced_tx_set) << 10)
            | (u32::from(skip_mode_present) << 11);
        pic_param.cdef_damping_minus_3 = cdef_damping_minus_3;
        pic_param.cdef_bits = cdef_bits;
        pic_param.cdef_y_strengths = cdef_y;
        pic_param.cdef_uv_strengths = cdef_uv;
        pic_param.loop_restoration_fields = lr_fields;
        pic_param.wm = wm;

        self.pending = Some(PendingFrame {
            pic_param,
            target_surface_idx,
            width,
            height,
            order_hint,
            show_frame,
            refresh_frame_flags,
            tile_cols,
            tile_rows,
            tile_size_bytes,
            tiles: Vec::new(),
        });

        if has_tile_group {
            br.byte_align();
            let tg_bytes = payload
                .get(br.byte_pos()..)
                .ok_or("AV1 OBU_FRAME missing tile group bytes")?;
            return self.parse_tile_group(tg_bytes, pts);
        }
        Ok(None)
    }

    fn parse_tile_group(
        &mut self,
        payload: &[u8],
        pts: i64,
    ) -> Result<Option<PlaybackFrame>, String> {
        let pending = self
            .pending
            .as_mut()
            .ok_or("AV1 tile group without preceding frame header")?;
        let num_tiles = pending.tile_cols.saturating_mul(pending.tile_rows).max(1);
        let mut br = Av1BitReader::new(payload);
        let (tg_start, tg_end) = if num_tiles > 1 {
            let has_start_end = br
                .read_bit()
                .ok_or("truncated tile_start_and_end_present_flag")?;
            if has_start_end {
                let tile_bits = (tile_log2(1, u32::from(pending.tile_cols.max(1)))
                    + tile_log2(1, u32::from(pending.tile_rows.max(1))))
                    as usize;
                let s = br.read_bits(tile_bits).ok_or("truncated tg_start")? as u16;
                let e = br.read_bits(tile_bits).ok_or("truncated tg_end")? as u16;
                (s, e)
            } else {
                (0, num_tiles - 1)
            }
        } else {
            (0, 0)
        };
        let expected_start =
            u16::try_from(pending.tiles.len()).map_err(|_| "AV1 pending tile count overflow")?;
        if tg_start != expected_start || tg_start > tg_end || tg_end >= num_tiles {
            self.pending = None;
            return Err("non-contiguous or out-of-range AV1 tile group".into());
        }
        br.byte_align();
        let mut pos = br.byte_pos();
        const MAX_AV1_FRAME_BYTES: usize = 32 * 1024 * 1024;
        let mut cumulative_bytes: usize = pending.tiles.iter().map(|(_, data)| data.len()).sum();

        for tile_num in tg_start..=tg_end {
            let tile_row = tile_num / pending.tile_cols.max(1);
            let tile_col = tile_num % pending.tile_cols.max(1);
            let tile_size = if tile_num == tg_end {
                payload.len().saturating_sub(pos)
            } else {
                let n = pending.tile_size_bytes;
                let size_slice = payload.get(pos..pos + n).ok_or("truncated AV1 tile size")?;
                pos += n;
                let mut sz = 0usize;
                for (i, &b) in size_slice.iter().enumerate() {
                    sz |= usize::from(b) << (i * 8);
                }
                sz + 1
            };
            cumulative_bytes = cumulative_bytes
                .checked_add(tile_size)
                .filter(|&total| total <= MAX_AV1_FRAME_BYTES)
                .ok_or("AV1 tile data exceeds frame budget")?;
            let tile_bytes = payload
                .get(pos..pos + tile_size)
                .ok_or("truncated AV1 tile payload")?;
            pos += tile_size;

            let mut sp: VaSliceParameterBufferAv1 =
                // SAFETY: Plain C struct where zero-initialization is valid.
                unsafe { std::mem::zeroed() };
            sp.slice_data_size = tile_bytes.len() as u32;
            sp.slice_data_offset = 0;
            sp.slice_data_flag = 0;
            sp.tile_row = tile_row;
            sp.tile_column = tile_col;
            sp.tg_start = tg_start;
            sp.tg_end = tg_end;
            pending.tiles.push((sp, tile_bytes.to_vec()));
        }

        if pending.tiles.len() < usize::from(num_tiles) {
            return Ok(None);
        }

        let completed = self.pending.take().ok_or("missing completed AV1 frame")?;
        let slice_pairs: Vec<(Param<'_>, &[u8])> = completed
            .tiles
            .iter()
            .map(|(sp, data)| (Param::new(sp), data.as_slice()))
            .collect();

        let session = self.session.as_mut().ok_or("VA-API session missing")?;
        session.submit_picture_with_slices(
            completed.target_surface_idx,
            Param::new(&completed.pic_param),
            None,
            &slice_pairs,
        )?;

        for (slot, ref_slot) in self.refs.iter_mut().enumerate() {
            if (completed.refresh_frame_flags & (1 << slot)) != 0 {
                *ref_slot = Some(RefSlotMeta {
                    surface_idx: completed.target_surface_idx,
                    width: completed.width,
                    height: completed.height,
                    order_hint: completed.order_hint,
                    seg_info: completed.pic_param.seg_info,
                    film_grain_info: completed.pic_param.film_grain_info,
                    wm: completed.pic_param.wm,
                });
            }
        }

        if completed.show_frame {
            let frame = session.readback_surface(
                completed.target_surface_idx,
                completed.width,
                completed.height,
                self.color,
                pts,
            )?;
            Ok(Some(frame))
        } else {
            Ok(None)
        }
    }
}

fn iter_obus(mut bytes: &[u8]) -> Vec<(u8, &[u8])> {
    let mut out = Vec::new();
    while let Some((&header, mut tail)) = bytes.split_first() {
        let obu_type = (header >> 3) & 15;
        let has_ext = (header & 4) != 0;
        let has_size = (header & 2) != 0;
        if has_ext {
            let Some((_, rest)) = tail.split_first() else {
                break;
            };
            tail = rest;
        }
        if has_size {
            let mut len = 0u64;
            let mut consumed = 0usize;
            for (i, &b) in tail.iter().take(8).enumerate() {
                len |= u64::from(b & 0x7f) << (i * 7);
                consumed = i + 1;
                if (b & 0x80) == 0 {
                    break;
                }
            }
            let Some(rest) = tail.get(consumed..) else {
                break;
            };
            let Ok(sz) = usize::try_from(len) else {
                break;
            };
            let Some((payload, next)) = rest.split_at_checked(sz) else {
                break;
            };
            out.push((obu_type, payload));
            bytes = next;
        } else {
            out.push((obu_type, tail));
            break;
        }
    }
    out
}

fn parse_av1_frame_size(
    br: &mut Av1BitReader<'_>,
    seq: &SequenceHeader,
    override_flag: bool,
) -> Result<(u32, u32, bool, u8), String> {
    let (w, h) = if override_flag {
        (
            br.read_bits(seq.frame_width_bits as usize)
                .ok_or("truncated frame_width")?
                + 1,
            br.read_bits(seq.frame_height_bits as usize)
                .ok_or("truncated frame_height")?
                + 1,
        )
    } else {
        (seq.max_frame_width, seq.max_frame_height)
    };
    let (use_superres, denom) =
        if seq.enable_superres && br.read_bit().ok_or("truncated use_superres")? {
            (
                true,
                br.read_bits(3).ok_or("truncated coded_denom")? as u8 + 9,
            )
        } else {
            (false, 8)
        };
    Ok((w, h, use_superres, denom))
}

fn parse_av1_render_size(br: &mut Av1BitReader<'_>) -> Result<(), String> {
    if br
        .read_bit()
        .ok_or("truncated render_and_frame_size_different")?
    {
        let _ = br.read_bits(16).ok_or("truncated render_width")?;
        let _ = br.read_bits(16).ok_or("truncated render_height")?;
    }
    Ok(())
}

type Av1TileInfoResult = (u16, u16, bool, [u16; 63], [u16; 63], u16, usize);

fn parse_av1_tile_info(
    br: &mut Av1BitReader<'_>,
    seq: &SequenceHeader,
    width: u32,
    height: u32,
) -> Result<Av1TileInfoResult, String> {
    let sb_size = if seq.use_128x128_superblock { 128 } else { 64 };
    let sb_cols = width.div_ceil(sb_size).max(1);
    let sb_rows = height.div_ceil(sb_size).max(1);
    let max_tile_width_sb = 4096 / sb_size;
    let max_tile_area_sb = (4096 * 2304) / (sb_size * sb_size);

    let min_log2_cols = tile_log2(max_tile_width_sb, sb_cols);
    let max_log2_cols = tile_log2(1, sb_cols.min(64));
    let max_log2_rows = tile_log2(1, sb_rows.min(64));
    let min_log2_tiles = tile_log2(max_tile_area_sb, sb_cols * sb_rows).max(min_log2_cols);

    let uniform = br.read_bit().ok_or("truncated uniform_tile_spacing_flag")?;
    let mut width_in_sbs_m1 = [0u16; 63];
    let mut height_in_sbs_m1 = [0u16; 63];

    let (tile_cols, tile_rows) = if uniform {
        let mut log2_cols = min_log2_cols;
        while log2_cols < max_log2_cols && br.read_bit().ok_or("truncated inc_tile_cols")? {
            log2_cols += 1;
        }
        let tile_w_sb = sb_cols.div_ceil(1 << log2_cols);
        let mut cols = 0usize;
        let mut start = 0u32;
        while start < sb_cols {
            let w = tile_w_sb.min(sb_cols - start);
            if cols < 63 {
                width_in_sbs_m1[cols] = w.saturating_sub(1) as u16;
            }
            start += tile_w_sb;
            cols += 1;
        }

        let min_log2_rows = min_log2_tiles.saturating_sub(log2_cols);
        let mut log2_rows = min_log2_rows;
        while log2_rows < max_log2_rows && br.read_bit().ok_or("truncated inc_tile_rows")? {
            log2_rows += 1;
        }
        let tile_h_sb = sb_rows.div_ceil(1 << log2_rows);
        let mut rows = 0usize;
        let mut rstart = 0u32;
        while rstart < sb_rows {
            let h = tile_h_sb.min(sb_rows - rstart);
            if rows < 63 {
                height_in_sbs_m1[rows] = h.saturating_sub(1) as u16;
            }
            rstart += tile_h_sb;
            rows += 1;
        }
        (cols as u16, rows as u16)
    } else {
        let mut widest = 0u32;
        let mut start = 0u32;
        let mut cols = 0usize;
        while start < sb_cols {
            let max_w = (sb_cols - start).min(max_tile_width_sb);
            let w = br.read_ns(max_w).ok_or("truncated width_in_sbs_minus_1")? + 1;
            if cols < 63 {
                width_in_sbs_m1[cols] = (w - 1) as u16;
            }
            widest = widest.max(w);
            start += w;
            cols += 1;
        }
        let max_tile_h_sb = (max_tile_area_sb / widest.max(1)).max(1);
        let mut rstart = 0u32;
        let mut rows = 0usize;
        while rstart < sb_rows {
            let max_h = (sb_rows - rstart).min(max_tile_h_sb);
            let h = br.read_ns(max_h).ok_or("truncated height_in_sbs_minus_1")? + 1;
            if rows < 63 {
                height_in_sbs_m1[rows] = (h - 1) as u16;
            }
            rstart += h;
            rows += 1;
        }
        (cols as u16, rows as u16)
    };

    let (ctx_tile_id, tile_size_bytes) = if tile_cols > 1 || tile_rows > 1 {
        let cols_log2 = tile_log2(1, u32::from(tile_cols));
        let rows_log2 = tile_log2(1, u32::from(tile_rows));
        let ctx_id = br
            .read_bits((cols_log2 + rows_log2) as usize)
            .ok_or("truncated context_update_tile_id")? as u16;
        let sz_bytes = br.read_bits(2).ok_or("truncated tile_size_bytes_minus_1")? as usize + 1;
        (ctx_id, sz_bytes)
    } else {
        (0, 4)
    };

    Ok((
        tile_cols,
        tile_rows,
        uniform,
        width_in_sbs_m1,
        height_in_sbs_m1,
        ctx_tile_id,
        tile_size_bytes,
    ))
}

fn tile_log2(blk_size: u32, target: u32) -> u32 {
    let mut k = 0u32;
    while (blk_size << k) < target {
        k += 1;
    }
    k
}

fn read_av1_delta_q(br: &mut Av1BitReader<'_>) -> Result<i8, String> {
    if br.read_bit().ok_or("truncated delta_coded")? {
        Ok(br.read_su(7).ok_or("truncated delta_q")? as i8)
    } else {
        Ok(0)
    }
}

fn av1_relative_dist(a: u8, b: u8, order_hint_bits: u32) -> i32 {
    if order_hint_bits == 0 {
        return 0;
    }
    let m = 1i32 << (order_hint_bits - 1);
    let diff = i32::from(a) - i32::from(b);
    (diff & (m - 1)) - (diff & m)
}

/// AV1 §7.8 `set_frame_refs`: derive the 7 inter reference slots from `last_frame_idx` and `gold_frame_idx`.
fn compute_av1_short_ref_frames(
    refs: &[Option<RefSlotMeta>; 8],
    cur_order_hint: u8,
    order_hint_bits: u32,
    last_frame_idx: u8,
    gold_frame_idx: u8,
) -> [u8; 7] {
    let mut ref_idx = [None::<u8>; 7];
    let mut used = [false; 8];
    let last = last_frame_idx.min(7);
    let gold = gold_frame_idx.min(7);
    ref_idx[0] = Some(last); // LAST_FRAME
    ref_idx[3] = Some(gold); // GOLDEN_FRAME
    used[last as usize] = true;
    used[gold as usize] = true;

    let mut shifted_hints = [0i32; 8];
    let cur_hint = 1i32 << order_hint_bits.saturating_sub(1);
    for (i, slot) in refs.iter().enumerate() {
        let oh = slot.map_or(0, |r| r.order_hint);
        shifted_hints[i] = cur_hint + av1_relative_dist(oh, cur_order_hint, order_hint_bits);
    }

    let last_hint = shifted_hints[last as usize];
    let gold_hint = shifted_hints[gold as usize];

    let find_latest = |used: &[bool; 8], limit: i32| -> Option<u8> {
        let mut best: Option<(u8, i32)> = None;
        for (i, &h) in shifted_hints.iter().enumerate() {
            if !used[i] && h < limit && best.is_none_or(|(_, bh)| h >= bh) {
                best = Some((i as u8, h));
            }
        }
        best.map(|(i, _)| i)
    };
    let find_earliest = |used: &[bool; 8], limit: i32| -> Option<u8> {
        let mut best: Option<(u8, i32)> = None;
        for (i, &h) in shifted_hints.iter().enumerate() {
            if !used[i] && h >= limit && best.is_none_or(|(_, bh)| h < bh) {
                best = Some((i as u8, h));
            }
        }
        best.map(|(i, _)| i)
    };

    // ALTREF_FRAME (6): latest future frame.
    if let Some(i) = find_latest(&used, i32::MAX)
        && shifted_hints[i as usize] >= cur_hint
    {
        ref_idx[6] = Some(i);
        used[i as usize] = true;
    }
    // BWDREF_FRAME (4), ALTREF2_FRAME (5): earliest future frames.
    for target in [4usize, 5usize] {
        if let Some(i) = find_earliest(&used, cur_hint) {
            ref_idx[target] = Some(i);
            used[i as usize] = true;
        }
    }
    // LAST2 (1), LAST3 (2), BWDREF (4), ALTREF2 (5), ALTREF (6): latest backward frames.
    for target in [1usize, 2, 4, 5, 6] {
        if ref_idx[target].is_none()
            && let Some(i) = find_latest(&used, cur_hint)
        {
            ref_idx[target] = Some(i);
            used[i as usize] = true;
        }
    }
    // Fallback for any remaining slot: earliest overall ref slot.
    let fallback = (0..8u8)
        .min_by_key(|&i| shifted_hints[i as usize])
        .unwrap_or(last);
    let _ = (last_hint, gold_hint);
    let mut out = [fallback; 7];
    for (dst, src) in out.iter_mut().zip(ref_idx.iter()) {
        if let Some(v) = src {
            *dst = *v;
        }
    }
    out
}

fn parse_av1_segmentation(
    br: &mut Av1BitReader<'_>,
    primary_ref_frame: u8,
    prev: Option<VaSegmentationStructAv1>,
) -> Result<VaSegmentationStructAv1, String> {
    // SAFETY: Plain C struct where zero-initialization is valid.
    let mut seg: VaSegmentationStructAv1 = unsafe { std::mem::zeroed() };
    let enabled = br.read_bit().ok_or("truncated segmentation_enabled")?;
    if !enabled {
        return Ok(seg);
    }

    let (update_map, temporal_update, update_data) = if primary_ref_frame == 7 {
        (true, false, true)
    } else {
        let um = br.read_bit().ok_or("truncated segmentation_update_map")?;
        let tu = if um {
            br.read_bit()
                .ok_or("truncated segmentation_temporal_update")?
        } else {
            false
        };
        let ud = br.read_bit().ok_or("truncated segmentation_update_data")?;
        (um, tu, ud)
    };

    seg.segment_info_fields = 1
        | (u32::from(update_map) << 1)
        | (u32::from(temporal_update) << 2)
        | (u32::from(update_data) << 3);

    if update_data {
        const FEATURE_BITS: [usize; 8] = [8, 6, 6, 6, 6, 3, 0, 0];
        const FEATURE_SIGNED: [bool; 8] = [true, true, true, true, true, false, false, false];
        const FEATURE_MAX: [i16; 8] = [255, 63, 63, 63, 63, 7, 0, 0];
        for seg_id in 0..8 {
            for feat in 0..8 {
                if br.read_bit().ok_or("truncated feature_enabled")? {
                    seg.feature_mask[seg_id] |= 1 << feat;
                    let bits = FEATURE_BITS[feat];
                    let val = if bits == 0 {
                        0i16
                    } else if FEATURE_SIGNED[feat] {
                        br.read_su(bits + 1)
                            .ok_or("truncated seg feature_value")?
                            .clamp(-i32::from(FEATURE_MAX[feat]), i32::from(FEATURE_MAX[feat]))
                            as i16
                    } else {
                        (br.read_bits(bits).ok_or("truncated seg feature_value")? as i16)
                            .min(FEATURE_MAX[feat])
                    };
                    seg.feature_data[seg_id][feat] = val;
                }
            }
        }
    } else if let Some(p) = prev {
        seg.feature_data = p.feature_data;
        seg.feature_mask = p.feature_mask;
    }

    Ok(seg)
}

fn av1_decode_subexp(br: &mut Av1BitReader<'_>, num_syms: u32) -> Result<u32, String> {
    let mut i = 0u32;
    let mut mk = 0u32;
    loop {
        let b2 = if i > 0 { 3 + i - 1 } else { 3 };
        let a = 1u32 << b2;
        if num_syms <= mk + 3 * a {
            let v = br.read_ns(num_syms - mk).ok_or("truncated subexp ns")?;
            return Ok(v + mk);
        }
        if br.read_bit().ok_or("truncated subexp_more_bits")? {
            i += 1;
            mk += a;
        } else {
            let v = br.read_bits(b2 as usize).ok_or("truncated subexp_bits")?;
            return Ok(v + mk);
        }
    }
}

fn av1_decode_signed_subexp_with_ref(
    br: &mut Av1BitReader<'_>,
    low: i32,
    high: i32,
    r: i32,
) -> Result<i32, String> {
    let x = av1_decode_subexp(br, (high - low) as u32)? as i32;
    let n = high - low;
    let ref_off = r - low;
    let v = if (ref_off * 2) <= n {
        let recenter = if x > 2 * ref_off {
            x
        } else if (x & 1) != 0 {
            ref_off - ((x + 1) >> 1)
        } else {
            ref_off + (x >> 1)
        };
        recenter + low
    } else {
        let rev_ref = n - 1 - ref_off;
        let recenter = if x > 2 * rev_ref {
            x
        } else if (x & 1) != 0 {
            rev_ref - ((x + 1) >> 1)
        } else {
            rev_ref + (x >> 1)
        };
        high - 1 - recenter
    };
    Ok(v)
}

fn av1_read_global_param(
    br: &mut Av1BitReader<'_>,
    wmtype: u32,
    idx: usize,
    prev: i32,
    allow_high_precision_mv: bool,
) -> Result<i32, String> {
    const WARPEDMODEL_PREC_BITS: i32 = 16;
    const GM_ABS_ALPHA_BITS: i32 = 12;
    const GM_ALPHA_PREC_BITS: i32 = 15;
    const GM_ABS_TRANS_ONLY_BITS: i32 = 9;
    const GM_TRANS_ONLY_PREC_BITS: i32 = 3;
    const GM_ABS_TRANS_BITS: i32 = 12;
    const GM_TRANS_PREC_BITS: i32 = 6;

    let (abs_bits, prec_bits) = if idx < 2 {
        if wmtype == 1 {
            (
                GM_ABS_TRANS_ONLY_BITS - i32::from(!allow_high_precision_mv),
                GM_TRANS_ONLY_PREC_BITS - i32::from(!allow_high_precision_mv),
            )
        } else {
            (GM_ABS_TRANS_BITS, GM_TRANS_PREC_BITS)
        }
    } else {
        (GM_ABS_ALPHA_BITS, GM_ALPHA_PREC_BITS)
    };
    let prec_diff = WARPEDMODEL_PREC_BITS - prec_bits;
    let round = if (idx % 3) == 2 {
        1i32 << WARPEDMODEL_PREC_BITS
    } else {
        0
    };
    let sub = if (idx % 3) == 2 { 1i32 << prec_bits } else { 0 };
    let mx = 1i32 << abs_bits;
    let r = (prev >> prec_diff) - sub;
    let v = av1_decode_signed_subexp_with_ref(br, -mx, mx + 1, r)?;
    Ok((v << prec_diff) + round)
}

fn parse_av1_global_motion(
    br: &mut Av1BitReader<'_>,
    frame_is_intra: bool,
    allow_high_precision_mv: bool,
    prev_wm: Option<[VaWarpedMotionParamsAv1; 7]>,
) -> Result<[VaWarpedMotionParamsAv1; 7], String> {
    let identity = VaWarpedMotionParamsAv1 {
        wmtype: 0,
        wmmat: [0, 0, 1 << 16, 0, 0, 1 << 16, 0, 0],
        invalid: 0,
        va_reserved: [0; 4],
    };
    let mut wm = [identity; 7];
    if frame_is_intra {
        return Ok(wm);
    }
    for (ref_idx, slot) in wm.iter_mut().enumerate() {
        let prev = prev_wm.map_or(identity.wmmat, |p| p[ref_idx].wmmat);
        let is_global = br.read_bit().ok_or("truncated is_global")?;
        if !is_global {
            *slot = identity;
            continue;
        }
        let is_rot_zoom = br.read_bit().ok_or("truncated is_rot_zoom")?;
        let wmtype = if is_rot_zoom {
            2 // ROTZOOM
        } else if br.read_bit().ok_or("truncated is_translation")? {
            1 // TRANSLATION
        } else {
            3 // AFFINE
        };
        slot.wmtype = wmtype;
        if wmtype >= 2 {
            slot.wmmat[2] = av1_read_global_param(br, wmtype, 2, prev[2], allow_high_precision_mv)?;
            slot.wmmat[3] = av1_read_global_param(br, wmtype, 3, prev[3], allow_high_precision_mv)?;
            if wmtype == 3 {
                slot.wmmat[4] =
                    av1_read_global_param(br, wmtype, 4, prev[4], allow_high_precision_mv)?;
                slot.wmmat[5] =
                    av1_read_global_param(br, wmtype, 5, prev[5], allow_high_precision_mv)?;
            } else {
                slot.wmmat[4] = -slot.wmmat[3];
                slot.wmmat[5] = slot.wmmat[2];
            }
        }
        if wmtype >= 1 {
            slot.wmmat[0] = av1_read_global_param(br, wmtype, 0, prev[0], allow_high_precision_mv)?;
            slot.wmmat[1] = av1_read_global_param(br, wmtype, 1, prev[1], allow_high_precision_mv)?;
        }
    }
    Ok(wm)
}

fn parse_av1_film_grain(
    br: &mut Av1BitReader<'_>,
    frame_type: u32,
    refs: &[Option<RefSlotMeta>; 8],
    mono_chrome: bool,
) -> Result<VaFilmGrainStructAv1, String> {
    // SAFETY: Plain C struct where zero-initialization is valid.
    let mut fg: VaFilmGrainStructAv1 = unsafe { std::mem::zeroed() };
    let apply_grain = br.read_bit().ok_or("truncated apply_grain")?;
    if !apply_grain {
        return Ok(fg);
    }
    let grain_seed = br.read_bits(16).ok_or("truncated grain_seed")? as u16;
    let update_grain = if frame_type == 1 {
        br.read_bit().ok_or("truncated update_grain")?
    } else {
        true
    };
    if !update_grain {
        let ref_idx = br
            .read_bits(3)
            .ok_or("truncated film_grain_params_ref_idx")? as usize;
        if let Some(meta) = refs[ref_idx] {
            fg = meta.film_grain_info;
            fg.grain_seed = grain_seed;
            fg.film_grain_info_fields |= 1;
            return Ok(fg);
        }
    }

    fg.grain_seed = grain_seed;
    fg.num_y_points = br.read_bits(4).ok_or("truncated num_y_points")? as u8;
    for i in 0..usize::from(fg.num_y_points).min(14) {
        fg.point_y_value[i] = br.read_bits(8).ok_or("truncated point_y_value")? as u8;
        fg.point_y_scaling[i] = br.read_bits(8).ok_or("truncated point_y_scaling")? as u8;
    }
    let chroma_scaling_from_luma = if mono_chrome {
        false
    } else {
        br.read_bit().ok_or("truncated chroma_scaling_from_luma")?
    };
    // VA-API AV1 path decodes 4:2:0 (subsampling_x=1, subsampling_y=1): skip chroma
    // point counts when num_y_points == 0 per AV1 spec §5.9.30.
    if !(mono_chrome || chroma_scaling_from_luma || fg.num_y_points == 0) {
        fg.num_cb_points = br.read_bits(4).ok_or("truncated num_cb_points")? as u8;
        for i in 0..usize::from(fg.num_cb_points).min(10) {
            fg.point_cb_value[i] = br.read_bits(8).ok_or("truncated point_cb_value")? as u8;
            fg.point_cb_scaling[i] = br.read_bits(8).ok_or("truncated point_cb_scaling")? as u8;
        }
        fg.num_cr_points = br.read_bits(4).ok_or("truncated num_cr_points")? as u8;
        for i in 0..usize::from(fg.num_cr_points).min(10) {
            fg.point_cr_value[i] = br.read_bits(8).ok_or("truncated point_cr_value")? as u8;
            fg.point_cr_scaling[i] = br.read_bits(8).ok_or("truncated point_cr_scaling")? as u8;
        }
    }
    let grain_scaling_minus_8 = br.read_bits(2).ok_or("truncated grain_scaling_minus_8")?;
    let ar_coeff_lag = br.read_bits(2).ok_or("truncated ar_coeff_lag")?;
    let num_pos_luma = (2 * ar_coeff_lag * (ar_coeff_lag + 1)) as usize;
    let num_pos_chroma = if fg.num_y_points > 0 {
        num_pos_luma + 1
    } else {
        num_pos_luma
    };
    if fg.num_y_points > 0 {
        for coeff in fg.ar_coeffs_y.iter_mut().take(num_pos_luma.min(24)) {
            let v = br.read_bits(8).ok_or("truncated ar_coeffs_y")? as i32 - 128;
            *coeff = v as i8;
        }
    }
    if chroma_scaling_from_luma || fg.num_cb_points > 0 {
        for coeff in fg.ar_coeffs_cb.iter_mut().take(num_pos_chroma.min(25)) {
            let v = br.read_bits(8).ok_or("truncated ar_coeffs_cb")? as i32 - 128;
            *coeff = v as i8;
        }
    }
    if chroma_scaling_from_luma || fg.num_cr_points > 0 {
        for coeff in fg.ar_coeffs_cr.iter_mut().take(num_pos_chroma.min(25)) {
            let v = br.read_bits(8).ok_or("truncated ar_coeffs_cr")? as i32 - 128;
            *coeff = v as i8;
        }
    }
    let ar_coeff_shift_minus_6 = br.read_bits(2).ok_or("truncated ar_coeff_shift_minus_6")?;
    let grain_scale_shift = br.read_bits(2).ok_or("truncated grain_scale_shift")?;
    if fg.num_cb_points > 0 {
        fg.cb_mult = br.read_bits(8).ok_or("truncated cb_mult")? as u8;
        fg.cb_luma_mult = br.read_bits(8).ok_or("truncated cb_luma_mult")? as u8;
        fg.cb_offset = br.read_bits(9).ok_or("truncated cb_offset")? as u16;
    }
    if fg.num_cr_points > 0 {
        fg.cr_mult = br.read_bits(8).ok_or("truncated cr_mult")? as u8;
        fg.cr_luma_mult = br.read_bits(8).ok_or("truncated cr_luma_mult")? as u8;
        fg.cr_offset = br.read_bits(9).ok_or("truncated cr_offset")? as u16;
    }
    let overlap_flag = br.read_bit().ok_or("truncated overlap_flag")?;
    let clip_to_restricted_range = br.read_bit().ok_or("truncated clip_to_restricted_range")?;

    fg.film_grain_info_fields = 1
        | (u32::from(chroma_scaling_from_luma) << 1)
        | ((grain_scaling_minus_8 & 3) << 2)
        | ((ar_coeff_lag & 3) << 4)
        | ((ar_coeff_shift_minus_6 & 3) << 6)
        | ((grain_scale_shift & 3) << 8)
        | (u32::from(overlap_flag) << 10)
        | (u32::from(clip_to_restricted_range) << 11);

    Ok(fg)
}
