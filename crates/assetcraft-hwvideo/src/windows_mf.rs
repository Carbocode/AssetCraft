//! Windows Media Foundation + Direct3D 11 DXVA hardware decoder (`windows` crate).
//!
//! Uses a D3D11-aware decoder MFT bound to an `IMFDXGIDeviceManager` so decoding runs on the
//! GPU's DXVA video engine and outputs NV12 (8-bit) or P010 (10-bit) D3D11 textures. Any MFT
//! that is not D3D11-aware or emits system-memory samples is rejected so `HybridVideoDecoder`
//! falls back cleanly to Craft's CPU decoder.

use crate::PlaybackFrame;

use std::ptr;

use windows::Win32::Foundation::{HMODULE, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    ID3D11VideoDevice,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_P010};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaType, IMFSample, IMFTransform,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_SA_D3D11_AWARE, MF_VERSION, MFCreateDXGIDeviceManager,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFSTARTUP_LITE,
    MFShutdown, MFStartup, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_REGISTER_TYPE_INFO, MFTEnumEx,
    MFVideoFormat_AV1, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoFormat_P010, MFVideoFormat_VP90,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::core::{GUID, Interface};

use crate::biplanar::{BiplanarSurface, CropRect, PlaybackSurface};
use crate::bitstream::{HwCodec, StreamSpec};
use crate::gpu_surface::{DxgiHandleGuard, NativeSurfaceFormat, NativeSurfaceHandle};
use crate::{HardwareBackend, HwDecoder};

const MAX_OUTPUTS_PER_CALL: usize = 64;

struct ComApartment(bool);
impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Thread-local destruction balances this thread's successful CoInitializeEx.
            unsafe { CoUninitialize() };
        }
    }
}
fn ensure_com() -> Result<(), String> {
    thread_local! {
        static APARTMENT: Result<ComApartment,String> = {
            // SAFETY: No reserved pointer, one initialization per calling thread.
            let hr=unsafe {CoInitializeEx(None,COINIT_MULTITHREADED)};
            if hr.is_ok() || hr==RPC_E_CHANGED_MODE {Ok(ComApartment(hr.is_ok()))}
            else {Err(format!("CoInitializeEx failed ({hr:?})"))}
        };
    }
    APARTMENT.with(|v| v.as_ref().map(|_| ()).map_err(Clone::clone))
}
struct MfRuntime;
impl Drop for MfRuntime {
    fn drop(&mut self) {
        // SAFETY: Each guard owns one successful startup and outlives the transform.
        let _ = unsafe { MFShutdown() };
    }
}
fn ensure_com_and_mf() -> Result<MfRuntime, String> {
    ensure_com()?;
    // SAFETY: COM is initialized on the calling thread.
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.map_err(|e| e.to_string())?;
    Ok(MfRuntime)
}
fn input_length(len: usize) -> Result<u32, String> {
    u32::try_from(len).map_err(|_| "Media Foundation packet exceeds DWORD length".into())
}

fn codec_subtype(codec: HwCodec) -> GUID {
    match codec {
        HwCodec::H264 => MFVideoFormat_H264,
        HwCodec::Hevc => MFVideoFormat_HEVC,
        HwCodec::Vp9 => MFVideoFormat_VP90,
        HwCodec::Av1 => MFVideoFormat_AV1,
    }
}

fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext, IMFDXGIDeviceManager), String>
{
    let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    // SAFETY: Standard D3D11 hardware video device creation.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;

    let device = device.ok_or("D3D11CreateDevice returned null device")?;
    let context = context.ok_or("D3D11CreateDevice returned null context")?;
    // Ensure the device exposes ID3D11VideoDevice (hardware video engine present).
    let _video: ID3D11VideoDevice = device
        .cast()
        .map_err(|e| format!("D3D11 video device unavailable: {e}"))?;
    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
        // SAFETY: Enabling multithread protection on the D3D11 device used by the MFT.
        let _ = unsafe { mt.SetMultithreadProtected(true) };
    }

    let mut reset_token = 0u32;
    let mut manager: Option<IMFDXGIDeviceManager> = None;
    // SAFETY: Creates an `IMFDXGIDeviceManager` bound to `device`.
    unsafe { MFCreateDXGIDeviceManager(&mut reset_token, &mut manager) }
        .map_err(|e| format!("MFCreateDXGIDeviceManager failed: {e}"))?;
    let manager = manager.ok_or("MFCreateDXGIDeviceManager returned null")?;
    // SAFETY: Registers `device` with `manager` using `reset_token`.
    unsafe { manager.ResetDevice(&device, reset_token) }
        .map_err(|e| format!("IMFDXGIDeviceManager::ResetDevice failed: {e}"))?;

    Ok((device, context, manager))
}

