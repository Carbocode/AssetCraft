//! Linux NVDEC hardware decoder (`libcuda.so.1` + `libnvcuvid.so.1` loaded dynamically at runtime).
//!
//! Supports H.264, HEVC, VP9, and AV1 (8-bit NV12 and 10-bit P010/P016, 4:2:0 progressive).
//! Requires no CUDA or Video Codec SDK headers at compile time; if the NVIDIA driver libraries
//! are absent or the GPU does not support the stream, initialization returns `Err` so the caller
//! falls back cleanly to VA-API or Craft CPU decoding.

#![allow(
    non_snake_case,
    non_camel_case_types,
    non_upper_case_globals,
    dead_code
)]

use crate::{PlaybackFrame, biplanar::PlaybackSurface};
use std::ffi::{c_int, c_uint, c_ulong, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::{Arc, OnceLock};

use craft::video::frame::ColorTags;
use libloading::Library;

use crate::HardwareBackend;
use crate::HwDecoder;
use crate::biplanar::{BiplanarSurface, CropRect};
use crate::bitstream::{HwCodec, StreamSpec};

const CUDA_SUCCESS: c_int = 0;

const cudaVideoCodec_H264: c_int = 4;
const cudaVideoCodec_HEVC: c_int = 8;
const cudaVideoCodec_VP9: c_int = 10;
const cudaVideoCodec_AV1: c_int = 11;

const cudaVideoChromaFormat_420: c_int = 1;
const cudaVideoSurfaceFormat_NV12: c_int = 0;
const cudaVideoSurfaceFormat_P016: c_int = 1;
const cudaVideoDeinterlaceMode_Weave: c_int = 0;
const cudaVideoCreate_PreferCUVID: c_ulong = 4;

const CUVID_PKT_ENDOFSTREAM: c_ulong = 1;
const CUVID_PKT_TIMESTAMP: c_ulong = 2;
const CUVID_PKT_ENDOFPICTURE: c_ulong = 8;

const CU_MEMORYTYPE_HOST: c_int = 1;
const CU_MEMORYTYPE_DEVICE: c_int = 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct FrameRate {
    numerator: u32,
    denominator: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ShortRect {
    left: i16,
    top: i16,
    right: i16,
    bottom: i16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AspectRatio {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VideoSignal {
    flags: u8,
    color_primaries: u8,
    transfer_characteristics: u8,
    matrix_coefficients: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CuVideoFormat {
    codec: c_int,
    frame_rate: FrameRate,
    progressive_sequence: u8,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
    min_num_decode_surfaces: u8,
    coded_width: u32,
    coded_height: u32,
    display_area: Rect,
    chroma_format: c_int,
    bitrate: u32,
    display_aspect_ratio: AspectRatio,
    video_signal_description: VideoSignal,
    seqhdr_data_length: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CuvidDecodeCaps {
    eCodecType: c_int,
    eChromaFormat: c_int,
    nBitDepthMinus8: u32,
    reserved1: [u32; 3],
    bIsSupported: u8,
    nNumNVDECs: u8,
    nOutputFormatMask: u16,
    nMaxWidth: u32,
    nMaxHeight: u32,
    nMaxMBCount: u32,
    nMinWidth: u16,
    nMinHeight: u16,
    bIsHistogramSupported: u8,
    nCounterBitDepth: u8,
    nMaxHistogramBins: u16,
    bIsDecodeStatsSupported: u8,
    reserved4: [u8; 3],
    reserved3: [u32; 9],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CuvidDecodeCreateInfo {
    ulWidth: c_ulong,
    ulHeight: c_ulong,
    ulNumDecodeSurfaces: c_ulong,
    CodecType: c_int,
    ChromaFormat: c_int,
    ulCreationFlags: c_ulong,
    bitDepthMinus8: c_ulong,
    ulIntraDecodeOnly: c_ulong,
    ulMaxWidth: c_ulong,
    ulMaxHeight: c_ulong,
    Reserved1: c_ulong,
    display_area: ShortRect,
    OutputFormat: c_int,
    DeinterlaceMode: c_int,
    ulTargetWidth: c_ulong,
    ulTargetHeight: c_ulong,
    ulNumOutputSurfaces: c_ulong,
    vidLock: *mut c_void,
    target_rect: ShortRect,
    enableHistogram: c_ulong,
    enableDecodeFeatures: c_ulong,
    Reserved2: [c_ulong; 3],
}

#[repr(C)]
struct CuvidPicParams {
    PicWidthInMbs: c_int,
    FrameHeightInMbs: c_int,
    CurrPicIdx: c_int,
    field_pic_flag: c_int,
    bottom_field_flag: c_int,
    second_field: c_int,
    nBitstreamDataLen: c_uint,
    pBitstreamData: *const u8,
    nNumSlices: c_uint,
    pSliceDataOffsets: *const c_uint,
}

type SequenceCallback = unsafe extern "C" fn(*mut c_void, *mut CuVideoFormat) -> c_int;
type DecodeCallback = unsafe extern "C" fn(*mut c_void, *mut CuvidPicParams) -> c_int;
type DisplayCallback = unsafe extern "C" fn(*mut c_void, *mut CuvidParserDispInfo) -> c_int;

#[repr(C)]
#[derive(Clone, Copy)]
struct CuvidParserParams {
    CodecType: c_int,
    ulMaxNumDecodeSurfaces: u32,
    ulClockRate: u32,
    ulErrorThreshold: u32,
    ulMaxDisplayDelay: u32,
    flags: u32,
    uReserved1: [u32; 4],
    pUserData: *mut c_void,
    pfnSequenceCallback: Option<SequenceCallback>,
    pfnDecodePicture: Option<DecodeCallback>,
    pfnDisplayPicture: Option<DisplayCallback>,
    pfnGetOperatingPoint: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
    pfnGetSEIMsg: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
    pvReserved2: [*mut c_void; 5],
    pExtVideoInfo: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CuvidSourceDataPacket {
    flags: c_ulong,
    payload_size: c_ulong,
    payload: *const u8,
    timestamp: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CuvidParserDispInfo {
    picture_index: c_int,
    progressive_frame: c_int,
    top_field_first: c_int,
    repeat_first_field: c_int,
    timestamp: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CuvidProcParams {
    progressive_frame: c_int,
    second_field: c_int,
    top_field_first: c_int,
    unpaired_field: c_int,
    reserved_flags: u32,
    reserved_zero: u32,
    raw_input_dptr: u64,
    raw_input_pitch: u32,
    raw_input_format: u32,
    raw_output_dptr: u64,
    raw_output_pitch: u32,
    Reserved1: u32,
    output_stream: *mut c_void,
    Reserved: [u32; 46],
    histogram_dptr: *mut u64,
    pCuvidProcExt: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CUDA_MEMCPY2D {
    srcXInBytes: usize,
    srcY: usize,
    srcMemoryType: c_int,
    srcHost: *const c_void,
    srcDevice: u64,
    srcArray: *mut c_void,
    srcPitch: usize,
    dstXInBytes: usize,
    dstY: usize,
    dstMemoryType: c_int,
    dstHost: *mut c_void,
    dstDevice: u64,
    dstArray: *mut c_void,
    dstPitch: usize,
    WidthInBytes: usize,
    Height: usize,
}

type CuInit = unsafe extern "C" fn(c_uint) -> c_int;
type CuDeviceGetCount = unsafe extern "C" fn(*mut c_int) -> c_int;
type CuDeviceGet = unsafe extern "C" fn(*mut c_int, c_int) -> c_int;
type CuDevicePrimaryCtxRetain = unsafe extern "C" fn(*mut *mut c_void, c_int) -> c_int;
type CuCtxPushCurrent = unsafe extern "C" fn(*mut c_void) -> c_int;
type CuCtxPopCurrent = unsafe extern "C" fn(*mut *mut c_void) -> c_int;
type CuMemcpy2D = unsafe extern "C" fn(*const CUDA_MEMCPY2D) -> c_int;
type CuMemAllocHost = unsafe extern "C" fn(*mut *mut c_void, usize) -> c_int;
type CuMemFreeHost = unsafe extern "C" fn(*mut c_void) -> c_int;

type GetDecoderCaps = unsafe extern "C" fn(*mut CuvidDecodeCaps) -> c_int;
type CreateDecoder = unsafe extern "C" fn(*mut *mut c_void, *mut CuvidDecodeCreateInfo) -> c_int;
type DestroyDecoder = unsafe extern "C" fn(*mut c_void) -> c_int;
type DecodePicture = unsafe extern "C" fn(*mut c_void, *mut CuvidPicParams) -> c_int;
type MapVideoFrame =
    unsafe extern "C" fn(*mut c_void, c_int, *mut u64, *mut u32, *mut CuvidProcParams) -> c_int;
type UnmapVideoFrame = unsafe extern "C" fn(*mut c_void, u64) -> c_int;
type CreateVideoParser = unsafe extern "C" fn(*mut *mut c_void, *mut CuvidParserParams) -> c_int;
type ParseVideoData = unsafe extern "C" fn(*mut c_void, *mut CuvidSourceDataPacket) -> c_int;
type DestroyVideoParser = unsafe extern "C" fn(*mut c_void) -> c_int;

pub(crate) struct NvdecApi {
    _cuda: Library,
    _cuvid: Library,
    ctx: *mut c_void,
    cu_ctx_push: CuCtxPushCurrent,
    cu_ctx_pop: CuCtxPopCurrent,
    cu_memcpy_2d: CuMemcpy2D,
    cu_mem_alloc_host: Option<CuMemAllocHost>,
    cu_mem_free_host: Option<CuMemFreeHost>,
    get_caps: GetDecoderCaps,
    create_decoder: CreateDecoder,
    destroy_decoder: DestroyDecoder,
    decode_picture: DecodePicture,
    map_frame: MapVideoFrame,
    unmap_frame: UnmapVideoFrame,
    create_parser: CreateVideoParser,
    parse_data: ParseVideoData,
    destroy_parser: DestroyVideoParser,
}

// SAFETY: CUDA primary contexts and `libnvcuvid` entry points are process-wide thread-safe when
// each thread pushes/pops the context around CUDA/CUVID calls.
unsafe impl Send for NvdecApi {}
// SAFETY: Same as above; all fields are immutable after initialization.
unsafe impl Sync for NvdecApi {}

pub(crate) struct CtxGuard<'a> {
    api: &'a NvdecApi,
}

impl<'a> CtxGuard<'a> {
    pub(crate) fn push(api: &'a NvdecApi) -> Result<Self, String> {
        // SAFETY: `api.ctx` is a valid retained primary CUDA context.
        let rc = unsafe { (api.cu_ctx_push)(api.ctx) };
        if rc != CUDA_SUCCESS {
            return Err(format!("cuCtxPushCurrent_v2 failed ({rc})"));
        }
        Ok(Self { api })
    }
}

impl Drop for CtxGuard<'_> {
    fn drop(&mut self) {
        let mut popped: *mut c_void = ptr::null_mut();
        // SAFETY: Balances the `cuCtxPushCurrent_v2` call made in `CtxGuard::push`.
        let _ = unsafe { (self.api.cu_ctx_pop)(&mut popped) };
    }
}

static NVDEC_API: OnceLock<Result<NvdecApi, String>> = OnceLock::new();

fn api() -> Result<&'static NvdecApi, String> {
    NVDEC_API
        .get_or_init(|| load_api(0))
        .as_ref()
        .map_err(Clone::clone)
}

#[cfg(feature = "wgpu-interop")]
pub(crate) fn matched_api(ordinal: i32, count: i32) -> Option<&'static NvdecApi> {
    if ordinal == 0 {
        return api().ok();
    }
    // As with the default decoder, keep one primary context per GPU alive
    // while any decoder, staging buffer or renderer may reference it.
    static OTHERS: OnceLock<Vec<OnceLock<Result<NvdecApi, String>>>> = OnceLock::new();
    OTHERS
        .get_or_init(|| (0..count).map(|_| OnceLock::new()).collect())
        .get(ordinal as usize)?
        .get_or_init(|| load_api(ordinal))
        .as_ref()
        .ok()
}

fn load_api(ordinal: c_int) -> Result<NvdecApi, String> {
    // SAFETY: Dynamically loading standard NVIDIA driver libraries on Linux.
    let cuda = unsafe { Library::new("libcuda.so.1") }
        .map_err(|e| format!("libcuda.so.1 unavailable: {e}"))?;
    // SAFETY: Dynamically loading NVIDIA Video Codec library on Linux.
    let cuvid = unsafe { Library::new("libnvcuvid.so.1") }
        .map_err(|e| format!("libnvcuvid.so.1 unavailable: {e}"))?;

    // SAFETY: Symbols match CUDA Driver API and NVDEC C ABI signatures.
    unsafe {
        let cu_init: CuInit = *cuda.get::<CuInit>(b"cuInit\0").map_err(|e| e.to_string())?;
        let cu_dev_count: CuDeviceGetCount = *cuda
            .get::<CuDeviceGetCount>(b"cuDeviceGetCount\0")
            .map_err(|e| e.to_string())?;
        let cu_dev_get: CuDeviceGet = *cuda
            .get::<CuDeviceGet>(b"cuDeviceGet\0")
            .map_err(|e| e.to_string())?;
        let cu_primary_retain: CuDevicePrimaryCtxRetain = *cuda
            .get::<CuDevicePrimaryCtxRetain>(b"cuDevicePrimaryCtxRetain\0")
            .map_err(|e| e.to_string())?;
        let cu_ctx_push: CuCtxPushCurrent = *cuda
            .get::<CuCtxPushCurrent>(b"cuCtxPushCurrent_v2\0")
            .map_err(|e| e.to_string())?;
        let cu_ctx_pop: CuCtxPopCurrent = *cuda
            .get::<CuCtxPopCurrent>(b"cuCtxPopCurrent_v2\0")
            .map_err(|e| e.to_string())?;
        let cu_memcpy_2d: CuMemcpy2D = *cuda
            .get::<CuMemcpy2D>(b"cuMemcpy2D_v2\0")
            .map_err(|e| e.to_string())?;
        let cu_mem_alloc_host: Option<CuMemAllocHost> = cuda
            .get::<CuMemAllocHost>(b"cuMemAllocHost_v2\0")
            .ok()
            .map(|s| *s);
        let cu_mem_free_host: Option<CuMemFreeHost> = cuda
            .get::<CuMemFreeHost>(b"cuMemFreeHost\0")
            .ok()
            .map(|s| *s);

        let get_caps: GetDecoderCaps = *cuvid
            .get::<GetDecoderCaps>(b"cuvidGetDecoderCaps\0")
            .map_err(|e| e.to_string())?;
        let create_decoder: CreateDecoder = *cuvid
            .get::<CreateDecoder>(b"cuvidCreateDecoder\0")
            .map_err(|e| e.to_string())?;
        let destroy_decoder: DestroyDecoder = *cuvid
            .get::<DestroyDecoder>(b"cuvidDestroyDecoder\0")
            .map_err(|e| e.to_string())?;
        let decode_picture: DecodePicture = *cuvid
            .get::<DecodePicture>(b"cuvidDecodePicture\0")
            .map_err(|e| e.to_string())?;
        let map_frame: MapVideoFrame = *cuvid
            .get::<MapVideoFrame>(b"cuvidMapVideoFrame64\0")
            .map_err(|e| e.to_string())?;
        let unmap_frame: UnmapVideoFrame = *cuvid
            .get::<UnmapVideoFrame>(b"cuvidUnmapVideoFrame64\0")
            .map_err(|e| e.to_string())?;
        let create_parser: CreateVideoParser = *cuvid
            .get::<CreateVideoParser>(b"cuvidCreateVideoParser\0")
            .map_err(|e| e.to_string())?;
        let parse_data: ParseVideoData = *cuvid
            .get::<ParseVideoData>(b"cuvidParseVideoData\0")
            .map_err(|e| e.to_string())?;
        let destroy_parser: DestroyVideoParser = *cuvid
            .get::<DestroyVideoParser>(b"cuvidDestroyVideoParser\0")
            .map_err(|e| e.to_string())?;

        if cu_init(0) != CUDA_SUCCESS {
            return Err("cuInit failed".into());
        }
        let mut count: c_int = 0;
        if cu_dev_count(&mut count) != CUDA_SUCCESS || count <= 0 {
            return Err("no CUDA devices available".into());
        }
        let mut device: c_int = 0;
        if cu_dev_get(&mut device, ordinal) != CUDA_SUCCESS {
            return Err("cuDeviceGet failed".into());
        }
        let mut ctx: *mut c_void = ptr::null_mut();
        if cu_primary_retain(&mut ctx, device) != CUDA_SUCCESS || ctx.is_null() {
            return Err("cuDevicePrimaryCtxRetain failed".into());
        }

        Ok(NvdecApi {
            _cuda: cuda,
            _cuvid: cuvid,
            ctx,
            cu_ctx_push,
            cu_ctx_pop,
            cu_memcpy_2d,
            cu_mem_alloc_host,
            cu_mem_free_host,
            get_caps,
            create_decoder,
            destroy_decoder,
            decode_picture,
            map_frame,
            unmap_frame,
            create_parser,
            parse_data,
            destroy_parser,
        })
    }
}

fn codec_to_cuvid(codec: HwCodec) -> c_int {
    match codec {
        HwCodec::H264 => cudaVideoCodec_H264,
        HwCodec::Hevc => cudaVideoCodec_HEVC,
        HwCodec::Vp9 => cudaVideoCodec_VP9,
        HwCodec::Av1 => cudaVideoCodec_AV1,
    }
}

fn query_caps(api: &NvdecApi, codec: HwCodec, bit_depth: u8) -> Result<CuvidDecodeCaps, String> {
    let _guard = CtxGuard::push(api)?;
    let mut caps: CuvidDecodeCaps =
        // SAFETY: `CuvidDecodeCaps` is a plain C struct where zero-initialization is valid.
        unsafe { std::mem::zeroed() };
    caps.eCodecType = codec_to_cuvid(codec);
    caps.eChromaFormat = cudaVideoChromaFormat_420;
    caps.nBitDepthMinus8 = u32::from(bit_depth.saturating_sub(8));
    // SAFETY: `caps` is valid and the CUDA context is active on this thread.
    let rc = unsafe { (api.get_caps)(&mut caps) };
    if rc != CUDA_SUCCESS {
        return Err(format!("cuvidGetDecoderCaps failed ({rc})"));
    }
    Ok(caps)
}

pub fn supported_codecs() -> Vec<HwCodec> {
    let Ok(api) = api() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for codec in [HwCodec::H264, HwCodec::Hevc, HwCodec::Vp9, HwCodec::Av1] {
        if query_caps(api, codec, 8).is_ok_and(|c| c.bIsSupported != 0) {
            out.push(codec);
        }
    }
    out
}

struct ParserState {
    api: &'static NvdecApi,
    codec: HwCodec,
    decoder: *mut c_void,
    coded_width: u32,
    coded_height: u32,
    crop: CropRect,
    bit_depth: u8,
    surface_height: u32,
    color: ColorTags,
    draft: bool,
    output_width: u32,
    output_height: u32,
    buffers: Vec<Arc<HostBuffer>>,
    #[cfg(feature = "wgpu-interop")]
    gpu_interop: Option<crate::cuda_vk_interop::VulkanCudaInterop>,
    #[cfg(feature = "wgpu-interop")]
    gpu_slots: Vec<Arc<crate::cuda_vk_interop::SharedVramSlot>>,
    #[cfg(feature = "wgpu-interop")]
    gpu_cursor: usize,
    out_frames: Vec<PlaybackFrame>,
    error: Option<String>,
}

struct HostBuffer {
    api: &'static NvdecApi,
    pinned_ptr: *mut u8,
    pinned_len: usize,
    fallback_staging: Vec<u8>,
}

// SAFETY: Host memory is accessible from any CPU thread. Only an exclusive
// borrow can write it, and CUDA copies finish before publishing the Arc.
unsafe impl Send for HostBuffer {}
// SAFETY: Shared access exposes only immutable, initialized bytes.
unsafe impl Sync for HostBuffer {}

impl AsRef<[u8]> for HostBuffer {
    fn as_ref(&self) -> &[u8] {
        if self.pinned_ptr.is_null() {
            return &self.fallback_staging;
        }
        // SAFETY: The allocation is initialized on creation and lives until Drop.
        unsafe { std::slice::from_raw_parts(self.pinned_ptr, self.pinned_len) }
    }
}

impl Drop for HostBuffer {
    fn drop(&mut self) {
        if !self.pinned_ptr.is_null()
            && let Ok(_guard) = CtxGuard::push(self.api)
        {
            self.free_pinned();
        }
    }
}

impl HostBuffer {
    fn free_pinned(&mut self) {
        if !self.pinned_ptr.is_null() {
            if let Some(free_fn) = self.api.cu_mem_free_host {
                // SAFETY: `self.pinned_ptr` was allocated by `cuMemAllocHost_v2` on this CUDA context.
                let _ = unsafe { free_fn(self.pinned_ptr.cast()) };
            }
            self.pinned_ptr = ptr::null_mut();
            self.pinned_len = 0;
        }
    }

    fn ensure_staging_buf(&mut self, needed: usize) -> *mut u8 {
        if let (Some(alloc_fn), Some(_)) = (self.api.cu_mem_alloc_host, self.api.cu_mem_free_host) {
            if self.pinned_len < needed {
                self.free_pinned();
                let mut raw: *mut c_void = ptr::null_mut();
                // SAFETY: CUDA context is active; allocating page-locked host DMA buffer.
                if unsafe { alloc_fn(&mut raw, needed) } == CUDA_SUCCESS
                    && let Some(pinned) = ptr::NonNull::new(raw.cast::<u8>())
                {
                    // SAFETY: The successful allocation holds exactly `needed` writable bytes.
                    unsafe { ptr::write_bytes(pinned.as_ptr(), 0, needed) };
                    self.pinned_ptr = pinned.as_ptr();
                    self.pinned_len = needed;
                }
            }
            if !self.pinned_ptr.is_null() && self.pinned_len >= needed {
                return self.pinned_ptr;
            }
        }
        if self.fallback_staging.len() < needed {
            self.fallback_staging.resize(needed, 0);
        }
        self.fallback_staging.as_mut_ptr()
    }
}

impl ParserState {
    fn destroy_decoder(&mut self) {
        self.buffers.clear();
        if !self.decoder.is_null() {
            // SAFETY: Called while CUDA context is active; `self.decoder` was created by `cuvidCreateDecoder`.
            let _ = unsafe { (self.api.destroy_decoder)(self.decoder) };
            self.decoder = ptr::null_mut();
        }
    }

    fn on_sequence(&mut self, fmt: &CuVideoFormat) -> c_int {
        if fmt.chroma_format != cudaVideoChromaFormat_420 {
            self.error = Some(format!(
                "NVDEC unsupported chroma format {}",
                fmt.chroma_format
            ));
            return 0;
        }
        let bit_depth = 8u8.saturating_add(fmt.bit_depth_luma_minus8);
        if !matches!(bit_depth, 8 | 10) {
            self.error = Some(format!("NVDEC unsupported bit depth {bit_depth}"));
            return 0;
        }
        let coded_w = fmt.coded_width;
        let coded_h = fmt.coded_height;
        if coded_w == 0 || coded_h == 0 {
            self.error = Some("NVDEC reported zero coded dimensions".into());
            return 0;
        }

        let num_surfaces = u32::from(fmt.min_num_decode_surfaces).clamp(4, 24);
        let disp_w = fmt
            .display_area
            .right
            .saturating_sub(fmt.display_area.left)
            .max(0) as u32;
        let disp_h = fmt
            .display_area
            .bottom
            .saturating_sub(fmt.display_area.top)
            .max(0) as u32;
        let crop = CropRect {
            left: fmt.display_area.left.max(0) as u32,
            top: fmt.display_area.top.max(0) as u32,
            width: if disp_w > 0 { disp_w } else { coded_w },
            height: if disp_h > 0 { disp_h } else { coded_h },
        };

        // Scale on the GPU before readback for the desktop draft preview.
        // Leave cropped streams at coded resolution to preserve crop semantics.
        #[cfg(feature = "wgpu-interop")]
        let readback = self.gpu_interop.is_none();
        #[cfg(not(feature = "wgpu-interop"))]
        let readback = true;
        let (out_w, out_h) = if self.draft && readback && crop == CropRect::full(coded_w, coded_h) {
            preview_size(coded_w, coded_h)
        } else {
            (coded_w, coded_h)
        };
        let needs_recreate = self.output_width != out_w
            || self.output_height != out_h
            || self.decoder.is_null()
            || self.coded_width != coded_w
            || self.coded_height != coded_h
            || self.bit_depth != bit_depth;

        if needs_recreate {
            self.destroy_decoder();
            let output_format = if bit_depth > 8 {
                cudaVideoSurfaceFormat_P016
            } else {
                cudaVideoSurfaceFormat_NV12
            };
            // Align surface height to 2 for 4:2:0 chroma plane placement.
            let target_h = out_h.next_multiple_of(2);
            let mut info: CuvidDecodeCreateInfo =
                // SAFETY: Plain C struct where zero-initialization is valid.
                unsafe { std::mem::zeroed() };
            info.ulWidth = c_ulong::from(coded_w);
            info.ulHeight = c_ulong::from(coded_h);
            info.ulNumDecodeSurfaces = c_ulong::from(num_surfaces);
            info.CodecType = codec_to_cuvid(self.codec);
            info.ChromaFormat = cudaVideoChromaFormat_420;
            info.ulCreationFlags = cudaVideoCreate_PreferCUVID;
            info.bitDepthMinus8 = c_ulong::from(fmt.bit_depth_luma_minus8);
            info.ulMaxWidth = c_ulong::from(coded_w);
            info.ulMaxHeight = c_ulong::from(coded_h);
            info.display_area = ShortRect {
                left: 0,
                top: 0,
                right: coded_w.min(i16::MAX as u32) as i16,
                bottom: coded_h.min(i16::MAX as u32) as i16,
            };
            info.OutputFormat = output_format;
            info.DeinterlaceMode = cudaVideoDeinterlaceMode_Weave;
            info.ulTargetWidth = c_ulong::from(out_w);
            info.ulTargetHeight = c_ulong::from(target_h);
            info.ulNumOutputSurfaces = 2;
            info.target_rect = ShortRect {
                right: out_w.min(i16::MAX as u32) as i16,
                bottom: out_h.min(i16::MAX as u32) as i16,
                ..info.display_area
            };

            let mut decoder: *mut c_void = ptr::null_mut();
            // SAFETY: CUDA context is pushed by the caller of `cuvidParseVideoData`; `info` is valid.
            let rc = unsafe { (self.api.create_decoder)(&mut decoder, &mut info) };
            if rc != CUDA_SUCCESS || decoder.is_null() {
                self.error = Some(format!("cuvidCreateDecoder failed ({rc})"));
                return 0;
            }
            self.decoder = decoder;
            self.coded_width = coded_w;
            self.coded_height = coded_h;
            self.surface_height = target_h;
            self.output_width = out_w;
            self.output_height = out_h;
            self.bit_depth = bit_depth;
        }

        self.crop = if (out_w, out_h) == (coded_w, coded_h) {
            crop
        } else {
            CropRect::full(out_w, out_h)
        };
        let sig = fmt.video_signal_description;
        if sig.color_primaries != 0
            || sig.transfer_characteristics != 0
            || sig.matrix_coefficients != 0
        {
            self.color = ColorTags {
                primaries: sig.color_primaries,
                transfer: sig.transfer_characteristics,
                matrix: sig.matrix_coefficients,
                // CUVIDEOFORMAT::video_signal_description bitfield:
                // bits 0..=2 = video_format, bit 3 (0x08) = video_full_range_flag.
                full_range: (sig.flags & 0x08) != 0,
            };
        }
        num_surfaces as c_int
    }

    fn on_decode(&mut self, pic: *mut CuvidPicParams) -> c_int {
        if self.decoder.is_null() {
            self.error = Some("NVDEC decode callback without active decoder".into());
            return 0;
        }
        // SAFETY: `self.decoder` is valid and `pic` is provided by `libnvcuvid`.
        let rc = unsafe { (self.api.decode_picture)(self.decoder, pic) };
        if rc != CUDA_SUCCESS {
            self.error = Some(format!("cuvidDecodePicture failed ({rc})"));
            return 0;
        }
        1
    }

    fn on_display(&mut self, disp: &CuvidParserDispInfo) -> c_int {
        if self.decoder.is_null() {
            return 0;
        }
        let mut proc_params: CuvidProcParams =
            // SAFETY: Plain C struct where zero-initialization is valid.
            unsafe { std::mem::zeroed() };
        proc_params.progressive_frame = disp.progressive_frame;
        proc_params.top_field_first = disp.top_field_first;

        let mut dev_ptr: u64 = 0;
        let mut pitch: u32 = 0;
        // SAFETY: `self.decoder` is valid and CUDA context is active.
        let rc = unsafe {
            (self.api.map_frame)(
                self.decoder,
                disp.picture_index,
                &mut dev_ptr,
                &mut pitch,
                &mut proc_params,
            )
        };
        if rc != CUDA_SUCCESS {
            self.error = Some(format!("cuvidMapVideoFrame64 failed ({rc})"));
            return 0;
        }

        let copy_result = self.readback_frame(dev_ptr, pitch as usize, disp.timestamp);
        // SAFETY: Matches the successful `cuvidMapVideoFrame64` above.
        let _ = unsafe { (self.api.unmap_frame)(self.decoder, dev_ptr) };

        match copy_result {
            Ok(frame) => {
                self.out_frames.push(frame);
                1
            }
            Err(err) => {
                self.error = Some(err);
                0
            }
        }
    }

    fn readback_frame(
        &mut self,
        dev_ptr: u64,
        src_pitch: usize,
        pts: i64,
    ) -> Result<PlaybackFrame, String> {
        let bytes_per_sample = if self.bit_depth > 8 { 2usize } else { 1usize };
        let row_bytes = usize::try_from(self.output_width)
            .ok()
            .and_then(|w| w.checked_next_multiple_of(2))
            .and_then(|w| w.checked_mul(bytes_per_sample))
            .ok_or("NVDEC row byte size overflow")?;
        if row_bytes == 0 || row_bytes > src_pitch {
            return Err("invalid NVDEC source pitch".into());
        }
        let y_h = usize::try_from(self.output_height).map_err(|_| "NVDEC height overflow")?;
        let uv_h = usize::try_from(self.output_height.div_ceil(2))
            .map_err(|_| "NVDEC chroma height overflow")?;
        let surf_h = usize::try_from(self.surface_height).map_err(|_| "NVDEC surface overflow")?;

        let y_len = row_bytes
            .checked_mul(y_h)
            .ok_or("NVDEC Y buffer overflow")?;
        let uv_len = row_bytes
            .checked_mul(uv_h)
            .ok_or("NVDEC UV buffer overflow")?;
        let total_len = y_len
            .checked_add(uv_len)
            .ok_or("NVDEC staging buffer overflow")?;

        #[cfg(feature = "wgpu-interop")]
        if self.gpu_interop.is_some()
            && self.crop == CropRect::full(self.output_width, self.output_height)
            && self.output_width.is_multiple_of(2)
        {
            match self.copy_to_gpu_slot(dev_ptr, src_pitch, row_bytes, y_h, uv_h, surf_h, pts) {
                Ok(Some(frame)) => return Ok(frame),
                Ok(None) => {} // Read back just this picture while all slots are busy.
                Err(_) => {
                    // Disable zero-copy interop on allocation/import failure and fall back cleanly.
                    self.gpu_interop = None;
                    self.gpu_slots.clear();
                }
            }
        }

        // Keep at most eight reusable slots. Transient overflow pictures
        // (e.g. delayed output during a seek) must not grow the pool forever.
        self.buffers.truncate(8);
        let index = self
            .buffers
            .iter()
            .position(|buf| Arc::strong_count(buf) == 1)
            .unwrap_or_else(|| {
                self.buffers.push(Arc::new(HostBuffer {
                    api: self.api,
                    pinned_ptr: ptr::null_mut(),
                    pinned_len: 0,
                    fallback_staging: Vec::new(),
                }));
                self.buffers.len() - 1
            });
        let buffer = &mut self.buffers[index];
        let staging_ptr = Arc::get_mut(buffer)
            .ok_or("NVDEC buffer still in use")?
            .ensure_staging_buf(total_len);

        let mut cp_y: CUDA_MEMCPY2D =
            // SAFETY: Plain C struct where zero-initialization is valid.
            unsafe { std::mem::zeroed() };
        cp_y.srcMemoryType = CU_MEMORYTYPE_DEVICE;
        cp_y.srcDevice = dev_ptr;
        cp_y.srcPitch = src_pitch;
        cp_y.dstMemoryType = CU_MEMORYTYPE_HOST;
        cp_y.dstHost = staging_ptr.cast();
        cp_y.dstPitch = row_bytes;
        cp_y.WidthInBytes = row_bytes;
        // A normal even-height surface has the same pitch for both planes.
        // Transfer them in one synchronous DMA instead of paying two fences.
        cp_y.Height = if surf_h == y_h { y_h + uv_h } else { y_h };

        // SAFETY: The mapped rows share src_pitch and the destination has
        // total_len writable bytes, including chroma when there is no gap.
        let rc = unsafe { (self.api.cu_memcpy_2d)(&cp_y) };
        if rc != CUDA_SUCCESS {
            return Err(format!("cuMemcpy2D_v2 (video) failed ({rc})"));
        }
        if surf_h != y_h {
            // Odd heights have a padding row before chroma.
            cp_y.srcY = surf_h;
            cp_y.dstY = y_h;
            cp_y.Height = uv_h;
            // SAFETY: Skip the padded luma row on the mapped surface and
            // write uv_len bytes after the initialized y_len bytes.
            let rc = unsafe { (self.api.cu_memcpy_2d)(&cp_y) };
            if rc != CUDA_SUCCESS {
                return Err(format!("cuMemcpy2D_v2 (chroma) failed ({rc})"));
            }
        }

        if self.crop == CropRect::full(self.output_width, self.output_height)
            && self.output_width.is_multiple_of(2)
        {
            return Ok(PlaybackFrame::Biplanar(PlaybackSurface {
                data: buffer.clone(),
                y_offset: 0,
                uv_offset: y_len,
                y_stride: row_bytes,
                uv_stride: row_bytes,
                crop: self.crop,
                width: self.output_width,
                height: self.output_height,
                color: self.color,
                pts,
                p010: self.bit_depth > 8,
            }));
        }
        let (y_host, uv_host) = buffer.as_ref().as_ref()[..total_len].split_at(y_len);
        let surface = BiplanarSurface {
            y_plane: y_host,
            y_stride: row_bytes,
            uv_plane: uv_host,
            uv_stride: row_bytes,
            coded_width: self.output_width,
            coded_height: self.output_height,
            crop: self.crop,
            color: self.color,
            pts,
        };
        PlaybackSurface::stage(&surface, self.bit_depth > 8)
    }

    #[cfg(feature = "wgpu-interop")]
    #[allow(clippy::too_many_arguments)]
    fn copy_to_gpu_slot(
        &mut self,
        dev_ptr: u64,
        src_pitch: usize,
        row_bytes: usize,
        y_h: usize,
        uv_h: usize,
        surf_h: usize,
        pts: i64,
    ) -> Result<Option<PlaybackFrame>, String> {
        let p010 = self.bit_depth > 8;
        let w = self.output_width;
        let h = self.output_height;
        self.gpu_slots.retain(|slot| slot.matches(w, h, p010));
        let interop = self
            .gpu_interop
            .as_ref()
            .ok_or("Vulkan-CUDA interop unavailable")?;
        let Some(slot) = crate::cuda_vk_interop::acquire_slot(
            &mut self.gpu_slots,
            &mut self.gpu_cursor,
            || interop.allocate_slot(w, h, p010),
        )?
        else {
            return Ok(None);
        };
        let dst_pitch = slot.pitch() as usize;
        let dst_y = slot.cuda_dev_ptr();
        let dst_uv = dst_y
            .checked_add(slot.uv_offset())
            .ok_or("shared VRAM UV pointer overflow")?;

        let mut cp_y: CUDA_MEMCPY2D =
            // SAFETY: Plain C struct where zero-initialization is valid.
            unsafe { std::mem::zeroed() };
        cp_y.srcMemoryType = CU_MEMORYTYPE_DEVICE;
        cp_y.srcDevice = dev_ptr;
        cp_y.srcPitch = src_pitch;
        cp_y.dstMemoryType = CU_MEMORYTYPE_DEVICE;
        cp_y.dstDevice = dst_y;
        cp_y.dstPitch = dst_pitch;
        cp_y.WidthInBytes = row_bytes;
        let contiguous = surf_h == y_h && src_pitch == dst_pitch;
        cp_y.Height = if contiguous {
            y_h.checked_add(uv_h).ok_or("surface height overflow")?
        } else {
            y_h
        };

        // SAFETY: Both `dev_ptr` and `dst_y` are valid device pointers on the active CUDA context.
        let rc = unsafe { (self.api.cu_memcpy_2d)(&cp_y) };
        if rc != CUDA_SUCCESS {
            return Err(format!("cuMemcpy2D_v2 (device->device Y) failed ({rc})"));
        }

        if !contiguous {
            let mut cp_uv: CUDA_MEMCPY2D =
            // SAFETY: Plain C struct where zero-initialization is valid.
            unsafe { std::mem::zeroed() };
            cp_uv.srcMemoryType = CU_MEMORYTYPE_DEVICE;
            cp_uv.srcDevice = dev_ptr;
            cp_uv.srcY = surf_h;
            cp_uv.srcPitch = src_pitch;
            cp_uv.dstMemoryType = CU_MEMORYTYPE_DEVICE;
            cp_uv.dstDevice = dst_uv;
            cp_uv.dstPitch = dst_pitch;
            cp_uv.WidthInBytes = row_bytes;
            cp_uv.Height = uv_h;

            // SAFETY: Chroma starts at row `surf_h` in NVDEC surface and at `dst_uv` in the shared VRAM buffer.
            let rc = unsafe { (self.api.cu_memcpy_2d)(&cp_uv) };
            if rc != CUDA_SUCCESS {
                return Err(format!("cuMemcpy2D_v2 (device->device UV) failed ({rc})"));
            }
        }
        // Flush CUDA writes in VRAM before Vulkan (`wgpu`) reads from the shared buffer.
        slot.sync_cuda()?;

        Ok(Some(PlaybackFrame::GpuBuffer(
            crate::cuda_vk_interop::GpuBiplanarFrame {
                slot,
                width: w,
                height: h,
                color: self.color,
                pts,
                p010,
            },
        )))
    }
}

unsafe extern "C" fn cb_sequence(user: *mut c_void, fmt: *mut CuVideoFormat) -> c_int {
    if user.is_null() || fmt.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `user` points to the pinned `Box<ParserState>` owned by `NvdecDecoder`; `fmt` is provided by `libnvcuvid`.
        let state = unsafe { &mut *user.cast::<ParserState>() };
        // SAFETY: `fmt` is non-null and valid for the duration of the callback.
        let fmt = unsafe { &*fmt };
        state.on_sequence(fmt)
    }))
    .unwrap_or(0)
}

unsafe extern "C" fn cb_decode(user: *mut c_void, pic: *mut CuvidPicParams) -> c_int {
    if user.is_null() || pic.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `user` points to the pinned `Box<ParserState>` owned by `NvdecDecoder`.
        let state = unsafe { &mut *user.cast::<ParserState>() };
        state.on_decode(pic)
    }))
    .unwrap_or(0)
}

unsafe extern "C" fn cb_display(user: *mut c_void, disp: *mut CuvidParserDispInfo) -> c_int {
    if user.is_null() || disp.is_null() {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `user` points to the pinned `Box<ParserState>` owned by `NvdecDecoder`.
        let state = unsafe { &mut *user.cast::<ParserState>() };
        // SAFETY: `disp` is non-null and valid for the duration of the callback.
        let disp = unsafe { &*disp };
        state.on_display(disp)
    }))
    .unwrap_or(0)
}

