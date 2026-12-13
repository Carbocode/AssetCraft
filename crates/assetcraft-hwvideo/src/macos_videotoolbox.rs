//! macOS VideoToolbox hardware decoder (`objc2-video-toolbox`).
//!
//! Creates a `VTDecompressionSession` with `RequireHardwareAcceleratedVideoDecoder = true` so
//! streams that the Mac's hardware media engine cannot decode are declined up front, letting
//! `HybridVideoDecoder` fall back cleanly to Craft's CPU decoder.

use crate::PlaybackFrame;

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};
use std::sync::{Mutex, PoisonError};

use craft::video::frame::ColorTags;
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime, CMTimeFlags,
    CMVideoFormatDescriptionCreate, CMVideoFormatDescriptionCreateFromH264ParameterSets,
    CMVideoFormatDescriptionCreateFromHEVCParameterSets, kCMBlockBufferAssureMemoryNowFlag,
};
use objc2_core_video::{
    CVImageBuffer, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane,
    CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType, CVPixelBufferGetPlaneCount,
    CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVPixelBufferPixelFormatTypeKey,
};
use objc2_video_toolbox::{
    VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionOutputCallbackRecord,
    VTDecompressionSession, VTIsHardwareDecodeSupported,
    kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder,
};

use crate::biplanar::{BiplanarSurface, CropRect, PlaybackSurface};
use crate::bitstream::{HwCodec, StreamSpec};
use crate::gpu_surface::{NativeSurfaceFormat, NativeSurfaceHandle};
use crate::{HardwareBackend, HwDecoder};

const CODEC_H264: u32 = u32::from_be_bytes(*b"avc1");
const CODEC_HEVC: u32 = u32::from_be_bytes(*b"hvc1");
const CODEC_VP9: u32 = u32::from_be_bytes(*b"vp09");
const CODEC_AV1: u32 = u32::from_be_bytes(*b"av01");

const NV12_VIDEO: u32 = u32::from_be_bytes(*b"420v");
const NV12_FULL: u32 = u32::from_be_bytes(*b"420f");
const P010_VIDEO: u32 = u32::from_be_bytes(*b"x420");
const P010_FULL: u32 = u32::from_be_bytes(*b"xf20");

fn codec_fourcc(codec: HwCodec) -> u32 {
    match codec {
        HwCodec::H264 => CODEC_H264,
        HwCodec::Hevc => CODEC_HEVC,
        HwCodec::Vp9 => CODEC_VP9,
        HwCodec::Av1 => CODEC_AV1,
    }
}

pub fn supported_codecs() -> Vec<HwCodec> {
    let mut out = Vec::new();
    for codec in [HwCodec::H264, HwCodec::Hevc, HwCodec::Vp9, HwCodec::Av1] {
        // SAFETY: `VTIsHardwareDecodeSupported` is a pure query taking a FourCC codec type.
        if unsafe { VTIsHardwareDecodeSupported(codec_fourcc(codec)) } {
            out.push(codec);
        }
    }
    out
}

enum CallbackItem {
    Frame(PlaybackFrame),
    Error(String),
}

struct SharedState {
    color: ColorTags,
    out: Mutex<Vec<CallbackItem>>,
}

impl SharedState {
    fn push(&self, item: CallbackItem) {
        self.out
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(item);
    }
}

pub struct VideoToolboxDecoder {
    session: CFRetained<VTDecompressionSession>,
    format: CFRetained<CMFormatDescription>,
    shared: Box<SharedState>,
    spec: StreamSpec,
}

// SAFETY: `VTDecompressionSession` and `CMFormatDescription` are thread-safe per Apple docs, and
// `VideoToolboxDecoder` is accessed exclusively through `&mut self`.
unsafe impl Send for VideoToolboxDecoder {}

impl Drop for VideoToolboxDecoder {
    fn drop(&mut self) {
        // SAFETY: Invalidating the session waits for any in-flight callbacks to complete before
        // `self.shared` is dropped.
        unsafe {
            self.session.invalidate();
        }
    }
}

