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

#[cfg(all(target_os = "linux", feature = "wgpu-interop"))]
#[allow(unsafe_code)]
pub mod cuda_vk_interop;
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod linux_nvdec;
#[cfg(all(target_os = "linux", feature = "wgpu-interop"))]
pub use cuda_vk_interop::{GpuBiplanarFrame, VulkanCudaInterop};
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

/// Opaque per-packet tokens survive reordering, negative PTS and timebase rounding.
#[cfg(any(target_os = "linux", windows))]
#[derive(Default)]
struct Timestamps {
    next: i64,
    pending: std::collections::VecDeque<(i64, i64)>,
}
#[cfg(any(target_os = "linux", windows))]
impl Timestamps {
    fn insert(&mut self, pts: i64) -> i64 {
        self.next = self.next.wrapping_add(1);
        if self.pending.len() >= 1024 {
            self.pending.pop_front();
        }
        self.pending.push_back((self.next, pts));
        self.next
    }
    fn take(&mut self, key: i64) -> Option<i64> {
        let idx = self.pending.iter().position(|&(k, _)| k == key)?;
        self.pending.remove(idx).map(|(_, pts)| pts)
    }
}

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

/// Playback can retain interleaved chroma until the renderer chooses its path.
pub enum PlaybackFrame {
    Planar(VideoFrame),
    Biplanar(biplanar::PlaybackSurface),
    #[cfg(all(target_os = "linux", feature = "wgpu-interop"))]
    GpuBuffer(cuda_vk_interop::GpuBiplanarFrame),
}

impl PlaybackFrame {
    pub fn pts(&self) -> Option<i64> {
        match self {
            Self::Planar(frame) => frame.pts,
            Self::Biplanar(frame) => Some(frame.pts),
            #[cfg(all(target_os = "linux", feature = "wgpu-interop"))]
            Self::GpuBuffer(frame) => Some(frame.pts),
        }
    }

    pub fn into_planar(self) -> Result<VideoFrame, VideoError> {
        match self {
            Self::Planar(frame) => Ok(frame),
            Self::Biplanar(frame) => frame.to_planar().map_err(VideoError::Malformed),
            #[cfg(all(target_os = "linux", feature = "wgpu-interop"))]
            Self::GpuBuffer(frame) => frame.to_planar().map_err(VideoError::Malformed),
        }
    }
}

fn planar_frames(frames: Vec<VideoFrame>) -> Vec<PlaybackFrame> {
    frames.into_iter().map(PlaybackFrame::Planar).collect()
}

pub(crate) trait HwDecoder: Send {
    fn decode_playback(&mut self, packet: &[u8], pts: i64) -> Result<Vec<PlaybackFrame>, String>;
    fn flush_playback(&mut self) -> Result<Vec<PlaybackFrame>, VideoError>;
    fn set_draft(&mut self, _draft: bool) {}
    #[cfg(all(target_os = "linux", feature = "wgpu-interop"))]
    fn set_gpu_interop(&mut self, _interop: Option<VulkanCudaInterop>) {}

    fn backend(&self) -> HardwareBackend;
    /// Clears DPB/reorder state for a discontinuity/seek while keeping the GPU session alive.
    /// Returns `Err` if the backend requires a full reopen.
    fn reset(&mut self) -> Result<(), String> {
        let _ = self.flush_playback().map_err(|e| e.to_string())?;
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
    replay_incomplete: bool,
    #[cfg(all(target_os = "linux", feature = "wgpu-interop"))]
    gpu_interop: Option<VulkanCudaInterop>,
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
                replay_incomplete: false,
                #[cfg(all(target_os = "linux", feature = "wgpu-interop"))]
                gpu_interop: None,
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
            replay_incomplete: false,
            #[cfg(all(target_os = "linux", feature = "wgpu-interop"))]
            gpu_interop: None,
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
            replay_incomplete: false,
            #[cfg(all(target_os = "linux", feature = "wgpu-interop"))]
            gpu_interop: None,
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
        match &mut self.active {
            ActiveDecoder::Software(sw) => sw.set_draft(draft),
            ActiveDecoder::Hardware(hw) => hw.set_draft(draft),
        }
    }

