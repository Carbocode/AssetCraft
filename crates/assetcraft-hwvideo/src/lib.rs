//! Cross-platform native hardware video decoding with automatic Craft CPU fallback.
//!
//! Supported hardware backends:
//! - Linux: NVDEC (`libcuda` + `libnvcuvid` loaded dynamically) and VA-API (`libva` + `libva-drm`
//!   loaded dynamically)
//! - macOS: VideoToolbox (`objc2-video-toolbox`, hardware-required session)
//! - Windows: Media Foundation + Direct3D 11 DXVA (`windows` crate, D3D11-aware MFTs only)
//!
//! Every stream is probed against the platform hardware backend first. If hardware decoding is
//! unavailable, declines the stream (codec, profile, bit depth, resolution), or fails mid-stream,
//! [`HybridVideoDecoder`] transparently falls back to Craft's pure-Rust [`TrackDecoder`].

#![deny(unsafe_code)]

#[allow(unsafe_code)]
pub mod biplanar;
pub mod bitstream;
pub mod gpu_surface;
pub mod still_image;

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod linux_nvdec;
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod linux_v4l2;
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod linux_vaapi;
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos_videotoolbox;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows_mf;

use craft::media::{CodecId, CodecParams};
use craft::video::{TrackDecoder, VideoError, frame::VideoFrame};

use crate::bitstream::{HwCodec, StreamSpec};

const MAX_REPLAY_PACKETS: usize = 512;
const MAX_REPLAY_BYTES: usize = 64 << 20;

/// Platform hardware video decoding engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HardwareBackend {
    Nvdec,
    Vaapi,
    V4l2,
    VideoToolbox,
    MediaFoundation,
}

impl HardwareBackend {
    pub fn label(self) -> &'static str {
        match self {
            Self::Nvdec => "NVDEC",
            Self::Vaapi => "VA-API",
            Self::V4l2 => "V4L2 M2M",
            Self::VideoToolbox => "VideoToolbox",
            Self::MediaFoundation => "Media Foundation (D3D11)",
        }
    }
}

/// Active decoding path for a video stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DecoderBackend {
    Hardware(HardwareBackend),
    Software,
}

impl DecoderBackend {
    pub fn is_hardware(self) -> bool {
        matches!(self, Self::Hardware(_))
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Hardware(hw) => hw.label(),
            Self::Software => "CPU (Craft)",
        }
    }
}

/// Runtime-detected hardware decoding capabilities on this host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub backends: Vec<HardwareBackend>,
    pub codecs: Vec<HwCodec>,
}