pub struct NvdecDecoder {
    api: &'static NvdecApi,
    spec: StreamSpec,
    parser: *mut c_void,
    state: Box<ParserState>,
    primed: bool,
}

// SAFETY: `NvdecDecoder` owns its parser, decoder, and `ParserState` exclusively and pushes the
// CUDA context on whichever thread calls `decode`/`flush`/`drop`.
unsafe impl Send for NvdecDecoder {}

impl NvdecDecoder {
    pub fn new(spec: &StreamSpec) -> Result<Self, String> {
        Self::on_device(spec, api()?)
    }
    fn on_device(spec: &StreamSpec, api: &'static NvdecApi) -> Result<Self, String> {
        if !matches!(spec.bit_depth, 8 | 10) {
            return Err(format!("NVDEC unsupported bit depth {}", spec.bit_depth));
        }
        let caps = query_caps(api, spec.codec, spec.bit_depth)?;
        if caps.bIsSupported == 0 {
            return Err(format!(
                "NVDEC does not support {} {}-bit on this GPU",
                spec.codec.label(),
                spec.bit_depth
            ));
        }
        if spec.width > 0 && (spec.width < u32::from(caps.nMinWidth) || spec.width > caps.nMaxWidth)
        {
            return Err(format!("NVDEC width {} out of range", spec.width));
        }
        if spec.height > 0
            && (spec.height < u32::from(caps.nMinHeight) || spec.height > caps.nMaxHeight)
        {
            return Err(format!("NVDEC height {} out of range", spec.height));
        }

        let mut state = Box::new(ParserState {
            api,
            codec: spec.codec,
            decoder: ptr::null_mut(),
            coded_width: spec.width,
            coded_height: spec.height,
            crop: CropRect::full(spec.width, spec.height),
            bit_depth: spec.bit_depth,
            surface_height: spec.height.next_multiple_of(2),
            color: spec.color,
            output_width: 0,
            output_height: 0,
            draft: false,
            buffers: Vec::new(),
            #[cfg(feature = "wgpu-interop")]
            gpu_interop: None,
            #[cfg(feature = "wgpu-interop")]
            gpu_slots: Vec::new(),
            #[cfg(feature = "wgpu-interop")]
            gpu_cursor: 0,
            out_frames: Vec::new(),
            error: None,
        });

        let _guard = CtxGuard::push(api)?;
        let mut params: CuvidParserParams =
            // SAFETY: Plain C struct where zero-initialization is valid.
            unsafe { std::mem::zeroed() };
        params.CodecType = codec_to_cuvid(spec.codec);
        params.ulMaxNumDecodeSurfaces = 20;
        params.ulClockRate = 1_000_000_000;
        params.ulErrorThreshold = 0;
        params.ulMaxDisplayDelay = match spec.codec {
            HwCodec::Vp9 | HwCodec::Av1 => 0,
            HwCodec::H264 | HwCodec::Hevc => 4,
        };
        params.pUserData = (&mut *state as *mut ParserState).cast();
        params.pfnSequenceCallback = Some(cb_sequence);
        params.pfnDecodePicture = Some(cb_decode);
        params.pfnDisplayPicture = Some(cb_display);

        let mut parser: *mut c_void = ptr::null_mut();
        // SAFETY: CUDA context is active; `state` is heap-allocated and stays at a stable address for the lifetime of `parser`.
        let rc = unsafe { (api.create_parser)(&mut parser, &mut params) };
        if rc != CUDA_SUCCESS || parser.is_null() {
            return Err(format!("cuvidCreateVideoParser failed ({rc})"));
        }

        Ok(Self {
            api,
            spec: spec.clone(),
            parser,
            state,
            primed: false,
        })
    }
}

