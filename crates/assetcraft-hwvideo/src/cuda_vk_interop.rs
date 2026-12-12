//! Zero-copy CUDA ↔ Vulkan shared VRAM buffer pool for Linux NVDEC playback.
//!
//! Allocates device-local Vulkan buffers exported via `VK_KHR_external_memory_fd`
//! (`OPAQUE_FD`) and imports them into CUDA via `cuImportExternalMemory` +
//! `cuExternalMemoryGetMappedBuffer`. NVDEC copies decoded surfaces directly
//! VRAM-to-VRAM (`cuMemcpy2D_v2` device→device) into a pooled slot, and `wgpu`
//! blits from that same VRAM buffer into the Y/UV shader textures without any
//! PCIe or host-RAM transfer.

use std::ffi::{c_int, c_uint, c_void};
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::ptr;
use std::sync::{Arc, OnceLock};

use crate::linux_nvdec::{self, CtxGuard, NvdecApi};
use ash::vk;
use craft::video::frame::{ColorTags, VideoFrame};
use libloading::Library;

use crate::biplanar::{BiplanarSurface, CropRect, nv12_to_video_frame, p010_to_video_frame};

const CUDA_SUCCESS: c_int = 0;
const CU_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD: u32 = 1;
const CUDA_EXTERNAL_MEMORY_DEDICATED: u32 = 1;
const WGPU_ROW_ALIGN: u32 = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;

#[repr(C)]
struct CudaExternalMemoryHandleDesc {
    handle_type: u32,
    _pad0: u32,
    handle_fd: c_int,
    _pad1: u32,
    _handle_name: *const c_void,
    size: u64,
    flags: u32,
    reserved: [u32; 16],
}

#[repr(C)]
struct CudaExternalMemoryBufferDesc {
    offset: u64,
    size: u64,
    flags: u32,
    reserved: [u32; 16],
}

const _: () = {
    assert!(std::mem::size_of::<CudaExternalMemoryHandleDesc>() == 104);
    assert!(std::mem::size_of::<CudaExternalMemoryBufferDesc>() == 88);
};

type CuInit = unsafe extern "C" fn(c_uint) -> c_int;
type CuDeviceGetCount = unsafe extern "C" fn(*mut c_int) -> c_int;
type CuDeviceGet = unsafe extern "C" fn(*mut c_int, c_int) -> c_int;
type CuDeviceGetUuid = unsafe extern "C" fn(*mut [u8; 16], c_int) -> c_int;
type CuMemsetD8 = unsafe extern "C" fn(u64, u8, usize) -> c_int;
type CuCtxSynchronize = unsafe extern "C" fn() -> c_int;
type CuImportExternalMemory =
    unsafe extern "C" fn(*mut *mut c_void, *const CudaExternalMemoryHandleDesc) -> c_int;
type CuExternalMemoryGetMappedBuffer =
    unsafe extern "C" fn(*mut u64, *mut c_void, *const CudaExternalMemoryBufferDesc) -> c_int;
type CuDestroyExternalMemory = unsafe extern "C" fn(*mut c_void) -> c_int;
type CuMemFree = unsafe extern "C" fn(u64) -> c_int;
type CuMemcpyDtoH = unsafe extern "C" fn(*mut c_void, u64, usize) -> c_int;

struct CudaExtMemApi {
    _cuda: Library,
    cu_dev_get: CuDeviceGet,
    count: c_int,
    uuid: CuDeviceGetUuid,
    memset: CuMemsetD8,
    cu_ctx_sync: CuCtxSynchronize,
    cu_import_ext_mem: CuImportExternalMemory,
    cu_ext_mem_get_buffer: CuExternalMemoryGetMappedBuffer,
    cu_destroy_ext_mem: CuDestroyExternalMemory,
    cu_mem_free: CuMemFree,
    cu_memcpy_dtoh: CuMemcpyDtoH,
}

static CUDA_EXT_API: OnceLock<Result<CudaExtMemApi, String>> = OnceLock::new();

fn cuda_ext_api() -> Result<&'static CudaExtMemApi, String> {
    CUDA_EXT_API
        .get_or_init(load_cuda_ext_api)
        .as_ref()
        .map_err(Clone::clone)
}