/// Probes available native hardware video decoders on the current OS and GPU drivers.
pub fn probe_capabilities() -> Capabilities {
    let mut caps = Capabilities::default();

    #[cfg(target_os = "linux")]
    {
        let nv = linux_nvdec::supported_codecs();
        if !nv.is_empty() {
            caps.backends.push(HardwareBackend::Nvdec);
            for c in nv {
                if !caps.codecs.contains(&c) {
                    caps.codecs.push(c);
                }
            }
        }
        let va = linux_vaapi::supported_codecs();
        if !va.is_empty() {
            caps.backends.push(HardwareBackend::Vaapi);
            for c in va {
                if !caps.codecs.contains(&c) {
                    caps.codecs.push(c);
                }
            }
        }
        let v4l2 = linux_v4l2::supported_codecs();
        if !v4l2.is_empty() {
            caps.backends.push(HardwareBackend::V4l2);
            for c in v4l2 {
                if !caps.codecs.contains(&c) {
                    caps.codecs.push(c);
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let vt = macos_videotoolbox::supported_codecs();
        if !vt.is_empty() {
            caps.backends.push(HardwareBackend::VideoToolbox);
            caps.codecs.extend(vt);
        }
    }

    #[cfg(windows)]
    {
        let mf = windows_mf::supported_codecs();
        if !mf.is_empty() {
            caps.backends.push(HardwareBackend::MediaFoundation);
            caps.codecs.extend(mf);
        }
    }

    caps
}

pub(crate) trait HwDecoder: Send {
    fn backend(&self) -> HardwareBackend;
    fn decode(&mut self, packet: &[u8], pts: i64) -> Result<Vec<VideoFrame>, String>;
    fn flush(&mut self) -> Result<Vec<VideoFrame>, String>;
    /// Clears DPB/reorder state for a discontinuity/seek while keeping the GPU session alive.
    /// Returns `Err` if the backend requires a full reopen.
    fn reset(&mut self) -> Result<(), String> {
        let _ = self.flush()?;
        Ok(())
    }
}

struct BufferedPacket {
    bytes: Vec<u8>,
    pts: i64,
}

enum ActiveDecoder {
    Hardware(Box<dyn HwDecoder>),
    Software(TrackDecoder),
}

/// Video decoder that prefers native hardware decoding and falls back automatically to Craft CPU.
pub struct HybridVideoDecoder {
    params: CodecParams,
    spec: Option<StreamSpec>,
    threads: usize,
    draft: bool,
    mjpeg_limit: Option<u64>,
    active: ActiveDecoder,
    gop_history: Vec<BufferedPacket>,
    gop_bytes: usize,
    hw_confirmed: bool,
    last_emitted_pts: Option<i64>,
}

impl HybridVideoDecoder {
    /// Opens a decoder for `params`, attempting native hardware acceleration first and falling
    /// back to Craft's pure-Rust `TrackDecoder` if hardware is unavailable or declines the stream.
    pub fn open(params: &CodecParams, threads: usize) -> Result<Self, VideoError> {
        let spec = StreamSpec::from_params(params);
        if let Some(ref stream_spec) = spec
            && let Some(hw) = try_open_hardware(stream_spec)
        {
            return Ok(Self {
                params: params.clone(),
                spec,
                threads: threads.max(1),
                draft: false,
                mjpeg_limit: None,
                active: ActiveDecoder::Hardware(hw),
                gop_history: Vec::new(),
                gop_bytes: 0,
                hw_confirmed: false,
                last_emitted_pts: None,
            });
        }
        Self::open_software(params, threads)
    }

    /// Opens a pure-Rust software `TrackDecoder` directly (bypassing hardware probing).
    pub fn open_software(params: &CodecParams, threads: usize) -> Result<Self, VideoError> {
        let decoder = TrackDecoder::with_threads(params, threads.max(1))?;
        Ok(Self {
            params: params.clone(),
            spec: StreamSpec::from_params(params),
            threads: threads.max(1),
            draft: false,
            mjpeg_limit: None,
            active: ActiveDecoder::Software(decoder),
            gop_history: Vec::new(),
            gop_bytes: 0,
            hw_confirmed: false,
            last_emitted_pts: None,
        })
    }

    /// Creates a `HybridVideoDecoder` backed by a custom `HwDecoder` implementation (for tests).
    #[cfg(test)]
    fn with_hw_for_test(params: &CodecParams, hw: Box<dyn HwDecoder>) -> Self {
        Self {
            params: params.clone(),
            spec: StreamSpec::from_params(params),
            threads: 1,
            draft: false,
            mjpeg_limit: None,
            active: ActiveDecoder::Hardware(hw),
            gop_history: Vec::new(),
            gop_bytes: 0,
            hw_confirmed: false,
            last_emitted_pts: None,
        }
    }

    pub fn backend(&self) -> DecoderBackend {
        match &self.active {
            ActiveDecoder::Hardware(hw) => DecoderBackend::Hardware(hw.backend()),
            ActiveDecoder::Software(_) => DecoderBackend::Software,
        }
    }

    pub fn backend_label(&self) -> &'static str {
        self.backend().label()
    }

    pub fn set_draft(&mut self, draft: bool) {
        self.draft = draft;
        if let ActiveDecoder::Software(sw) = &mut self.active {
            sw.set_draft(draft);
        }
    }

    pub fn limit_mjpeg_allocation(&mut self, max_bytes: u64) -> Result<(), VideoError> {
        self.mjpeg_limit = Some(max_bytes);
        if let ActiveDecoder::Software(sw) = &mut self.active
            && self.params.codec == CodecId::Mjpeg
        {
            sw.limit_mjpeg_allocation(max_bytes)?;
        }
        Ok(())
    }

    pub fn decode(&mut self, packet: &[u8], pts: i64) -> Result<Vec<VideoFrame>, VideoError> {
        match &mut self.active {
            ActiveDecoder::Software(sw) => {
                let frames = sw.decode(packet, pts)?;
                self.record_emitted(&frames);
                Ok(frames)
            }
            ActiveDecoder::Hardware(hw) => {
                let is_key = self
                    .spec
                    .as_ref()
                    .is_some_and(|spec| spec.is_keyframe(packet));
                if is_key {
                    self.gop_history.clear();
                    self.gop_bytes = 0;
                }
                // Keep a replay copy only until the hardware backend has proven it can decode
                // this stream cleanly; avoids cloning up to 64 MiB per GOP during steady playback.
                if !self.hw_confirmed
                    && self.gop_history.len() < MAX_REPLAY_PACKETS
                    && self.gop_bytes.saturating_add(packet.len()) <= MAX_REPLAY_BYTES
                {
                    self.gop_bytes = self.gop_bytes.saturating_add(packet.len());
                    self.gop_history.push(BufferedPacket {
                        bytes: packet.to_vec(),
                        pts,
                    });
                }

                match hw.decode(packet, pts) {
                    Ok(frames) => {
                        if !frames.is_empty() && !self.hw_confirmed {
                            self.hw_confirmed = true;
                            self.gop_history.clear();
                            self.gop_bytes = 0;
                        }
                        self.record_emitted(&frames);
                        Ok(frames)
                    }
                    Err(_hw_err) => self.fallback_to_software(false),
                }
            }
        }
    }

    /// Resets decoder state for a seek/discontinuity, keeping the hardware GPU session alive
    /// when possible instead of tearing down and recreating contexts/surfaces.
    pub fn reset(&mut self) -> Result<(), VideoError> {
        self.gop_history.clear();
        self.gop_bytes = 0;
        self.hw_confirmed = false;
        self.last_emitted_pts = None;
        match &mut self.active {
            ActiveDecoder::Hardware(hw) => {
                if hw.reset().is_err() {
                    // Reopen cleanly if this backend cannot reset in place.
                    if let Some(ref spec) = self.spec
                        && let Some(new_hw) = try_open_hardware(spec)
                    {
                        self.active = ActiveDecoder::Hardware(new_hw);
                    } else {
                        let mut sw = TrackDecoder::with_threads(&self.params, self.threads)?;
                        sw.set_draft(self.draft);
                        self.active = ActiveDecoder::Software(sw);
                    }
                }
                Ok(())
            }
            ActiveDecoder::Software(_) => {
                let mut sw = TrackDecoder::with_threads(&self.params, self.threads)?;
                sw.set_draft(self.draft);
                if let Some(limit) = self.mjpeg_limit
                    && self.params.codec == CodecId::Mjpeg
                {
                    sw.limit_mjpeg_allocation(limit)?;
                }
                self.active = ActiveDecoder::Software(sw);
                Ok(())
            }
        }
    }

    pub fn flush(&mut self) -> Result<Vec<VideoFrame>, VideoError> {
        match &mut self.active {
            ActiveDecoder::Software(sw) => {
                let frames = sw.flush()?;
                self.record_emitted(&frames);
                Ok(frames)
            }
            ActiveDecoder::Hardware(hw) => match hw.flush() {
                Ok(frames) => {
                    self.record_emitted(&frames);
                    Ok(frames)
                }
                Err(_hw_err) => self.fallback_to_software(true),
            },
        }
    }

    fn record_emitted(&mut self, frames: &[VideoFrame]) {
        for frame in frames {
            if let Some(pts) = frame.pts {
                self.last_emitted_pts =
                    Some(self.last_emitted_pts.map_or(pts, |prev| prev.max(pts)));
            }
        }
    }

    fn fallback_to_software(
        &mut self,
        flush_after_replay: bool,
    ) -> Result<Vec<VideoFrame>, VideoError> {
        let mut sw = TrackDecoder::with_threads(&self.params, self.threads)?;
        sw.set_draft(self.draft);
        if let Some(limit) = self.mjpeg_limit
            && self.params.codec == CodecId::Mjpeg
        {
            sw.limit_mjpeg_allocation(limit)?;
        }

        let mut recovered = Vec::new();
        for pkt in &self.gop_history {
            let frames = sw.decode(&pkt.bytes, pkt.pts)?;
            recovered.extend(frames);
        }
        if flush_after_replay {
            recovered.extend(sw.flush()?);
        }

        let cutoff = self.last_emitted_pts;
        recovered.retain(|frame| match (frame.pts, cutoff) {
            (Some(pts), Some(last)) => pts > last,
            _ => true,
        });
        self.record_emitted(&recovered);
        self.gop_history.clear();
        self.gop_bytes = 0;
        self.active = ActiveDecoder::Software(sw);
        Ok(recovered)
    }
}

fn try_open_hardware(spec: &StreamSpec) -> Option<Box<dyn HwDecoder>> {
    // Allow explicit opt-out for testing/diagnostics without recompiling.
    if std::env::var_os("ASSETCRAFT_DISABLE_HWVIDEO").is_some() {
        return None;
    }

    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("ASSETCRAFT_DISABLE_NVDEC").is_none()
            && let Ok(dec) = linux_nvdec::NvdecDecoder::new(spec)
        {
            return Some(Box::new(dec));
        }
        if let Ok(dec) = linux_vaapi::VaapiDecoder::new(spec) {
            return Some(Box::new(dec));
        }
        if let Ok(dec) = linux_v4l2::V4l2Decoder::new(spec) {
            return Some(Box::new(dec));
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(dec) = macos_videotoolbox::VideoToolboxDecoder::new(spec) {
            return Some(Box::new(dec));
        }
    }

    #[cfg(windows)]
    {
        if let Ok(dec) = windows_mf::MediaFoundationDecoder::new(spec) {
            return Some(Box::new(dec));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::biplanar::{BiplanarSurface, CropRect, nv12_to_video_frame, p010_to_video_frame};
    use craft::video::frame::{ColorFamily, ColorTags, Samples};

    #[test]
    fn nv12_converts_with_crop_and_stride() {
        // 4x4 coded frame with stride 6, cropped to 2x2 at (0, 0).
        let mut y = vec![0u8; 6 * 4];
        y[0] = 16;
        y[1] = 32;
        y[6] = 48;
        y[7] = 64;
        let mut uv = vec![128u8; 6 * 2];
        uv[0] = 90;
        uv[1] = 180;

        let frame = nv12_to_video_frame(&BiplanarSurface {
            y_plane: &y,
            y_stride: 6,
            uv_plane: &uv,
            uv_stride: 6,
            coded_width: 4,
            coded_height: 4,
            crop: CropRect {
                left: 0,
                top: 0,
                width: 2,
                height: 2,
            },
            color: ColorTags::UNSPECIFIED,
            pts: 42_000,
        })
        .expect("nv12 conversion should succeed");

        assert_eq!(frame.width(), 2);
        assert_eq!(frame.height(), 2);
        assert_eq!(frame.family(), ColorFamily::YCbCr);
        assert_eq!(frame.pts, Some(42_000));
        assert_eq!(
            frame.planes()[0].samples(),
            &Samples::U8(vec![16, 32, 48, 64])
        );
        assert_eq!(frame.planes()[1].samples(), &Samples::U8(vec![90]));
        assert_eq!(frame.planes()[2].samples(), &Samples::U8(vec![180]));
    }

    #[test]
    fn p010_shifts_msb_samples_to_10bit() {
        let mut y = Vec::new();
        for val in [100u16, 200, 300, 400] {
            y.extend_from_slice(&(val << 6).to_le_bytes());
        }
        let mut uv = Vec::new();
        uv.extend_from_slice(&(512u16 << 6).to_le_bytes());
        uv.extend_from_slice(&(768u16 << 6).to_le_bytes());

        let frame = p010_to_video_frame(&BiplanarSurface {
            y_plane: &y,
            y_stride: 4,
            uv_plane: &uv,
            uv_stride: 4,
            coded_width: 2,
            coded_height: 2,
            crop: CropRect::full(2, 2),
            color: ColorTags::UNSPECIFIED,
            pts: 99,
        })
        .expect("p010 conversion should succeed");

        assert_eq!(frame.bit_depth(), 10);
        assert_eq!(
            frame.planes()[0].samples(),
            &Samples::U16(vec![100, 200, 300, 400])
        );
        assert_eq!(frame.planes()[1].samples(), &Samples::U16(vec![512]));
        assert_eq!(frame.planes()[2].samples(), &Samples::U16(vec![768]));
    }

    struct FailingHwDecoder {
        fail_on_call: usize,
        calls: usize,
    }

    impl HwDecoder for FailingHwDecoder {
        fn backend(&self) -> HardwareBackend {
            HardwareBackend::Nvdec
        }

        fn decode(&mut self, _packet: &[u8], _pts: i64) -> Result<Vec<VideoFrame>, String> {
            self.calls += 1;
            if self.calls >= self.fail_on_call {
                return Err("simulated GPU reset".into());
            }
            Ok(Vec::new())
        }

        fn flush(&mut self) -> Result<Vec<VideoFrame>, String> {
            Err("simulated GPU flush error".into())
        }
    }

    #[test]
    fn mid_stream_hw_error_falls_back_to_software() {
        let params = CodecParams::new(CodecId::Vp9).with_size(16, 16);
        let mut dec = HybridVideoDecoder::with_hw_for_test(
            &params,
            Box::new(FailingHwDecoder {
                fail_on_call: 1,
                calls: 0,
            }),
        );
        assert_eq!(
            dec.backend(),
            DecoderBackend::Hardware(HardwareBackend::Nvdec)
        );
        // Flushing triggers the simulated HW error, which switches to Software TrackDecoder.
        let _ = dec.flush();
        assert_eq!(dec.backend(), DecoderBackend::Software);
    }

    #[test]
    fn probe_capabilities_never_panics() {
        let _caps = probe_capabilities();
    }

    #[test]
    fn u16_slice_as_ne_bytes_matches_native_endian() {
        let samples = [0x0102u16, 0x0304u16];
        let bytes = crate::biplanar::u16_slice_as_ne_bytes(&samples);
        assert_eq!(bytes.len(), 4);
        assert_eq!(&bytes[0..2], &0x0102u16.to_ne_bytes());
        assert_eq!(&bytes[2..4], &0x0304u16.to_ne_bytes());
    }
}
