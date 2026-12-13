//! Stream parameter inspection and Annex-B / AVCC / HVCC packet conversion for hardware decoders.

use craft::media::{
    CodecId, CodecParams,
    bitstream::{annexb_nals, length_prefixed_nals, unescape_rbsp},
    isobmff,
};
use craft::video::frame::ColorTags;

/// Codecs eligible for hardware-accelerated decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HwCodec {
    H264,
    Hevc,
    Vp9,
    Av1,
}

impl HwCodec {
    pub fn from_codec_id(codec: CodecId) -> Option<Self> {
        match codec {
            CodecId::H264 => Some(Self::H264),
            CodecId::Hevc => Some(Self::Hevc),
            CodecId::Vp9 => Some(Self::Vp9),
            CodecId::Av1 => Some(Self::Av1),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
            Self::Vp9 => "VP9",
            Self::Av1 => "AV1",
        }
    }
}

/// Parsed hardware-relevant properties of a video stream.
#[derive(Clone, Debug)]
pub struct StreamSpec {
    pub codec: HwCodec,
    pub width: u32,
    pub height: u32,
    pub bit_depth: u8,
    pub color: ColorTags,
    pub extradata: Vec<u8>,
    pub nal_length_size: Option<u8>,
    pub parameter_sets: Vec<Vec<u8>>,
}

impl StreamSpec {
    pub fn from_params(params: &CodecParams) -> Option<Self> {
        let codec = HwCodec::from_codec_id(params.codec)?;
        let width = params.width.unwrap_or(0);
        let height = params.height.unwrap_or(0);
        let mut bit_depth = 8u8;
        let mut nal_length_size = None;
        let mut parameter_sets = Vec::new();
        let mut parsed_w = width;
        let mut parsed_h = height;

        match codec {
            HwCodec::H264 => {
                if let Ok(cfg) = isobmff::AvcConfig::parse(&params.extradata) {
                    nal_length_size = Some(cfg.length_size);
                    for sps in &cfg.sps {
                        if let Some((w, h, bd)) = parse_h264_sps(sps) {
                            if parsed_w == 0 {
                                parsed_w = w;
                            }
                            if parsed_h == 0 {
                                parsed_h = h;
                            }
                            bit_depth = bd;
                        }
                        parameter_sets.push(sps.clone());
                    }
                    for pps in &cfg.pps {
                        parameter_sets.push(pps.clone());
                    }
                } else {
                    for nal in annexb_nals(&params.extradata) {
                        if nal.first().is_some_and(|b| matches!(b & 31, 7 | 8)) {
                            if nal[0] & 31 == 7
                                && let Some((w, h, bd)) = parse_h264_sps(nal)
                            {
                                if parsed_w == 0 {
                                    parsed_w = w;
                                }
                                if parsed_h == 0 {
                                    parsed_h = h;
                                }
                                bit_depth = bd;
                            }
                            parameter_sets.push(nal.to_vec());
                        }
                    }
                }
            }
            HwCodec::Hevc => {
                if let Ok(cfg) = isobmff::HevcConfig::parse(&params.extradata) {
                    nal_length_size = Some(cfg.length_size);
                    for array in &cfg.arrays {
                        for nalu in &array.nalus {
                            if array.nal_type == 33
                                && let Some((w, h, bd)) = parse_hevc_sps(nalu)
                            {
                                if parsed_w == 0 {
                                    parsed_w = w;
                                }
                                if parsed_h == 0 {
                                    parsed_h = h;
                                }
                                bit_depth = bd;
                            }
                            parameter_sets.push(nalu.clone());
                        }
                    }
                } else {
                    for nal in annexb_nals(&params.extradata) {
                        let nal_type = nal.first().map(|b| (b >> 1) & 63);
                        if matches!(nal_type, Some(32..=34)) {
                            if nal_type == Some(33)
                                && let Some((w, h, bd)) = parse_hevc_sps(nal)
                            {
                                if parsed_w == 0 {
                                    parsed_w = w;
                                }
                                if parsed_h == 0 {
                                    parsed_h = h;
                                }
                                bit_depth = bd;
                            }
                            parameter_sets.push(nal.to_vec());
                        }
                    }
                }
            }
            HwCodec::Vp9 => {
                // `vpcC` box (ISO/IEC): version(1) flags(3) profile(1) level(1) bitDepth(4 bits) ...
                if params.extradata.len() >= 7 {
                    let bd = params.extradata[6] >> 4;
                    if matches!(bd, 8 | 10 | 12) {
                        bit_depth = bd;
                    }
                }
            }
            HwCodec::Av1 => {
                if let Ok(cfg) = isobmff::Av1Config::parse(&params.extradata)
                    && cfg.high_bitdepth
                {
                    bit_depth = if cfg.twelve_bit { 12 } else { 10 };
                }
            }
        }

        Some(Self {
            codec,
            width: parsed_w,
            height: parsed_h,
            bit_depth,
            color: ColorTags::UNSPECIFIED,
            extradata: params.extradata.clone(),
            nal_length_size,
            parameter_sets,
        })
    }

