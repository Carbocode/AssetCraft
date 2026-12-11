//! Stateless VP9 hardware decoder over `libva.so.2` (`VADecPictureParameterBufferVP9` +
//! `VASliceParameterBufferVP9`).
//!
//! Supports VP9 Profile 0 (8-bit 4:2:0) and Profile 2 (10-bit 4:2:0) on AMD (`radeonsi`) and
//! Intel (`iHD`/`i965`) GPUs without any compile-time `libva-devel` headers or `bindgen`.

use craft::video::frame::{ColorTags, VideoFrame};

use crate::bitstream::StreamSpec;

use super::va::{VA_INVALID_SURFACE, VA_PROFILE_VP9_PROFILE0, VA_PROFILE_VP9_PROFILE2, VaSession};

const SURFACE_POOL_SIZE: usize = 10;

// VP9 spec §8.6.1 8-bit DC/AC quantizer lookup tables (256 entries).
#[rustfmt::skip]
const DC_QLOOKUP_8: [i16; 256] = [
    4, 8, 8, 9, 10, 11, 12, 12, 13, 14, 15, 16, 17, 18, 19, 19,
    20, 21, 22, 23, 24, 25, 26, 26, 27, 28, 29, 30, 31, 32, 32, 33,
    34, 35, 36, 37, 38, 38, 39, 40, 41, 42, 43, 43, 44, 45, 46, 47,
    48, 48, 49, 50, 51, 52, 53, 53, 54, 55, 56, 57, 57, 58, 59, 60,
    61, 62, 62, 63, 64, 65, 66, 66, 67, 68, 69, 70, 70, 71, 72, 73,
    74, 74, 75, 76, 77, 78, 78, 79, 80, 81, 81, 82, 83, 84, 85, 85,
    87, 88, 90, 92, 93, 95, 96, 98, 99, 101, 102, 104, 105, 107, 108, 110,
    111, 113, 114, 116, 117, 118, 120, 121, 123, 125, 127, 129, 131, 134, 136, 138,
    140, 142, 144, 146, 148, 150, 152, 154, 156, 158, 161, 164, 166, 169, 172, 174,
    177, 180, 182, 185, 187, 190, 192, 195, 199, 202, 205, 208, 211, 214, 217, 220,
    223, 226, 230, 233, 237, 240, 243, 247, 250, 253, 257, 261, 265, 269, 272, 276,
    280, 284, 288, 292, 296, 300, 304, 309, 313, 317, 322, 326, 330, 335, 340, 344,
    349, 354, 359, 364, 369, 374, 379, 384, 389, 395, 400, 406, 411, 417, 423, 429,
    435, 441, 447, 454, 461, 467, 475, 482, 489, 497, 505, 513, 522, 530, 539, 549,
    559, 569, 579, 590, 602, 614, 626, 640, 654, 668, 684, 700, 717, 736, 755, 775,
    796, 819, 843, 869, 896, 925, 955, 988, 1022, 1058, 1098, 1139, 1184, 1232, 1282, 1336,
];

#[rustfmt::skip]
const AC_QLOOKUP_8: [i16; 256] = [
    4, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22,
    23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38,
    39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53, 54,
    55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70,
    71, 72, 73, 74, 75, 76, 77, 78, 79, 80, 81, 82, 83, 84, 85, 86,
    87, 88, 89, 90, 91, 92, 93, 94, 95, 96, 97, 98, 99, 100, 101, 102,
    104, 106, 108, 110, 112, 114, 116, 118, 120, 122, 124, 126, 128, 130, 132, 134,
    136, 138, 140, 142, 144, 146, 148, 150, 152, 155, 158, 161, 164, 167, 170, 173,
    176, 179, 182, 185, 188, 191, 194, 197, 200, 203, 207, 211, 215, 219, 223, 227,
    231, 235, 239, 243, 247, 251, 255, 260, 265, 270, 275, 280, 285, 290, 295, 300,
    305, 311, 317, 323, 329, 335, 341, 347, 353, 359, 366, 373, 380, 387, 394, 401,
    408, 416, 424, 432, 440, 448, 456, 465, 474, 483, 492, 501, 510, 520, 530, 540,
    550, 560, 571, 582, 593, 604, 615, 627, 639, 651, 663, 676, 689, 702, 715, 729,
    743, 757, 771, 786, 801, 816, 832, 848, 864, 881, 898, 915, 933, 951, 969, 988,
    1007, 1026, 1046, 1066, 1087, 1108, 1129, 1151, 1173, 1196, 1219, 1243, 1267, 1292, 1317, 1343,
    1369, 1396, 1423, 1451, 1479, 1508, 1537, 1567, 1597, 1628, 1660, 1692, 1725, 1759, 1793, 1828,
];