    /// Enables zero-copy CUDA ↔ Vulkan VRAM playback frames on compatible Linux NVIDIA devices.
    #[cfg(all(target_os = "linux", feature = "wgpu-interop"))]
    pub fn set_gpu_interop(&mut self, interop: Option<VulkanCudaInterop>) {
        self.gpu_interop = interop.clone();
        if let ActiveDecoder::Hardware(hw) = &mut self.active {
            hw.set_gpu_interop(interop);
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
        self.decode_playback(packet, pts)?
            .into_iter()
            .map(PlaybackFrame::into_planar)
            .collect()
    }

    pub fn decode_playback(
        &mut self,
        packet: &[u8],
        pts: i64,
    ) -> Result<Vec<PlaybackFrame>, VideoError> {
        match &mut self.active {
            ActiveDecoder::Software(sw) => {
                if self.replay_incomplete {
                    if !self.spec.as_ref().is_some_and(|s| s.is_keyframe(packet)) {
                        return Ok(Vec::new());
                    }
                    self.replay_incomplete = false;
                }
                let frames = sw.decode(packet, pts)?;
                self.record_emitted(&frames);
                Ok(planar_frames(frames))
            }
            ActiveDecoder::Hardware(hw) => {
                let is_key = self
                    .spec
                    .as_ref()
                    .is_some_and(|spec| spec.is_keyframe(packet));
                if is_key {
                    self.gop_history.clear();
                    self.gop_bytes = 0;
                    self.replay_incomplete = false;
                }
                if !self.replay_incomplete
                    && self.gop_history.len() < MAX_REPLAY_PACKETS
                    && self.gop_bytes.saturating_add(packet.len()) <= MAX_REPLAY_BYTES
                {
                    self.gop_bytes = self.gop_bytes.saturating_add(packet.len());
                    self.gop_history.push(BufferedPacket {
                        bytes: packet.to_vec(),
                        pts,
                    });
                } else {
                    self.replay_incomplete = true;
                    self.gop_history.clear();
                    self.gop_bytes = 0;
                }
                match hw.decode_playback(packet, pts) {
                    Ok(frames) => {
                        if let Some(pts) = frames.iter().filter_map(PlaybackFrame::pts).max() {
                            self.last_emitted_pts =
                                Some(self.last_emitted_pts.map_or(pts, |last| last.max(pts)));
                        }
                        Ok(frames)
                    }
                    Err(_hw_err) => self.fallback_to_software(false).map(planar_frames),
                }
            }
        }
    }

    /// Resets decoder state for a seek/discontinuity, keeping the hardware GPU session alive
    /// when possible instead of tearing down and recreating contexts/surfaces.
    pub fn reset(&mut self) -> Result<(), VideoError> {
        self.gop_history.clear();
        self.gop_bytes = 0;
        self.replay_incomplete = false;
        self.last_emitted_pts = None;
        match &mut self.active {
            ActiveDecoder::Hardware(hw) => {
                if hw.reset().is_err() {
                    // Reopen cleanly if this backend cannot reset in place.
                    if let Some(ref spec) = self.spec
                        && let Some(mut new_hw) = try_open_hardware(spec)
                    {
                        new_hw.set_draft(self.draft);
                        #[cfg(all(target_os = "linux", feature = "wgpu-interop"))]
                        new_hw.set_gpu_interop(self.gpu_interop.clone());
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
        self.flush_playback()?
            .into_iter()
            .map(PlaybackFrame::into_planar)
            .collect()
    }

    /// Drain delayed pictures without forcing a planar readback.
    pub fn flush_playback(&mut self) -> Result<Vec<PlaybackFrame>, VideoError> {
        let frames = match &mut self.active {
            ActiveDecoder::Software(sw) => planar_frames(sw.flush()?),
            ActiveDecoder::Hardware(hw) => match hw.flush_playback() {
                Ok(frames) => frames,
                Err(_) => return self.fallback_to_software(true).map(planar_frames),
            },
        };
        self.last_emitted_pts = frames
            .iter()
            .filter_map(PlaybackFrame::pts)
            .chain(self.last_emitted_pts)
            .max();
        Ok(frames)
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

        fn decode_playback(
            &mut self,
            _packet: &[u8],
            pts: i64,
        ) -> Result<Vec<PlaybackFrame>, String> {
            self.calls += 1;
            if self.calls >= self.fail_on_call {
                return Err("simulated GPU reset".into());
            }
            Ok(vec![biplanar::PlaybackSurface::stage(
                &BiplanarSurface {
                    y_plane: &[42; 4],
                    y_stride: 2,
                    uv_plane: &[128; 2],
                    uv_stride: 2,
                    coded_width: 2,
                    coded_height: 2,
                    crop: CropRect::full(2, 2),
                    color: ColorTags::UNSPECIFIED,
                    pts,
                },
                false,
            )?])
        }

        fn flush_playback(&mut self) -> Result<Vec<PlaybackFrame>, VideoError> {
            Err(VideoError::Malformed("simulated GPU flush error".into()))
        }
    }

    #[test]
    fn flush_preserves_delayed_biplanar_output() {
        struct Delayed(Option<PlaybackFrame>);
        impl HwDecoder for Delayed {
            fn backend(&self) -> HardwareBackend {
                HardwareBackend::Nvdec
            }
            fn decode_playback(
                &mut self,
                _: &[u8],
                pts: i64,
            ) -> Result<Vec<PlaybackFrame>, String> {
                self.0 = Some(biplanar::PlaybackSurface::stage(
                    &BiplanarSurface {
                        y_plane: &[12; 4],
                        y_stride: 2,
                        uv_plane: &[90, 128],
                        uv_stride: 2,
                        coded_width: 2,
                        coded_height: 2,
                        crop: CropRect::full(2, 2),
                        color: ColorTags::UNSPECIFIED,
                        pts,
                    },
                    false,
                )?);
                Ok(Vec::new())
            }
            fn flush_playback(&mut self) -> Result<Vec<PlaybackFrame>, VideoError> {
                Ok(self.0.take().into_iter().collect())
            }
        }
        let params = CodecParams::new(CodecId::Vp9).with_size(16, 16);
        let mut dec = HybridVideoDecoder::with_hw_for_test(&params, Box::new(Delayed(None)));
        assert!(dec.decode_playback(&[1], -101).unwrap().is_empty());
        let frames = dec.flush_playback().unwrap();
        assert!(matches!(frames.as_slice(), [PlaybackFrame::Biplanar(_)]));
        assert_eq!(frames[0].pts(), Some(-101));
        assert!(dec.flush_playback().unwrap().is_empty());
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
    fn fallback_replays_reference_after_first_hardware_picture() {
        use craft::video::vp9::{EncoderConfig, Vp9Encoder};
        let mut encoder = Vp9Encoder::new(EncoderConfig {
            width: 128,
            height: 128,
            quality: 85,
            keyframe_interval: 10,
            ..Default::default()
        });
        let mut packet =
            |level| encoder.encode_yuv420(&vec![level; 128 * 128], &[128; 4096], &[128; 4096]);
        let key = packet(42);
        let predicted = packet(43);
        let params = CodecParams::new(CodecId::Vp9).with_size(128, 128);
        let mut dec = HybridVideoDecoder::with_hw_for_test(
            &params,
            Box::new(FailingHwDecoder {
                fail_on_call: 2,
                calls: 0,
            }),
        );
        assert!(!dec.spec.as_ref().unwrap().is_keyframe(&predicted));
        assert_eq!(dec.decode_playback(&key, 101).unwrap()[0].pts(), Some(101));
        let mut frames = dec.decode_playback(&predicted, 203).unwrap();
        frames.extend(dec.flush_playback().unwrap());
        assert_eq!(dec.backend(), DecoderBackend::Software);
        assert_eq!(
            frames.iter().map(PlaybackFrame::pts).collect::<Vec<_>>(),
            [Some(203)]
        );
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn timestamps_survive_reordering_and_rounding_collisions() {
        let mut ts = Timestamps::default();
        let a = ts.insert(-101);
        let b = ts.insert(-102);
        assert_eq!(ts.take(b), Some(-102));
        assert_eq!(ts.take(a), Some(-101));
        assert_eq!(ts.take(a), None);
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