fn load_cuda_ext_api() -> Result<CudaExtMemApi, String> {
    // SAFETY: Dynamically loading `libcuda.so.1` and resolving documented CUDA Driver API symbols.
    unsafe {
        let cuda = Library::new("libcuda.so.1")
            .or_else(|_| Library::new("libcuda.so"))
            .map_err(|e| format!("libcuda unavailable: {e}"))?;

        let cu_init = *cuda.get::<CuInit>(b"cuInit\0").map_err(|e| e.to_string())?;
        let cu_dev_count = *cuda
            .get::<CuDeviceGetCount>(b"cuDeviceGetCount\0")
            .map_err(|e| e.to_string())?;
        let cu_dev_get = *cuda
            .get::<CuDeviceGet>(b"cuDeviceGet\0")
            .map_err(|e| e.to_string())?;
        let uuid = *cuda
            .get::<CuDeviceGetUuid>(b"cuDeviceGetUuid\0")
            .map_err(|e| e.to_string())?;
        let memset = *cuda
            .get::<CuMemsetD8>(b"cuMemsetD8_v2\0")
            .map_err(|e| e.to_string())?;
        let cu_ctx_sync = *cuda
            .get::<CuCtxSynchronize>(b"cuCtxSynchronize\0")
            .map_err(|e| e.to_string())?;
        let cu_import_ext_mem = *cuda
            .get::<CuImportExternalMemory>(b"cuImportExternalMemory\0")
            .map_err(|e| e.to_string())?;
        let cu_ext_mem_get_buffer = *cuda
            .get::<CuExternalMemoryGetMappedBuffer>(b"cuExternalMemoryGetMappedBuffer\0")
            .map_err(|e| e.to_string())?;
        let cu_destroy_ext_mem = *cuda
            .get::<CuDestroyExternalMemory>(b"cuDestroyExternalMemory\0")
            .map_err(|e| e.to_string())?;
        let cu_mem_free = *cuda
            .get::<CuMemFree>(b"cuMemFree_v2\0")
            .map_err(|e| e.to_string())?;
        let cu_memcpy_dtoh = *cuda
            .get::<CuMemcpyDtoH>(b"cuMemcpyDtoH_v2\0")
            .map_err(|e| e.to_string())?;

        if cu_init(0) != CUDA_SUCCESS {
            return Err("cuInit failed".into());
        }
        let mut count: c_int = 0;
        if cu_dev_count(&mut count) != CUDA_SUCCESS || count <= 0 {
            return Err("no CUDA devices available".into());
        }
        Ok(CudaExtMemApi {
            _cuda: cuda,
            cu_dev_get,
            count,
            uuid,
            memset,
            cu_ctx_sync,
            cu_import_ext_mem,
            cu_ext_mem_get_buffer,
            cu_destroy_ext_mem,
            cu_mem_free,
            cu_memcpy_dtoh,
        })
    }
}

/// Safe handle enabling zero-copy CUDA ↔ Vulkan VRAM buffer allocation on a `wgpu::Device`.
#[derive(Clone)]
pub struct VulkanCudaInterop {
    device: wgpu::Device,
    pub(crate) nvdec: &'static NvdecApi,
}