// VP9 spec §8.6.1 10-bit DC/AC quantizer lookup tables (256 entries).
#[rustfmt::skip]
const DC_QLOOKUP_10: [i16; 256] = [
    4, 9, 10, 13, 15, 17, 20, 22, 25, 28, 31, 34, 37, 40, 43, 47,
    50, 53, 57, 60, 64, 68, 71, 75, 78, 82, 86, 90, 93, 97, 101, 105,
    109, 113, 116, 120, 124, 128, 132, 136, 140, 143, 147, 151, 155, 159, 163, 166,
    170, 174, 178, 182, 185, 189, 193, 197, 200, 204, 208, 212, 215, 219, 223, 226,
    230, 233, 237, 241, 244, 248, 251, 255, 259, 262, 266, 269, 273, 276, 280, 283,
    287, 290, 293, 297, 300, 304, 307, 310, 314, 317, 321, 324, 327, 331, 334, 337,
    343, 350, 356, 362, 369, 375, 381, 387, 394, 400, 406, 412, 418, 424, 430, 436,
    442, 448, 454, 460, 466, 472, 478, 484, 490, 499, 507, 516, 525, 533, 542, 550,
    559, 567, 576, 584, 592, 601, 609, 617, 625, 634, 644, 655, 666, 676, 687, 698,
    708, 718, 729, 739, 749, 759, 770, 782, 795, 807, 819, 831, 844, 856, 868, 880,
    891, 906, 920, 933, 947, 961, 975, 988, 1001, 1015, 1030, 1045, 1061, 1076, 1090, 1105,
    1120, 1137, 1153, 1170, 1186, 1202, 1218, 1236, 1253, 1271, 1288, 1306, 1323, 1342, 1361, 1379,
    1398, 1416, 1436, 1456, 1476, 1496, 1516, 1537, 1559, 1580, 1601, 1624, 1647, 1670, 1692, 1717,
    1741, 1766, 1791, 1817, 1844, 1871, 1900, 1929, 1958, 1990, 2021, 2054, 2088, 2123, 2159, 2197,
    2236, 2276, 2319, 2363, 2410, 2458, 2508, 2561, 2616, 2675, 2737, 2802, 2871, 2944, 3020, 3102,
    3188, 3280, 3375, 3478, 3586, 3702, 3823, 3953, 4089, 4236, 4394, 4559, 4737, 4929, 5130, 5347,
];

#[rustfmt::skip]
const AC_QLOOKUP_10: [i16; 256] = [
    4, 9, 11, 13, 16, 18, 21, 24, 27, 30, 33, 37, 40, 44, 48, 51,
    55, 59, 63, 67, 71, 75, 79, 83, 88, 92, 96, 100, 105, 109, 114, 118,
    122, 127, 131, 136, 140, 145, 149, 154, 158, 163, 168, 172, 177, 181, 186, 190,
    195, 199, 204, 208, 213, 217, 222, 226, 231, 235, 240, 244, 249, 253, 258, 262,
    267, 271, 275, 280, 284, 289, 293, 297, 302, 306, 311, 315, 319, 324, 328, 332,
    337, 341, 345, 349, 354, 358, 362, 367, 371, 375, 379, 384, 388, 392, 396, 401,
    409, 417, 425, 433, 441, 449, 458, 466, 474, 482, 490, 498, 506, 514, 523, 531,
    539, 547, 555, 563, 571, 579, 588, 596, 604, 616, 628, 640, 652, 664, 676, 688,
    700, 713, 725, 737, 749, 761, 773, 785, 797, 809, 825, 841, 857, 873, 889, 905,
    922, 938, 954, 970, 986, 1002, 1018, 1038, 1058, 1078, 1098, 1118, 1138, 1158, 1178, 1198,
    1218, 1242, 1266, 1290, 1314, 1338, 1362, 1386, 1411, 1435, 1463, 1491, 1519, 1547, 1575, 1603,
    1631, 1663, 1695, 1727, 1759, 1791, 1823, 1859, 1895, 1931, 1967, 2003, 2039, 2079, 2119, 2159,
    2199, 2239, 2283, 2327, 2371, 2415, 2459, 2507, 2555, 2603, 2651, 2703, 2755, 2807, 2859, 2915,
    2971, 3027, 3083, 3143, 3203, 3263, 3327, 3391, 3455, 3523, 3591, 3659, 3731, 3803, 3876, 3952,
    4028, 4104, 4184, 4264, 4348, 4432, 4516, 4604, 4692, 4784, 4876, 4972, 5068, 5168, 5268, 5372,
    5476, 5584, 5692, 5804, 5916, 6032, 6148, 6268, 6388, 6512, 6640, 6768, 6900, 7036, 7172, 7312,
];