fn find_d3d11_decoder_mft(codec: HwCodec) -> Result<IMFTransform, String> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: codec_subtype(codec),
    };
    let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
    let mut activates_ptr: *mut Option<IMFActivate> = ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: `MFTEnumEx` allocates a COM array of `IMFActivate` pointers freed via `CoTaskMemFree`.
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            flags,
            Some(&input),
            None,
            &mut activates_ptr,
            &mut count,
        )
    }
    .map_err(|e| format!("MFTEnumEx failed: {e}"))?;

    if activates_ptr.is_null() || count == 0 {
        return Err(format!(
            "no Media Foundation decoder MFT for {}",
            codec.label()
        ));
    }

    // SAFETY: `activates_ptr` is valid for `count` elements allocated by `MFTEnumEx`.
    let activates = unsafe { std::slice::from_raw_parts(activates_ptr, count as usize) };
    let mut chosen: Option<IMFTransform> = None;
    for act in activates.iter().flatten() {
        // SAFETY: Activating an enumerated `IMFActivate` into an `IMFTransform`.
        let Ok(mft) = (unsafe { act.ActivateObject::<IMFTransform>() }) else {
            continue;
        };
        // SAFETY: Checking `MF_SA_D3D11_AWARE` attribute on the MFT.
        let aware = unsafe {
            mft.GetAttributes()
                .ok()
                .and_then(|attrs| attrs.GetUINT32(&MF_SA_D3D11_AWARE).ok())
                .unwrap_or(0)
        };
        if aware != 0 {
            chosen = Some(mft);
            break;
        }
    }

    // SAFETY: Releases each COM pointer in the array before freeing the array itself.
    unsafe {
        for i in 0..(count as usize) {
            ptr::drop_in_place(activates_ptr.add(i));
        }
        CoTaskMemFree(Some(activates_ptr.cast()));
    }

    chosen.ok_or_else(|| format!("no D3D11-aware decoder MFT for {}", codec.label()))
}

pub fn supported_codecs() -> Vec<HwCodec> {
    let Ok(_runtime) = ensure_com_and_mf() else {
        return Vec::new();
    };
    if create_d3d11_device().is_err() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for codec in [HwCodec::H264, HwCodec::Hevc, HwCodec::Vp9, HwCodec::Av1] {
        if find_d3d11_decoder_mft(codec).is_ok() {
            out.push(codec);
        }
    }
    out
}

pub struct MediaFoundationDecoder {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    _manager: IMFDXGIDeviceManager,
    mft: IMFTransform,
    staging: Option<(ID3D11Texture2D, u32, u32, DXGI_FORMAT)>,
    spec: StreamSpec,
    primed: bool,
    timestamps: crate::Timestamps,
    _runtime: MfRuntime,
}

// SAFETY: `ID3D11Device` is multithread-protected, `IMFDXGIDeviceManager` is free-threaded, and
// `MediaFoundationDecoder` is accessed exclusively through `&mut self`.
unsafe impl Send for MediaFoundationDecoder {}

impl MediaFoundationDecoder {
    pub fn new(spec: &StreamSpec) -> Result<Self, String> {
        if !matches!(spec.bit_depth, 8 | 10) {
            return Err(format!(
                "Media Foundation unsupported bit depth {}",
                spec.bit_depth
            ));
        }
        let runtime = ensure_com_and_mf()?;
        let (device, context, manager) = create_d3d11_device()?;
        let mft = find_d3d11_decoder_mft(spec.codec)?;

        // SAFETY: Passing `IMFDXGIDeviceManager` as an `IUnknown` pointer to `MFT_MESSAGE_SET_D3D_MANAGER`.
        unsafe { mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize) }
            .map_err(|e| format!("MFT_MESSAGE_SET_D3D_MANAGER failed: {e}"))?;

        let in_type = create_input_type(spec)?;
        // SAFETY: Setting input media type on stream 0.
        unsafe { mft.SetInputType(0, &in_type, 0) }
            .map_err(|e| format!("MFT SetInputType failed: {e}"))?;

        select_output_type(&mft, spec.bit_depth)?;