unsafe extern "C-unwind" fn output_callback(
    refcon: *mut c_void,
    frame_refcon: *mut c_void,
    status: i32,
    _info_flags: VTDecodeInfoFlags,
    image_buffer: *mut CVImageBuffer,
    _pts: CMTime,
    _duration: CMTime,
) {
    if refcon.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `refcon` points to the boxed `SharedState` owned by `VideoToolboxDecoder`.
        let shared = unsafe { &*refcon.cast::<SharedState>() };
        if status != 0 {
            shared.push(CallbackItem::Error(format!(
                "VideoToolbox decode callback status {status}"
            )));
            return;
        }
        let Some(buf) = NonNull::new(image_buffer) else {
            return;
        };
        // SAFETY: `buf` is a valid `CVImageBuffer` (`CVPixelBuffer`) for the duration of this callback.
        let result = unsafe {
            readback_pixel_buffer(buf.as_ref(), frame_refcon.addr() as i64, shared.color)
        };
        match result {
            Ok(frame) => shared.push(CallbackItem::Frame(frame)),
            Err(err) => shared.push(CallbackItem::Error(err)),
        }
    }));
}

unsafe fn readback_pixel_buffer(
    buf: &CVImageBuffer,
    pts: i64,
    color: ColorTags,
) -> Result<PlaybackFrame, String> {
    let lock_flags = CVPixelBufferLockFlags::ReadOnly;
    // SAFETY: Locking pixel buffer base address for read-only CPU access.
    let rc = unsafe { CVPixelBufferLockBaseAddress(buf, lock_flags) };
    if rc != 0 {
        return Err(format!("CVPixelBufferLockBaseAddress failed ({rc})"));
    }

    let res = (|| {
        let plane_count = CVPixelBufferGetPlaneCount(buf);
        if plane_count < 2 {
            return Err(format!(
                "unexpected CVPixelBuffer plane count {plane_count}"
            ));
        }
        let width = CVPixelBufferGetWidth(buf) as u32;
        let height = CVPixelBufferGetHeight(buf) as u32;
        let pixel_fmt = CVPixelBufferGetPixelFormatType(buf);
        let y_ptr = CVPixelBufferGetBaseAddressOfPlane(buf, 0) as *const u8;
        let y_stride = CVPixelBufferGetBytesPerRowOfPlane(buf, 0);
        let uv_ptr = CVPixelBufferGetBaseAddressOfPlane(buf, 1) as *const u8;
        let uv_stride = CVPixelBufferGetBytesPerRowOfPlane(buf, 1);
        if y_ptr.is_null() || uv_ptr.is_null() {
            return Err("CVPixelBuffer plane base address was null".into());
        }
        let y_len = y_stride
            .checked_mul(height as usize)
            .ok_or("CVPixelBuffer Y size overflow")?;
        let uv_len = uv_stride
            .checked_mul(height.div_ceil(2) as usize)
            .ok_or("CVPixelBuffer UV size overflow")?;
        // SAFETY: Base addresses are valid for `stride * plane_height` while locked.
        let y_slice = unsafe { std::slice::from_raw_parts(y_ptr, y_len) };
        // SAFETY: Base addresses are valid for `stride * plane_height` while locked.
        let uv_slice = unsafe { std::slice::from_raw_parts(uv_ptr, uv_len) };

        let mut frame_color = color;
        frame_color.full_range = matches!(pixel_fmt, NV12_FULL | P010_FULL);
        let crop = CropRect::full(width, height);

        let surface = BiplanarSurface {
            y_plane: y_slice,
            y_stride,
            uv_plane: uv_slice,
            uv_stride,
            coded_width: width,
            coded_height: height,
            crop,
            color: frame_color,
            pts,
        };
        match pixel_fmt {
            NV12_VIDEO | NV12_FULL => PlaybackSurface::stage(&surface, false),
            P010_VIDEO | P010_FULL => PlaybackSurface::stage(&surface, true),
            other => Err(format!("unsupported CVPixelBuffer format 0x{other:08x}")),
        }
    })();

    // SAFETY: Balances the successful `CVPixelBufferLockBaseAddress` above.
    let _ = unsafe { CVPixelBufferUnlockBaseAddress(buf, lock_flags) };
    res
}

