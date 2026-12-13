//! Stateless HEVC / H.265 hardware decoder over `libva.so.2` (`VAPictureParameterBufferHEVC` +
//! `VAIQMatrixBufferHEVC` + `VASliceParameterBufferHEVC`).
//!
//! Supports Main (8-bit 4:2:0) and Main10 (10-bit 4:2:0) progressive streams on AMD (`radeonsi`)
//! and Intel (`iHD`/`i965`) GPUs without any compile-time `libva-devel` headers or `bindgen`.

use crate::PlaybackFrame;

use craft::media::bitstream::{BitReader, annexb_nals, length_prefixed_nals, unescape_rbsp};
use craft::video::frame::ColorTags;
use craft::video::hevc::decode::params::{Pps, Sps, StRps};

use crate::bitstream::StreamSpec;

use super::va::{
    Param, VA_INVALID_SURFACE, VA_PROFILE_HEVC_MAIN, VA_PROFILE_HEVC_MAIN10, VaSession,
};

const SURFACE_POOL_SIZE: usize = 20;

const VA_PICTURE_HEVC_INVALID: u32 = 0x0000_0001;
const VA_PICTURE_HEVC_LONG_TERM_REFERENCE: u32 = 0x0000_0008;
const VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE: u32 = 0x0000_0010;
const VA_PICTURE_HEVC_RPS_ST_CURR_AFTER: u32 = 0x0000_0020;
const VA_PICTURE_HEVC_RPS_LT_CURR: u32 = 0x0000_0040;

#[repr(C)]
#[derive(Clone, Copy)]
struct VaPictureHevc {
    picture_id: u32,
    pic_order_cnt: i32,
    flags: u32,
    va_reserved: [u32; 4],
}