fn preview_size(width: u32, height: u32) -> (u32, u32) {
    let edge = width.max(height);
    if edge <= 1440 {
        return (width, height);
    }
    let scale =
        |n: u32| ((u64::from(n) * 720 + u64::from(edge) / 2) / u64::from(edge)).max(1) as u32 * 2;
    (scale(width), scale(height))
}

impl HwDecoder for NvdecDecoder {
    fn set_draft(&mut self, draft: bool) {
        self.state.draft = draft;
    }

    #[cfg(feature = "wgpu-interop")]
    fn set_gpu_interop(&mut self, interop: Option<crate::cuda_vk_interop::VulkanCudaInterop>) {
        self.state.gpu_slots.clear();
        self.state.gpu_interop = None;
        if let Some(handle) = interop {
            if !std::ptr::eq(self.api, handle.nvdec) {
                // A live parser cannot switch CUDA contexts mid-GOP.
                if self.primed {
                    return;
                }
                let Ok(mut decoder) = Self::on_device(&self.spec, handle.nvdec) else {
                    return;
                };
                decoder.state.draft = self.state.draft;
                *self = decoder;
            }
            self.state.gpu_interop = Some(handle);
        }
    }

    fn backend(&self) -> HardwareBackend {
        HardwareBackend::Nvdec
    }