fn create_format_description(spec: &StreamSpec) -> Result<CFRetained<CMFormatDescription>, String> {
    let mut desc_ptr: *const CMFormatDescription = ptr::null();
    match spec.codec {
        HwCodec::H264 => {
            if spec.parameter_sets.is_empty() {
                return Err("H.264 stream missing SPS/PPS parameter sets".into());
            }
            let ptrs: Vec<NonNull<u8>> = spec
                .parameter_sets
                .iter()
                .map(|p| NonNull::new(p.as_ptr().cast_mut()).ok_or("null param set"))
                .collect::<Result<_, _>>()?;
            let sizes: Vec<usize> = spec.parameter_sets.iter().map(Vec::len).collect();
            let nal_len = i32::from(spec.nal_length_size.unwrap_or(4));
            // SAFETY: `ptrs` and `sizes` have matching lengths and valid pointers for the call.
            let rc = unsafe {
                CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    None,
                    ptrs.len(),
                    NonNull::new(ptrs.as_ptr().cast_mut()).ok_or("empty ptrs")?,
                    NonNull::new(sizes.as_ptr().cast_mut()).ok_or("empty sizes")?,
                    nal_len,
                    NonNull::from(&mut desc_ptr),
                )
            };
            if rc != 0 || desc_ptr.is_null() {
                return Err(format!(
                    "CMVideoFormatDescriptionCreateFromH264ParameterSets failed ({rc})"
                ));
            }
        }
        HwCodec::Hevc => {
            if spec.parameter_sets.is_empty() {
                return Err("HEVC stream missing VPS/SPS/PPS parameter sets".into());
            }
            let ptrs: Vec<NonNull<u8>> = spec
                .parameter_sets
                .iter()
                .map(|p| NonNull::new(p.as_ptr().cast_mut()).ok_or("null param set"))
                .collect::<Result<_, _>>()?;
            let sizes: Vec<usize> = spec.parameter_sets.iter().map(Vec::len).collect();
            let nal_len = i32::from(spec.nal_length_size.unwrap_or(4));
            // SAFETY: `ptrs` and `sizes` have matching lengths and valid pointers for the call.
            let rc = unsafe {
                CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    None,
                    ptrs.len(),
                    NonNull::new(ptrs.as_ptr().cast_mut()).ok_or("empty ptrs")?,
                    NonNull::new(sizes.as_ptr().cast_mut()).ok_or("empty sizes")?,
                    nal_len,
                    None,
                    NonNull::from(&mut desc_ptr),
                )
            };
            if rc != 0 || desc_ptr.is_null() {
                return Err(format!(
                    "CMVideoFormatDescriptionCreateFromHEVCParameterSets failed ({rc})"
                ));
            }
        }
        HwCodec::Vp9 | HwCodec::Av1 => {
            if spec.width == 0 || spec.height == 0 {
                return Err("VP9/AV1 stream missing dimensions for VideoToolbox".into());
            }
            // SAFETY: Creating a CMVideoFormatDescription for VP9/AV1 with explicit dimensions.
            let rc = unsafe {
                CMVideoFormatDescriptionCreate(
                    None,
                    codec_fourcc(spec.codec),
                    spec.width as i32,
                    spec.height as i32,
                    None,
                    NonNull::from(&mut desc_ptr),
                )
            };
            if rc != 0 || desc_ptr.is_null() {
                return Err(format!("CMVideoFormatDescriptionCreate failed ({rc})"));
            }
        }
    }

    let nn = NonNull::new(desc_ptr.cast_mut()).ok_or("null CMFormatDescription")?;
    // SAFETY: `desc_ptr` was created by a CoreMedia Create function (caller owns +1 retain).
    Ok(unsafe { CFRetained::from_raw(nn) })
}

