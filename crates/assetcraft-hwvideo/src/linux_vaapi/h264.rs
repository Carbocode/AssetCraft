//! Stateless H.264 / AVC hardware decoder over `libva.so.2` (`VAPictureParameterBufferH264` +
//! `VAIQMatrixBufferH264` + `VASliceParameterBufferH264`).
//!
//! Supports progressive 8-bit 4:2:0 H.264 (Baseline / Main / High) on AMD (`radeonsi`) and Intel
//! (`iHD`/`i965`) GPUs without any compile-time `libva-devel` headers or `bindgen`.

use craft::media::bitstream::{BitReader, annexb_nals, length_prefixed_nals, unescape_rbsp};
use craft::video::frame::{ColorTags, VideoFrame};
use craft::video::h264::decode::params::{Pps, Sps};

use crate::bitstream::StreamSpec;

use super::va::{VA_INVALID_SURFACE, VA_PROFILE_H264_HIGH, VA_PROFILE_H264_MAIN, VaSession};

const SURFACE_POOL_SIZE: usize = 20;

const VA_PICTURE_H264_INVALID: u32 = 0x0000_0001;
const VA_PICTURE_H264_SHORT_TERM_REFERENCE: u32 = 0x0000_0008;
const VA_PICTURE_H264_LONG_TERM_REFERENCE: u32 = 0x0000_0010;

#[repr(C)]
#[derive(Clone, Copy)]
struct VaPictureH264 {
    picture_id: u32,
    frame_idx: u32,
    flags: u32,
    top_field_order_cnt: i32,
    bottom_field_order_cnt: i32,
    va_reserved: [u32; 4],
}

