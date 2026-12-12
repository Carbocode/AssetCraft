//! Linux VA-API runtime hardware video decoder (`libva.so.2` + `libva-drm.so.2` via `libloading`).
//!
//! Supports H.264, HEVC, VP9, and AV1 on AMD (`radeonsi`) and Intel (`iHD`/`i965`) GPUs with zero
//! build-time `libva-devel` headers and zero `bindgen`.

mod av1;
mod h264;
mod hevc;
mod va;
mod vp9;

use crate::PlaybackFrame;

use crate::bitstream::{HwCodec, StreamSpec};
use crate::{HardwareBackend, HwDecoder};

pub use va::supported_codecs;

pub struct VaapiDecoder {
    inner: VaapiCodec,
}

enum VaapiCodec {
    H264(Box<h264::H264VaapiDecoder>),
    Hevc(Box<hevc::HevcVaapiDecoder>),
    Vp9(Box<vp9::Vp9VaapiDecoder>),
    Av1(Box<av1::Av1VaapiDecoder>),
}

impl VaapiDecoder {
    pub fn new(spec: &StreamSpec) -> Result<Self, String> {
        match spec.codec {
            HwCodec::H264 => Ok(Self {
                inner: VaapiCodec::H264(Box::new(h264::H264VaapiDecoder::new(spec)?)),
            }),
            HwCodec::Hevc => Ok(Self {
                inner: VaapiCodec::Hevc(Box::new(hevc::HevcVaapiDecoder::new(spec)?)),
            }),
            HwCodec::Vp9 => Ok(Self {
                inner: VaapiCodec::Vp9(Box::new(vp9::Vp9VaapiDecoder::new(spec)?)),
            }),
            HwCodec::Av1 => Ok(Self {
                inner: VaapiCodec::Av1(Box::new(av1::Av1VaapiDecoder::new(spec)?)),
            }),
        }
    }
}

impl HwDecoder for VaapiDecoder {
    fn backend(&self) -> HardwareBackend {
        HardwareBackend::Vaapi
    }

    fn decode_playback(&mut self, packet: &[u8], pts: i64) -> Result<Vec<PlaybackFrame>, String> {
        match &mut self.inner {
            VaapiCodec::H264(dec) => dec.decode_packet(packet, pts),
            VaapiCodec::Hevc(dec) => dec.decode_packet(packet, pts),
            VaapiCodec::Vp9(dec) => dec.decode_packet(packet, pts),
            VaapiCodec::Av1(dec) => dec.decode_packet(packet, pts),
        }
    }

    fn flush_playback(&mut self) -> Result<Vec<PlaybackFrame>, crate::VideoError> {
        match &mut self.inner {
            VaapiCodec::H264(dec) => dec.flush(),
            VaapiCodec::Hevc(dec) => dec.flush(),
            VaapiCodec::Vp9(_) | VaapiCodec::Av1(_) => Ok(Vec::new()),
        }
        .map_err(crate::VideoError::Malformed)
    }

    fn reset(&mut self) -> Result<(), String> {
        match &mut self.inner {
            VaapiCodec::H264(dec) => dec.reset(),
            VaapiCodec::Hevc(dec) => dec.reset(),
            VaapiCodec::Vp9(dec) => dec.reset(),
            VaapiCodec::Av1(dec) => dec.reset(),
        }
        Ok(())
    }
}