        // SAFETY: Notifying the MFT to allocate streaming resources.
        unsafe { mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0) }
            .map_err(|e| format!("MFT BEGIN_STREAMING failed: {e}"))?;
        // SAFETY: Notifying start of stream.
        unsafe { mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0) }
            .map_err(|e| format!("MFT START_OF_STREAM failed: {e}"))?;

        Ok(Self {
            device,
            context,
            _manager: manager,
            mft,
            staging: None,
            spec: spec.clone(),
            primed: false,
            timestamps: Default::default(),
            _runtime: runtime,
        })
    }

    fn drain_outputs(&mut self) -> Result<Vec<PlaybackFrame>, String> {
        let mut frames = Vec::new();
        for _ in 0..MAX_OUTPUTS_PER_CALL {
            let mut out_buf = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(None),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            };
            let mut status = 0u32;
            // SAFETY: Requesting the next decoded output sample from the MFT.
            let res = unsafe {
                self.mft
                    .ProcessOutput(0, std::slice::from_mut(&mut out_buf), &mut status)
            };
            // SAFETY: Taking ownership of COM fields in `MFT_OUTPUT_DATA_BUFFER` so they are properly dropped.
            let sample = unsafe { std::mem::ManuallyDrop::take(&mut out_buf.pSample) };
            // SAFETY: Dropping any returned events collection.
            let _events = unsafe { std::mem::ManuallyDrop::take(&mut out_buf.pEvents) };

            match res {
                Ok(()) => {
                    if let Some(sample) = sample {
                        frames.push(self.readback_sample(&sample)?);
                    }
                }
                Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    select_output_type(&self.mft, self.spec.bit_depth)?;
                }
                Err(err) => return Err(format!("MFT ProcessOutput failed: {err}")),
            }
        }
        Ok(frames)
    }

    fn readback_sample(&mut self, sample: &IMFSample) -> Result<PlaybackFrame, String> {
        // SAFETY: The live output sample holds the token supplied with SetSampleTime.
        let token = unsafe { sample.GetSampleTime() }.map_err(|e| e.to_string())?;
        let pts_ns = self
            .timestamps
            .take(token)
            .ok_or("unmatched MF timestamp")?;

        // SAFETY: Obtaining the first media buffer from the output sample.
        let buffer = unsafe { sample.GetBufferByIndex(0) }
            .map_err(|e| format!("IMFSample::GetBufferByIndex failed: {e}"))?;
        // Require a DXGI surface (reject silent software system-memory fallback).
        let dxgi_buf: IMFDXGIBuffer = buffer
            .cast()
            .map_err(|_| "MFT returned system-memory buffer instead of D3D11 DXVA surface")?;

        // SAFETY: Querying the subresource index inside the texture array.
        let subresource = unsafe { dxgi_buf.GetSubresourceIndex() }
            .map_err(|e| format!("IMFDXGIBuffer::GetSubresourceIndex failed: {e}"))?;
        let mut tex_ptr: *mut std::ffi::c_void = ptr::null_mut();
        // SAFETY: Querying the underlying `ID3D11Texture2D` by its COM IID.
        unsafe { dxgi_buf.GetResource(&ID3D11Texture2D::IID, &mut tex_ptr) }
            .map_err(|e| format!("IMFDXGIBuffer::GetResource failed: {e}"))?;
        if tex_ptr.is_null() {
            return Err("IMFDXGIBuffer::GetResource returned null texture".into());
        }
        // SAFETY: `tex_ptr` is a non-null `ID3D11Texture2D` COM interface with +1 refcount from `GetResource`.
        let texture = unsafe { ID3D11Texture2D::from_raw(tex_ptr) };

        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: Reading texture descriptor.
        unsafe { texture.GetDesc(&mut desc) };

        let needs_staging = match &self.staging {
            Some((_, w, h, f)) => *w != desc.Width || *h != desc.Height || *f != desc.Format,
            None => true,
        };
        if needs_staging {
            let mut st_desc = desc;
            st_desc.ArraySize = 1;
            st_desc.MipLevels = 1;
            st_desc.BindFlags = 0;
            st_desc.MiscFlags = 0;
            st_desc.Usage = D3D11_USAGE_STAGING;
            st_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut st: Option<ID3D11Texture2D> = None;
            // SAFETY: Creating a CPU-readable staging texture matching the decoded surface.
            unsafe { self.device.CreateTexture2D(&st_desc, None, Some(&mut st)) }
                .map_err(|e| format!("CreateTexture2D(staging) failed: {e}"))?;
            let st = st.ok_or("CreateTexture2D returned null staging texture")?;
            self.staging = Some((st, desc.Width, desc.Height, desc.Format));
        }

        let (staging, width, height, format) =
            self.staging.as_ref().ok_or("staging texture missing")?;
        // SAFETY: Copying decoded GPU subresource into our staging texture.
        unsafe {
            self.context
                .CopySubresourceRegion(staging, 0, 0, 0, 0, &texture, subresource, None);
        }

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: Mapping the staging texture for CPU read access.
        unsafe {
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        }
        .map_err(|e| format!("ID3D11DeviceContext::Map failed: {e}"))?;

        let convert_res = (|| {
            let pitch = mapped.RowPitch as usize;
            let y_len = pitch
                .checked_mul(*height as usize)
                .ok_or("D3D11 Y plane size overflow")?;
            let uv_len = pitch
                .checked_mul(height.div_ceil(2) as usize)
                .ok_or("D3D11 UV plane size overflow")?;
            let total = y_len
                .checked_add(uv_len)
                .ok_or("D3D11 total surface size overflow")?;
            // SAFETY: `mapped.pData` is valid for `pitch * (height + height/2)` bytes while mapped.
            let bytes = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), total) };
            let (y_slice, uv_slice) = bytes.split_at(y_len);
            let crop = CropRect {
                left: 0,
                top: 0,
                width: if self.spec.width > 0 {
                    self.spec.width.min(*width)
                } else {
                    *width
                },
                height: if self.spec.height > 0 {
                    self.spec.height.min(*height)
                } else {
                    *height
                },
            };
            let surface = BiplanarSurface {
                y_plane: y_slice,
                y_stride: pitch,
                uv_plane: uv_slice,
                uv_stride: pitch,
                coded_width: *width,
                coded_height: *height,
                crop,
                color: self.spec.color,
                pts: pts_ns,
            };
            if *format == DXGI_FORMAT_P010 {
                PlaybackSurface::stage(&surface, true)
            } else if *format == DXGI_FORMAT_NV12 {
                PlaybackSurface::stage(&surface, false)
            } else {
                Err(format!("unsupported DXGI output format {:?}", format))
            }
        })();

        // SAFETY: Balances the successful `Map` call above.
        unsafe { self.context.Unmap(staging, 0) };
        convert_res
    }
}