impl VulkanCudaInterop {
    /// Probes whether `device` is an NVIDIA Vulkan device with `VK_KHR_external_memory_fd`
    /// and a compatible CUDA Driver API, returning a handle for zero-copy NVDEC playback.
    pub fn new(device: &wgpu::Device) -> Option<Self> {
        let api = cuda_ext_api().ok()?;
        let uuid = {
            // SAFETY: Read-only inspection of the live `wgpu_hal::vulkan::Device` handle.
            let hal = unsafe { device.as_hal::<wgpu_hal::api::Vulkan>() }?;
            let has_ext = hal
                .enabled_device_extensions()
                .contains(&ash::khr::external_memory_fd::NAME);
            if !has_ext {
                return None;
            }
            let raw_instance = hal.shared_instance().raw_instance();
            let phys = hal.raw_physical_device();
            let mut ids = vk::PhysicalDeviceIDProperties::default();
            let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut ids);
            // SAFETY: The live physical device belongs to this instance and the output chain is writable.
            unsafe { raw_instance.get_physical_device_properties2(phys, &mut props) };
            ids.device_uuid
        };
        let ordinal = (0..api.count).find(|&ordinal| {
            let mut dev = 0;
            let mut candidate = [0; 16];
            // SAFETY: Both CUDA output pointers have the required size and remain live for the calls.
            unsafe {
                (api.cu_dev_get)(&mut dev, ordinal) == CUDA_SUCCESS
                    && (api.uuid)(&mut candidate, dev) == CUDA_SUCCESS
                    && candidate == uuid
            }
        })?;
        Some(Self {
            device: device.clone(),
            nvdec: linux_nvdec::matched_api(ordinal, api.count)?,
        })
    }

    /// Allocates one device-local Vulkan buffer exported as an opaque FD and mapped into CUDA.
    pub(crate) fn allocate_slot(
        &self,
        width: u32,
        height: u32,
        p010: bool,
    ) -> Result<Arc<SharedVramSlot>, String> {
        let api = cuda_ext_api()?;
        let bytes_per_sample = if p010 { 2u32 } else { 1u32 };
        let row_bytes = width
            .checked_mul(bytes_per_sample)
            .ok_or("shared VRAM row byte overflow")?;
        let pitch = row_bytes
            .checked_next_multiple_of(WGPU_ROW_ALIGN)
            .ok_or("shared VRAM pitch overflow")?;
        let y_bytes = u64::from(pitch)
            .checked_mul(u64::from(height))
            .ok_or("shared VRAM Y plane overflow")?;
        let uv_height = height.div_ceil(2);
        let uv_bytes = u64::from(pitch)
            .checked_mul(u64::from(uv_height))
            .ok_or("shared VRAM UV plane overflow")?;
        let total_bytes = y_bytes
            .checked_add(uv_bytes)
            .ok_or("shared VRAM total size overflow")?;
        if total_bytes == 0 {
            return Err("shared VRAM buffer size must be non-zero".into());
        }

        let (hal_buffer, fd, alloc_size) = self.allocate_vulkan_buffer(total_bytes)?;
        let _guard = CtxGuard::push(self.nvdec)?;
        let (cuda_ext_mem, cuda_dev_ptr) = import_fd_into_cuda(api, fd, alloc_size, total_bytes)?;

        let desc = wgpu::BufferDescriptor {
            label: Some("nvdec-cuda-vk-shared"),
            size: total_bytes,
            usage: wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        };
        // SAFETY: `hal_buffer` was created on `self.device` with `TRANSFER_SRC` and fully initialized, including pitch padding, by CUDA.
        let wgpu_buffer = unsafe {
            self.device
                .create_buffer_from_hal::<wgpu_hal::api::Vulkan>(hal_buffer, &desc)
        };
        Ok(Arc::new(SharedVramSlot {
            nvdec: self.nvdec,
            cuda_api: api,
            cuda_ext_mem,
            cuda_dev_ptr,
            buffer: wgpu_buffer,
            width,
            height,
            pitch,
            uv_offset: y_bytes,
            total_bytes,
            p010,
        }))
    }

    fn allocate_vulkan_buffer(
        &self,
        total_bytes: u64,
    ) -> Result<(wgpu_hal::vulkan::Buffer, OwnedFd, u64), String> {
        // SAFETY: We access the live `wgpu_hal::vulkan::Device` to create an external-memory
        // `VkBuffer` and wrap it back into `wgpu::Buffer` with an explicit cleanup callback.
        let (hal_buffer, fd, alloc_size) = unsafe {
            let hal = self
                .device
                .as_hal::<wgpu_hal::api::Vulkan>()
                .ok_or("wgpu device is not backed by Vulkan")?;
            let raw_device = hal.raw_device();
            let raw_instance = hal.shared_instance().raw_instance();
            let phys = hal.raw_physical_device();

            let mut ext_buf_info = vk::ExternalMemoryBufferCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
            let buf_info = vk::BufferCreateInfo::default()
                .size(total_bytes)
                .usage(vk::BufferUsageFlags::TRANSFER_SRC)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .push_next(&mut ext_buf_info);
            let vk_buffer = raw_device
                .create_buffer(&buf_info, None)
                .map_err(|e| format!("vkCreateBuffer (external) failed: {e}"))?;

            let mem_req = raw_device.get_buffer_memory_requirements(vk_buffer);
            let mem_props = raw_instance.get_physical_device_memory_properties(phys);
            let Some(mem_type_index) = (0..mem_props.memory_type_count).find(|&i| {
                (mem_req.memory_type_bits & (1u32 << i)) != 0
                    && mem_props.memory_types[i as usize]
                        .property_flags
                        .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
            }) else {
                raw_device.destroy_buffer(vk_buffer, None);
                return Err("no DEVICE_LOCAL Vulkan memory type for shared NVDEC buffer".into());
            };

            let mut export_info = vk::ExportMemoryAllocateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
            let mut dedicated_info = vk::MemoryDedicatedAllocateInfo::default().buffer(vk_buffer);
            let alloc_info = vk::MemoryAllocateInfo::default()
                .allocation_size(mem_req.size)
                .memory_type_index(mem_type_index)
                .push_next(&mut export_info)
                .push_next(&mut dedicated_info);
            let vk_memory = match raw_device.allocate_memory(&alloc_info, None) {
                Ok(mem) => mem,
                Err(e) => {
                    raw_device.destroy_buffer(vk_buffer, None);
                    return Err(format!("vkAllocateMemory (external) failed: {e}"));
                }
            };

            if let Err(e) = raw_device.bind_buffer_memory(vk_buffer, vk_memory, 0) {
                raw_device.destroy_buffer(vk_buffer, None);
                raw_device.free_memory(vk_memory, None);
                return Err(format!("vkBindBufferMemory (external) failed: {e}"));
            }

            let ext_mem_fd = ash::khr::external_memory_fd::Device::new(raw_instance, raw_device);
            let fd_info = vk::MemoryGetFdInfoKHR::default()
                .memory(vk_memory)
                .handle_type(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
            let raw_fd = match ext_mem_fd.get_memory_fd(&fd_info) {
                Ok(fd) => fd,
                Err(e) => {
                    raw_device.destroy_buffer(vk_buffer, None);
                    raw_device.free_memory(vk_memory, None);
                    return Err(format!("vkGetMemoryFdKHR failed: {e}"));
                }
            };
            let owned_fd = OwnedFd::from_raw_fd(raw_fd);

            let cleanup_device = raw_device.clone();
            let drop_cb: wgpu_hal::DropCallback = Box::new(move || {
                // SAFETY: `wgpu-hal` invokes this callback only after all GPU commands
                // referencing `vk_buffer` have finished and before the `VkDevice` is destroyed.
                cleanup_device.destroy_buffer(vk_buffer, None);
                cleanup_device.free_memory(vk_memory, None);
            });
            let hal_buffer =
                wgpu_hal::vulkan::Buffer::from_raw_externally_owned(vk_buffer, drop_cb);
            (hal_buffer, owned_fd, mem_req.size)
        };

        Ok((hal_buffer, fd, alloc_size))
    }
}

