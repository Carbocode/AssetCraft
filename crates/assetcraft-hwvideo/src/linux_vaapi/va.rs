//! Runtime `libva.so.2` + `libva-drm.so.2` loader and surface/buffer session via `libloading`.
//!
//! No `libva-devel` headers or `bindgen` are required at compile time; all symbols are resolved
//! dynamically at runtime so binaries remain portable across Linux distributions and `libva` versions.

#![allow(non_camel_case_types, dead_code)]

use crate::PlaybackFrame;

use std::ffi::{c_int, c_uint, c_void};
use std::fs::{File, OpenOptions};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr;
use std::sync::OnceLock;

use craft::video::frame::ColorTags;
use libloading::Library;

use crate::biplanar::{BiplanarSurface, CropRect, PlaybackSurface};
use crate::bitstream::HwCodec;
use crate::gpu_surface::{DmaBufLayer, DmaBufObject, NativeSurfaceFormat, NativeSurfaceHandle};

pub const VA_STATUS_SUCCESS: c_int = 0;
pub const VA_ENTRYPOINT_VLD: c_int = 1;
pub const VA_INVALID_ID: u32 = 0xffff_ffff;
pub const VA_INVALID_SURFACE: u32 = VA_INVALID_ID;

pub const VA_PROFILE_H264_MAIN: c_int = 6;
pub const VA_PROFILE_H264_HIGH: c_int = 7;
pub const VA_PROFILE_HEVC_MAIN: c_int = 17;
pub const VA_PROFILE_HEVC_MAIN10: c_int = 18;
pub const VA_PROFILE_VP9_PROFILE0: c_int = 19;
pub const VA_PROFILE_VP9_PROFILE2: c_int = 21;
pub const VA_PROFILE_AV1_PROFILE0: c_int = 32;

pub const VA_CONFIG_ATTRIB_RT_FORMAT: c_int = 0;
pub const VA_RT_FORMAT_YUV420: u32 = 0x0000_0001;
pub const VA_RT_FORMAT_YUV420_10: u32 = 0x0000_0100;

pub const VA_PICTURE_PARAMETER_BUFFER_TYPE: c_int = 0;
pub const VA_IQ_MATRIX_BUFFER_TYPE: c_int = 1;
pub const VA_SLICE_PARAMETER_BUFFER_TYPE: c_int = 4;
pub const VA_SLICE_DATA_BUFFER_TYPE: c_int = 5;

pub const VA_PROGRESSIVE: c_int = 0x1;

pub const VA_FOURCC_NV12: u32 = u32::from_le_bytes(*b"NV12");
pub const VA_FOURCC_P010: u32 = u32::from_le_bytes(*b"P010");