    fn decode_playback(&mut self, packet: &[u8], pts: i64) -> Result<Vec<PlaybackFrame>, String> {
        let converted;
        let payload: &[u8] = match self.spec.codec {
            HwCodec::H264 | HwCodec::Hevc => {
                converted = self.spec.to_annex_b(packet, !self.primed)?;
                &converted
            }
            HwCodec::Vp9 | HwCodec::Av1 => packet,
        };
        self.primed = true;

        let _guard = CtxGuard::push(self.api)?;
        self.state.error = None;
        let mut pkt = CuvidSourceDataPacket {
            flags: CUVID_PKT_TIMESTAMP | CUVID_PKT_ENDOFPICTURE,
            payload_size: payload.len() as c_ulong,
            payload: payload.as_ptr(),
            timestamp: pts,
        };
        // SAFETY: `self.parser` is valid, `pkt.payload` is valid for `payload_size` bytes, and CUDA context is active.
        let rc = unsafe { (self.api.parse_data)(self.parser, &mut pkt) };
        if let Some(err) = self.state.error.take() {
            return Err(err);
        }
        if rc != CUDA_SUCCESS {
            return Err(format!("cuvidParseVideoData failed ({rc})"));
        }
        // VP9 has no display reordering. With zero display delay CUVID reports
        // the shown picture synchronously, but may attach a stale timestamp
        // after invisible reference pictures in a Matroska superframe.
        if self.spec.codec == HwCodec::Vp9
            && let [frame] = self.state.out_frames.as_mut_slice()
        {
            match frame {
                PlaybackFrame::Planar(f) => f.pts = Some(pts),
                PlaybackFrame::Biplanar(f) => f.pts = pts,
                #[cfg(feature = "wgpu-interop")]
                PlaybackFrame::GpuBuffer(f) => f.pts = pts,
            }
        }
        Ok(std::mem::take(&mut self.state.out_frames))
    }