fn import_fd_into_cuda(
    api: &'static CudaExtMemApi,
    fd: OwnedFd,
    alloc_size: u64,
    buffer_size: u64,
) -> Result<(*mut c_void, u64), String> {
    let len = usize::try_from(buffer_size).map_err(|_| "CUDA buffer too large")?;
    let raw_fd = fd.into_raw_fd();
    let handle_desc = CudaExternalMemoryHandleDesc {
        handle_type: CU_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD,
        _pad0: 0,
        handle_fd: raw_fd,
        _pad1: 0,
        _handle_name: ptr::null(),
        size: alloc_size,
        flags: CUDA_EXTERNAL_MEMORY_DEDICATED,
        reserved: [0; 16],
    };
    let mut ext_mem: *mut c_void = ptr::null_mut();
    // SAFETY: `handle_desc` is valid for an exported Vulkan `OPAQUE_FD`; CUDA assumes
    // ownership of `raw_fd` iff `cuImportExternalMemory` returns `CUDA_SUCCESS`.
    let rc = unsafe { (api.cu_import_ext_mem)(&mut ext_mem, &handle_desc) };
    if rc != CUDA_SUCCESS {
        // SAFETY: Import failed, so CUDA did not assume ownership of `raw_fd`.
        let _ = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        return Err(format!("cuImportExternalMemory failed ({rc})"));
    }

    if ext_mem.is_null() {
        // CUDA consumed the descriptor on success even if it returned a bad handle.
        return Err("cuImportExternalMemory returned a null handle".into());
    }
    let buf_desc = CudaExternalMemoryBufferDesc {
        offset: 0,
        size: buffer_size,
        flags: 0,
        reserved: [0; 16],
    };
    let mut dev_ptr: u64 = 0;
    // SAFETY: `ext_mem` is a valid imported external memory handle on the active CUDA context.
    let rc = unsafe { (api.cu_ext_mem_get_buffer)(&mut dev_ptr, ext_mem, &buf_desc) };
    if rc != CUDA_SUCCESS || dev_ptr == 0 {
        // SAFETY: Clean up the imported handle on failure.
        let _ = unsafe { (api.cu_destroy_ext_mem)(ext_mem) };
        return Err(format!("cuExternalMemoryGetMappedBuffer failed ({rc})"));
    }
    // SAFETY: The entire mapped buffer is exclusively owned on the active
    // matched context. Synchronize before handing initialized storage to wgpu.
    unsafe {
        if (api.memset)(dev_ptr, 0, len) != CUDA_SUCCESS || (api.cu_ctx_sync)() != CUDA_SUCCESS {
            (api.cu_mem_free)(dev_ptr);
            (api.cu_destroy_ext_mem)(ext_mem);
            return Err("CUDA external buffer initialization failed".into());
        }
    }
    Ok((ext_mem, dev_ptr))
}