impl VideoToolboxDecoder {
    pub fn new(spec: &StreamSpec) -> Result<Self, String> {
        if !matches!(spec.bit_depth, 8 | 10) {
            return Err(format!(
                "VideoToolbox unsupported bit depth {}",
                spec.bit_depth
            ));
        }
        // SAFETY: Pure hardware-support query for the codec FourCC.
        if !unsafe { VTIsHardwareDecodeSupported(codec_fourcc(spec.codec)) } {
            return Err(format!(
                "VideoToolbox hardware decode not supported for {}",
                spec.codec.label()
            ));
        }

        let format = create_format_description(spec)?;
        let shared = Box::new(SharedState {
            color: spec.color,
            out: Mutex::new(Vec::new()),
        });

        let pixel_fmt = if spec.bit_depth > 8 {
            P010_VIDEO
        } else {
            NV12_VIDEO
        };
        let cf_true = CFBoolean::new(true);
        let cf_pix = CFNumber::new_i32(pixel_fmt as i32);

        // SAFETY: Static CoreFoundation key constants provided by VideoToolbox / CoreVideo.
        let (req_key, pix_key) = unsafe {
            (
                kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder,
                kCVPixelBufferPixelFormatTypeKey,
            )
        };
        let decoder_spec =
            CFDictionary::<CFString, CFType>::from_slices(&[req_key], &[cf_true.as_ref()]);
        let dst_attrs =
            CFDictionary::<CFString, CFType>::from_slices(&[pix_key], &[cf_pix.as_ref()]);

        let callback = VTDecompressionOutputCallbackRecord {
            decompressionOutputCallback: Some(output_callback),
            decompressionOutputRefCon: (&*shared as *const SharedState).cast_mut().cast(),
        };

        let mut session_ptr: *mut VTDecompressionSession = ptr::null_mut();
        // SAFETY: All CF dictionaries, format description, and callback record are valid.
        let rc = unsafe {
            VTDecompressionSession::create(
                None,
                &format,
                Some(decoder_spec.as_opaque()),
                Some(dst_attrs.as_opaque()),
                &callback,
                NonNull::from(&mut session_ptr),
            )
        };
        if rc != 0 || session_ptr.is_null() {
            return Err(format!("VTDecompressionSessionCreate failed ({rc})"));
        }
        let nn = NonNull::new(session_ptr).ok_or("null VTDecompressionSession")?;
        // SAFETY: `session_ptr` was created with +1 retain count.
        let session = unsafe { CFRetained::from_raw(nn) };

        Ok(Self {
            session,
            format,
            shared,
            spec: spec.clone(),
        })
    }

    fn drain_outputs(&self) -> Result<Vec<PlaybackFrame>, String> {
        let items = {
            let mut guard = self
                .shared
                .out
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        let mut frames = Vec::with_capacity(items.len());
        for item in items {
            match item {
                CallbackItem::Frame(f) => frames.push(f),
                CallbackItem::Error(e) => return Err(e),
            }
        }
        Ok(frames)
    }
}

unsafe extern "C" {
    fn CVPixelBufferGetIOSurface(pixel_buffer: *const c_void) -> *const c_void;
    fn IOSurfaceGetID(surface: *const c_void) -> u32;
}

/// Extracts the zero-copy macOS `IOSurfaceID` backing a VideoToolbox `CVPixelBuffer`,
/// suitable for Metal `newTextureWithDescriptor:iosurface:plane:` interop.
#[allow(dead_code)]
pub(crate) fn export_cv_pixel_buffer_iosurface(
    pixel_buffer: *const c_void,
    width: u32,
    height: u32,
    is_10bit: bool,
) -> Result<NativeSurfaceHandle, String> {
    if pixel_buffer.is_null() {
        return Err("null CVPixelBuffer".into());
    }
    // SAFETY: `pixel_buffer` is a valid non-null `CVPixelBufferRef` during the VT callback.
    let surface = unsafe { CVPixelBufferGetIOSurface(pixel_buffer) };
    if surface.is_null() {
        return Err("CVPixelBuffer is not backed by an IOSurface".into());
    }
    // SAFETY: `surface` is a valid non-null `IOSurfaceRef` owned by `pixel_buffer`.
    let iosurface_id = unsafe { IOSurfaceGetID(surface) };
    if iosurface_id == 0 {
        return Err("IOSurface has no global IOSurfaceID".into());
    }
    Ok(NativeSurfaceHandle::IoSurface {
        iosurface_id,
        width,
        height,
        format: if is_10bit {
            NativeSurfaceFormat::P010
        } else {
            NativeSurfaceFormat::Nv12
        },
    })
}

impl HwDecoder for VideoToolboxDecoder {
    fn backend(&self) -> HardwareBackend {
        HardwareBackend::VideoToolbox
    }