#[repr(C)]
#[derive(Clone, Copy)]
struct VaDecPictureParameterBufferVp9 {
    frame_width: u16,
    frame_height: u16,
    reference_frames: [u32; 8],
    pic_fields: u32,
    filter_level: u8,
    sharpness_level: u8,
    log2_tile_rows: u8,
    log2_tile_columns: u8,
    frame_header_length_in_bytes: u8,
    first_partition_size: u16,
    mb_segment_tree_probs: [u8; 7],
    segment_pred_probs: [u8; 3],
    profile: u8,
    bit_depth: u8,
    va_reserved: [u32; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaSegmentParameterVp9 {
    segment_flags: u16,
    filter_level: [[u8; 2]; 4],
    luma_ac_quant_scale: i16,
    luma_dc_quant_scale: i16,
    chroma_ac_quant_scale: i16,
    chroma_dc_quant_scale: i16,
    va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VaSliceParameterBufferVp9 {
    slice_data_size: u32,
    slice_data_offset: u32,
    slice_data_flag: u32,
    seg_param: [VaSegmentParameterVp9; 8],
    va_reserved: [u32; 4],
}

fn struct_as_bytes<T: Copy>(val: &T) -> &[u8] {
    let ptr = (val as *const T).cast::<u8>();
    // SAFETY: `val` is a `#[repr(C)]` POD struct initialized in full (including padding via `zeroed`).
    unsafe { std::slice::from_raw_parts(ptr, std::mem::size_of::<T>()) }
}

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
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

    fn read_signed(&mut self, n: usize) -> Option<i32> {
        let mag = self.read_bits(n)? as i32;
        let sign = self.read_bit()?;
        Some(if sign { -mag } else { mag })
    }

    fn byte_pos(&self) -> usize {
        self.bit_pos.div_ceil(8)
    }
}

#[derive(Clone, Copy)]
struct SegmentState {
    enabled: bool,
    update_map: bool,
    temporal_update: bool,
    abs_or_delta: bool,
    tree_probs: [u8; 7],
    pred_probs: [u8; 3],
    feature_enabled: [[bool; 4]; 8],
    feature_data: [[i16; 4]; 8],
}

impl Default for SegmentState {
    fn default() -> Self {
        Self {
            enabled: false,
            update_map: false,
            temporal_update: false,
            abs_or_delta: false,
            tree_probs: [255; 7],
            pred_probs: [255; 3],
            feature_enabled: [[false; 4]; 8],
            feature_data: [[0; 4]; 8],
        }
    }
}

#[derive(Clone, Copy)]
struct LoopFilterState {
    level: u8,
    sharpness: u8,
    delta_enabled: bool,
    ref_deltas: [i8; 4],
    mode_deltas: [i8; 2],
}

impl Default for LoopFilterState {
    fn default() -> Self {
        Self {
            level: 0,
            sharpness: 0,
            delta_enabled: true,
            ref_deltas: [1, 0, -1, -1],
            mode_deltas: [0, 0],
        }
    }
}

pub struct Vp9VaapiDecoder {
    session: Option<VaSession>,
    ref_slots: [Option<usize>; 8],
    ref_dims: [(u32, u32); 8],
    lf: LoopFilterState,
    seg: SegmentState,
    color: ColorTags,
    bit_depth: u8,
    profile: u8,
}

impl Vp9VaapiDecoder {
    pub fn reset(&mut self) {
        self.ref_slots = [None; 8];
        self.ref_dims = [(0, 0); 8];
    }

    pub fn new(spec: &StreamSpec) -> Result<Self, String> {
        if !matches!(spec.bit_depth, 8 | 10) {
            return Err(format!(
                "VA-API VP9 supports 8-bit and 10-bit 4:2:0 (got {}-bit)",
                spec.bit_depth
            ));
        }
        let va_profile = if spec.bit_depth > 8 {
            VA_PROFILE_VP9_PROFILE2
        } else {
            VA_PROFILE_VP9_PROFILE0
        };
        let session = if spec.width > 0 && spec.height > 0 {
            Some(VaSession::new(
                va_profile,
                spec.width,
                spec.height,
                spec.bit_depth,
                SURFACE_POOL_SIZE,
            )?)
        } else {
            if !super::va::supported_codecs().contains(&crate::bitstream::HwCodec::Vp9) {
                return Err("VA-API VP9 not supported by local DRM render node".into());
            }
            None
        };

        Ok(Self {
            session,
            ref_slots: [None; 8],
            ref_dims: [(0, 0); 8],
            lf: LoopFilterState::default(),
            seg: SegmentState::default(),
            color: spec.color,
            bit_depth: spec.bit_depth,
            profile: 0,
        })
    }

    pub fn decode_packet(&mut self, packet: &[u8], pts: i64) -> Result<Vec<VideoFrame>, String> {
        let subframes = split_vp9_superframe(packet);
        let mut out = Vec::new();
        for frame_bytes in subframes {
            if let Some(frame) = self.decode_frame(frame_bytes, pts)? {
                out.push(frame);
            }
        }
        Ok(out)
    }

    fn alloc_free_surface(&self, surface_count: usize) -> Result<usize, String> {
        for idx in 0..surface_count {
            if !self.ref_slots.contains(&Some(idx)) {
                return Ok(idx);
            }
        }
        Err("no free VA-API surface available in VP9 pool".into())
    }

    fn ensure_session(
        &mut self,
        width: u32,
        height: u32,
        profile: u8,
        bit_depth: u8,
    ) -> Result<(), String> {
        let needs_new = match &self.session {
            Some(s) => s.width() != width || s.height() != height || s.bit_depth() != bit_depth,
            None => true,
        };
        if needs_new {
            let va_profile = match profile {
                0 => VA_PROFILE_VP9_PROFILE0,
                2 => VA_PROFILE_VP9_PROFILE2,
                other => return Err(format!("VA-API VP9 unsupported profile {other}")),
            };
            self.session = Some(VaSession::new(
                va_profile,
                width,
                height,
                bit_depth,
                SURFACE_POOL_SIZE,
            )?);
            self.ref_slots = [None; 8];
            self.ref_dims = [(0, 0); 8];
        }
        Ok(())
    }

    fn decode_frame(&mut self, data: &[u8], pts: i64) -> Result<Option<VideoFrame>, String> {
        let mut br = BitReader::new(data);
        let marker = br.read_bits(2).ok_or("truncated VP9 frame marker")?;
        if marker != 2 {
            return Err(format!("invalid VP9 frame marker {marker}"));
        }
        let profile_low = br.read_bits(1).ok_or("truncated VP9 profile")?;
        let profile_high = br.read_bits(1).ok_or("truncated VP9 profile")?;
        let profile = ((profile_high << 1) | profile_low) as u8;
        if profile == 3 {
            let _ = br
                .read_bits(1)
                .ok_or("truncated VP9 profile reserved bit")?;
            return Err("VA-API VP9 profile 3 is not supported".into());
        }
        if !matches!(profile, 0 | 2) {
            return Err(format!(
                "VA-API VP9 profile {profile} not supported (only Profile 0 8-bit and Profile 2 10-bit 4:2:0)"
            ));
        }

        let show_existing_frame = br.read_bit().ok_or("truncated show_existing_frame")?;
        if show_existing_frame {
            let idx = br.read_bits(3).ok_or("truncated frame_to_show_map_idx")? as usize;
            let Some(surface_idx) = self.ref_slots[idx] else {
                return Err("VP9 show_existing_frame referenced empty slot".into());
            };
            let (w, h) = self.ref_dims[idx];
            let session = self
                .session
                .as_mut()
                .ok_or("VA-API session not initialized")?;
            let frame = session.readback_surface(surface_idx, w, h, self.color, pts)?;
            return Ok(Some(frame));
        }

        let frame_type = br.read_bits(1).ok_or("truncated frame_type")?;
        let is_key = frame_type == 0;
        let show_frame = br.read_bit().ok_or("truncated show_frame")?;
        let error_resilient = br.read_bit().ok_or("truncated error_resilient_mode")?;

        let mut intra_only = false;
        let mut reset_frame_context = 0u32;
        let refresh_frame_flags: u8;
        let mut ref_frame_idx = [0u32; 3];
        let mut ref_frame_sign_bias = [0u32; 3];
        let mut allow_high_precision_mv = false;
        let mut mcomp_filter_type = 0u32;
        let width: u32;
        let height: u32;
        let mut subsampling_x = true;
        let mut subsampling_y = true;

        if is_key {
            let sync0 = br.read_bits(8).ok_or("truncated VP9 sync code")?;
            let sync1 = br.read_bits(8).ok_or("truncated VP9 sync code")?;
            let sync2 = br.read_bits(8).ok_or("truncated VP9 sync code")?;
            if (sync0, sync1, sync2) != (0x49, 0x83, 0x42) {
                return Err("invalid VP9 keyframe sync code".into());
            }
            let (bd, sx, sy, color) = parse_color_config(&mut br, profile)?;
            self.bit_depth = bd;
            subsampling_x = sx;
            subsampling_y = sy;
            self.color = color;
            (width, height) = parse_frame_size(&mut br)?;
            parse_render_size(&mut br)?;
            refresh_frame_flags = 0xff;
            self.lf = LoopFilterState::default();
            self.seg = SegmentState::default();
        } else {
            intra_only = if !show_frame {
                br.read_bit().ok_or("truncated intra_only")?
            } else {
                false
            };
            if !error_resilient {
                reset_frame_context = br.read_bits(2).ok_or("truncated reset_frame_context")?;
            }
            if intra_only {
                let sync0 = br.read_bits(8).ok_or("truncated VP9 intra sync code")?;
                let sync1 = br.read_bits(8).ok_or("truncated VP9 intra sync code")?;
                let sync2 = br.read_bits(8).ok_or("truncated VP9 intra sync code")?;
                if (sync0, sync1, sync2) != (0x49, 0x83, 0x42) {
                    return Err("invalid VP9 intra_only sync code".into());
                }
                if profile > 0 {
                    let (bd, sx, sy, color) = parse_color_config(&mut br, profile)?;
                    self.bit_depth = bd;
                    subsampling_x = sx;
                    subsampling_y = sy;
                    self.color = color;
                } else {
                    self.bit_depth = 8;
                    subsampling_x = true;
                    subsampling_y = true;
                }
                refresh_frame_flags = br.read_bits(8).ok_or("truncated refresh_frame_flags")? as u8;
                (width, height) = parse_frame_size(&mut br)?;
                parse_render_size(&mut br)?;
                self.lf = LoopFilterState::default();
                self.seg = SegmentState::default();
            } else {
                refresh_frame_flags = br.read_bits(8).ok_or("truncated refresh_frame_flags")? as u8;
                for i in 0..3 {
                    ref_frame_idx[i] = br.read_bits(3).ok_or("truncated ref_frame_idx")?;
                    ref_frame_sign_bias[i] =
                        br.read_bits(1).ok_or("truncated ref_frame_sign_bias")?;
                }
                let mut found_dims = None;
                for &slot in &ref_frame_idx {
                    if br.read_bit().ok_or("truncated found_ref")? {
                        found_dims = Some(self.ref_dims[slot as usize]);
                        break;
                    }
                }
                (width, height) = match found_dims {
                    Some((w, h)) if w > 0 && h > 0 => (w, h),
                    _ => parse_frame_size(&mut br)?,
                };
                parse_render_size(&mut br)?;
                allow_high_precision_mv =
                    br.read_bit().ok_or("truncated allow_high_precision_mv")?;
                let is_switchable = br.read_bit().ok_or("truncated is_filter_switchable")?;
                mcomp_filter_type = if is_switchable {
                    4
                } else {
                    const LITERAL_TO_FILTER: [u32; 4] = [1, 0, 2, 3];
                    let raw = br.read_bits(2).ok_or("truncated raw_interp_filter")? as usize;
                    LITERAL_TO_FILTER[raw]
                };
            }
        }

        if !subsampling_x || !subsampling_y || !matches!(self.bit_depth, 8 | 10) {
            return Err("VA-API VP9 requires 8-bit or 10-bit 4:2:0".into());
        }

        let (refresh_frame_context, frame_parallel_decoding) = if !error_resilient {
            (
                br.read_bit().ok_or("truncated refresh_frame_context")?,
                br.read_bit()
                    .ok_or("truncated frame_parallel_decoding_mode")?,
            )
        } else {
            (false, true)
        };
        let frame_context_idx = br.read_bits(2).ok_or("truncated frame_context_idx")?;

        if is_key || error_resilient || intra_only {
            self.lf = LoopFilterState::default();
        }
        parse_loop_filter(&mut br, &mut self.lf)?;

        let base_q_idx = br.read_bits(8).ok_or("truncated base_q_idx")? as i32;
        let delta_q_y_dc = read_delta_q(&mut br)?;
        let delta_q_uv_dc = read_delta_q(&mut br)?;
        let delta_q_uv_ac = read_delta_q(&mut br)?;
        let lossless =
            base_q_idx == 0 && delta_q_y_dc == 0 && delta_q_uv_dc == 0 && delta_q_uv_ac == 0;

        if is_key || intra_only || error_resilient {
            self.seg = SegmentState::default();
        }
        parse_segmentation(&mut br, &mut self.seg)?;

        let (log2_tile_cols, log2_tile_rows) = parse_tile_info(&mut br, width)?;
        let first_partition_size = br.read_bits(16).ok_or("truncated header_size_in_bytes")? as u16;
        let header_len = br.byte_pos();
        if header_len > u8::MAX as usize {
            return Err("VP9 uncompressed header exceeds 255 bytes".into());
        }

        self.profile = profile;
        self.ensure_session(width, height, profile, self.bit_depth)?;
        let surface_count = self
            .session
            .as_ref()
            .ok_or("VA-API session missing")?
            .surface_count();
        let target_surface_idx = self.alloc_free_surface(surface_count)?;

        let mut reference_frames = [VA_INVALID_SURFACE; 8];
        {
            let session = self.session.as_ref().ok_or("VA-API session missing")?;
            for (slot, dst) in self.ref_slots.iter().zip(reference_frames.iter_mut()) {
                if let Some(s_idx) = slot {
                    *dst = session.surface_id(*s_idx);
                }
            }
        }

        let pic_fields: u32 = u32::from(subsampling_x)
            | (u32::from(subsampling_y) << 1)
            | ((frame_type & 1) << 2)
            | (u32::from(show_frame) << 3)
            | (u32::from(error_resilient) << 4)
            | (u32::from(intra_only) << 5)
            | (u32::from(allow_high_precision_mv) << 6)
            | ((mcomp_filter_type & 7) << 7)
            | (u32::from(frame_parallel_decoding) << 10)
            | ((reset_frame_context & 3) << 11)
            | (u32::from(refresh_frame_context) << 13)
            | ((frame_context_idx & 3) << 14)
            | (u32::from(self.seg.enabled) << 16)
            | (u32::from(self.seg.temporal_update) << 17)
            | (u32::from(self.seg.update_map) << 18)
            | ((ref_frame_idx[0] & 7) << 19)
            | ((ref_frame_sign_bias[0] & 1) << 22)
            | ((ref_frame_idx[1] & 7) << 23)
            | ((ref_frame_sign_bias[1] & 1) << 26)
            | ((ref_frame_idx[2] & 7) << 27)
            | ((ref_frame_sign_bias[2] & 1) << 30)
            | (u32::from(lossless) << 31);

        let mut pic_param: VaDecPictureParameterBufferVp9 =
            // SAFETY: Plain C struct where zero-initialization is valid.
            unsafe { std::mem::zeroed() };
        pic_param.frame_width = u16::try_from(width).map_err(|_| "VP9 width exceeds u16")?;
        pic_param.frame_height = u16::try_from(height).map_err(|_| "VP9 height exceeds u16")?;
        pic_param.reference_frames = reference_frames;
        pic_param.pic_fields = pic_fields;
        pic_param.filter_level = self.lf.level;
        pic_param.sharpness_level = self.lf.sharpness;
        pic_param.log2_tile_rows = log2_tile_rows;
        pic_param.log2_tile_columns = log2_tile_cols;
        pic_param.frame_header_length_in_bytes = header_len as u8;
        pic_param.first_partition_size = first_partition_size;
        pic_param.mb_segment_tree_probs = self.seg.tree_probs;
        pic_param.segment_pred_probs = self.seg.pred_probs;
        pic_param.profile = profile;
        pic_param.bit_depth = self.bit_depth;

        let mut slice_param: VaSliceParameterBufferVp9 =
            // SAFETY: Plain C struct where zero-initialization is valid.
            unsafe { std::mem::zeroed() };
        slice_param.slice_data_size =
            u32::try_from(data.len()).map_err(|_| "VP9 frame size exceeds u32")?;
        slice_param.slice_data_offset = 0;
        slice_param.slice_data_flag = 0; // VA_SLICE_DATA_FLAG_ALL

        let seg_count = if self.seg.enabled { 8 } else { 1 };
        for s in 0..seg_count {
            let mut seg_flags = 0u16;
            if self.seg.enabled {
                if self.seg.feature_enabled[s][2] {
                    seg_flags |= 1;
                    seg_flags |= ((self.seg.feature_data[s][2] as u16) & 3) << 1;
                }
                if self.seg.feature_enabled[s][3] {
                    seg_flags |= 1 << 3;
                }
            }
            let q = if self.seg.enabled && self.seg.feature_enabled[s][0] {
                if self.seg.abs_or_delta {
                    i32::from(self.seg.feature_data[s][0])
                } else {
                    base_q_idx + i32::from(self.seg.feature_data[s][0])
                }
            } else {
                base_q_idx
            }
            .clamp(0, 255);

            let y_dc = (q + delta_q_y_dc).clamp(0, 255) as usize;
            let y_ac = q as usize;
            let uv_dc = (q + delta_q_uv_dc).clamp(0, 255) as usize;
            let uv_ac = (q + delta_q_uv_ac).clamp(0, 255) as usize;

            let mut filter_level = [[0u8; 2]; 4];
            let seg_lf = if self.seg.enabled && self.seg.feature_enabled[s][1] {
                if self.seg.abs_or_delta {
                    i32::from(self.seg.feature_data[s][1])
                } else {
                    i32::from(self.lf.level) + i32::from(self.seg.feature_data[s][1])
                }
            } else {
                i32::from(self.lf.level)
            }
            .clamp(0, 63);

            let scale = 1 + i32::from(self.lf.level >> 5);
            for (r, row) in filter_level.iter_mut().enumerate() {
                for (m, cell) in row.iter_mut().enumerate() {
                    let lvl = if !self.lf.delta_enabled {
                        seg_lf
                    } else if r == 0 {
                        seg_lf + i32::from(self.lf.ref_deltas[0]) * scale
                    } else {
                        seg_lf
                            + i32::from(self.lf.ref_deltas[r]) * scale
                            + i32::from(self.lf.mode_deltas[m]) * scale
                    };
                    *cell = lvl.clamp(0, 63) as u8;
                }
            }

            let (dc_lut, ac_lut) = if self.bit_depth > 8 {
                (&DC_QLOOKUP_10, &AC_QLOOKUP_10)
            } else {
                (&DC_QLOOKUP_8, &AC_QLOOKUP_8)
            };
            slice_param.seg_param[s].segment_flags = seg_flags;
            slice_param.seg_param[s].filter_level = filter_level;
            slice_param.seg_param[s].luma_ac_quant_scale = ac_lut[y_ac];
            slice_param.seg_param[s].luma_dc_quant_scale = dc_lut[y_dc];
            slice_param.seg_param[s].chroma_ac_quant_scale = ac_lut[uv_ac];
            slice_param.seg_param[s].chroma_dc_quant_scale = dc_lut[uv_dc];
        }

        let session = self.session.as_mut().ok_or("VA-API session missing")?;
        session.submit_picture(
            target_surface_idx,
            struct_as_bytes(&pic_param),
            struct_as_bytes(&slice_param),
            data,
        )?;

        for slot in 0..8 {
            if (refresh_frame_flags & (1 << slot)) != 0 {
                self.ref_slots[slot] = Some(target_surface_idx);
                self.ref_dims[slot] = (width, height);
            }
        }

        if show_frame {
            let frame =
                session.readback_surface(target_surface_idx, width, height, self.color, pts)?;
            Ok(Some(frame))
        } else {
            Ok(None)
        }
    }
}

fn split_vp9_superframe(bytes: &[u8]) -> Vec<&[u8]> {
    let Some(&marker) = bytes.last() else {
        return Vec::new();
    };
    if marker & 0xe0 != 0xc0 {
        return vec![bytes];
    }
    let frames = usize::from(marker & 7) + 1;
    let width = usize::from((marker >> 3) & 3) + 1;
    let index_len = 2 + frames * width;
    if bytes.len() < index_len || bytes[bytes.len() - index_len] != marker {
        return vec![bytes];
    }
    let idx_start = bytes.len() - index_len + 1;
    let payload_end = bytes.len() - index_len;
    let mut offset = 0usize;
    let mut out = Vec::with_capacity(frames);
    for i in 0..frames {
        let mut size_buf = [0u8; 4];
        size_buf[..width]
            .copy_from_slice(&bytes[idx_start + i * width..idx_start + (i + 1) * width]);
        let sz = u32::from_le_bytes(size_buf) as usize;
        let Some(end) = offset.checked_add(sz) else {
            return vec![bytes];
        };
        if end > payload_end {
            return vec![bytes];
        }
        out.push(&bytes[offset..end]);
        offset = end;
    }
    out
}

fn parse_color_config(
    br: &mut BitReader<'_>,
    profile: u8,
) -> Result<(u8, bool, bool, ColorTags), String> {
    let bit_depth = if profile >= 2 {
        if br.read_bit().ok_or("truncated ten_or_twelve_bit")? {
            12
        } else {
            10
        }
    } else {
        8
    };
    let color_space = br.read_bits(3).ok_or("truncated color_space")?;
    let full_range;
    let mut sx = true;
    let mut sy = true;
    if color_space != 7 {
        full_range = br.read_bit().ok_or("truncated color_range")?;
        if profile == 1 || profile == 3 {
            sx = br.read_bit().ok_or("truncated subsampling_x")?;
            sy = br.read_bit().ok_or("truncated subsampling_y")?;
            let _ = br.read_bit().ok_or("truncated reserved_zero")?;
        }
    } else {
        full_range = true;
        if profile == 1 || profile == 3 {
            sx = false;
            sy = false;
            let _ = br.read_bit().ok_or("truncated reserved_zero")?;
        }
    }
    let (primaries, transfer, matrix) = match color_space {
        1 => (6, 6, 6),  // BT.601
        2 => (1, 1, 1),  // BT.709
        3 => (6, 6, 7),  // SMPTE 170 / 240
        4 => (9, 14, 9), // BT.2020
        _ => (2, 2, 2),
    };
    Ok((
        bit_depth,
        sx,
        sy,
        ColorTags {
            primaries,
            transfer,
            matrix,
            full_range,
        },
    ))
}

fn parse_frame_size(br: &mut BitReader<'_>) -> Result<(u32, u32), String> {
    let w = br.read_bits(16).ok_or("truncated frame_width")? + 1;
    let h = br.read_bits(16).ok_or("truncated frame_height")? + 1;
    Ok((w, h))
}

fn parse_render_size(br: &mut BitReader<'_>) -> Result<(), String> {
    if br
        .read_bit()
        .ok_or("truncated render_and_frame_size_different")?
    {
        let _ = br.read_bits(16).ok_or("truncated render_width")?;
        let _ = br.read_bits(16).ok_or("truncated render_height")?;
    }
    Ok(())
}

fn parse_loop_filter(br: &mut BitReader<'_>, lf: &mut LoopFilterState) -> Result<(), String> {
    lf.level = br.read_bits(6).ok_or("truncated loop_filter_level")? as u8;
    lf.sharpness = br.read_bits(3).ok_or("truncated loop_filter_sharpness")? as u8;
    lf.delta_enabled = br.read_bit().ok_or("truncated loop_filter_delta_enabled")?;
    if lf.delta_enabled && br.read_bit().ok_or("truncated loop_filter_delta_update")? {
        for slot in &mut lf.ref_deltas {
            if br.read_bit().ok_or("truncated update_ref_delta")? {
                *slot = br.read_signed(6).ok_or("truncated loop_filter_ref_delta")? as i8;
            }
        }
        for slot in &mut lf.mode_deltas {
            if br.read_bit().ok_or("truncated update_mode_delta")? {
                *slot = br
                    .read_signed(6)
                    .ok_or("truncated loop_filter_mode_delta")? as i8;
            }
        }
    }
    Ok(())
}

fn read_delta_q(br: &mut BitReader<'_>) -> Result<i32, String> {
    if br.read_bit().ok_or("truncated delta_coded")? {
        br.read_signed(4).ok_or_else(|| "truncated delta_q".into())
    } else {
        Ok(0)
    }
}

fn parse_segmentation(br: &mut BitReader<'_>, seg: &mut SegmentState) -> Result<(), String> {
    seg.enabled = br.read_bit().ok_or("truncated segmentation_enabled")?;
    if !seg.enabled {
        seg.update_map = false;
        seg.temporal_update = false;
        return Ok(());
    }
    seg.update_map = br.read_bit().ok_or("truncated segmentation_update_map")?;
    if seg.update_map {
        for prob in &mut seg.tree_probs {
            *prob = if br.read_bit().ok_or("truncated tree_prob flag")? {
                br.read_bits(8).ok_or("truncated tree_prob")? as u8
            } else {
                255
            };
        }
        seg.temporal_update = br
            .read_bit()
            .ok_or("truncated segmentation_temporal_update")?;
        for prob in &mut seg.pred_probs {
            *prob = if seg.temporal_update && br.read_bit().ok_or("truncated pred_prob flag")? {
                br.read_bits(8).ok_or("truncated pred_prob")? as u8
            } else {
                255
            };
        }
    } else {
        seg.temporal_update = false;
    }

    if br.read_bit().ok_or("truncated segmentation_update_data")? {
        seg.abs_or_delta = br
            .read_bit()
            .ok_or("truncated segmentation_abs_or_delta_update")?;
        const FEATURE_BITS: [usize; 4] = [8, 6, 2, 0];
        const FEATURE_SIGNED: [bool; 4] = [true, true, false, false];
        for s in 0..8 {
            for f in 0..4 {
                let enabled = br.read_bit().ok_or("truncated feature_enabled")?;
                seg.feature_enabled[s][f] = enabled;
                seg.feature_data[s][f] = if enabled {
                    let bits = FEATURE_BITS[f];
                    if bits == 0 {
                        0
                    } else if FEATURE_SIGNED[f] {
                        br.read_signed(bits).ok_or("truncated signed feature")? as i16
                    } else {
                        br.read_bits(bits).ok_or("truncated unsigned feature")? as i16
                    }
                } else {
                    0
                };
            }
        }
    }
    Ok(())
}

fn parse_tile_info(br: &mut BitReader<'_>, width: u32) -> Result<(u8, u8), String> {
    let sb64_cols = width.div_ceil(64).max(1);
    let mut min_log2 = 0u32;
    while (64u32 << min_log2) < sb64_cols {
        min_log2 += 1;
    }
    let mut max_log2 = 0u32;
    while (sb64_cols >> (max_log2 + 1)) >= 4 {
        max_log2 += 1;
    }
    let mut log2_cols = min_log2;
    while log2_cols < max_log2 && br.read_bit().ok_or("truncated tile_cols")? {
        log2_cols += 1;
    }
    let mut log2_rows = if br.read_bit().ok_or("truncated tile_rows_0")? {
        1u32
    } else {
        0u32
    };
    if log2_rows != 0 && br.read_bit().ok_or("truncated tile_rows_1")? {
        log2_rows += 1;
    }
    Ok((log2_cols as u8, log2_rows as u8))
}