    fn flush_playback(&mut self) -> Result<Vec<PlaybackFrame>, crate::VideoError> {
        let _guard = CtxGuard::push(self.api).map_err(crate::VideoError::Unsupported)?;
        self.state.error = None;
        let mut pkt = CuvidSourceDataPacket {
            flags: CUVID_PKT_ENDOFSTREAM,
            payload_size: 0,
            payload: ptr::null(),
            timestamp: 0,
        };
        // SAFETY: `self.parser` is valid and CUDA context is active.
        let rc = unsafe { (self.api.parse_data)(self.parser, &mut pkt) };
        if let Some(err) = self.state.error.take() {
            return Err(crate::VideoError::Malformed(err));
        }
        if rc != CUDA_SUCCESS {
            return Err(crate::VideoError::Malformed(format!(
                "cuvidParseVideoData(EOS) failed ({rc})"
            )));
        }
        Ok(std::mem::take(&mut self.state.out_frames))
    }

    fn reset(&mut self) -> Result<(), String> {
        const CUVID_PKT_DISCONTINUITY: c_ulong = 0x04;
        let _guard = CtxGuard::push(self.api)?;
        self.state.error = None;
        let mut pkt = CuvidSourceDataPacket {
            flags: CUVID_PKT_DISCONTINUITY,
            payload_size: 0,
            payload: ptr::null(),
            timestamp: 0,
        };
        // SAFETY: `self.parser` is valid and CUDA context is active.
        let rc = unsafe { (self.api.parse_data)(self.parser, &mut pkt) };
        self.state.out_frames.clear();
        self.primed = false;
        if rc != CUDA_SUCCESS {
            return Err(format!("cuvidParseVideoData(DISCONTINUITY) failed ({rc})"));
        }
        Ok(())
    }
}

impl Drop for NvdecDecoder {
    fn drop(&mut self) {
        let _guard = CtxGuard::push(self.api);
        if !self.parser.is_null() {
            // SAFETY: `self.parser` was created by `cuvidCreateVideoParser` and is destroyed before `self.state`.
            let _ = unsafe { (self.api.destroy_parser)(self.parser) };
            self.parser = ptr::null_mut();
        }
        self.state.destroy_decoder();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nvdec_preview_preserves_orientation_and_chroma_alignment() {
        assert_eq!(preview_size(3840, 2160), (1440, 810));
        assert_eq!(preview_size(2160, 3840), (810, 1440));
        assert_eq!(preview_size(1280, 720), (1280, 720));
        assert_eq!(preview_size(4096, 1), (1440, 2));
    }
}