impl VaPictureHevc {
    fn invalid() -> Self {
        Self {
            picture_id: VA_INVALID_SURFACE,
            pic_order_cnt: 0,
            flags: VA_PICTURE_HEVC_INVALID,
            va_reserved: [0; 4],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaPictureParameterBufferHevc {
    curr_pic: VaPictureHevc,
    reference_frames: [VaPictureHevc; 15],
    pic_width_in_luma_samples: u16,
    pic_height_in_luma_samples: u16,
    pic_fields: u32,
    sps_max_dec_pic_buffering_minus1: u8,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
    pcm_sample_bit_depth_luma_minus1: u8,
    pcm_sample_bit_depth_chroma_minus1: u8,
    log2_min_luma_coding_block_size_minus3: u8,
    log2_diff_max_min_luma_coding_block_size: u8,
    log2_min_transform_block_size_minus2: u8,
    log2_diff_max_min_transform_block_size: u8,
    log2_min_pcm_luma_coding_block_size_minus3: u8,
    log2_diff_max_min_pcm_luma_coding_block_size: u8,
    max_transform_hierarchy_depth_intra: u8,
    max_transform_hierarchy_depth_inter: u8,
    init_qp_minus26: i8,
    diff_cu_qp_delta_depth: u8,
    pps_cb_qp_offset: i8,
    pps_cr_qp_offset: i8,
    log2_parallel_merge_level_minus2: u8,
    num_tile_columns_minus1: u8,
    num_tile_rows_minus1: u8,
    column_width_minus1: [u16; 19],
    row_height_minus1: [u16; 21],
    slice_parsing_fields: u32,
    log2_max_pic_order_cnt_lsb_minus4: u8,
    num_short_term_ref_pic_sets: u8,
    num_long_term_ref_pic_sps: u8,
    num_ref_idx_l0_default_active_minus1: u8,
    num_ref_idx_l1_default_active_minus1: u8,
    pps_beta_offset_div2: i8,
    pps_tc_offset_div2: i8,
    num_extra_slice_header_bits: u8,
    st_rps_bits: u32,
    va_reserved: [u32; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaIqMatrixBufferHevc {
    scaling_list_4x4: [[u8; 16]; 6],
    scaling_list_8x8: [[u8; 64]; 6],
    scaling_list_16x16: [[u8; 64]; 6],
    scaling_list_32x32: [[u8; 64]; 2],
    scaling_list_dc_16x16: [u8; 6],
    scaling_list_dc_32x32: [u8; 2],
    va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaSliceParameterBufferHevc {
    slice_data_size: u32,
    slice_data_offset: u32,
    slice_data_flag: u32,
    slice_data_byte_offset: u32,
    slice_segment_address: u32,
    ref_pic_list: [[u8; 15]; 2],
    long_slice_flags: u32,
    collocated_ref_idx: u8,
    num_ref_idx_l0_active_minus1: u8,
    num_ref_idx_l1_active_minus1: u8,
    slice_qp_delta: i8,
    slice_cb_qp_offset: i8,
    slice_cr_qp_offset: i8,
    slice_beta_offset_div2: i8,
    slice_tc_offset_div2: i8,
    luma_log2_weight_denom: u8,
    delta_chroma_log2_weight_denom: i8,
    delta_luma_weight_l0: [i8; 15],
    luma_offset_l0: [i8; 15],
    delta_chroma_weight_l0: [[i8; 2]; 15],
    chroma_offset_l0: [[i8; 2]; 15],
    delta_luma_weight_l1: [i8; 15],
    luma_offset_l1: [i8; 15],
    delta_chroma_weight_l1: [[i8; 2]; 15],
    chroma_offset_l1: [[i8; 2]; 15],
    five_minus_max_num_merge_cand: u8,
    num_entry_point_offsets: u16,
    entry_offset_to_subset_array: u16,
    slice_data_num_emu_prevn_bytes: u16,
    va_reserved: [u32; 2],
}

#[derive(Clone, Copy)]
struct DpbEntry {
    surface_idx: usize,
    poc: i32,
    is_ref: bool,
    needs_output: bool,
    pts: i64,
    width: u32,
    height: u32,
}

#[derive(Clone, Copy)]
struct HevcLtRef {
    poc_lsb: u32,
    used: bool,
    delta_poc_msb_present: bool,
    delta_poc_msb_cycle: u32,
}

#[derive(Clone, Copy, Default)]
struct HevcPredWeights {
    luma_log2_weight_denom: u8,
    delta_chroma_log2_weight_denom: i8,
    delta_luma_weight_l0: [i8; 15],
    luma_offset_l0: [i8; 15],
    delta_chroma_weight_l0: [[i8; 2]; 15],
    chroma_offset_l0: [[i8; 2]; 15],
    delta_luma_weight_l1: [i8; 15],
    luma_offset_l1: [i8; 15],
    delta_chroma_weight_l1: [[i8; 2]; 15],
    chroma_offset_l1: [[i8; 2]; 15],
}

#[derive(Clone)]
struct ParsedHevcSlice {
    nal_type: u8,
    pps_id: usize,
    dependent: bool,
    slice_segment_address: u32,
    slice_type: u8,
    pic_output_flag: bool,
    poc_lsb: u32,
    st_rps: Option<StRps>,
    st_rps_bits: u32,
    lt_refs: Vec<HevcLtRef>,
    sao_luma: bool,
    sao_chroma: bool,
    num_ref_l0: usize,
    num_ref_l1: usize,
    rpl_mod_l0: Option<Vec<u32>>,
    rpl_mod_l1: Option<Vec<u32>>,
    temporal_mvp: bool,
    mvd_l1_zero: bool,
    cabac_init: bool,
    collocated_from_l0: bool,
    collocated_ref_idx: u8,
    pred_weights: HevcPredWeights,
    five_minus_max_num_merge_cand: u8,
    slice_qp_delta: i8,
    slice_cb_qp_offset: i8,
    slice_cr_qp_offset: i8,
    deblocking_disabled: bool,
    beta_offset_div2: i8,
    tc_offset_div2: i8,
    loop_filter_across_slices: bool,
    slice_data_byte_offset: u32,
    emu_prev_bytes: u16,
}

pub struct HevcVaapiDecoder {
    session: Option<VaSession>,
    nal_length_size: Option<u8>,
    spss: Vec<Option<Sps>>,
    ppss: Vec<Option<Pps>>,
    dpb: Vec<DpbEntry>,
    prev_tid0_poc_msb: i32,
    prev_tid0_poc_lsb: u32,
    color: ColorTags,
}

impl HevcVaapiDecoder {
    pub fn new(spec: &StreamSpec) -> Result<Self, String> {
        if !matches!(spec.bit_depth, 8 | 10) {
            return Err(format!(
                "VA-API HEVC supports 8-bit and 10-bit 4:2:0 (got {}-bit)",
                spec.bit_depth
            ));
        }
        if !super::va::supported_codecs().contains(&crate::bitstream::HwCodec::Hevc) {
            return Err("VA-API HEVC not supported by local DRM render node".into());
        }

        let mut dec = Self {
            session: None,
            nal_length_size: spec.nal_length_size,
            spss: vec![None; 16],
            ppss: vec![None; 64],
            dpb: Vec::new(),
            prev_tid0_poc_msb: 0,
            prev_tid0_poc_lsb: 0,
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
        if sps.chroma_format_idc != 1
            || sps.bit_depth_luma != sps.bit_depth_chroma
            || !matches!(sps.bit_depth_luma, 8 | 10)
            || sps.range_extension
        {
            return Err("VA-API HEVC requires 8-bit or 10-bit 4:2:0 Main/Main10".into());
        }
        Ok(())
    }

    fn ingest_param_nal(&mut self, nal: &[u8]) -> Result<(), String> {
        if nal.len() < 2 {
            return Ok(());
        }
        let nal_type = (nal[0] >> 1) & 63;
        match nal_type {
            33 => {
                let rbsp = unescape_rbsp(&nal[2..]);
                let sps = Sps::parse(&rbsp).map_err(|e| format!("HEVC SPS parse failed: {e}"))?;
                self.validate_sps(&sps)?;
                let id = sps.id as usize;
                if id < self.spss.len() {
                    self.spss[id] = Some(sps);
                }
            }
            34 => {
                let rbsp = unescape_rbsp(&nal[2..]);
                let pps = Pps::parse(&rbsp).map_err(|e| format!("HEVC PPS parse failed: {e}"))?;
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
        let bd = sps.bit_depth_luma as u8;
        let needs_new = match &self.session {
            Some(s) => s.width() != sps.width || s.height() != sps.height || s.bit_depth() != bd,
            None => true,
        };
        if needs_new {
            let profile = if bd > 8 {
                VA_PROFILE_HEVC_MAIN10
            } else {
                VA_PROFILE_HEVC_MAIN
            };
            self.session = Some(VaSession::new(
                profile,
                sps.width,
                sps.height,
                bd,
                SURFACE_POOL_SIZE,
            )?);
            self.dpb.clear();
        }
        Ok(())
    }

    fn alloc_free_surface(&self) -> Result<usize, String> {
        let count = self
            .session
            .as_ref()
            .ok_or("VA-API HEVC session missing")?
            .surface_count();
        for idx in 0..count {
            if !self.dpb.iter().any(|e| e.surface_idx == idx) {
                return Ok(idx);
            }
        }
        Err("no free VA-API surface in HEVC pool".into())
    }

    pub fn decode_packet(&mut self, packet: &[u8], pts: i64) -> Result<Vec<PlaybackFrame>, String> {
        let nals: Vec<&[u8]> = if let Some(len_size) = self.nal_length_size {
            length_prefixed_nals(packet, usize::from(len_size))
                .map_err(|_| "invalid HEVC length-prefixed NAL")?
        } else {
            annexb_nals(packet)
        };

        let mut slices: Vec<(&[u8], ParsedHevcSlice)> = Vec::new();
        for nal in nals {
            if nal.len() < 2 {
                continue;
            }
            let nal_type = (nal[0] >> 1) & 63;
            match nal_type {
                32..=34 => self.ingest_param_nal(nal)?,
                0..=9 | 16..=21 => {
                    let prev_indep = slices
                        .iter()
                        .rev()
                        .find(|(_, s)| !s.dependent)
                        .map(|(_, s)| s);
                    let parsed = self.parse_slice_header(nal, prev_indep)?;
                    slices.push((nal, parsed));
                }
                _ => {}
            }
        }

        if slices.is_empty() {
            return Ok(Vec::new());
        }

        let first = &slices[0].1;
        let pps = self
            .ppss
            .get(first.pps_id)
            .and_then(|p| p.as_ref())
            .ok_or("HEVC slice references unknown PPS")?
            .clone();
        let sps = self
            .spss
            .get(pps.sps_id as usize)
            .and_then(|s| s.as_ref())
            .ok_or("HEVC PPS references unknown SPS")?
            .clone();
        self.validate_sps(&sps)?;
        self.ensure_session(&sps)?;

        let is_idr = matches!(first.nal_type, 19 | 20);
        let is_irap = matches!(first.nal_type, 16..=21);
        let mut emitted = Vec::new();
        if is_idr {
            self.emit_ready_outputs(0, &mut emitted)?;
            self.dpb.clear();
            self.prev_tid0_poc_msb = 0;
            self.prev_tid0_poc_lsb = 0;
        }

        let poc = self.compute_poc(&sps, first);
        let surface_idx = self.alloc_free_surface()?;
        let curr_surface_id = self
            .session
            .as_ref()
            .ok_or("VA-API session missing")?
            .surface_id(surface_idx);

        // Build active RPS sets (StCurrBefore, StCurrAfter, LtCurr, LtFoll).
        let mut st_before_pocs = Vec::new();
        let mut st_after_pocs = Vec::new();
        let mut st_foll_pocs = Vec::new();
        let mut lt_curr_pocs = Vec::new();
        let mut lt_foll_pocs = Vec::new();
        if let Some(ref rps) = first.st_rps {
            for &(delta, used) in &rps.s0 {
                let ref_poc = poc + delta;
                if used {
                    st_before_pocs.push(ref_poc);
                } else {
                    st_foll_pocs.push(ref_poc);
                }
            }
            for &(delta, used) in &rps.s1 {
                let ref_poc = poc + delta;
                if used {
                    st_after_pocs.push(ref_poc);
                } else {
                    st_foll_pocs.push(ref_poc);
                }
            }
        }
        let max_poc_lsb = 1i32 << sps.log2_max_poc_lsb;
        let poc_lsb_mask = max_poc_lsb - 1;
        let mut delta_msb_cycle_acc = 0i32;
        for lt in &first.lt_refs {
            let ref_poc = if lt.delta_poc_msb_present {
                delta_msb_cycle_acc += lt.delta_poc_msb_cycle as i32;
                let curr_msb = poc - (poc & poc_lsb_mask);
                curr_msb - delta_msb_cycle_acc * max_poc_lsb + lt.poc_lsb as i32
            } else {
                // Match by LSB in DPB.
                self.dpb
                    .iter()
                    .find(|e| e.is_ref && (e.poc & poc_lsb_mask) == lt.poc_lsb as i32)
                    .map_or(lt.poc_lsb as i32, |e| e.poc)
            };
            if lt.used {
                lt_curr_pocs.push(ref_poc);
            } else {
                lt_foll_pocs.push(ref_poc);
            }
        }

        // Unmark DPB entries not in the current RPS.
        for e in &mut self.dpb {
            if e.is_ref
                && !st_before_pocs.contains(&e.poc)
                && !st_after_pocs.contains(&e.poc)
                && !st_foll_pocs.contains(&e.poc)
                && !lt_curr_pocs.contains(&e.poc)
                && !lt_foll_pocs.contains(&e.poc)
            {
                e.is_ref = false;
            }
        }

        let mut reference_frames = [VaPictureHevc::invalid(); 15];
        let mut dpb_poc_to_slot: Vec<(i32, u8)> = Vec::new();
        {
            let session = self.session.as_ref().ok_or("VA-API session missing")?;
            for (slot, entry) in self.dpb.iter().filter(|e| e.is_ref).enumerate().take(15) {
                let mut flags = 0u32;
                if st_before_pocs.contains(&entry.poc) {
                    flags |= VA_PICTURE_HEVC_RPS_ST_CURR_BEFORE;
                } else if st_after_pocs.contains(&entry.poc) {
                    flags |= VA_PICTURE_HEVC_RPS_ST_CURR_AFTER;
                } else if lt_curr_pocs.contains(&entry.poc) {
                    flags |= VA_PICTURE_HEVC_LONG_TERM_REFERENCE | VA_PICTURE_HEVC_RPS_LT_CURR;
                } else if lt_foll_pocs.contains(&entry.poc) {
                    flags |= VA_PICTURE_HEVC_LONG_TERM_REFERENCE;
                }
                reference_frames[slot] = VaPictureHevc {
                    picture_id: session.surface_id(entry.surface_idx),
                    pic_order_cnt: entry.poc,
                    flags,
                    va_reserved: [0; 4],
                };
                dpb_poc_to_slot.push((entry.poc, slot as u8));
            }
        }

        let pic_fields: u32 = (sps.chroma_format_idc & 3)
            | (u32::from(sps.separate_colour_plane) << 2)
            | (u32::from(sps.pcm) << 3)
            | (u32::from(sps.scaling_list_enabled) << 4)
            | (u32::from(pps.transform_skip) << 5)
            | (u32::from(sps.amp) << 6)
            | (u32::from(sps.strong_intra_smoothing) << 7)
            | (u32::from(pps.sign_data_hiding) << 8)
            | (u32::from(pps.constrained_intra_pred) << 9)
            | (u32::from(pps.cu_qp_delta_enabled) << 10)
            | (u32::from(pps.weighted_pred) << 11)
            | (u32::from(pps.weighted_bipred) << 12)
            | (u32::from(pps.transquant_bypass) << 13)
            | (u32::from(pps.tiles_enabled) << 14)
            | (u32::from(pps.entropy_coding_sync) << 15)
            | (u32::from(pps.loop_filter_across_slices) << 16)
            | (u32::from(pps.loop_filter_across_tiles) << 17)
            | (u32::from(sps.pcm_loop_filter_disabled) << 18)
            | (u32::from(sps.max_num_reorder == 0) << 19);

        let all_intra = slices.iter().all(|(_, s)| s.slice_type == 2);
        let slice_parsing_fields: u32 = u32::from(pps.lists_modification_present)
            | (u32::from(sps.long_term_refs_present) << 1)
            | (u32::from(sps.temporal_mvp) << 2)
            | (u32::from(pps.cabac_init_present) << 3)
            | (u32::from(pps.output_flag_present) << 4)
            | (u32::from(pps.dependent_slice_segments_enabled) << 5)
            | (u32::from(pps.slice_chroma_qp_offsets_present) << 6)
            | (u32::from(sps.sao) << 7)
            | (u32::from(pps.deblocking_override_enabled) << 8)
            | (u32::from(pps.deblocking_disabled) << 9)
            | (u32::from(pps.slice_header_extension_present) << 10)
            | (u32::from(is_irap) << 11)
            | (u32::from(is_idr) << 12)
            | (u32::from(all_intra) << 13);

        let mut pic_param: VaPictureParameterBufferHevc =
            // SAFETY: Plain C struct where zero-initialization is valid.
            unsafe { std::mem::zeroed() };
        pic_param.curr_pic = VaPictureHevc {
            picture_id: curr_surface_id,
            pic_order_cnt: poc,
            flags: 0,
            va_reserved: [0; 4],
        };
        pic_param.reference_frames = reference_frames;
        pic_param.pic_width_in_luma_samples = sps.width as u16;
        pic_param.pic_height_in_luma_samples = sps.height as u16;
        pic_param.pic_fields = pic_fields;
        pic_param.sps_max_dec_pic_buffering_minus1 =
            sps.max_dec_pic_buffering.saturating_sub(1) as u8;
        pic_param.bit_depth_luma_minus8 = sps.bit_depth_luma.saturating_sub(8) as u8;
        pic_param.bit_depth_chroma_minus8 = sps.bit_depth_chroma.saturating_sub(8) as u8;
        pic_param.pcm_sample_bit_depth_luma_minus1 = sps.pcm_bit_depth_luma.saturating_sub(1) as u8;
        pic_param.pcm_sample_bit_depth_chroma_minus1 =
            sps.pcm_bit_depth_chroma.saturating_sub(1) as u8;
        pic_param.log2_min_luma_coding_block_size_minus3 = sps.log2_min_cb.saturating_sub(3) as u8;
        pic_param.log2_diff_max_min_luma_coding_block_size =
            sps.log2_ctb.saturating_sub(sps.log2_min_cb) as u8;
        pic_param.log2_min_transform_block_size_minus2 = sps.log2_min_tb.saturating_sub(2) as u8;
        pic_param.log2_diff_max_min_transform_block_size =
            sps.log2_max_tb.saturating_sub(sps.log2_min_tb) as u8;
        pic_param.log2_min_pcm_luma_coding_block_size_minus3 =
            sps.log2_min_pcm.saturating_sub(3) as u8;
        pic_param.log2_diff_max_min_pcm_luma_coding_block_size =
            sps.log2_max_pcm.saturating_sub(sps.log2_min_pcm) as u8;
        pic_param.max_transform_hierarchy_depth_intra = sps.max_th_depth_intra as u8;
        pic_param.max_transform_hierarchy_depth_inter = sps.max_th_depth_inter as u8;
        pic_param.init_qp_minus26 = (pps.init_qp - 26) as i8;
        pic_param.diff_cu_qp_delta_depth = pps.diff_cu_qp_delta_depth as u8;
        pic_param.pps_cb_qp_offset = pps.cb_qp_offset as i8;
        pic_param.pps_cr_qp_offset = pps.cr_qp_offset as i8;
        pic_param.log2_parallel_merge_level_minus2 =
            pps.log2_parallel_merge_level.saturating_sub(2) as u8;
        pic_param.num_tile_columns_minus1 = pps.num_tile_columns.saturating_sub(1) as u8;
        pic_param.num_tile_rows_minus1 = pps.num_tile_rows.saturating_sub(1) as u8;
        for (dst, &w) in pic_param
            .column_width_minus1
            .iter_mut()
            .zip(pps.column_widths.iter())
        {
            *dst = w.saturating_sub(1) as u16;
        }
        for (dst, &h) in pic_param
            .row_height_minus1
            .iter_mut()
            .zip(pps.row_heights.iter())
        {
            *dst = h.saturating_sub(1) as u16;
        }
        pic_param.slice_parsing_fields = slice_parsing_fields;
        pic_param.log2_max_pic_order_cnt_lsb_minus4 = sps.log2_max_poc_lsb.saturating_sub(4) as u8;
        pic_param.num_short_term_ref_pic_sets = sps.st_rps.len() as u8;
        pic_param.num_long_term_ref_pic_sps = sps.lt_ref_pics.len() as u8;
        pic_param.num_ref_idx_l0_default_active_minus1 =
            pps.num_ref_idx_l0_default.saturating_sub(1) as u8;
        pic_param.num_ref_idx_l1_default_active_minus1 =
            pps.num_ref_idx_l1_default.saturating_sub(1) as u8;
        pic_param.pps_beta_offset_div2 = pps.beta_offset_div2 as i8;
        pic_param.pps_tc_offset_div2 = pps.tc_offset_div2 as i8;
        pic_param.num_extra_slice_header_bits = pps.num_extra_slice_header_bits as u8;
        pic_param.st_rps_bits = first.st_rps_bits;

        let iq_buf = if sps.scaling_list_enabled {
            let mut iq: VaIqMatrixBufferHevc =
                // SAFETY: Plain C struct where zero-initialization is valid.
                unsafe { std::mem::zeroed() };
            iq.scaling_list_4x4 = [[16; 16]; 6];
            iq.scaling_list_8x8 = [[16; 64]; 6];
            iq.scaling_list_16x16 = [[16; 64]; 6];
            iq.scaling_list_32x32 = [[16; 64]; 2];
            iq.scaling_list_dc_16x16 = [16; 6];
            iq.scaling_list_dc_32x32 = [16; 2];
            Some(iq)
        } else {
            None
        };

        let find_slot = |target_poc: i32| -> Option<u8> {
            dpb_poc_to_slot
                .iter()
                .find(|&&(p, _)| p == target_poc)
                .map(|&(_, s)| s)
        };
        let mut l0_temp: Vec<u8> = Vec::new();
        for &p in st_before_pocs
            .iter()
            .chain(st_after_pocs.iter())
            .chain(lt_curr_pocs.iter())
        {
            if let Some(s) = find_slot(p) {
                l0_temp.push(s);
            }
        }
        let mut l1_temp: Vec<u8> = Vec::new();
        for &p in st_after_pocs
            .iter()
            .chain(st_before_pocs.iter())
            .chain(lt_curr_pocs.iter())
        {
            if let Some(s) = find_slot(p) {
                l1_temp.push(s);
            }
        }

        let last_idx = slices.len().saturating_sub(1);
        let mut slice_params = Vec::with_capacity(slices.len());
        for (i, (nal, sl)) in slices.iter().enumerate() {
            let mut sp: VaSliceParameterBufferHevc =
                // SAFETY: Plain C struct where zero-initialization is valid.
                unsafe { std::mem::zeroed() };
            sp.slice_data_size = nal.len() as u32;
            sp.slice_data_offset = 0;
            sp.slice_data_flag = 0;
            sp.slice_data_byte_offset = sl.slice_data_byte_offset;
            sp.slice_segment_address = sl.slice_segment_address;
            sp.ref_pic_list = [[0xff; 15]; 2];
            if sl.slice_type != 2 && !l0_temp.is_empty() {
                for (idx, dst) in sp.ref_pic_list[0]
                    .iter_mut()
                    .enumerate()
                    .take(sl.num_ref_l0.min(15))
                {
                    let temp_idx = sl
                        .rpl_mod_l0
                        .as_ref()
                        .and_then(|m| m.get(idx).copied())
                        .map_or(idx, |v| v as usize);
                    *dst = l0_temp[temp_idx % l0_temp.len()];
                }
            }
            if sl.slice_type == 0 && !l1_temp.is_empty() {
                for (idx, dst) in sp.ref_pic_list[1]
                    .iter_mut()
                    .enumerate()
                    .take(sl.num_ref_l1.min(15))
                {
                    let temp_idx = sl
                        .rpl_mod_l1
                        .as_ref()
                        .and_then(|m| m.get(idx).copied())
                        .map_or(idx, |v| v as usize);
                    *dst = l1_temp[temp_idx % l1_temp.len()];
                }
            }
            sp.long_slice_flags = u32::from(i == last_idx)
                | (u32::from(sl.dependent) << 1)
                | (u32::from(sl.slice_type & 3) << 2)
                | (u32::from(sl.sao_luma) << 6)
                | (u32::from(sl.sao_chroma) << 7)
                | (u32::from(sl.mvd_l1_zero) << 8)
                | (u32::from(sl.cabac_init) << 9)
                | (u32::from(sl.temporal_mvp) << 10)
                | (u32::from(sl.deblocking_disabled) << 11)
                | (u32::from(sl.collocated_from_l0) << 12)
                | (u32::from(sl.loop_filter_across_slices) << 13);
            sp.collocated_ref_idx = sl.collocated_ref_idx;
            sp.num_ref_idx_l0_active_minus1 = sl.num_ref_l0.saturating_sub(1) as u8;
            sp.num_ref_idx_l1_active_minus1 = sl.num_ref_l1.saturating_sub(1) as u8;
            sp.slice_qp_delta = sl.slice_qp_delta;
            sp.slice_cb_qp_offset = sl.slice_cb_qp_offset;
            sp.slice_cr_qp_offset = sl.slice_cr_qp_offset;
            sp.slice_beta_offset_div2 = sl.beta_offset_div2;
            sp.slice_tc_offset_div2 = sl.tc_offset_div2;
            sp.luma_log2_weight_denom = sl.pred_weights.luma_log2_weight_denom;
            sp.delta_chroma_log2_weight_denom = sl.pred_weights.delta_chroma_log2_weight_denom;
            sp.delta_luma_weight_l0 = sl.pred_weights.delta_luma_weight_l0;
            sp.luma_offset_l0 = sl.pred_weights.luma_offset_l0;
            sp.delta_chroma_weight_l0 = sl.pred_weights.delta_chroma_weight_l0;
            sp.chroma_offset_l0 = sl.pred_weights.chroma_offset_l0;
            sp.delta_luma_weight_l1 = sl.pred_weights.delta_luma_weight_l1;
            sp.luma_offset_l1 = sl.pred_weights.luma_offset_l1;
            sp.delta_chroma_weight_l1 = sl.pred_weights.delta_chroma_weight_l1;
            sp.chroma_offset_l1 = sl.pred_weights.chroma_offset_l1;
            sp.five_minus_max_num_merge_cand = sl.five_minus_max_num_merge_cand;
            sp.slice_data_num_emu_prevn_bytes = sl.emu_prev_bytes;
            slice_params.push(sp);
        }

        let slice_pairs: Vec<(Param<'_>, &[u8])> = slice_params
            .iter()
            .zip(slices.iter())
            .map(|(sp, (nal, _))| (Param::new(sp), *nal))
            .collect();

        self.session
            .as_mut()
            .ok_or("VA-API session missing")?
            .submit_picture_with_slices(
                surface_idx,
                Param::new(&pic_param),
                iq_buf.as_ref().map(Param::new),
                &slice_pairs,
            )?;

        let disp_w = sps
            .width
            .saturating_sub(sps.conf_win.0.saturating_add(sps.conf_win.1))
            .max(1);
        let disp_h = sps
            .height
            .saturating_sub(sps.conf_win.2.saturating_add(sps.conf_win.3))
            .max(1);
        self.dpb.push(DpbEntry {
            surface_idx,
            poc,
            is_ref: true,
            needs_output: first.pic_output_flag,
            pts,
            width: disp_w,
            height: disp_h,
        });

        self.emit_ready_outputs(sps.max_num_reorder as usize, &mut emitted)?;
        self.dpb.retain(|e| e.is_ref || e.needs_output);
        Ok(emitted)
    }

    pub fn flush(&mut self) -> Result<Vec<PlaybackFrame>, String> {
        let mut out = Vec::new();
        self.emit_ready_outputs(0, &mut out)?;
        self.dpb.clear();
        Ok(out)
    }

    pub fn reset(&mut self) {
        self.dpb.clear();
        self.prev_tid0_poc_msb = 0;
        self.prev_tid0_poc_lsb = 0;
    }

    fn emit_ready_outputs(
        &mut self,
        reorder_depth: usize,
        out: &mut Vec<PlaybackFrame>,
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

    fn compute_poc(&mut self, sps: &Sps, sl: &ParsedHevcSlice) -> i32 {
        if matches!(sl.nal_type, 19 | 20) {
            self.prev_tid0_poc_msb = 0;
            self.prev_tid0_poc_lsb = 0;
            return 0;
        }
        let max_lsb = 1i32 << sps.log2_max_poc_lsb;
        let lsb = sl.poc_lsb as i32;
        let prev_lsb = self.prev_tid0_poc_lsb as i32;
        let msb = if lsb < prev_lsb && (prev_lsb - lsb) >= max_lsb / 2 {
            self.prev_tid0_poc_msb + max_lsb
        } else if lsb > prev_lsb && (lsb - prev_lsb) > max_lsb / 2 {
            self.prev_tid0_poc_msb - max_lsb
        } else {
            self.prev_tid0_poc_msb
        };
        if !matches!(sl.nal_type, 2..=5) {
            self.prev_tid0_poc_msb = msb;
            self.prev_tid0_poc_lsb = sl.poc_lsb;
        }
        msb + lsb
    }

    fn parse_slice_header(
        &self,
        nal: &[u8],
        prev_indep: Option<&ParsedHevcSlice>,
    ) -> Result<ParsedHevcSlice, String> {
        let nal_type = (nal[0] >> 1) & 63;
        let rbsp = unescape_rbsp(&nal[2..]);
        let mut r = BitReader::new(&rbsp);

        let first_slice = r.read_bit().map_err(|_| "truncated first_slice_segment")?;
        if matches!(nal_type, 16..=23) {
            let _ = r
                .read_bit()
                .map_err(|_| "truncated no_output_of_prior_pics")?;
        }
        let pps_id = r.read_ue().map_err(|_| "truncated pps_id")? as usize;
        let pps = self
            .ppss
            .get(pps_id)
            .and_then(|p| p.as_ref())
            .ok_or("HEVC slice references missing PPS")?;
        let sps = self
            .spss
            .get(pps.sps_id as usize)
            .and_then(|s| s.as_ref())
            .ok_or("HEVC PPS references missing SPS")?;

        let mut dependent = false;
        let mut slice_segment_address = 0u32;
        if !first_slice {
            if pps.dependent_slice_segments_enabled {
                dependent = r.read_bit().map_err(|_| "truncated dependent_slice")?;
            }
            let ctb_size = 1u32 << sps.log2_ctb;
            let pic_ctbs = sps.width.div_ceil(ctb_size) * sps.height.div_ceil(ctb_size);
            let addr_bits = (32 - pic_ctbs.saturating_sub(1).leading_zeros()).max(1);
            slice_segment_address = r
                .read_bits(addr_bits)
                .map_err(|_| "truncated slice_segment_address")?;
        }

        if dependent {
            let base = prev_indep
                .ok_or("HEVC dependent slice segment without preceding independent slice")?;
            if pps.tiles_enabled || pps.entropy_coding_sync {
                let num_offsets = r
                    .read_ue()
                    .map_err(|_| "truncated dependent num_entry_point_offsets")?;
                if num_offsets > 0 {
                    let len_m1 = r
                        .read_ue()
                        .map_err(|_| "truncated dependent offset_len_minus1")?;
                    for _ in 0..num_offsets {
                        r.skip((len_m1 + 1) as usize)
                            .map_err(|_| "truncated dependent entry_point_offset")?;
                    }
                }
            }
            if pps.slice_header_extension_present {
                let ext_len = r
                    .read_ue()
                    .map_err(|_| "truncated dependent slice_header_ext_len")?;
                r.skip((ext_len * 8) as usize)
                    .map_err(|_| "truncated dependent slice_header_ext_bytes")?;
            }
            let _ = r.read_bit().map_err(|_| "truncated alignment bit")?;
            r.byte_align();
            let (_, emu) = count_emu_prev_bytes(nal, r.byte_pos());
            let mut inherited = base.clone();
            inherited.dependent = true;
            inherited.slice_segment_address = slice_segment_address;
            // libva expects slice_data_byte_offset in unescaped RBSP bytes + 2-byte NAL header.
            inherited.slice_data_byte_offset = (r.byte_pos() + 2) as u32;
            inherited.emu_prev_bytes = emu;
            return Ok(inherited);
        }

        if pps.num_extra_slice_header_bits > 0 {
            r.skip(pps.num_extra_slice_header_bits as usize)
                .map_err(|_| "truncated extra_slice_header_bits")?;
        }
        let slice_type = r.read_ue().map_err(|_| "truncated slice_type")? as u8;
        let pic_output_flag = if pps.output_flag_present {
            r.read_bit().map_err(|_| "truncated pic_output_flag")?
        } else {
            true
        };

        let mut poc_lsb = 0u32;
        let mut st_rps = None;
        let mut st_rps_bits = 0u32;
        let mut lt_refs = Vec::new();
        let mut temporal_mvp = false;
        if !matches!(nal_type, 19 | 20) {
            poc_lsb = r
                .read_bits(sps.log2_max_poc_lsb)
                .map_err(|_| "truncated slice_pic_order_cnt_lsb")?;
            let rps_start = r.position();
            let from_sps = r.read_bit().map_err(|_| "truncated st_rps_sps_flag")?;
            if from_sps {
                let idx = if sps.st_rps.len() > 1 {
                    let bits = 32 - (sps.st_rps.len() as u32 - 1).leading_zeros();
                    r.read_bits(bits).map_err(|_| "truncated st_rps_idx")? as usize
                } else {
                    0
                };
                st_rps = sps.st_rps.get(idx).cloned();
            } else {
                st_rps = Some(
                    StRps::parse(&mut r, sps.st_rps.len(), &sps.st_rps, sps.st_rps.len())
                        .map_err(|e| format!("HEVC inline StRps parse failed: {e}"))?,
                );
            }
            st_rps_bits = (r.position() - rps_start) as u32;
            if sps.long_term_refs_present {
                let num_lt_sps = if !sps.lt_ref_pics.is_empty() {
                    r.read_ue().map_err(|_| "truncated num_long_term_sps")? as usize
                } else {
                    0
                };
                let num_lt_pics = r.read_ue().map_err(|_| "truncated num_long_term_pics")? as usize;
                let total_lt = num_lt_sps + num_lt_pics;
                for i in 0..total_lt {
                    let (poc_lsb_lt, used) = if i < num_lt_sps {
                        let idx = if sps.lt_ref_pics.len() > 1 {
                            let bits = 32 - (sps.lt_ref_pics.len() as u32 - 1).leading_zeros();
                            r.read_bits(bits).map_err(|_| "truncated lt_idx_sps")? as usize
                        } else {
                            0
                        };
                        *sps.lt_ref_pics.get(idx).ok_or("lt_idx_sps out of range")?
                    } else {
                        let lsb = r
                            .read_bits(sps.log2_max_poc_lsb)
                            .map_err(|_| "truncated poc_lsb_lt")?;
                        let used_flag = r
                            .read_bit()
                            .map_err(|_| "truncated used_by_curr_pic_lt_flag")?;
                        (lsb, used_flag)
                    };
                    let delta_poc_msb_present = r
                        .read_bit()
                        .map_err(|_| "truncated delta_poc_msb_present_flag")?;
                    let delta_poc_msb_cycle = if delta_poc_msb_present {
                        r.read_ue()
                            .map_err(|_| "truncated delta_poc_msb_cycle_lt")?
                    } else {
                        0
                    };
                    lt_refs.push(HevcLtRef {
                        poc_lsb: poc_lsb_lt,
                        used,
                        delta_poc_msb_present,
                        delta_poc_msb_cycle,
                    });
                }
            }
            if sps.temporal_mvp {
                temporal_mvp = r
                    .read_bit()
                    .map_err(|_| "truncated slice_temporal_mvp_enabled_flag")?;
            }
        }

        let (sao_luma, sao_chroma) = if sps.sao {
            (
                r.read_bit().map_err(|_| "truncated sao_luma")?,
                r.read_bit().map_err(|_| "truncated sao_chroma")?,
            )
        } else {
            (false, false)
        };

        let mut num_ref_l0 = pps.num_ref_idx_l0_default as usize;
        let mut num_ref_l1 = pps.num_ref_idx_l1_default as usize;
        let mut rpl_mod_l0 = None;
        let mut rpl_mod_l1 = None;
        let mut mvd_l1_zero = false;
        let mut cabac_init = false;
        let mut collocated_from_l0 = true;
        let mut collocated_ref_idx = 0u8;
        let mut pred_weights = HevcPredWeights::default();
        let mut five_minus_max_num_merge_cand = 0u8;

        if slice_type != 2 {
            if r.read_bit().map_err(|_| "truncated num_ref_idx_override")? {
                let l0_minus1 = r.read_ue().map_err(|_| "truncated num_ref_l0")?;
                if l0_minus1 > 14 {
                    return Err("HEVC num_ref_l0 out of range".into());
                }
                num_ref_l0 = (l0_minus1 + 1) as usize;
                if slice_type == 0 {
                    let l1_minus1 = r.read_ue().map_err(|_| "truncated num_ref_l1")?;
                    if l1_minus1 > 14 {
                        return Err("HEVC num_ref_l1 out of range".into());
                    }
                    num_ref_l1 = (l1_minus1 + 1) as usize;
                }
            }
            if num_ref_l0 == 0 || num_ref_l0 > 15 {
                return Err("HEVC num_ref_l0 out of range".into());
            }
            if slice_type == 0 && (num_ref_l1 == 0 || num_ref_l1 > 15) {
                return Err("HEVC num_ref_l1 out of range".into());
            }
            let num_poc_total_curr = st_rps.as_ref().map_or(0usize, |rps| {
                rps.s0.iter().filter(|&&(_, u)| u).count()
                    + rps.s1.iter().filter(|&&(_, u)| u).count()
            }) + lt_refs.iter().filter(|lt| lt.used).count();
            if pps.lists_modification_present && num_poc_total_curr > 1 {
                let entry_bits = (32 - (num_poc_total_curr as u32 - 1).leading_zeros()).max(1);
                if r.read_bit().map_err(|_| "truncated ref_pic_list_mod_l0")? {
                    let mut entries = Vec::with_capacity(num_ref_l0);
                    for _ in 0..num_ref_l0 {
                        entries.push(
                            r.read_bits(entry_bits)
                                .map_err(|_| "truncated list_entry_l0")?,
                        );
                    }
                    rpl_mod_l0 = Some(entries);
                }
                if slice_type == 0 && r.read_bit().map_err(|_| "truncated ref_pic_list_mod_l1")? {
                    let mut entries = Vec::with_capacity(num_ref_l1);
                    for _ in 0..num_ref_l1 {
                        entries.push(
                            r.read_bits(entry_bits)
                                .map_err(|_| "truncated list_entry_l1")?,
                        );
                    }
                    rpl_mod_l1 = Some(entries);
                }
            }
            if slice_type == 0 {
                mvd_l1_zero = r.read_bit().map_err(|_| "truncated mvd_l1_zero")?;
            }
            if pps.cabac_init_present {
                cabac_init = r.read_bit().map_err(|_| "truncated cabac_init")?;
            }
            if temporal_mvp {
                if slice_type == 0 {
                    collocated_from_l0 =
                        r.read_bit().map_err(|_| "truncated collocated_from_l0")?;
                }
                let active = if collocated_from_l0 {
                    num_ref_l0
                } else {
                    num_ref_l1
                };
                if active > 1 {
                    collocated_ref_idx =
                        r.read_ue().map_err(|_| "truncated collocated_ref_idx")? as u8;
                }
            }
            if (pps.weighted_pred && slice_type == 1) || (pps.weighted_bipred && slice_type == 0) {
                pred_weights = parse_pred_weight_table(
                    &mut r,
                    slice_type,
                    num_ref_l0,
                    num_ref_l1,
                    sps.chroma_format_idc != 0,
                )?;
            }
            five_minus_max_num_merge_cand =
                r.read_ue()
                    .map_err(|_| "truncated five_minus_max_num_merge_cand")? as u8;
        } else {
            num_ref_l0 = 0;
            num_ref_l1 = 0;
        }

        let slice_qp_delta = r.read_se().map_err(|_| "truncated slice_qp_delta")? as i8;
        let (slice_cb_qp_offset, slice_cr_qp_offset) = if pps.slice_chroma_qp_offsets_present {
            (
                r.read_se().map_err(|_| "truncated cb_qp_offset")? as i8,
                r.read_se().map_err(|_| "truncated cr_qp_offset")? as i8,
            )
        } else {
            (0, 0)
        };

        let mut deblocking_disabled = pps.deblocking_disabled;
        let mut beta_offset_div2 = pps.beta_offset_div2 as i8;
        let mut tc_offset_div2 = pps.tc_offset_div2 as i8;
        if pps.deblocking_override_enabled
            && r.read_bit().map_err(|_| "truncated deblocking_override")?
        {
            deblocking_disabled = r.read_bit().map_err(|_| "truncated deblocking_disabled")?;
            if !deblocking_disabled {
                beta_offset_div2 = r.read_se().map_err(|_| "truncated beta_offset")? as i8;
                tc_offset_div2 = r.read_se().map_err(|_| "truncated tc_offset")? as i8;
            }
        }
        let loop_filter_across_slices =
            if pps.loop_filter_across_slices && (sao_luma || sao_chroma || !deblocking_disabled) {
                r.read_bit()
                    .map_err(|_| "truncated loop_filter_across_slices")?
            } else {
                pps.loop_filter_across_slices
            };

        if pps.tiles_enabled || pps.entropy_coding_sync {
            let num_offsets = r
                .read_ue()
                .map_err(|_| "truncated num_entry_point_offsets")?;
            if num_offsets > 0 {
                let len_m1 = r.read_ue().map_err(|_| "truncated offset_len_minus1")?;
                for _ in 0..num_offsets {
                    r.skip((len_m1 + 1) as usize)
                        .map_err(|_| "truncated entry_point_offset")?;
                }
            }
        }
        if pps.slice_header_extension_present {
            let ext_len = r.read_ue().map_err(|_| "truncated slice_header_ext_len")?;
            r.skip((ext_len * 8) as usize)
                .map_err(|_| "truncated slice_header_ext_bytes")?;
        }
        // Byte alignment: trailing 1 bit + 0 bits to byte boundary.
        let _ = r.read_bit().map_err(|_| "truncated alignment bit")?;
        r.byte_align();
        let (_, emu) = count_emu_prev_bytes(nal, r.byte_pos());

        Ok(ParsedHevcSlice {
            nal_type,
            pps_id,
            dependent,
            slice_segment_address,
            slice_type,
            pic_output_flag,
            poc_lsb,
            st_rps,
            st_rps_bits,
            lt_refs,
            sao_luma,
            sao_chroma,
            num_ref_l0,
            num_ref_l1,
            rpl_mod_l0,
            rpl_mod_l1,
            temporal_mvp,
            mvd_l1_zero,
            cabac_init,
            collocated_from_l0,
            collocated_ref_idx,
            pred_weights,
            five_minus_max_num_merge_cand,
            slice_qp_delta,
            slice_cb_qp_offset,
            slice_cr_qp_offset,
            deblocking_disabled,
            beta_offset_div2,
            tc_offset_div2,
            loop_filter_across_slices,
            slice_data_byte_offset: (r.byte_pos() + 2) as u32,
            emu_prev_bytes: emu,
        })
    }
}

fn count_emu_prev_bytes(nal: &[u8], rbsp_header_bytes: usize) -> (usize, u16) {
    let mut raw_pos = 2usize;
    let mut rbsp_seen = 0usize;
    let mut emu = 0u16;
    while raw_pos < nal.len() && rbsp_seen < rbsp_header_bytes {
        if raw_pos >= 4 && nal[raw_pos - 2] == 0 && nal[raw_pos - 1] == 0 && nal[raw_pos] == 3 {
            emu = emu.saturating_add(1);
            raw_pos += 1;
        } else {
            rbsp_seen += 1;
            raw_pos += 1;
        }
    }
    (raw_pos, emu)
}

fn parse_pred_weight_table(
    r: &mut BitReader<'_>,
    slice_type: u8,
    num_ref_l0: usize,
    num_ref_l1: usize,
    has_chroma: bool,
) -> Result<HevcPredWeights, String> {
    let mut w = HevcPredWeights {
        luma_log2_weight_denom: r
            .read_ue()
            .map_err(|_| "truncated luma_log2_weight_denom")? as u8,
        ..HevcPredWeights::default()
    };
    if has_chroma {
        w.delta_chroma_log2_weight_denom =
            r.read_se()
                .map_err(|_| "truncated delta_chroma_log2_weight_denom")? as i8;
    }
    let chroma_denom = (i32::from(w.luma_log2_weight_denom)
        + i32::from(w.delta_chroma_log2_weight_denom))
    .clamp(0, 7);

    parse_pred_weight_list(
        r,
        num_ref_l0,
        has_chroma,
        chroma_denom,
        &mut w.delta_luma_weight_l0,
        &mut w.luma_offset_l0,
        &mut w.delta_chroma_weight_l0,
        &mut w.chroma_offset_l0,
    )?;
    if slice_type == 0 {
        parse_pred_weight_list(
            r,
            num_ref_l1,
            has_chroma,
            chroma_denom,
            &mut w.delta_luma_weight_l1,
            &mut w.luma_offset_l1,
            &mut w.delta_chroma_weight_l1,
            &mut w.chroma_offset_l1,
        )?;
    }
    Ok(w)
}

#[allow(clippy::too_many_arguments)]
fn parse_pred_weight_list(
    r: &mut BitReader<'_>,
    num_ref: usize,
    has_chroma: bool,
    chroma_denom: i32,
    delta_luma_w: &mut [i8; 15],
    luma_off: &mut [i8; 15],
    delta_chroma_w: &mut [[i8; 2]; 15],
    chroma_off: &mut [[i8; 2]; 15],
) -> Result<(), String> {
    let n = num_ref.min(15);
    let mut luma_flags = [false; 15];
    for flag in luma_flags.iter_mut().take(n) {
        *flag = r.read_bit().map_err(|_| "truncated luma_weight_flag")?;
    }
    let mut chroma_flags = [false; 15];
    if has_chroma {
        for flag in chroma_flags.iter_mut().take(n) {
            *flag = r.read_bit().map_err(|_| "truncated chroma_weight_flag")?;
        }
    }
    for i in 0..n {
        if luma_flags[i] {
            delta_luma_w[i] = r.read_se().map_err(|_| "truncated delta_luma_weight")? as i8;
            luma_off[i] = r.read_se().map_err(|_| "truncated luma_offset")? as i8;
        }
        if chroma_flags[i] {
            for j in 0..2 {
                let dw = r.read_se().map_err(|_| "truncated delta_chroma_weight")?;
                let doff = r.read_se().map_err(|_| "truncated delta_chroma_offset")?;
                delta_chroma_w[i][j] = dw as i8;
                let chroma_w = (1i32 << chroma_denom) + dw;
                let derived = (doff - ((128 * chroma_w) >> chroma_denom) + 128).clamp(-128, 127);
                chroma_off[i][j] = derived as i8;
            }
        }
    }
    Ok(())
}