    fn decode_playback(&mut self, packet: &[u8], pts: i64) -> Result<Vec<PlaybackFrame>, String> {
        if packet.is_empty() {
            return Ok(Vec::new());
        }
        let mut block_ptr: *mut CMBlockBuffer = ptr::null_mut();
        // SAFETY: Allocates an owned `CMBlockBuffer` of `packet.len()` bytes.
        let rc = unsafe {
            CMBlockBuffer::create_with_memory_block(
                None,
                ptr::null_mut(),
                packet.len(),
                None,
                ptr::null(),
                0,
                packet.len(),
                kCMBlockBufferAssureMemoryNowFlag,
                NonNull::from(&mut block_ptr),
            )
        };
        if rc != 0 || block_ptr.is_null() {
            return Err(format!("CMBlockBufferCreateWithMemoryBlock failed ({rc})"));
        }
        let block_nn = NonNull::new(block_ptr).ok_or("null CMBlockBuffer")?;
        // SAFETY: `block_ptr` has +1 retain from Create.
        let block = unsafe { CFRetained::from_raw(block_nn) };

        // SAFETY: Copies `packet` into the freshly allocated `CMBlockBuffer`.
        let rc = unsafe {
            CMBlockBuffer::replace_data_bytes(
                NonNull::new(packet.as_ptr().cast_mut())
                    .ok_or("null packet")?
                    .cast(),
                &block,
                0,
                packet.len(),
            )
        };
        if rc != 0 {
            return Err(format!("CMBlockBufferReplaceDataBytes failed ({rc})"));
        }

        let timing = CMSampleTimingInfo {
            duration: CMTime {
                value: 0,
                timescale: 1_000_000_000,
                flags: CMTimeFlags(0),
                epoch: 0,
            },
            presentationTimeStamp: CMTime {
                value: pts,
                timescale: 1_000_000_000,
                flags: CMTimeFlags::Valid,
                epoch: 0,
            },
            decodeTimeStamp: CMTime {
                value: 0,
                timescale: 1_000_000_000,
                flags: CMTimeFlags(0),
                epoch: 0,
            },
        };
        let sample_size = packet.len();
        let mut sample_ptr: *mut CMSampleBuffer = ptr::null_mut();
        // SAFETY: `block`, `self.format`, `timing`, and `sample_size` are valid for the call.
        let rc = unsafe {
            CMSampleBuffer::create_ready(
                None,
                Some(&block),
                Some(&self.format),
                1,
                1,
                &timing,
                1,
                &sample_size,
                NonNull::from(&mut sample_ptr),
            )
        };
        if rc != 0 || sample_ptr.is_null() {
            return Err(format!("CMSampleBufferCreateReady failed ({rc})"));
        }
        let sample_nn = NonNull::new(sample_ptr).ok_or("null CMSampleBuffer")?;
        // SAFETY: `sample_ptr` has +1 retain from Create.
        let sample = unsafe { CFRetained::from_raw(sample_nn) };

        let mut info_flags = VTDecodeInfoFlags(0);
        // SAFETY: Synchronous decode frame call on valid `self.session` and `sample`.
        let rc = unsafe {
            self.session.decode_frame(
                &sample,
                VTDecodeFrameFlags(0),
                // Opaque 64-bit token, never dereferenced. Preserve the original PTS even if CoreMedia rescales it.
                ptr::without_provenance_mut(pts as usize),
                &mut info_flags,
            )
        };
        if rc != 0 {
            return Err(format!(
                "VTDecompressionSessionDecodeFrame ({}) failed ({rc})",
                self.spec.codec.label()
            ));
        }
        self.drain_outputs()
    }

    fn flush_playback(&mut self) -> Result<Vec<PlaybackFrame>, crate::VideoError> {
        // SAFETY: The session and its callback state remain alive until both drain calls finish.
        let rc = unsafe { self.session.finish_delayed_frames() };
        if rc != 0 {
            return Err(crate::VideoError::Malformed(format!(
                "VideoToolbox finish delayed frames failed ({rc})"
            )));
        }
        // SAFETY: Waits for all pending asynchronous frames to be emitted via callback.
        let rc = unsafe { self.session.wait_for_asynchronous_frames() };
        if rc != 0 {
            return Err(crate::VideoError::Malformed(format!(
                "VTDecompressionSessionWaitForAsynchronousFrames failed ({rc})"
            )));
        }
        self.drain_outputs().map_err(crate::VideoError::Malformed)
    }
}