/// One pooled device-local VRAM buffer shared between CUDA (NVDEC) and Vulkan (`wgpu`).
pub(crate) struct SharedVramSlot {
    cuda_api: &'static CudaExtMemApi,
    nvdec: &'static NvdecApi,
    cuda_ext_mem: *mut c_void,
    cuda_dev_ptr: u64,
    buffer: wgpu::Buffer,
    width: u32,
    height: u32,
    pitch: u32,
    uv_offset: u64,
    total_bytes: u64,
    p010: bool,
}

// SAFETY: CUDA external memory handles are immutable once mapped and only written by NVDEC
// after the pool has regained sole ownership and before publishing the next frame.
// The renderer holds its Arc through GPU completion. `wgpu::Buffer` is `Send + Sync`.
unsafe impl Send for SharedVramSlot {}
// SAFETY: Shared access only exposes immutable buffer metadata and `wgpu::Buffer`.
unsafe impl Sync for SharedVramSlot {}

impl Drop for SharedVramSlot {
    fn drop(&mut self) {
        if let Ok(_guard) = CtxGuard::push(self.nvdec) {
            if self.cuda_dev_ptr != 0 {
                // SAFETY: `cuda_dev_ptr` was mapped by `cuExternalMemoryGetMappedBuffer` on this context.
                let _ = unsafe { (self.cuda_api.cu_mem_free)(self.cuda_dev_ptr) };
                self.cuda_dev_ptr = 0;
            }
            if !self.cuda_ext_mem.is_null() {
                // SAFETY: `cuda_ext_mem` was imported by `cuImportExternalMemory` on this context.
                let _ = unsafe { (self.cuda_api.cu_destroy_ext_mem)(self.cuda_ext_mem) };
                self.cuda_ext_mem = ptr::null_mut();
            }
        }
        // `self.buffer` drops after `Drop::drop`, releasing the Vulkan buffer & memory via `wgpu-hal`.
    }
}

impl SharedVramSlot {
    pub(crate) fn matches(&self, width: u32, height: u32, p010: bool) -> bool {
        self.width == width && self.height == height && self.p010 == p010
    }

    pub(crate) fn cuda_dev_ptr(&self) -> u64 {
        self.cuda_dev_ptr
    }

    pub(crate) fn pitch(&self) -> u32 {
        self.pitch
    }

    pub(crate) fn uv_offset(&self) -> u64 {
        self.uv_offset
    }

    pub(crate) fn sync_cuda(&self) -> Result<(), String> {
        // SAFETY: Called on the active NVDEC CUDA context immediately after `cuMemcpy2D_v2`.
        let rc = unsafe { (self.cuda_api.cu_ctx_sync)() };
        if rc != CUDA_SUCCESS {
            return Err(format!("cuCtxSynchronize failed ({rc})"));
        }
        Ok(())
    }