    /// Converts an input packet to Annex-B format for H.264/HEVC decoders (NVDEC, Media Foundation).
    /// When `include_param_sets` is true, prepends cached SPS/PPS/VPS NALUs if not already present.
    pub fn to_annex_b(&self, packet: &[u8], include_param_sets: bool) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(packet.len() + 64);
        if include_param_sets {
            for ps in &self.parameter_sets {
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(ps);
            }
        }
        if let Some(len_size) = self.nal_length_size {
            let nals = length_prefixed_nals(packet, usize::from(len_size))
                .map_err(|_| "invalid length-prefixed NAL unit")?;
            for nal in nals {
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(nal);
            }
        } else {
            out.extend_from_slice(packet);
        }
        Ok(out)
    }

    /// Best-effort check whether `packet` starts an independent keyframe / random access point.
    pub fn is_keyframe(&self, packet: &[u8]) -> bool {
        match self.codec {
            HwCodec::H264 => {
                let nals = self
                    .nal_length_size
                    .and_then(|ls| length_prefixed_nals(packet, usize::from(ls)).ok())
                    .unwrap_or_else(|| annexb_nals(packet));
                nals.iter().any(|n| n.first().is_some_and(|b| b & 31 == 5))
            }
            HwCodec::Hevc => {
                let nals = self
                    .nal_length_size
                    .and_then(|ls| length_prefixed_nals(packet, usize::from(ls)).ok())
                    .unwrap_or_else(|| annexb_nals(packet));
                nals.iter()
                    .any(|n| n.first().is_some_and(|b| matches!((b >> 1) & 63, 16..=21)))
            }
            HwCodec::Vp9 => craft::video::vp9::decode::keyframe_info(packet).is_some(),
            HwCodec::Av1 => {
                // OBU_SEQUENCE_HEADER (1) indicates a random-access entry point.
                let mut data = packet;
                while let Some((&header, tail)) = data.split_first() {
                    let obu_type = (header >> 3) & 15;
                    if obu_type == 1 {
                        return true;
                    }
                    let Some(tail) = tail.get(usize::from(header & 4 != 0)..) else {
                        break;
                    };
                    if header & 2 == 0 {
                        break;
                    }
                    let Some((_, rest)) = av1_leb128_split(tail) else {
                        break;
                    };
                    data = rest;
                }
                false
            }
        }
    }
}

fn av1_leb128_split(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut length = 0u64;
    for (i, &byte) in bytes.iter().take(8).enumerate() {
        length |= u64::from(byte & 127) << (i * 7);
        if byte & 128 == 0 {
            return bytes[i + 1..].split_at_checked(usize::try_from(length).ok()?);
        }
    }
    None
}

fn parse_h264_sps(nal: &[u8]) -> Option<(u32, u32, u8)> {
    let rbsp = unescape_rbsp(nal.get(1..)?);
    let sps = craft::video::h264::decode::params::Sps::parse(&rbsp).ok()?;
    let mb_h = if sps.frame_mbs_only { 16 } else { 32 };
    let w = sps.pic_width_in_mbs.checked_mul(16)?;
    let h = sps.pic_height_in_map_units.checked_mul(mb_h)?;
    Some((w, h, u8::try_from(sps.bit_depth_luma).ok()?))
}

fn parse_hevc_sps(nal: &[u8]) -> Option<(u32, u32, u8)> {
    let rbsp = unescape_rbsp(nal.get(2..)?);
    let sps = craft::video::hevc::decode::params::Sps::parse(&rbsp).ok()?;
    Some((
        sps.width,
        sps.height,
        u8::try_from(sps.bit_depth_luma).ok()?,
    ))
}
