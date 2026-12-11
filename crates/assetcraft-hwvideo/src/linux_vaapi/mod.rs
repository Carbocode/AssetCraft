//! Linux VA-API runtime hardware video decoder (`libva.so.2` + `libva-drm.so.2` via `libloading`).
//!
//! Works on AMD (`radeonsi`) and Intel (`iHD`/`i965`) GPUs with zero build-time `libva-devel`
//! headers and zero `bindgen`.

mod h264;
mod va;
mod vp9;

use craft::video::frame::VideoFrame;

use crate::bitstream::{HwCodec, StreamSpec};
use crate::{HardwareBackend, HwDecoder};

pub use va::supported_codecs;

pub struct VaapiDecoder {
    inner: VaapiCodec,
}

enum VaapiCodec {
    H264(Box<h264::H264VaapiDecoder>),
    Vp9(Box<vp9::Vp9VaapiDecoder>),
}

impl VaapiDecoder {
    pub fn new(spec: &StreamSpec) -> Result<Self, String> {
        match spec.codec {
            HwCodec::H264 => Ok(Self {
                inner: VaapiCodec::H264(Box::new(h264::H264VaapiDecoder::new(spec)?)),
            }),
            HwCodec::Vp9 => Ok(Self {
                inner: VaapiCodec::Vp9(Box::new(vp9::Vp9VaapiDecoder::new(spec)?)),
            }),
            other => Err(format!(
                "VA-API stateless decode for {} not yet implemented; falling back to CPU",
                other.label()
            )),
        }
    }
}

impl HwDecoder for VaapiDecoder {
    fn backend(&self) -> HardwareBackend {
        HardwareBackend::Vaapi
    }

    fn decode(&mut self, packet: &[u8], pts: i64) -> Result<Vec<VideoFrame>, String> {
        match &mut self.inner {
            VaapiCodec::H264(dec) => dec.decode_packet(packet, pts),
            VaapiCodec::Vp9(dec) => dec.decode_packet(packet, pts),
        }
    }

    fn flush(&mut self) -> Result<Vec<VideoFrame>, String> {
        match &mut self.inner {
            VaapiCodec::H264(dec) => dec.flush(),
            VaapiCodec::Vp9(_) => Ok(Vec::new()),
        }
    }
}