pub const VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2: u32 = 0x4000_0000;
pub const VA_EXPORT_SURFACE_READ_ONLY: u32 = 0x0001;
pub const VA_EXPORT_SURFACE_SEPARATE_LAYERS: u32 = 0x0004;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VaDrmPrimeObject {
    pub fd: c_int,
    pub size: u32,
    pub drm_format_modifier: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VaDrmPrimeLayer {
    pub drm_format: u32,
    pub num_planes: u32,
    pub object_index: [u32; 4],
    pub offset: [u32; 4],
    pub pitch: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VaDrmPrimeSurfaceDescriptor {
    pub fourcc: u32,
    pub width: u32,
    pub height: u32,
    pub num_objects: u32,
    pub objects: [VaDrmPrimeObject; 4],
    pub num_layers: u32,
    pub layers: [VaDrmPrimeLayer; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VaConfigAttrib {
    pub attrib_type: c_int,
    pub value: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VaImageFormat {
    pub fourcc: u32,
    pub byte_order: u32,
    pub bits_per_pixel: u32,
    pub depth: u32,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
    pub alpha_mask: u32,
    pub va_reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VaImage {
    pub image_id: u32,
    pub format: VaImageFormat,
    pub buf: u32,
    pub width: u16,
    pub height: u16,
    pub data_size: u32,
    pub num_planes: u32,
    pub pitches: [u32; 3],
    pub offsets: [u32; 3],
    pub num_palette_entries: i32,
    pub entry_bytes: i32,
    pub component_order: [i8; 4],
    pub va_reserved: [u32; 4],
}

type VaGetDisplayDrm = unsafe extern "C" fn(c_int) -> *mut c_void;
type VaInitialize = unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int) -> c_int;
type VaTerminate = unsafe extern "C" fn(*mut c_void) -> c_int;
type VaMaxNumProfiles = unsafe extern "C" fn(*mut c_void) -> c_int;
type VaMaxNumEntrypoints = unsafe extern "C" fn(*mut c_void) -> c_int;
type VaQueryConfigProfiles = unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int) -> c_int;
type VaQueryConfigEntrypoints =
    unsafe extern "C" fn(*mut c_void, c_int, *mut c_int, *mut c_int) -> c_int;
type VaCreateConfig =
    unsafe extern "C" fn(*mut c_void, c_int, c_int, *mut VaConfigAttrib, c_int, *mut u32) -> c_int;
type VaDestroyConfig = unsafe extern "C" fn(*mut c_void, u32) -> c_int;
type VaCreateSurfaces = unsafe extern "C" fn(
    *mut c_void,
    c_uint,
    c_uint,
    c_uint,
    *mut u32,
    c_uint,
    *mut c_void,
    c_uint,
) -> c_int;
type VaDestroySurfaces = unsafe extern "C" fn(*mut c_void, *mut u32, c_int) -> c_int;
type VaCreateContext =
    unsafe extern "C" fn(*mut c_void, u32, c_int, c_int, c_int, *mut u32, c_int, *mut u32) -> c_int;
type VaDestroyContext = unsafe extern "C" fn(*mut c_void, u32) -> c_int;
type VaCreateBuffer =
    unsafe extern "C" fn(*mut c_void, u32, c_int, c_uint, c_uint, *const c_void, *mut u32) -> c_int;
type VaDestroyBuffer = unsafe extern "C" fn(*mut c_void, u32) -> c_int;
type VaBeginPicture = unsafe extern "C" fn(*mut c_void, u32, u32) -> c_int;
type VaRenderPicture = unsafe extern "C" fn(*mut c_void, u32, *mut u32, c_int) -> c_int;
type VaEndPicture = unsafe extern "C" fn(*mut c_void, u32) -> c_int;
type VaSyncSurface = unsafe extern "C" fn(*mut c_void, u32) -> c_int;
type VaMaxNumImageFormats = unsafe extern "C" fn(*mut c_void) -> c_int;
type VaQueryImageFormats =
    unsafe extern "C" fn(*mut c_void, *mut VaImageFormat, *mut c_int) -> c_int;
type VaCreateImage =
    unsafe extern "C" fn(*mut c_void, *mut VaImageFormat, c_int, c_int, *mut VaImage) -> c_int;
type VaDestroyImage = unsafe extern "C" fn(*mut c_void, u32) -> c_int;
type VaGetImage =
    unsafe extern "C" fn(*mut c_void, u32, c_int, c_int, c_uint, c_uint, u32) -> c_int;
type VaMapBuffer = unsafe extern "C" fn(*mut c_void, u32, *mut *mut c_void) -> c_int;
type VaUnmapBuffer = unsafe extern "C" fn(*mut c_void, u32) -> c_int;
type VaExportSurfaceHandle = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *mut c_void) -> c_int;

pub struct VaApi {
    _libva: Library,
    _libva_drm: Library,
    get_display_drm: VaGetDisplayDrm,
    initialize: VaInitialize,
    terminate: VaTerminate,
    max_profiles: VaMaxNumProfiles,
    max_entrypoints: VaMaxNumEntrypoints,
    query_profiles: VaQueryConfigProfiles,
    query_entrypoints: VaQueryConfigEntrypoints,
    create_config: VaCreateConfig,
    destroy_config: VaDestroyConfig,
    create_surfaces: VaCreateSurfaces,
    destroy_surfaces: VaDestroySurfaces,
    create_context: VaCreateContext,
    destroy_context: VaDestroyContext,
    create_buffer: VaCreateBuffer,
    destroy_buffer: VaDestroyBuffer,
    begin_picture: VaBeginPicture,
    render_picture: VaRenderPicture,
    end_picture: VaEndPicture,
    sync_surface: VaSyncSurface,
    max_image_formats: VaMaxNumImageFormats,
    query_image_formats: VaQueryImageFormats,
    create_image: VaCreateImage,
    destroy_image: VaDestroyImage,
    get_image: VaGetImage,
    map_buffer: VaMapBuffer,
    unmap_buffer: VaUnmapBuffer,
    export_surface_handle: Option<VaExportSurfaceHandle>,
}

// SAFETY: `VaApi` holds immutable function pointers and loaded shared library handles.
unsafe impl Send for VaApi {}
// SAFETY: Same as above.
unsafe impl Sync for VaApi {}

static VA_API: OnceLock<Result<VaApi, String>> = OnceLock::new();

pub fn api() -> Result<&'static VaApi, String> {
    VA_API.get_or_init(load_api).as_ref().map_err(Clone::clone)
}

fn load_api() -> Result<VaApi, String> {
    // SAFETY: Loading standard Linux VA-API shared libraries.
    let libva = unsafe { Library::new("libva.so.2") }
        .map_err(|e| format!("libva.so.2 unavailable: {e}"))?;
    // SAFETY: Loading standard Linux VA-API DRM backend.
    let libva_drm = unsafe { Library::new("libva-drm.so.2") }
        .map_err(|e| format!("libva-drm.so.2 unavailable: {e}"))?;

    // SAFETY: Symbol signatures match libva 2.x C ABI.
    unsafe {
        Ok(VaApi {
            get_display_drm: *libva_drm
                .get::<VaGetDisplayDrm>(b"vaGetDisplayDRM\0")
                .map_err(|e| e.to_string())?,
            initialize: *libva
                .get::<VaInitialize>(b"vaInitialize\0")
                .map_err(|e| e.to_string())?,
            terminate: *libva
                .get::<VaTerminate>(b"vaTerminate\0")
                .map_err(|e| e.to_string())?,
            max_profiles: *libva
                .get::<VaMaxNumProfiles>(b"vaMaxNumProfiles\0")
                .map_err(|e| e.to_string())?,
            max_entrypoints: *libva
                .get::<VaMaxNumEntrypoints>(b"vaMaxNumEntrypoints\0")
                .map_err(|e| e.to_string())?,
            query_profiles: *libva
                .get::<VaQueryConfigProfiles>(b"vaQueryConfigProfiles\0")
                .map_err(|e| e.to_string())?,
            query_entrypoints: *libva
                .get::<VaQueryConfigEntrypoints>(b"vaQueryConfigEntrypoints\0")
                .map_err(|e| e.to_string())?,
            create_config: *libva
                .get::<VaCreateConfig>(b"vaCreateConfig\0")
                .map_err(|e| e.to_string())?,
            destroy_config: *libva
                .get::<VaDestroyConfig>(b"vaDestroyConfig\0")
                .map_err(|e| e.to_string())?,
            create_surfaces: *libva
                .get::<VaCreateSurfaces>(b"vaCreateSurfaces\0")
                .map_err(|e| e.to_string())?,
            destroy_surfaces: *libva
                .get::<VaDestroySurfaces>(b"vaDestroySurfaces\0")
                .map_err(|e| e.to_string())?,
            create_context: *libva
                .get::<VaCreateContext>(b"vaCreateContext\0")
                .map_err(|e| e.to_string())?,
            destroy_context: *libva
                .get::<VaDestroyContext>(b"vaDestroyContext\0")
                .map_err(|e| e.to_string())?,
            create_buffer: *libva
                .get::<VaCreateBuffer>(b"vaCreateBuffer\0")
                .map_err(|e| e.to_string())?,
            destroy_buffer: *libva
                .get::<VaDestroyBuffer>(b"vaDestroyBuffer\0")
                .map_err(|e| e.to_string())?,
            begin_picture: *libva
                .get::<VaBeginPicture>(b"vaBeginPicture\0")
                .map_err(|e| e.to_string())?,
            render_picture: *libva
                .get::<VaRenderPicture>(b"vaRenderPicture\0")
                .map_err(|e| e.to_string())?,
            end_picture: *libva
                .get::<VaEndPicture>(b"vaEndPicture\0")
                .map_err(|e| e.to_string())?,
            sync_surface: *libva
                .get::<VaSyncSurface>(b"vaSyncSurface\0")
                .map_err(|e| e.to_string())?,
            max_image_formats: *libva
                .get::<VaMaxNumImageFormats>(b"vaMaxNumImageFormats\0")
                .map_err(|e| e.to_string())?,
            query_image_formats: *libva
                .get::<VaQueryImageFormats>(b"vaQueryImageFormats\0")
                .map_err(|e| e.to_string())?,
            create_image: *libva
                .get::<VaCreateImage>(b"vaCreateImage\0")
                .map_err(|e| e.to_string())?,
            destroy_image: *libva
                .get::<VaDestroyImage>(b"vaDestroyImage\0")
                .map_err(|e| e.to_string())?,
            get_image: *libva
                .get::<VaGetImage>(b"vaGetImage\0")
                .map_err(|e| e.to_string())?,
            map_buffer: *libva
                .get::<VaMapBuffer>(b"vaMapBuffer\0")
                .map_err(|e| e.to_string())?,
            unmap_buffer: *libva
                .get::<VaUnmapBuffer>(b"vaUnmapBuffer\0")
                .map_err(|e| e.to_string())?,
            export_surface_handle: libva
                .get::<VaExportSurfaceHandle>(b"vaExportSurfaceHandle\0")
                .ok()
                .map(|s| *s),
            _libva: libva,
            _libva_drm: libva_drm,
        })
    }
}

pub fn supported_codecs() -> Vec<HwCodec> {
    let Ok(va) = api() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for index in 128..136 {
        let path = format!("/dev/dri/renderD{index}");
        let Ok(file) = OpenOptions::new().read(true).write(true).open(&path) else {
            continue;
        };
        // SAFETY: `file.as_raw_fd()` is valid for the duration of this iteration.
        let display = unsafe { (va.get_display_drm)(file.as_raw_fd()) };
        if display.is_null() {
            continue;
        }
        let mut major = 0;
        let mut minor = 0;
        // SAFETY: `display` is non-null from `vaGetDisplayDRM`.
        if unsafe { (va.initialize)(display, &mut major, &mut minor) } != VA_STATUS_SUCCESS {
            continue;
        }
        for codec in [HwCodec::H264, HwCodec::Hevc, HwCodec::Vp9, HwCodec::Av1] {
            if !found.contains(&codec) && display_supports_codec(va, display, codec) {
                found.push(codec);
            }
        }
        // SAFETY: Balances `vaInitialize`.
        let _ = unsafe { (va.terminate)(display) };
    }
    found
}

fn display_supports_codec(va: &VaApi, display: *mut c_void, codec: HwCodec) -> bool {
    let profiles: &[c_int] = match codec {
        HwCodec::H264 => &[VA_PROFILE_H264_MAIN, VA_PROFILE_H264_HIGH],
        HwCodec::Hevc => &[VA_PROFILE_HEVC_MAIN, VA_PROFILE_HEVC_MAIN10],
        HwCodec::Vp9 => &[VA_PROFILE_VP9_PROFILE0, VA_PROFILE_VP9_PROFILE2],
        HwCodec::Av1 => &[VA_PROFILE_AV1_PROFILE0],
    };
    profiles
        .iter()
        .any(|&p| display_supports_profile(va, display, p))
}

fn display_supports_profile(va: &VaApi, display: *mut c_void, target: c_int) -> bool {
    // SAFETY: `display` is an initialized VA display.
    unsafe {
        let max_p = (va.max_profiles)(display).max(0) as usize;
        let max_e = (va.max_entrypoints)(display).max(0) as usize;
        if max_p == 0 || max_e == 0 {
            return false;
        }
        let mut profiles = vec![0 as c_int; max_p];
        let mut num_p = 0;
        if (va.query_profiles)(display, profiles.as_mut_ptr(), &mut num_p) != VA_STATUS_SUCCESS {
            return false;
        }
        let count = (num_p.max(0) as usize).min(profiles.len());
        if !profiles[..count].contains(&target) {
            return false;
        }
        let mut entrypoints = vec![0 as c_int; max_e];
        let mut num_e = 0;
        if (va.query_entrypoints)(display, target, entrypoints.as_mut_ptr(), &mut num_e)
            != VA_STATUS_SUCCESS
        {
            return false;
        }
        let ecount = (num_e.max(0) as usize).min(entrypoints.len());
        entrypoints[..ecount].contains(&VA_ENTRYPOINT_VLD)
    }
}

/// Active VA-API decode session with a pool of `VASurfaceID`s and a reusable readback `VAImage`.
pub struct VaSession {
    va: &'static VaApi,
    _drm_file: File,
    display: *mut c_void,
    config: u32,
    context: u32,
    surfaces: Vec<u32>,
    readback_image: Option<VaImage>,
    width: u32,
    height: u32,
    bit_depth: u8,
}

// SAFETY: `VaSession` owns its DRM fd, VA display, config, surfaces, context, and image
// exclusively and is only ever accessed through `&mut self`.
unsafe impl Send for VaSession {}

impl VaSession {
    pub fn new(
        profile: c_int,
        width: u32,
        height: u32,
        bit_depth: u8,
        surface_count: usize,
    ) -> Result<Self, String> {
        let va = api()?;
        let rt_format = if bit_depth > 8 {
            VA_RT_FORMAT_YUV420_10
        } else {
            VA_RT_FORMAT_YUV420
        };
        let target_fourcc = if bit_depth > 8 {
            VA_FOURCC_P010
        } else {
            VA_FOURCC_NV12
        };

        for index in 128..136 {
            let path = format!("/dev/dri/renderD{index}");
            let Ok(drm_file) = OpenOptions::new().read(true).write(true).open(&path) else {
                continue;
            };
            // SAFETY: `drm_file` stays owned by `VaSession` until after `vaTerminate`.
            let display = unsafe { (va.get_display_drm)(drm_file.as_raw_fd()) };
            if display.is_null() {
                continue;
            }
            let mut major = 0;
            let mut minor = 0;
            // SAFETY: `display` is non-null.
            if unsafe { (va.initialize)(display, &mut major, &mut minor) } != VA_STATUS_SUCCESS {
                continue;
            }
            if !display_supports_profile(va, display, profile) {
                // SAFETY: Balances `vaInitialize`.
                let _ = unsafe { (va.terminate)(display) };
                continue;
            }

            let mut attrib = VaConfigAttrib {
                attrib_type: VA_CONFIG_ATTRIB_RT_FORMAT,
                value: rt_format,
            };
            let mut config = VA_INVALID_ID;
            // SAFETY: `display` is initialized; `attrib` is valid for 1 element.
            let rc = unsafe {
                (va.create_config)(
                    display,
                    profile,
                    VA_ENTRYPOINT_VLD,
                    &mut attrib,
                    1,
                    &mut config,
                )
            };
            if rc != VA_STATUS_SUCCESS {
                // SAFETY: Balances `vaInitialize`.
                let _ = unsafe { (va.terminate)(display) };
                continue;
            }

            let mut surfaces = vec![VA_INVALID_SURFACE; surface_count];
            // SAFETY: `display` is initialized; `surfaces` has `surface_count` elements.
            let rc = unsafe {
                (va.create_surfaces)(
                    display,
                    rt_format,
                    width,
                    height,
                    surfaces.as_mut_ptr(),
                    surface_count as c_uint,
                    ptr::null_mut(),
                    0,
                )
            };
            if rc != VA_STATUS_SUCCESS {
                // SAFETY: Cleans up config and display on error.
                unsafe {
                    let _ = (va.destroy_config)(display, config);
                    let _ = (va.terminate)(display);
                }
                return Err(format!("vaCreateSurfaces failed ({rc})"));
            }

            let mut context = VA_INVALID_ID;
            // SAFETY: `config` and `surfaces` are valid on `display`.
            let rc = unsafe {
                (va.create_context)(
                    display,
                    config,
                    width as c_int,
                    height as c_int,
                    VA_PROGRESSIVE,
                    surfaces.as_mut_ptr(),
                    surface_count as c_int,
                    &mut context,
                )
            };
            if rc != VA_STATUS_SUCCESS {
                // SAFETY: Cleans up surfaces, config, and display on error.
                unsafe {
                    let _ = (va.destroy_surfaces)(
                        display,
                        surfaces.as_mut_ptr(),
                        surfaces.len() as c_int,
                    );
                    let _ = (va.destroy_config)(display, config);
                    let _ = (va.terminate)(display);
                }
                return Err(format!("vaCreateContext failed ({rc})"));
            }

            let readback_image = create_readback_image(va, display, width, height, target_fourcc);
            let Ok(image) = readback_image else {
                // SAFETY: Cleans up context, surfaces, config, and display on error.
                unsafe {
                    let _ = (va.destroy_context)(display, context);
                    let _ = (va.destroy_surfaces)(
                        display,
                        surfaces.as_mut_ptr(),
                        surfaces.len() as c_int,
                    );
                    let _ = (va.destroy_config)(display, config);
                    let _ = (va.terminate)(display);
                }
                return Err(readback_image.err().unwrap_or_default());
            };

            return Ok(Self {
                va,
                _drm_file: drm_file,
                display,
                config,
                context,
                surfaces,
                readback_image: Some(image),
                width,
                height,
                bit_depth,
            });
        }

        Err("no VA-API DRM render node supports the requested profile".into())
    }

    pub fn surface_id(&self, index: usize) -> u32 {
        self.surfaces
            .get(index)
            .copied()
            .unwrap_or(VA_INVALID_SURFACE)
    }

    pub fn surface_count(&self) -> usize {
        self.surfaces.len()
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn bit_depth(&self) -> u8 {
        self.bit_depth
    }

    /// Submits picture parameter, slice parameter, and slice data buffers for `surface_index`.
    pub fn submit_picture(
        &mut self,
        surface_index: usize,
        pic_param: Param<'_>,
        slice_param: Param<'_>,
        slice_data: &[u8],
    ) -> Result<(), String> {
        self.submit_picture_with_slices(
            surface_index,
            pic_param,
            None,
            &[(slice_param, slice_data)],
        )
    }

    /// Submits a picture parameter buffer, optional IQ matrix buffer, and one or more
    /// `(slice_param, slice_data)` pairs for `surface_index`.
    pub fn submit_picture_with_slices(
        &mut self,
        surface_index: usize,
        pic_param: Param<'_>,
        iq_matrix: Option<Param<'_>>,
        slices: &[(Param<'_>, &[u8])],
    ) -> Result<(), String> {
        let surface = self.surface_id(surface_index);
        if surface == VA_INVALID_SURFACE {
            return Err("invalid VA-API surface index".into());
        }
        if slices.is_empty() {
            return Err("VA-API picture submission requires at least one slice".into());
        }

        let mut bufs = Vec::with_capacity(2 + slices.len() * 2);
        let create_buf = |buf_type: c_int, data: Param<'_>| -> Result<u32, String> {
            let mut id = VA_INVALID_ID;
            // SAFETY: `self.display` and `self.context` are valid; `data` is borrowed through this synchronous native copy.
            let rc = unsafe {
                (self.va.create_buffer)(
                    self.display,
                    self.context,
                    buf_type,
                    c_uint::try_from(data.size).map_err(|_| "VA buffer too large")?,
                    1,
                    data.ptr.cast(),
                    &mut id,
                )
            };
            if rc != VA_STATUS_SUCCESS {
                return Err(format!("vaCreateBuffer({buf_type}) failed ({rc})"));
            }
            Ok(id)
        };

        let result = (|| -> Result<(), String> {
            bufs.push(create_buf(VA_PICTURE_PARAMETER_BUFFER_TYPE, pic_param)?);
            if let Some(iq) = iq_matrix {
                bufs.push(create_buf(VA_IQ_MATRIX_BUFFER_TYPE, iq)?);
            }
            for &(sp, sd) in slices {
                bufs.push(create_buf(VA_SLICE_PARAMETER_BUFFER_TYPE, sp)?);
                bufs.push(create_buf(VA_SLICE_DATA_BUFFER_TYPE, Param::new(sd))?);
            }

            // SAFETY: `self.display`, `self.context`, and `surface` are valid.
            let rc_begin = unsafe { (self.va.begin_picture)(self.display, self.context, surface) };
            if rc_begin != VA_STATUS_SUCCESS {
                return Err(format!("vaBeginPicture failed ({rc_begin})"));
            }

            // SAFETY: `bufs` contains valid VA buffer IDs.
            let rc_render = unsafe {
                (self.va.render_picture)(
                    self.display,
                    self.context,
                    bufs.as_mut_ptr(),
                    bufs.len() as c_int,
                )
            };
            // SAFETY: Always pair `vaBeginPicture` with `vaEndPicture`.
            let rc_end = unsafe { (self.va.end_picture)(self.display, self.context) };

            if rc_render != VA_STATUS_SUCCESS {
                return Err(format!("vaRenderPicture failed ({rc_render})"));
            }
            if rc_end != VA_STATUS_SUCCESS {
                return Err(format!("vaEndPicture failed ({rc_end})"));
            }
            Ok(())
        })();

        self.destroy_buffers(&bufs);
        result
    }

    /// Waits for `surface_index` to finish decoding and stages the visible biplanar rows.
    pub fn readback_surface(
        &mut self,
        surface_index: usize,
        display_width: u32,
        display_height: u32,
        color: ColorTags,
        pts: i64,
    ) -> Result<PlaybackFrame, String> {
        let surface = self.surface_id(surface_index);
        if surface == VA_INVALID_SURFACE {
            return Err("invalid VA-API surface index for readback".into());
        }
        let image = self.readback_image.ok_or("VA-API readback image missing")?;

        // SAFETY: Synchronizing GPU decode work on `surface`.
        let rc = unsafe { (self.va.sync_surface)(self.display, surface) };
        if rc != VA_STATUS_SUCCESS {
            return Err(format!("vaSyncSurface failed ({rc})"));
        }

        // SAFETY: Copies decoded surface into the linear `VAImage` buffer.
        let rc = unsafe {
            (self.va.get_image)(
                self.display,
                surface,
                0,
                0,
                self.width,
                self.height,
                image.image_id,
            )
        };
        if rc != VA_STATUS_SUCCESS {
            return Err(format!("vaGetImage failed ({rc})"));
        }

        let mut mapped: *mut c_void = ptr::null_mut();
        // SAFETY: Maps `image.buf` for CPU reading.
        let rc = unsafe { (self.va.map_buffer)(self.display, image.buf, &mut mapped) };
        if rc != VA_STATUS_SUCCESS || mapped.is_null() {
            return Err(format!("vaMapBuffer failed ({rc})"));
        }

        let res = (|| {
            if image.num_planes < 2 {
                return Err(format!(
                    "unexpected VAImage plane count {}",
                    image.num_planes
                ));
            }
            let total_size = image.data_size as usize;
            // SAFETY: `mapped` is valid for `image.data_size` bytes while mapped.
            let bytes = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), total_size) };
            let y_off = image.offsets[0] as usize;
            let uv_off = image.offsets[1] as usize;
            let y_slice = bytes.get(y_off..).ok_or("VAImage Y offset out of bounds")?;
            let uv_slice = bytes
                .get(uv_off..)
                .ok_or("VAImage UV offset out of bounds")?;

            let surface_view = BiplanarSurface {
                y_plane: y_slice,
                y_stride: image.pitches[0] as usize,
                uv_plane: uv_slice,
                uv_stride: image.pitches[1] as usize,
                coded_width: self.width,
                coded_height: self.height,
                crop: CropRect::full(
                    display_width.min(self.width),
                    display_height.min(self.height),
                ),
                color,
                pts,
            };
            PlaybackSurface::stage(&surface_view, self.bit_depth > 8)
        })();

        // SAFETY: Balances the successful `vaMapBuffer` above.
        let _ = unsafe { (self.va.unmap_buffer)(self.display, image.buf) };
        res
    }

    /// Exports a decoded VA surface as zero-copy Linux DRM PRIME DMA-BUF file descriptors
    /// (`VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2`).
    pub fn export_surface_dmabuf(&self, surface_idx: usize) -> Result<NativeSurfaceHandle, String> {
        let export_fn = self
            .va
            .export_surface_handle
            .ok_or("libva does not expose vaExportSurfaceHandle")?;
        let surface_id = self.surface_id(surface_idx);
        // SAFETY: `surface_id` belongs to `self.display`.
        let rc = unsafe { (self.va.sync_surface)(self.display, surface_id) };
        if rc != VA_STATUS_SUCCESS {
            return Err(format!("vaSyncSurface failed before DMA-BUF export ({rc})"));
        }
        // SAFETY: Plain C struct zero-initialization for `VADRMPRIMESurfaceDescriptor`.
        let mut desc: VaDrmPrimeSurfaceDescriptor = unsafe { std::mem::zeroed() };
        // SAFETY: `self.display` and `surface_id` are valid; `desc` matches `DRM_PRIME_2`.
        let rc = unsafe {
            export_fn(
                self.display,
                surface_id,
                VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
                VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_SEPARATE_LAYERS,
                (&mut desc as *mut VaDrmPrimeSurfaceDescriptor).cast::<c_void>(),
            )
        };
        if rc != VA_STATUS_SUCCESS {
            return Err(format!("vaExportSurfaceHandle(DRM_PRIME_2) failed ({rc})"));
        }

        let mut objects = Vec::new();
        for obj in desc.objects.iter().take((desc.num_objects as usize).min(4)) {
            if obj.fd < 0 {
                return Err("vaExportSurfaceHandle returned negative DMA-BUF fd".into());
            }
            // SAFETY: `vaExportSurfaceHandle` transfers ownership of each exported DRM PRIME fd.
            let fd = unsafe { OwnedFd::from_raw_fd(obj.fd) };
            objects.push(DmaBufObject {
                fd,
                size: obj.size,
                modifier: obj.drm_format_modifier,
            });
        }
        let mut layers = Vec::new();
        for layer in desc.layers.iter().take((desc.num_layers as usize).min(4)) {
            layers.push(DmaBufLayer {
                drm_format: layer.drm_format,
                object_index: layer.object_index[0],
                offset: layer.offset[0],
                pitch: layer.pitch[0],
            });
        }
        let format = if desc.fourcc == VA_FOURCC_P010 || self.bit_depth > 8 {
            NativeSurfaceFormat::P010
        } else {
            NativeSurfaceFormat::Nv12
        };

        Ok(NativeSurfaceHandle::DmaBuf {
            fourcc: desc.fourcc,
            width: desc.width,
            height: desc.height,
            format,
            objects,
            layers,
        })
    }

    fn destroy_buffers(&self, bufs: &[u32]) {
        for &id in bufs {
            if id != VA_INVALID_ID {
                // SAFETY: `id` was created on `self.display`.
                let _ = unsafe { (self.va.destroy_buffer)(self.display, id) };
            }
        }
    }
}

impl Drop for VaSession {
    fn drop(&mut self) {
        // SAFETY: Destroys VA resources in reverse creation order while `self._drm_file` is still open.
        unsafe {
            if let Some(image) = self.readback_image.take() {
                let _ = (self.va.destroy_image)(self.display, image.image_id);
            }
            if self.context != VA_INVALID_ID {
                let _ = (self.va.destroy_context)(self.display, self.context);
            }
            if !self.surfaces.is_empty() {
                let _ = (self.va.destroy_surfaces)(
                    self.display,
                    self.surfaces.as_mut_ptr(),
                    self.surfaces.len() as c_int,
                );
            }
            if self.config != VA_INVALID_ID {
                let _ = (self.va.destroy_config)(self.display, self.config);
            }
            let _ = (self.va.terminate)(self.display);
        }
    }
}

fn create_readback_image(
    va: &VaApi,
    display: *mut c_void,
    width: u32,
    height: u32,
    target_fourcc: u32,
) -> Result<VaImage, String> {
    // SAFETY: `display` is initialized; querying supported image formats.
    let max_fmt = unsafe { (va.max_image_formats)(display) }.max(0) as usize;
    if max_fmt == 0 {
        return Err("VA-API reported zero image formats".into());
    }
    let zero_fmt: VaImageFormat =
        // SAFETY: Plain C struct where zero-initialization is valid.
        unsafe { std::mem::zeroed() };
    let mut formats = vec![zero_fmt; max_fmt];
    let mut num_fmt = 0;
    // SAFETY: `formats` has space for `max_fmt` entries.
    let rc = unsafe { (va.query_image_formats)(display, formats.as_mut_ptr(), &mut num_fmt) };
    if rc != VA_STATUS_SUCCESS {
        return Err(format!("vaQueryImageFormats failed ({rc})"));
    }
    let count = (num_fmt.max(0) as usize).min(formats.len());
    let mut chosen = formats[..count]
        .iter()
        .copied()
        .find(|f| f.fourcc == target_fourcc)
        .ok_or_else(|| format!("VA-API does not support readback fourcc 0x{target_fourcc:08x}"))?;

    let mut image: VaImage =
        // SAFETY: Plain C struct where zero-initialization is valid.
        unsafe { std::mem::zeroed() };
    // SAFETY: Creating a `VAImage` matching `chosen` format and frame size.
    let rc = unsafe {
        (va.create_image)(
            display,
            &mut chosen,
            width as c_int,
            height as c_int,
            &mut image,
        )
    };
    if rc != VA_STATUS_SUCCESS {
        return Err(format!("vaCreateImage failed ({rc})"));
    }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn va_export_dmabuf_surface_works_on_supported_gpu() {
        let codecs = supported_codecs();
        let profile = if codecs.contains(&HwCodec::Vp9) {
            VA_PROFILE_VP9_PROFILE0
        } else if codecs.contains(&HwCodec::Av1) {
            VA_PROFILE_AV1_PROFILE0
        } else {
            return;
        };
        let session = VaSession::new(profile, 64, 64, 8, 2).expect("VA session opens");
        let handle = session
            .export_surface_dmabuf(0)
            .expect("vaExportSurfaceHandle(DRM_PRIME_2) succeeds");
        match handle {
            NativeSurfaceHandle::DmaBuf {
                width,
                height,
                objects,
                layers,
                ..
            } => {
                assert!(width >= 64 && height >= 64);
                assert!(!objects.is_empty(), "expected at least 1 DMA-BUF object");
                assert!(!layers.is_empty(), "expected at least 1 DMA-BUF layer");
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Param<'a> {
    ptr: *const u8,
    size: usize,
    lifetime: std::marker::PhantomData<&'a ()>,
}
impl<'a> Param<'a> {
    pub(super) fn new<T: ?Sized>(value: &'a T) -> Self {
        Self {
            ptr: std::ptr::from_ref(value).cast(),
            size: std::mem::size_of_val(value),
            lifetime: std::marker::PhantomData,
        }
    }
}

#[test]
fn typed_parameters_borrow_native_layout_without_reading_padding() {
    #[repr(C)]
    struct Padded {
        a: u8,
        b: u32,
    }
    let value = Padded { a: 1, b: 2 };
    let p = Param::new(&value);
    assert_eq!(p.size, std::mem::size_of::<Padded>());
    assert_eq!(p.ptr, std::ptr::from_ref(&value).cast::<u8>());
    assert_eq!(Param::new(&[1u8, 2, 3][..]).size, 3);
}