fn create_input_type(spec: &StreamSpec) -> Result<IMFMediaType, String> {
    // SAFETY: Standard Media Foundation media type creation.
    let mt =
        unsafe { MFCreateMediaType() }.map_err(|e| format!("MFCreateMediaType failed: {e}"))?;
    // SAFETY: Setting major type and codec subtype GUIDs.
    unsafe {
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| e.to_string())?;
        mt.SetGUID(&MF_MT_SUBTYPE, &codec_subtype(spec.codec))
            .map_err(|e| e.to_string())?;
        if spec.width > 0 && spec.height > 0 {
            let packed = (u64::from(spec.width) << 32) | u64::from(spec.height);
            mt.SetUINT64(&MF_MT_FRAME_SIZE, packed)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(mt)
}

fn select_output_type(mft: &IMFTransform, bit_depth: u8) -> Result<(), String> {
    let preferred = if bit_depth > 8 {
        MFVideoFormat_P010
    } else {
        MFVideoFormat_NV12
    };
    for idx in 0..32u32 {
        // SAFETY: Enumerating available output types on stream 0.
        let Ok(mt) = (unsafe { mft.GetOutputAvailableType(0, idx) }) else {
            break;
        };
        // SAFETY: Reading output subtype GUID.
        let Ok(sub) = (unsafe { mt.GetGUID(&MF_MT_SUBTYPE) }) else {
            continue;
        };
        if sub == preferred {
            // SAFETY: Selecting matching NV12 or P010 output type.
            unsafe { mft.SetOutputType(0, &mt, 0) }
                .map_err(|e| format!("MFT SetOutputType failed: {e}"))?;
            return Ok(());
        }
    }
    Err("MFT does not offer NV12/P010 output".into())
}

/// Closes a Win32 shared `HANDLE` previously exported by [`export_d3d11_shared_handle`].
pub(crate) fn close_shared_handle(raw: isize) {
    // SAFETY: `raw` was returned by `IDXGIResource1::CreateSharedHandle` and is closed once on drop.
    let _ = unsafe {
        windows::Win32::Foundation::CloseHandle(windows::Win32::Foundation::HANDLE(raw as *mut _))
    };
}

/// Exports a decoded `ID3D11Texture2D` as a zero-copy DXGI shared handle when the texture
/// was created with `D3D11_RESOURCE_MISC_SHARED`.
#[allow(dead_code)]
pub(crate) fn export_d3d11_shared_handle(
    texture: &ID3D11Texture2D,
) -> Result<NativeSurfaceHandle, String> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: Reading texture description from a valid COM interface.
    unsafe { texture.GetDesc(&mut desc) };
    let format = if desc.Format == DXGI_FORMAT_P010 {
        NativeSurfaceFormat::P010
    } else if desc.Format == DXGI_FORMAT_NV12 {
        NativeSurfaceFormat::Nv12
    } else {
        return Err(format!(
            "unsupported DXGI format for shared export: {:?}",
            desc.Format
        ));
    };
    let dxgi: windows::Win32::Graphics::Dxgi::IDXGIResource = texture
        .cast()
        .map_err(|e| format!("QueryInterface(IDXGIResource) failed: {e}"))?;
    // SAFETY: Querying the DXGI shared handle on a valid `IDXGIResource`.
    let handle = unsafe { dxgi.GetSharedHandle() }
        .map_err(|e| format!("IDXGIResource::GetSharedHandle failed: {e}"))?;
    Ok(NativeSurfaceHandle::DxgiSharedHandle {
        handle: DxgiHandleGuard::new(handle.0 as isize, false),
        width: desc.Width,
        height: desc.Height,
        format,
    })
}