    fn readback_to_planar(&self, color: ColorTags, pts: i64) -> Result<VideoFrame, String> {
        let _guard = CtxGuard::push(self.nvdec)?;
        let len = usize::try_from(self.total_bytes).map_err(|_| "VRAM readback size overflow")?;
        let mut host = vec![0u8; len];
        // SAFETY: `self.cuda_dev_ptr` is mapped for `self.total_bytes` bytes on the active context.
        let rc = unsafe {
            (self.cuda_api.cu_memcpy_dtoh)(host.as_mut_ptr().cast(), self.cuda_dev_ptr, len)
        };
        if rc != CUDA_SUCCESS {
            return Err(format!("cuMemcpyDtoH_v2 fallback failed ({rc})"));
        }
        let uv_off = usize::try_from(self.uv_offset).map_err(|_| "UV offset overflow")?;
        let (y_plane, uv_plane) = host.split_at(uv_off);
        let stride = self.pitch as usize;
        let surface = BiplanarSurface {
            y_plane,
            y_stride: stride,
            uv_plane,
            uv_stride: stride,
            coded_width: self.width,
            coded_height: self.height,
            crop: CropRect::full(self.width, self.height),
            color,
            pts,
        };
        if self.p010 {
            p010_to_video_frame(&surface)
        } else {
            nv12_to_video_frame(&surface)
        }
    }
}

/// A decoded NV12/P010 video frame residing directly in shared CUDA/Vulkan VRAM.
#[derive(Clone)]
pub struct GpuBiplanarFrame {
    pub(crate) slot: Arc<SharedVramSlot>,
    pub width: u32,
    pub height: u32,
    pub color: ColorTags,
    pub pts: i64,
    pub p010: bool,
}

impl GpuBiplanarFrame {
    /// Returns the shared `wgpu::Buffer` (`COPY_SRC`) holding Y at offset 0 and UV at [`Self::uv_offset`].
    pub fn buffer(&self) -> &wgpu::Buffer {
        &self.slot.buffer
    }

    /// Row stride in bytes (aligned to `wgpu::COPY_BYTES_PER_ROW_ALIGNMENT`, i.e. 256 bytes).
    pub fn pitch(&self) -> u32 {
        self.slot.pitch
    }

    /// Byte offset of the interleaved UV plane within [`Self::buffer`].
    pub fn uv_offset(&self) -> u64 {
        self.slot.uv_offset
    }

    pub fn is_p010(&self) -> bool {
        self.p010
    }

    /// Fallback readback to a planar CPU `VideoFrame` if a software path needs pixels.
    pub fn to_planar(&self) -> Result<VideoFrame, String> {
        self.slot.readback_to_planar(self.color, self.pts)
    }
}

// Four queued, one waiting for presentation, one blocked sender, plus
// decoder bursts and submissions still executing on the graphics queue.
const MAX_GPU_SLOTS: usize = 12;

pub(crate) fn acquire_slot<T>(
    slots: &mut Vec<Arc<T>>,
    cursor: &mut usize,
    allocate: impl FnOnce() -> Result<Arc<T>, String>,
) -> Result<Option<Arc<T>>, String> {
    let len = slots.len();
    for offset in 0..len {
        let index = (*cursor + offset) % len;
        if Arc::strong_count(&slots[index]) == 1 {
            *cursor = (index + 1) % len;
            return Ok(Some(Arc::clone(&slots[index])));
        }
    }
    if len >= MAX_GPU_SLOTS {
        return Ok(None);
    }
    let slot = allocate()?;
    slots.push(Arc::clone(&slot));
    *cursor = 0;
    Ok(Some(slot))
}

#[test]
fn saturation_recovers_without_reallocating_or_overwriting_busy_slots() {
    let mut slots = Vec::new();
    let mut cursor = 0;
    let mut busy = (0..MAX_GPU_SLOTS)
        .map(|id| {
            acquire_slot(&mut slots, &mut cursor, || Ok(Arc::new(id)))
                .unwrap()
                .unwrap()
        })
        .collect::<Vec<_>>();
    assert!(
        acquire_slot(&mut slots, &mut cursor, || panic!())
            .unwrap()
            .is_none()
    );
    busy.remove(3);
    assert_eq!(
        *acquire_slot(&mut slots, &mut cursor, || panic!())
            .unwrap()
            .unwrap(),
        3
    );
    assert!(acquire_slot::<usize>(&mut Vec::new(), &mut cursor, || Err("import".into())).is_err());
}