impl VaPictureH264 {
    fn invalid() -> Self {
        Self {
            picture_id: VA_INVALID_SURFACE,
            frame_idx: 0,
            flags: VA_PICTURE_H264_INVALID,
            top_field_order_cnt: 0,
            bottom_field_order_cnt: 0,
            va_reserved: [0; 4],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaPictureParameterBufferH264 {
    curr_pic: VaPictureH264,
    reference_frames: [VaPictureH264; 16],
    picture_width_in_mbs_minus1: u16,
    picture_height_in_mbs_minus1: u16,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
    num_ref_frames: u8,
    seq_fields: u32,
    num_slice_groups_minus1: u8,
    slice_group_map_type: u8,
    slice_group_change_rate_minus1: u16,
    pic_init_qp_minus26: i8,
    pic_init_qs_minus26: i8,
    chroma_qp_index_offset: i8,
    second_chroma_qp_index_offset: i8,
    pic_fields: u32,
    frame_num: u16,
    va_reserved: [u32; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaIqMatrixBufferH264 {
    scaling_list_4x4: [[u8; 16]; 6],
    scaling_list_8x8: [[u8; 64]; 2],
    va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaSliceParameterBufferH264 {
    slice_data_size: u32,
    slice_data_offset: u32,
    slice_data_flag: u32,
    slice_data_bit_offset: u16,
    first_mb_in_slice: u16,
    slice_type: u8,
    direct_spatial_mv_pred_flag: u8,
    num_ref_idx_l0_active_minus1: u8,
    num_ref_idx_l1_active_minus1: u8,
    cabac_init_idc: u8,
    slice_qp_delta: i8,
    disable_deblocking_filter_idc: u8,
    slice_alpha_c0_offset_div2: i8,
    slice_beta_offset_div2: i8,
    ref_pic_list0: [VaPictureH264; 32],
    ref_pic_list1: [VaPictureH264; 32],
    luma_log2_weight_denom: u8,
    chroma_log2_weight_denom: u8,
    luma_weight_l0_flag: u8,
    luma_weight_l0: [i16; 32],
    luma_offset_l0: [i16; 32],
    chroma_weight_l0_flag: u8,
    chroma_weight_l0: [[i16; 2]; 32],
    chroma_offset_l0: [[i16; 2]; 32],
    luma_weight_l1_flag: u8,
    luma_weight_l1: [i16; 32],
    luma_offset_l1: [i16; 32],
    chroma_weight_l1_flag: u8,
    chroma_weight_l1: [[i16; 2]; 32],
    chroma_offset_l1: [[i16; 2]; 32],
    va_reserved: [u32; 4],
}

fn struct_as_bytes<T: Copy>(val: &T) -> &[u8] {
    let ptr = (val as *const T).cast::<u8>();
    // SAFETY: `val` is a `#[repr(C)]` POD struct initialized in full (including padding via `zeroed`).
    unsafe { std::slice::from_raw_parts(ptr, std::mem::size_of::<T>()) }
}

#[derive(Clone, Copy)]
struct DpbEntry {
    surface_idx: usize,
    frame_num: u16,
    poc: i32,
    long_term: bool,
    long_term_frame_idx: u32,
    is_ref: bool,
    needs_output: bool,
    pts: i64,
    width: u32,
    height: u32,
}

#[derive(Clone)]
enum RefMod {
    ShortTermSub(u32),
    ShortTermAdd(u32),
    LongTerm(u32),
}

#[derive(Clone)]
enum Mmco {
    UnmarkShort(u32),
    UnmarkLong(u32),
    MarkLong { diff_minus1: u32, long_idx: u32 },
    MaxLongTermPlus1(u32),
    ClearAll,
    MarkCurrentLong(u32),
}

struct ParsedSlice {
    nal_ref_idc: u8,
    is_idr: bool,
    first_mb_in_slice: u16,
    slice_type: u8,
    pps_id: usize,
    frame_num: u16,
    poc_lsb: u32,
    delta_poc_bottom: i32,
    direct_spatial_mv_pred: u8,
    num_ref_l0: usize,
    num_ref_l1: usize,
    ref_mod_l0: Vec<RefMod>,
    ref_mod_l1: Vec<RefMod>,
    luma_log2_weight_denom: u8,
    chroma_log2_weight_denom: u8,
    luma_weight_l0_flag: u8,
    luma_weight_l0: [i16; 32],
    luma_offset_l0: [i16; 32],
    chroma_weight_l0_flag: u8,
    chroma_weight_l0: [[i16; 2]; 32],
    chroma_offset_l0: [[i16; 2]; 32],
    luma_weight_l1_flag: u8,
    luma_weight_l1: [i16; 32],
    luma_offset_l1: [i16; 32],
    chroma_weight_l1_flag: u8,
    chroma_weight_l1: [[i16; 2]; 32],
    chroma_offset_l1: [[i16; 2]; 32],
    long_term_reference_flag: bool,
    adaptive_marking: Option<Vec<Mmco>>,
    cabac_init_idc: u8,
    slice_qp_delta: i8,
    disable_deblocking_filter_idc: u8,
    slice_alpha_c0_offset_div2: i8,
    slice_beta_offset_div2: i8,
    slice_data_bit_offset: u16,
}

pub struct H264VaapiDecoder {
    session: Option<VaSession>,
    nal_length_size: Option<u8>,
    spss: Vec<Option<Sps>>,
    ppss: Vec<Option<Pps>>,
    dpb: Vec<DpbEntry>,
    prev_poc_msb: i32,
    prev_poc_lsb: u32,
    prev_frame_num: u16,
    frame_num_offset: i32,
    max_long_term_frame_idx: Option<u32>,
    color: ColorTags,
}

impl H264VaapiDecoder {
    pub fn reset(&mut self) {
        self.dpb.clear();
        self.prev_poc_msb = 0;
        self.prev_poc_lsb = 0;
        self.prev_frame_num = 0;
        self.frame_num_offset = 0;
        self.max_long_term_frame_idx = None;
    }

    pub fn new(spec: &StreamSpec) -> Result<Self, String> {
        if spec.bit_depth != 8 {
            return Err(format!(
                "VA-API H.264 supports 8-bit 4:2:0 (got {}-bit)",
                spec.bit_depth
            ));
        }
        if !super::va::supported_codecs().contains(&crate::bitstream::HwCodec::H264) {
            return Err("VA-API H.264 not supported by local DRM render node".into());
        }

        let mut dec = Self {
            session: None,
            nal_length_size: spec.nal_length_size,
            spss: vec![None; 32],
            ppss: vec![None; 256],
            dpb: Vec::new(),
            prev_poc_msb: 0,
            prev_poc_lsb: 0,
            prev_frame_num: 0,
            frame_num_offset: 0,
            max_long_term_frame_idx: None,
            color: spec.color,
        };

        for ps in &spec.parameter_sets {
            dec.ingest_param_nal(ps)?;
        }

        if let Some(sps) = dec.spss.iter().flatten().next().cloned() {
            dec.validate_sps(&sps)?;
            dec.ensure_session(&sps)?;
        }
        Ok(dec)
    }

    fn validate_sps(&self, sps: &Sps) -> Result<(), String> {
        if !sps.frame_mbs_only {
            return Err("VA-API H.264 interlaced streams fall back to CPU".into());
        }
        if sps.chroma_format_idc != 1 || sps.bit_depth_luma != 8 || sps.bit_depth_chroma != 8 {
            return Err("VA-API H.264 requires 8-bit 4:2:0".into());
        }
        if !matches!(sps.pic_order_cnt_type, 0 | 2) {
            return Err(format!(
                "VA-API H.264 unsupported pic_order_cnt_type {}",
                sps.pic_order_cnt_type
            ));
        }
        Ok(())
    }

    fn ingest_param_nal(&mut self, nal: &[u8]) -> Result<(), String> {
        let Some(&hdr) = nal.first() else {
            return Ok(());
        };
        let nal_type = hdr & 31;
        match nal_type {
            7 => {
                let rbsp = unescape_rbsp(&nal[1..]);
                let sps = Sps::parse(&rbsp).map_err(|e| format!("H.264 SPS parse failed: {e}"))?;
                self.validate_sps(&sps)?;
                let id = sps.id as usize;
                if id < self.spss.len() {
                    self.spss[id] = Some(sps);
                }
            }
            8 => {
                let rbsp = unescape_rbsp(&nal[1..]);
                let pps = Pps::parse(&rbsp, &self.spss)
                    .map_err(|e| format!("H.264 PPS parse failed: {e}"))?;
                let id = pps.id as usize;
                if id < self.ppss.len() {
                    self.ppss[id] = Some(pps);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn ensure_session(&mut self, sps: &Sps) -> Result<(), String> {
        let coded_w = sps.pic_width_in_mbs.saturating_mul(16);
        let coded_h = sps.frame_height_in_mbs().saturating_mul(16);
        let needs_new = match &self.session {
            Some(s) => s.width() != coded_w || s.height() != coded_h,
            None => true,
        };
        if needs_new {
            let session =
                VaSession::new(VA_PROFILE_H264_HIGH, coded_w, coded_h, 8, SURFACE_POOL_SIZE)
                    .or_else(|_| {
                        VaSession::new(VA_PROFILE_H264_MAIN, coded_w, coded_h, 8, SURFACE_POOL_SIZE)
                    })?;
            self.session = Some(session);
            self.dpb.clear();
        }
        Ok(())
    }

    fn alloc_free_surface(&self) -> Result<usize, String> {
        let count = self
            .session
            .as_ref()
            .ok_or("VA-API H.264 session missing")?
            .surface_count();
        for idx in 0..count {
            if !self.dpb.iter().any(|e| e.surface_idx == idx) {
                return Ok(idx);
            }
        }
        Err("no free VA-API surface in H.264 pool".into())
    }

    pub fn decode_packet(&mut self, packet: &[u8], pts: i64) -> Result<Vec<VideoFrame>, String> {
        let nals: Vec<&[u8]> = if let Some(len_size) = self.nal_length_size {
            length_prefixed_nals(packet, usize::from(len_size))
                .map_err(|_| "invalid H.264 length-prefixed NAL")?
        } else {
            annexb_nals(packet)
        };

        let mut slice_nals: Vec<(&[u8], ParsedSlice)> = Vec::new();
        for nal in nals {
            let Some(&hdr) = nal.first() else {
                continue;
            };
            let nal_type = hdr & 31;
            match nal_type {
                7 | 8 => self.ingest_param_nal(nal)?,
                1 | 5 => {
                    let parsed = self.parse_slice_header(nal)?;
                    slice_nals.push((nal, parsed));
                }
                _ => {}
            }
        }

        if slice_nals.is_empty() {
            return Ok(Vec::new());
        }

        let first = &slice_nals[0].1;
        let pps = self
            .ppss
            .get(first.pps_id)
            .and_then(|p| p.as_ref())
            .ok_or("H.264 slice references unknown PPS")?
            .clone();
        let sps = self
            .spss
            .get(pps.sps_id as usize)
            .and_then(|s| s.as_ref())
            .ok_or("H.264 PPS references unknown SPS")?
            .clone();
        self.validate_sps(&sps)?;
        self.ensure_session(&sps)?;

        let mut emitted = Vec::new();
        if first.is_idr {
            self.drain_dpb_outputs(&mut emitted)?;
            self.dpb.clear();
            self.prev_poc_msb = 0;
            self.prev_poc_lsb = 0;
            self.prev_frame_num = 0;
            self.frame_num_offset = 0;
            self.max_long_term_frame_idx = None;
        }

        let poc = self.compute_poc(&sps, first);
        let surface_idx = self.alloc_free_surface()?;
        let curr_surface_id = self
            .session
            .as_ref()
            .ok_or("VA-API session missing")?
            .surface_id(surface_idx);

        let curr_pic = VaPictureH264 {
            picture_id: curr_surface_id,
            frame_idx: u32::from(first.frame_num),
            flags: 0,
            top_field_order_cnt: poc,
            bottom_field_order_cnt: poc,
            va_reserved: [0; 4],
        };

        let mut reference_frames = [VaPictureH264::invalid(); 16];
        {
            let session = self.session.as_ref().ok_or("VA-API session missing")?;
            for (slot, entry) in self.dpb.iter().filter(|e| e.is_ref).enumerate().take(16) {
                reference_frames[slot] = VaPictureH264 {
                    picture_id: session.surface_id(entry.surface_idx),
                    frame_idx: if entry.long_term {
                        entry.long_term_frame_idx
                    } else {
                        u32::from(entry.frame_num)
                    },
                    flags: if entry.long_term {
                        VA_PICTURE_H264_LONG_TERM_REFERENCE
                    } else {
                        VA_PICTURE_H264_SHORT_TERM_REFERENCE
                    },
                    top_field_order_cnt: entry.poc,
                    bottom_field_order_cnt: entry.poc,
                    va_reserved: [0; 4],
                };
            }
        }

        let seq_fields: u32 = (sps.chroma_format_idc & 3)
            | (u32::from(sps.separate_colour_plane) << 2)
            | (u32::from(sps.gaps_in_frame_num_allowed) << 3)
            | (u32::from(sps.frame_mbs_only) << 4)
            | (u32::from(sps.mb_adaptive_frame_field) << 5)
            | (u32::from(sps.direct_8x8_inference) << 6)
            | (u32::from(sps.level_idc >= 31) << 7)
            | ((sps.log2_max_frame_num.saturating_sub(4) & 0xf) << 8)
            | ((sps.pic_order_cnt_type & 3) << 12)
            | ((sps.log2_max_poc_lsb.saturating_sub(4) & 0xf) << 14)
            | (u32::from(sps.delta_pic_order_always_zero) << 18);

        let pic_fields: u32 = u32::from(pps.entropy_coding_mode)
            | (u32::from(pps.weighted_pred) << 1)
            | ((pps.weighted_bipred_idc & 3) << 2)
            | (u32::from(pps.transform_8x8_mode) << 4)
            | (u32::from(pps.constrained_intra_pred) << 6)
            | (u32::from(pps.bottom_field_pic_order_in_frame_present) << 7)
            | (u32::from(pps.deblocking_filter_control_present) << 8)
            | (u32::from(pps.redundant_pic_cnt_present) << 9)
            | (u32::from(first.nal_ref_idc != 0) << 10);

        let mut pic_param: VaPictureParameterBufferH264 =
            // SAFETY: Plain C struct where zero-initialization is valid.
            unsafe { std::mem::zeroed() };
        pic_param.curr_pic = curr_pic;
        pic_param.reference_frames = reference_frames;
        pic_param.picture_width_in_mbs_minus1 = sps.pic_width_in_mbs.saturating_sub(1) as u16;
        pic_param.picture_height_in_mbs_minus1 = sps.frame_height_in_mbs().saturating_sub(1) as u16;
        pic_param.bit_depth_luma_minus8 = sps.bit_depth_luma.saturating_sub(8) as u8;
        pic_param.bit_depth_chroma_minus8 = sps.bit_depth_chroma.saturating_sub(8) as u8;
        pic_param.num_ref_frames = sps.max_num_ref_frames as u8;
        pic_param.seq_fields = seq_fields;
        pic_param.pic_init_qp_minus26 = (pps.pic_init_qp - 26) as i8;
        pic_param.pic_init_qs_minus26 = (pps.pic_init_qs - 26) as i8;
        pic_param.chroma_qp_index_offset = pps.chroma_qp_index_offset as i8;
        pic_param.second_chroma_qp_index_offset = pps.second_chroma_qp_index_offset as i8;
        pic_param.pic_fields = pic_fields;
        pic_param.frame_num = first.frame_num;

        let mut iq: VaIqMatrixBufferH264 =
            // SAFETY: Plain C struct where zero-initialization is valid.
            unsafe { std::mem::zeroed() };
        iq.scaling_list_4x4 = pps.scaling.m4;
        iq.scaling_list_8x8[0] = pps.scaling.m8[0];
        iq.scaling_list_8x8[1] = pps.scaling.m8[1];

        let mut slice_params = Vec::with_capacity(slice_nals.len());
        for (nal, sl) in &slice_nals {
            let (list0, list1) = self.build_ref_lists(&sps, sl, poc);
            let mut sp: VaSliceParameterBufferH264 =
                // SAFETY: Plain C struct where zero-initialization is valid.
                unsafe { std::mem::zeroed() };
            sp.slice_data_size = nal.len() as u32;
            sp.slice_data_offset = 0;
            sp.slice_data_flag = 0;
            sp.slice_data_bit_offset = sl.slice_data_bit_offset;
            sp.first_mb_in_slice = sl.first_mb_in_slice;
            sp.slice_type = sl.slice_type;
            sp.direct_spatial_mv_pred_flag = sl.direct_spatial_mv_pred;
            sp.num_ref_idx_l0_active_minus1 = sl.num_ref_l0.saturating_sub(1) as u8;
            sp.num_ref_idx_l1_active_minus1 = sl.num_ref_l1.saturating_sub(1) as u8;
            sp.cabac_init_idc = sl.cabac_init_idc;
            sp.slice_qp_delta = sl.slice_qp_delta;
            sp.disable_deblocking_filter_idc = sl.disable_deblocking_filter_idc;
            sp.slice_alpha_c0_offset_div2 = sl.slice_alpha_c0_offset_div2;
            sp.slice_beta_offset_div2 = sl.slice_beta_offset_div2;
            sp.ref_pic_list0 = list0;
            sp.ref_pic_list1 = list1;
            sp.luma_log2_weight_denom = sl.luma_log2_weight_denom;
            sp.chroma_log2_weight_denom = sl.chroma_log2_weight_denom;
            sp.luma_weight_l0_flag = sl.luma_weight_l0_flag;
            sp.luma_weight_l0 = sl.luma_weight_l0;
            sp.luma_offset_l0 = sl.luma_offset_l0;
            sp.chroma_weight_l0_flag = sl.chroma_weight_l0_flag;
            sp.chroma_weight_l0 = sl.chroma_weight_l0;
            sp.chroma_offset_l0 = sl.chroma_offset_l0;
            sp.luma_weight_l1_flag = sl.luma_weight_l1_flag;
            sp.luma_weight_l1 = sl.luma_weight_l1;
            sp.luma_offset_l1 = sl.luma_offset_l1;
            sp.chroma_weight_l1_flag = sl.chroma_weight_l1_flag;
            sp.chroma_weight_l1 = sl.chroma_weight_l1;
            sp.chroma_offset_l1 = sl.chroma_offset_l1;
            slice_params.push(sp);
        }

        let slice_pairs: Vec<(&[u8], &[u8])> = slice_params
            .iter()
            .zip(slice_nals.iter())
            .map(|(sp, (nal, _))| (struct_as_bytes(sp), *nal))
            .collect();

        self.session
            .as_mut()
            .ok_or("VA-API session missing")?
            .submit_picture_with_slices(
                surface_idx,
                struct_as_bytes(&pic_param),
                Some(struct_as_bytes(&iq)),
                &slice_pairs,
            )?;

        let is_ref = first.nal_ref_idc != 0;
        let mut curr_long_term = false;
        let mut curr_long_idx = 0u32;
        if is_ref {
            if first.is_idr {
                if first.long_term_reference_flag {
                    curr_long_term = true;
                    curr_long_idx = 0;
                    self.max_long_term_frame_idx = Some(0);
                }
            } else if let Some(ref ops) = first.adaptive_marking {
                let max_fn = sps.max_frame_num() as i32;
                for op in ops {
                    match *op {
                        Mmco::UnmarkShort(diff_m1) => {
                            let target = (i32::from(first.frame_num) - (diff_m1 as i32 + 1))
                                .rem_euclid(max_fn) as u16;
                            for e in &mut self.dpb {
                                if e.is_ref && !e.long_term && e.frame_num == target {
                                    e.is_ref = false;
                                }
                            }
                        }
                        Mmco::UnmarkLong(lidx) => {
                            for e in &mut self.dpb {
                                if e.is_ref && e.long_term && e.long_term_frame_idx == lidx {
                                    e.is_ref = false;
                                }
                            }
                        }
                        Mmco::MarkLong {
                            diff_minus1,
                            long_idx,
                        } => {
                            let target = (i32::from(first.frame_num) - (diff_minus1 as i32 + 1))
                                .rem_euclid(max_fn) as u16;
                            for e in &mut self.dpb {
                                if e.is_ref && e.long_term && e.long_term_frame_idx == long_idx {
                                    e.is_ref = false;
                                }
                            }
                            for e in &mut self.dpb {
                                if e.is_ref && !e.long_term && e.frame_num == target {
                                    e.long_term = true;
                                    e.long_term_frame_idx = long_idx;
                                }
                            }
                        }
                        Mmco::MaxLongTermPlus1(v) => {
                            self.max_long_term_frame_idx = v.checked_sub(1);
                            for e in &mut self.dpb {
                                if e.is_ref
                                    && e.long_term
                                    && self
                                        .max_long_term_frame_idx
                                        .is_none_or(|m| e.long_term_frame_idx > m)
                                {
                                    e.is_ref = false;
                                }
                            }
                        }
                        Mmco::ClearAll => {
                            for e in &mut self.dpb {
                                e.is_ref = false;
                            }
                            self.max_long_term_frame_idx = None;
                        }
                        Mmco::MarkCurrentLong(lidx) => {
                            for e in &mut self.dpb {
                                if e.is_ref && e.long_term && e.long_term_frame_idx == lidx {
                                    e.is_ref = false;
                                }
                            }
                            curr_long_term = true;
                            curr_long_idx = lidx;
                        }
                    }
                }
            } else {
                // Sliding window: evict oldest short-term reference if DPB ref slots are full.
                let max_refs = (sps.max_num_ref_frames as usize).max(1);
                let ref_count = self.dpb.iter().filter(|e| e.is_ref).count();
                if ref_count >= max_refs
                    && let Some(oldest) = self.dpb.iter_mut().find(|e| e.is_ref && !e.long_term)
                {
                    oldest.is_ref = false;
                }
            }
        }

        let (_, _, disp_w, disp_h) = sps.crop_rect();
        self.dpb.push(DpbEntry {
            surface_idx,
            frame_num: first.frame_num,
            poc,
            long_term: curr_long_term,
            long_term_frame_idx: curr_long_idx,
            is_ref,
            needs_output: true,
            pts,
            width: disp_w,
            height: disp_h,
        });

        let reorder = sps.max_num_reorder_frames();
        self.emit_ready_outputs(reorder, &mut emitted)?;
        self.dpb.retain(|e| e.is_ref || e.needs_output);
        Ok(emitted)
    }

    pub fn flush(&mut self) -> Result<Vec<VideoFrame>, String> {
        let mut out = Vec::new();
        self.drain_dpb_outputs(&mut out)?;
        self.dpb.clear();
        Ok(out)
    }

    fn emit_ready_outputs(
        &mut self,
        reorder_depth: usize,
        out: &mut Vec<VideoFrame>,
    ) -> Result<(), String> {
        loop {
            let pending = self.dpb.iter().filter(|e| e.needs_output).count();
            if pending <= reorder_depth {
                break;
            }
            let Some((best_idx, _)) = self
                .dpb
                .iter()
                .enumerate()
                .filter(|(_, e)| e.needs_output)
                .min_by_key(|(_, e)| e.poc)
            else {
                break;
            };
            let entry = self.dpb[best_idx];
            self.dpb[best_idx].needs_output = false;
            let session = self.session.as_mut().ok_or("VA-API session missing")?;
            let frame = session.readback_surface(
                entry.surface_idx,
                entry.width,
                entry.height,
                self.color,
                entry.pts,
            )?;
            out.push(frame);
        }
        Ok(())
    }

    fn drain_dpb_outputs(&mut self, out: &mut Vec<VideoFrame>) -> Result<(), String> {
        self.emit_ready_outputs(0, out)
    }

    fn compute_poc(&mut self, sps: &Sps, sl: &ParsedSlice) -> i32 {
        match sps.pic_order_cnt_type {
            0 => {
                let max_lsb = 1i32 << sps.log2_max_poc_lsb;
                let lsb = sl.poc_lsb as i32;
                let prev_lsb = self.prev_poc_lsb as i32;
                let msb = if sl.is_idr {
                    0
                } else if lsb < prev_lsb && (prev_lsb - lsb) >= max_lsb / 2 {
                    self.prev_poc_msb + max_lsb
                } else if lsb > prev_lsb && (lsb - prev_lsb) > max_lsb / 2 {
                    self.prev_poc_msb - max_lsb
                } else {
                    self.prev_poc_msb
                };
                if sl.nal_ref_idc != 0 {
                    self.prev_poc_msb = msb;
                    self.prev_poc_lsb = sl.poc_lsb;
                }
                let _ = sl.delta_poc_bottom;
                msb + lsb
            }
            2 => {
                let max_fn = sps.max_frame_num() as i32;
                let fn_offset = if sl.is_idr {
                    0
                } else if sl.frame_num < self.prev_frame_num {
                    self.frame_num_offset + max_fn
                } else {
                    self.frame_num_offset
                };
                let temp = fn_offset + i32::from(sl.frame_num);
                let poc = if sl.is_idr {
                    0
                } else if sl.nal_ref_idc == 0 {
                    2 * temp - 1
                } else {
                    2 * temp
                };
                self.prev_frame_num = sl.frame_num;
                self.frame_num_offset = fn_offset;
                poc
            }
            _ => 0,
        }
    }

    fn build_ref_lists(
        &self,
        sps: &Sps,
        sl: &ParsedSlice,
        curr_poc: i32,
    ) -> ([VaPictureH264; 32], [VaPictureH264; 32]) {
        let mut l0_out = [VaPictureH264::invalid(); 32];
        let mut l1_out = [VaPictureH264::invalid(); 32];
        let st = sl.slice_type % 5;
        if st == 2 {
            return (l0_out, l1_out);
        }
        let Some(session) = &self.session else {
            return (l0_out, l1_out);
        };

        let max_fn = sps.max_frame_num() as i32;
        let curr_fn = i32::from(sl.frame_num);
        let pic_num = |e: &DpbEntry| -> i32 {
            let fn_i = i32::from(e.frame_num);
            if fn_i > curr_fn { fn_i - max_fn } else { fn_i }
        };

        let mut short_refs: Vec<DpbEntry> = self
            .dpb
            .iter()
            .copied()
            .filter(|e| e.is_ref && !e.long_term)
            .collect();
        let mut long_refs: Vec<DpbEntry> = self
            .dpb
            .iter()
            .copied()
            .filter(|e| e.is_ref && e.long_term)
            .collect();
        long_refs.sort_by_key(|e| e.long_term_frame_idx);

        let mut l0: Vec<DpbEntry> = Vec::new();
        let mut l1: Vec<DpbEntry> = Vec::new();

        if st == 0 {
            // P-slice: short-term descending by PicNum, then long-term ascending.
            short_refs.sort_by_key(|e| std::cmp::Reverse(pic_num(e)));
            l0.extend(&short_refs);
            l0.extend(&long_refs);
        } else if st == 1 {
            // B-slice: L0 = past POC desc, future POC asc, long-term asc.
            let mut past: Vec<DpbEntry> = short_refs
                .iter()
                .copied()
                .filter(|e| e.poc <= curr_poc)
                .collect();
            let mut future: Vec<DpbEntry> = short_refs
                .iter()
                .copied()
                .filter(|e| e.poc > curr_poc)
                .collect();
            past.sort_by_key(|e| std::cmp::Reverse(e.poc));
            future.sort_by_key(|e| e.poc);
            l0.extend(&past);
            l0.extend(&future);
            l0.extend(&long_refs);

            l1.extend(&future);
            l1.extend(&past);
            l1.extend(&long_refs);
            if l1.len() > 1
                && l1
                    .iter()
                    .map(|e| e.surface_idx)
                    .eq(l0.iter().map(|e| e.surface_idx))
            {
                l1.swap(0, 1);
            }
        }

        apply_ref_mods(&mut l0, &sl.ref_mod_l0, &self.dpb, curr_fn, max_fn);
        if st == 1 {
            apply_ref_mods(&mut l1, &sl.ref_mod_l1, &self.dpb, curr_fn, max_fn);
        }

        let to_va = |e: &DpbEntry| VaPictureH264 {
            picture_id: session.surface_id(e.surface_idx),
            frame_idx: if e.long_term {
                e.long_term_frame_idx
            } else {
                u32::from(e.frame_num)
            },
            flags: if e.long_term {
                VA_PICTURE_H264_LONG_TERM_REFERENCE
            } else {
                VA_PICTURE_H264_SHORT_TERM_REFERENCE
            },
            top_field_order_cnt: e.poc,
            bottom_field_order_cnt: e.poc,
            va_reserved: [0; 4],
        };

        for (dst, entry) in l0_out.iter_mut().zip(l0.iter().take(sl.num_ref_l0)) {
            *dst = to_va(entry);
        }
        if st == 1 {
            for (dst, entry) in l1_out.iter_mut().zip(l1.iter().take(sl.num_ref_l1)) {
                *dst = to_va(entry);
            }
        }

        (l0_out, l1_out)
    }

    fn parse_slice_header(&self, nal: &[u8]) -> Result<ParsedSlice, String> {
        let hdr = *nal.first().ok_or("empty H.264 NAL")?;
        let nal_ref_idc = (hdr >> 5) & 3;
        let nal_type = hdr & 31;
        let is_idr = nal_type == 5;

        let rbsp = unescape_rbsp(&nal[1..]);
        let mut r = BitReader::new(&rbsp);

        let first_mb_in_slice = r.read_ue().map_err(|_| "truncated first_mb_in_slice")? as u16;
        let slice_type = r.read_ue().map_err(|_| "truncated slice_type")? as u8;
        let pps_id = r.read_ue().map_err(|_| "truncated pps_id")? as usize;

        let pps = self
            .ppss
            .get(pps_id)
            .and_then(|p| p.as_ref())
            .ok_or("slice references missing PPS")?;
        let sps = self
            .spss
            .get(pps.sps_id as usize)
            .and_then(|s| s.as_ref())
            .ok_or("PPS references missing SPS")?;

        let frame_num = r
            .read_bits(sps.log2_max_frame_num)
            .map_err(|_| "truncated frame_num")? as u16;

        if is_idr {
            let _ = r.read_ue().map_err(|_| "truncated idr_pic_id")?;
        }

        let mut poc_lsb = 0u32;
        let mut delta_poc_bottom = 0i32;
        if sps.pic_order_cnt_type == 0 {
            poc_lsb = r
                .read_bits(sps.log2_max_poc_lsb)
                .map_err(|_| "truncated pic_order_cnt_lsb")?;
            if pps.bottom_field_pic_order_in_frame_present {
                delta_poc_bottom = r
                    .read_se()
                    .map_err(|_| "truncated delta_pic_order_cnt_bottom")?;
            }
        }

        if pps.redundant_pic_cnt_present {
            let _ = r.read_ue().map_err(|_| "truncated redundant_pic_cnt")?;
        }

        let st = slice_type % 5;
        let direct_spatial_mv_pred = if st == 1 {
            u8::from(
                r.read_bit()
                    .map_err(|_| "truncated direct_spatial_mv_pred_flag")?,
            )
        } else {
            0
        };

        let mut num_ref_l0 = pps.num_ref_idx_l0_default_active as usize;
        let mut num_ref_l1 = pps.num_ref_idx_l1_default_active as usize;
        if st == 0 || st == 1 {
            if r.read_bit()
                .map_err(|_| "truncated num_ref_idx_active_override_flag")?
            {
                num_ref_l0 = (r.read_ue().map_err(|_| "truncated num_ref_l0")? + 1) as usize;
                if st == 1 {
                    num_ref_l1 = (r.read_ue().map_err(|_| "truncated num_ref_l1")? + 1) as usize;
                }
            }
        } else {
            num_ref_l0 = 0;
            num_ref_l1 = 0;
        }
        num_ref_l0 = num_ref_l0.min(32);
        num_ref_l1 = num_ref_l1.min(32);

        let mut ref_mod_l0 = Vec::new();
        let mut ref_mod_l1 = Vec::new();
        if st == 0 || st == 1 {
            parse_ref_pic_list_mod(&mut r, &mut ref_mod_l0)?;
            if st == 1 {
                parse_ref_pic_list_mod(&mut r, &mut ref_mod_l1)?;
            }
        }

        let mut luma_log2_weight_denom = 0u8;
        let mut chroma_log2_weight_denom = 0u8;
        let mut luma_weight_l0_flag = 0u8;
        let mut luma_weight_l0 = [0i16; 32];
        let mut luma_offset_l0 = [0i16; 32];
        let mut chroma_weight_l0_flag = 0u8;
        let mut chroma_weight_l0 = [[0i16; 2]; 32];
        let mut chroma_offset_l0 = [[0i16; 2]; 32];
        let mut luma_weight_l1_flag = 0u8;
        let mut luma_weight_l1 = [0i16; 32];
        let mut luma_offset_l1 = [0i16; 32];
        let mut chroma_weight_l1_flag = 0u8;
        let mut chroma_weight_l1 = [[0i16; 2]; 32];
        let mut chroma_offset_l1 = [[0i16; 2]; 32];

        let has_weights =
            (pps.weighted_pred && st == 0) || (pps.weighted_bipred_idc == 1 && st == 1);
        if has_weights {
            luma_log2_weight_denom =
                r.read_ue()
                    .map_err(|_| "truncated luma_log2_weight_denom")? as u8;
            chroma_log2_weight_denom =
                r.read_ue()
                    .map_err(|_| "truncated chroma_log2_weight_denom")? as u8;
            let def_luma = 1i16 << luma_log2_weight_denom.min(7);
            let def_chroma = 1i16 << chroma_log2_weight_denom.min(7);
            luma_weight_l0.fill(def_luma);
            chroma_weight_l0.fill([def_chroma, def_chroma]);
            luma_weight_l1.fill(def_luma);
            chroma_weight_l1.fill([def_chroma, def_chroma]);

            for i in 0..num_ref_l0 {
                if r.read_bit().map_err(|_| "truncated luma_weight_l0_flag")? {
                    luma_weight_l0_flag = 1;
                    luma_weight_l0[i] = r.read_se().map_err(|_| "truncated luma_weight_l0")? as i16;
                    luma_offset_l0[i] = r.read_se().map_err(|_| "truncated luma_offset_l0")? as i16;
                }
                if r.read_bit()
                    .map_err(|_| "truncated chroma_weight_l0_flag")?
                {
                    chroma_weight_l0_flag = 1;
                    for c in 0..2 {
                        chroma_weight_l0[i][c] =
                            r.read_se().map_err(|_| "truncated chroma_weight_l0")? as i16;
                        chroma_offset_l0[i][c] =
                            r.read_se().map_err(|_| "truncated chroma_offset_l0")? as i16;
                    }
                }
            }
            if st == 1 {
                for i in 0..num_ref_l1 {
                    if r.read_bit().map_err(|_| "truncated luma_weight_l1_flag")? {
                        luma_weight_l1_flag = 1;
                        luma_weight_l1[i] =
                            r.read_se().map_err(|_| "truncated luma_weight_l1")? as i16;
                        luma_offset_l1[i] =
                            r.read_se().map_err(|_| "truncated luma_offset_l1")? as i16;
                    }
                    if r.read_bit()
                        .map_err(|_| "truncated chroma_weight_l1_flag")?
                    {
                        chroma_weight_l1_flag = 1;
                        for c in 0..2 {
                            chroma_weight_l1[i][c] =
                                r.read_se().map_err(|_| "truncated chroma_weight_l1")? as i16;
                            chroma_offset_l1[i][c] =
                                r.read_se().map_err(|_| "truncated chroma_offset_l1")? as i16;
                        }
                    }
                }
            }
        }

        let mut long_term_reference_flag = false;
        let mut adaptive_marking = None;
        if nal_ref_idc != 0 {
            if is_idr {
                let _ = r
                    .read_bit()
                    .map_err(|_| "truncated no_output_of_prior_pics_flag")?;
                long_term_reference_flag = r
                    .read_bit()
                    .map_err(|_| "truncated long_term_reference_flag")?;
            } else if r
                .read_bit()
                .map_err(|_| "truncated adaptive_ref_pic_marking_mode_flag")?
            {
                let mut ops = Vec::new();
                loop {
                    let op = r.read_ue().map_err(|_| "truncated mmco")?;
                    match op {
                        0 => break,
                        1 => ops.push(Mmco::UnmarkShort(
                            r.read_ue().map_err(|_| "truncated mmco1")?,
                        )),
                        2 => ops.push(Mmco::UnmarkLong(
                            r.read_ue().map_err(|_| "truncated mmco2")?,
                        )),
                        3 => {
                            let diff_minus1 = r.read_ue().map_err(|_| "truncated mmco3a")?;
                            let long_idx = r.read_ue().map_err(|_| "truncated mmco3b")?;
                            ops.push(Mmco::MarkLong {
                                diff_minus1,
                                long_idx,
                            });
                        }
                        4 => ops.push(Mmco::MaxLongTermPlus1(
                            r.read_ue().map_err(|_| "truncated mmco4")?,
                        )),
                        5 => ops.push(Mmco::ClearAll),
                        6 => ops.push(Mmco::MarkCurrentLong(
                            r.read_ue().map_err(|_| "truncated mmco6")?,
                        )),
                        _ => return Err(format!("invalid H.264 MMCO op {op}")),
                    }
                }
                adaptive_marking = Some(ops);
            }
        }

        let cabac_init_idc = if pps.entropy_coding_mode && st != 2 {
            r.read_ue().map_err(|_| "truncated cabac_init_idc")? as u8
        } else {
            0
        };
        let slice_qp_delta = r.read_se().map_err(|_| "truncated slice_qp_delta")? as i8;

        let mut disable_deblocking_filter_idc = 0u8;
        let mut slice_alpha_c0_offset_div2 = 0i8;
        let mut slice_beta_offset_div2 = 0i8;
        if pps.deblocking_filter_control_present {
            disable_deblocking_filter_idc =
                r.read_ue()
                    .map_err(|_| "truncated disable_deblocking_filter_idc")? as u8;
            if disable_deblocking_filter_idc != 1 {
                slice_alpha_c0_offset_div2 = r
                    .read_se()
                    .map_err(|_| "truncated slice_alpha_c0_offset_div2")?
                    as i8;
                slice_beta_offset_div2 =
                    r.read_se()
                        .map_err(|_| "truncated slice_beta_offset_div2")? as i8;
            }
        }

        // Bit offset from the start of the NAL unit header byte (8 bits) to the start of slice_data().
        let slice_data_bit_offset = u16::try_from(8usize.saturating_add(r.position()))
            .map_err(|_| "H.264 slice header bit offset exceeds u16")?;

        Ok(ParsedSlice {
            nal_ref_idc,
            is_idr,
            first_mb_in_slice,
            slice_type,
            pps_id,
            frame_num,
            poc_lsb,
            delta_poc_bottom,
            direct_spatial_mv_pred,
            num_ref_l0,
            num_ref_l1,
            ref_mod_l0,
            ref_mod_l1,
            luma_log2_weight_denom,
            chroma_log2_weight_denom,
            luma_weight_l0_flag,
            luma_weight_l0,
            luma_offset_l0,
            chroma_weight_l0_flag,
            chroma_weight_l0,
            chroma_offset_l0,
            luma_weight_l1_flag,
            luma_weight_l1,
            luma_offset_l1,
            chroma_weight_l1_flag,
            chroma_weight_l1,
            chroma_offset_l1,
            long_term_reference_flag,
            adaptive_marking,
            cabac_init_idc,
            slice_qp_delta,
            disable_deblocking_filter_idc,
            slice_alpha_c0_offset_div2,
            slice_beta_offset_div2,
            slice_data_bit_offset,
        })
    }
}

fn parse_ref_pic_list_mod(r: &mut BitReader<'_>, out: &mut Vec<RefMod>) -> Result<(), String> {
    if !r
        .read_bit()
        .map_err(|_| "truncated ref_pic_list_modification_flag")?
    {
        return Ok(());
    }
    loop {
        let idc = r
            .read_ue()
            .map_err(|_| "truncated modification_of_pic_nums_idc")?;
        match idc {
            0 => out.push(RefMod::ShortTermSub(
                r.read_ue().map_err(|_| "truncated abs_diff_pic_num")?,
            )),
            1 => out.push(RefMod::ShortTermAdd(
                r.read_ue().map_err(|_| "truncated abs_diff_pic_num")?,
            )),
            2 => out.push(RefMod::LongTerm(
                r.read_ue().map_err(|_| "truncated long_term_pic_num")?,
            )),
            3 => break,
            _ => return Err(format!("invalid ref_pic_list_modification idc {idc}")),
        }
    }
    Ok(())
}

fn apply_ref_mods(
    list: &mut Vec<DpbEntry>,
    mods: &[RefMod],
    dpb: &[DpbEntry],
    curr_fn: i32,
    max_fn: i32,
) {
    if mods.is_empty() {
        return;
    }
    let mut pred_pic_num = curr_fn;
    for (ref_idx, m) in mods.iter().enumerate() {
        let found = match *m {
            RefMod::ShortTermSub(diff_m1) => {
                pred_pic_num = (pred_pic_num - (diff_m1 as i32 + 1)).rem_euclid(max_fn);
                dpb.iter()
                    .copied()
                    .find(|e| e.is_ref && !e.long_term && i32::from(e.frame_num) == pred_pic_num)
            }
            RefMod::ShortTermAdd(diff_m1) => {
                pred_pic_num = (pred_pic_num + (diff_m1 as i32 + 1)).rem_euclid(max_fn);
                dpb.iter()
                    .copied()
                    .find(|e| e.is_ref && !e.long_term && i32::from(e.frame_num) == pred_pic_num)
            }
            RefMod::LongTerm(lidx) => dpb
                .iter()
                .copied()
                .find(|e| e.is_ref && e.long_term && e.long_term_frame_idx == lidx),
        };
        if let Some(pic) = found {
            let pos = ref_idx.min(list.len());
            list.insert(pos, pic);
            let mut seen = pos;
            let mut i = pos + 1;
            while i < list.len() {
                if list[i].surface_idx == pic.surface_idx {
                    list.remove(i);
                } else {
                    seen += 1;
                    i += 1;
                }
            }
            let _ = seen;
        }
    }
}