impl HwDecoder for MediaFoundationDecoder {
    fn backend(&self) -> HardwareBackend {
        HardwareBackend::MediaFoundation
    }

    fn decode_playback(&mut self, packet: &[u8], pts: i64) -> Result<Vec<PlaybackFrame>, String> {
        ensure_com()?;
        let converted;
        let payload: &[u8] = match self.spec.codec {
            HwCodec::H264 | HwCodec::Hevc => {
                converted = self.spec.to_annex_b(packet, !self.primed)?;
                &converted
            }
            HwCodec::Vp9 | HwCodec::Av1 => packet,
        };
        let length = input_length(payload.len())?;
        self.primed = true;

        // SAFETY: Allocating Media Foundation sample and memory buffer for `payload`.
        let sample = unsafe { MFCreateSample() }.map_err(|e| e.to_string())?;
        // SAFETY: Creating memory buffer of exact payload size.
        let buffer = unsafe { MFCreateMemoryBuffer(length) }.map_err(|e| e.to_string())?;
        let mut ptr_dst: *mut u8 = ptr::null_mut();
        // SAFETY: Locking buffer to copy `payload` bytes.
        unsafe { buffer.Lock(&mut ptr_dst, None, None) }.map_err(|e| e.to_string())?;
        if ptr_dst.is_null() {
            // SAFETY: Unlocking buffer before returning error.
            let _ = unsafe { buffer.Unlock() };
            return Err("IMFMediaBuffer::Lock returned null".into());
        }
        // SAFETY: `ptr_dst` is valid for `payload.len()` bytes.
        unsafe {
            ptr::copy_nonoverlapping(payload.as_ptr(), ptr_dst, length as usize);
            buffer.Unlock().map_err(|e| e.to_string())?;
            buffer.SetCurrentLength(length).map_err(|e| e.to_string())?;
            sample.AddBuffer(&buffer).map_err(|e| e.to_string())?;
            sample
                .SetSampleTime(self.timestamps.insert(pts))
                .map_err(|e| e.to_string())?;
            self.mft
                .ProcessInput(0, &sample, 0)
                .map_err(|e| format!("MFT ProcessInput failed: {e}"))?;
        }

        self.drain_outputs()
    }

    fn flush_playback(&mut self) -> Result<Vec<PlaybackFrame>, crate::VideoError> {
        ensure_com().map_err(crate::VideoError::Unsupported)?;
        // SAFETY: Commanding the MFT to drain all buffered decoded pictures.
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) }
            .map_err(|e| crate::VideoError::Malformed(format!("MFT COMMAND_DRAIN failed: {e}")))?;
        self.drain_outputs().map_err(crate::VideoError::Malformed)
    }

    fn reset(&mut self) -> Result<(), String> {
        ensure_com()?;
        // SAFETY: Commanding the MFT to flush DPB/reorder queues while keeping D3D11 resources alive.
        unsafe {
            self.mft.ProcessMessage(
                windows::Win32::Media::MediaFoundation::MFT_MESSAGE_COMMAND_FLUSH,
                0,
            )
        }
        .map_err(|e| format!("MFT COMMAND_FLUSH failed: {e}"))?;
        self.timestamps = Default::default();
        self.primed = false;
        Ok(())
    }
}

#[test]
fn input_length_rejects_truncation() {
    assert_eq!(input_length(u32::MAX as usize).unwrap(), u32::MAX);
    if let Some(too_big) = (u32::MAX as usize).checked_add(1) {
        assert!(input_length(too_big).is_err());
    }
}
