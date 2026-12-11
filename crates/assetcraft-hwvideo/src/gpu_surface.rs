//! Zero-copy native GPU surface handles for decoded hardware video frames.
//!
//! Each platform backend can export a decoded VRAM surface without a CPU readback:
//! - **Linux (VA-API)**: DRM PRIME DMA-BUF file descriptors via `vaExportSurfaceHandle`
//!   (`VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2`), suitable for Vulkan
//!   `VK_EXT_external_memory_dma_buf` / EGL `EGL_EXT_image_dma_buf_import`.
//! - **Windows (Media Foundation + D3D11)**: NT shared DXGI handle via
//!   `IDXGIResource1::CreateSharedHandle`, suitable for D3D12 / Vulkan interop.
//! - **macOS (VideoToolbox)**: `IOSurfaceID` from `CVPixelBufferGetIOSurface`, suitable for
//!   Metal `newTextureWithDescriptor:iosurface:plane:`.

use craft::video::frame::ColorTags;

/// Pixel layout of a native hardware video surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeSurfaceFormat {
    /// 8-bit 4:2:0 biplanar Y + interleaved UV (`NV12`).
    Nv12,
    /// 10-bit 4:2:0 biplanar Y + interleaved UV in high 10 bits of `u16` (`P010`).
    P010,
}

/// One DRM PRIME DMA-BUF backing object exported by VA-API on Linux.
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub struct DmaBufObject {
    /// Owned DMA-BUF file descriptor (closed automatically on drop).
    pub fd: std::os::fd::OwnedFd,
    /// Total allocation size of the DRM buffer object in bytes.
    pub size: u32,
    /// DRM format modifier (e.g. `DRM_FORMAT_MOD_LINEAR` or tiled GPU modifier).
    pub modifier: u64,
}

/// One plane/layer descriptor within an exported Linux DMA-BUF surface.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmaBufLayer {
    /// DRM fourcc for this layer (e.g. `R8`, `GR88`, `R16`, `GR1616`).
    pub drm_format: u32,
    /// Index into [`NativeSurfaceHandle::DmaBuf::objects`].
    pub object_index: u32,
    /// Byte offset of this plane within the referenced DMA-BUF object.
    pub offset: u32,
    /// Row stride in bytes.
    pub pitch: u32,
}

/// Platform-native zero-copy GPU surface handle.
#[derive(Debug)]
pub enum NativeSurfaceHandle {
    /// Linux DRM PRIME DMA-BUF surface exported from VA-API (`vaExportSurfaceHandle`).
    #[cfg(target_os = "linux")]
    DmaBuf {
        fourcc: u32,
        width: u32,
        height: u32,
        format: NativeSurfaceFormat,
        objects: Vec<DmaBufObject>,
        layers: Vec<DmaBufLayer>,
    },
    /// Windows DXGI shared NT handle exported from an `ID3D11Texture2D`.
    #[cfg(windows)]
    DxgiSharedHandle {
        /// Raw Win32 `HANDLE` value (closed by [`Drop`] on [`DxgiHandleGuard`]).
        handle: DxgiHandleGuard,
        width: u32,
        height: u32,
        format: NativeSurfaceFormat,
    },
    /// macOS `IOSurfaceID` backing a VideoToolbox `CVPixelBuffer`.
    #[cfg(target_os = "macos")]
    IoSurface {
        iosurface_id: u32,
        width: u32,
        height: u32,
        format: NativeSurfaceFormat,
    },
}

/// Wrapper for a Windows DXGI shared `HANDLE` (closes NT handles on drop when `owned` is true).
#[cfg(windows)]
#[derive(Debug)]
pub struct DxgiHandleGuard {
    raw: isize,
    owned: bool,
}

#[cfg(windows)]
impl DxgiHandleGuard {
    /// Wraps a Win32 DXGI shared `HANDLE`.
    #[allow(dead_code)]
    pub(crate) fn new(raw: isize, owned: bool) -> Self {
        Self { raw, owned }
    }

    /// Returns the raw Win32 `HANDLE` value for D3D12/Vulkan interop.
    pub fn as_raw(&self) -> isize {
        self.raw
    }
}

#[cfg(windows)]
impl Drop for DxgiHandleGuard {
    fn drop(&mut self) {
        if self.owned && self.raw != 0 {
            crate::windows_mf::close_shared_handle(self.raw);
        }
    }
}

/// A decoded video frame still residing in GPU memory via a native OS handle.
#[derive(Debug)]
pub struct GpuVideoFrame {
    pub handle: NativeSurfaceHandle,
    pub width: u32,
    pub height: u32,
    pub bit_depth: u8,
    pub color: ColorTags,
    pub pts: i64,
}
