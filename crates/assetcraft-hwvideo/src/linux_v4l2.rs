//! Linux V4L2 Memory-to-Memory (M2M) stateful hardware video decoder.
//!
//! Targets Linux ARM64 SoCs (Raspberry Pi 4/5 `bcm2835-codec`, Qualcomm Venus, Rockchip MPP/V4L2,
//! Samsung MFC, NXP i.MX) and any Linux host exposing a `/dev/video*` stateful M2M decoder node.
//!
//! Uses direct Linux `ioctl` / `mmap` / `poll` syscalls with zero compile-time C headers or
//! `bindgen`, and cleanly reports empty capabilities when no V4L2 M2M decoder node is present.

use crate::PlaybackFrame;

use std::ffi::{c_int, c_long, c_ulong, c_void};
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::ptr;

use craft::video::frame::ColorTags;

use crate::HardwareBackend;
use crate::HwDecoder;
use crate::biplanar::{BiplanarSurface, CropRect, PlaybackSurface};
use crate::bitstream::{HwCodec, StreamSpec};

const O_NONBLOCK: c_int = 0x800;
const PROT_READ: c_int = 1;
const PROT_WRITE: c_int = 2;
const MAP_SHARED: c_int = 1;
const MAP_FAILED: *mut c_void = !0usize as *mut c_void;
const POLLIN: i16 = 0x0001;

const V4L2_CAP_VIDEO_M2M_MPLANE: u32 = 0x0000_8000;
const V4L2_CAP_VIDEO_M2M: u32 = 0x0000_4000;
const V4L2_CAP_DEVICE_CAPS: u32 = 0x8000_0000;
const V4L2_CAP_STREAMING: u32 = 0x0400_0000;

const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const V4L2_BUF_TYPE_VIDEO_OUTPUT: u32 = 2;
const V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE: u32 = 9;
const V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE: u32 = 10;

const V4L2_MEMORY_MMAP: u32 = 1;
const V4L2_FIELD_NONE: u32 = 1;
const V4L2_BUF_FLAG_LAST: u32 = 0x0010_0000;
const V4L2_DEC_CMD_STOP: u32 = 1;

const OUTPUT_BUF_COUNT: u32 = 4;
const CAPTURE_BUF_COUNT: u32 = 6;

const fn fourcc(code: [u8; 4]) -> u32 {
    u32::from_le_bytes(code)
}

const V4L2_PIX_FMT_NV12: u32 = fourcc(*b"NV12");
const V4L2_PIX_FMT_NV12M: u32 = fourcc(*b"NM12");
const V4L2_PIX_FMT_H264: u32 = fourcc(*b"H264");
const V4L2_PIX_FMT_HEVC: u32 = fourcc(*b"HEVC");
const V4L2_PIX_FMT_VP9: u32 = fourcc(*b"VP90");
const V4L2_PIX_FMT_AV1: u32 = fourcc(*b"AV01");

const IOC_WRITE: c_ulong = 1;
const IOC_READ: c_ulong = 2;

const fn ioc(dir: c_ulong, ty: u8, nr: u8, size: usize) -> c_ulong {
    (dir << 30) | ((size as c_ulong) << 16) | ((ty as c_ulong) << 8) | (nr as c_ulong)
}

const fn ior<T>(ty: u8, nr: u8) -> c_ulong {
    ioc(IOC_READ, ty, nr, std::mem::size_of::<T>())
}

const fn iow<T>(ty: u8, nr: u8) -> c_ulong {
    ioc(IOC_WRITE, ty, nr, std::mem::size_of::<T>())
}

const fn iowr<T>(ty: u8, nr: u8) -> c_ulong {
    ioc(IOC_READ | IOC_WRITE, ty, nr, std::mem::size_of::<T>())
}

const VIDIOC_QUERYCAP: c_ulong = ior::<V4l2Capability>(b'V', 0);
const VIDIOC_ENUM_FMT: c_ulong = iowr::<V4l2FmtDesc>(b'V', 2);
const VIDIOC_G_FMT: c_ulong = iowr::<V4l2Format>(b'V', 4);
const VIDIOC_S_FMT: c_ulong = iowr::<V4l2Format>(b'V', 5);
const VIDIOC_REQBUFS: c_ulong = iowr::<V4l2RequestBuffers>(b'V', 8);
const VIDIOC_QUERYBUF: c_ulong = iowr::<V4l2Buffer>(b'V', 9);
const VIDIOC_QBUF: c_ulong = iowr::<V4l2Buffer>(b'V', 15);
const VIDIOC_DQBUF: c_ulong = iowr::<V4l2Buffer>(b'V', 17);
const VIDIOC_STREAMON: c_ulong = iow::<u32>(b'V', 18);
const VIDIOC_STREAMOFF: c_ulong = iow::<u32>(b'V', 19);
const VIDIOC_DECODER_CMD: c_ulong = iowr::<V4l2DecoderCmd>(b'V', 96);

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Timeval {
    tv_sec: c_long,
    tv_usec: c_long,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2FmtDesc {
    index: u32,
    buf_type: u32,
    flags: u32,
    description: [u8; 32],
    pixelformat: u32,
    mbus_code: u32,
    reserved: [u32; 3],
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct V4l2PlanePixFormat {
    sizeimage: u32,
    bytesperline: u32,
    reserved: [u16; 6],
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct V4l2PixFormatMplane {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    colorspace: u32,
    plane_fmt: [V4l2PlanePixFormat; 8],
    num_planes: u8,
    flags: u8,
    ycbcr_enc: u8,
    quantization: u8,
    xfer_func: u8,
    reserved: [u8; 7],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_field: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
union V4l2FormatUnion {
    pix: V4l2PixFormat,
    pix_mp: V4l2PixFormatMplane,
    raw_data: [u8; 200],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Format {
    buf_type: u32,
    #[cfg(target_pointer_width = "64")]
    _pad: u32,
    fmt: V4l2FormatUnion,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2RequestBuffers {
    count: u32,
    buf_type: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
union V4l2PlaneM {
    mem_offset: u32,
    userptr: c_ulong,
    fd: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Plane {
    bytesused: u32,
    length: u32,
    m: V4l2PlaneM,
    data_offset: u32,
    reserved: [u32; 11],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Timecode {
    kind: u32,
    flags: u32,
    frames: u8,
    seconds: u8,
    minutes: u8,
    hours: u8,
    userbits: [u8; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
union V4l2BufferM {
    offset: u32,
    userptr: c_ulong,
    planes: *mut V4l2Plane,
    fd: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Buffer {
    index: u32,
    buf_type: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    timestamp: Timeval,
    timecode: V4l2Timecode,
    sequence: u32,
    memory: u32,
    m: V4l2BufferM,
    length: u32,
    reserved2: u32,
    request_fd: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2DecoderCmd {
    cmd: u32,
    flags: u32,
    raw: [u32; 16],
}

unsafe extern "C" {
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    fn mmap(
        addr: *mut c_void,
        length: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: c_long,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, length: usize) -> c_int;
    fn poll(fds: *mut PollFd, nfds: c_ulong, timeout: c_int) -> c_int;
}

fn codec_to_fourcc(codec: HwCodec) -> u32 {
    match codec {
        HwCodec::H264 => V4L2_PIX_FMT_H264,
        HwCodec::Hevc => V4L2_PIX_FMT_HEVC,
        HwCodec::Vp9 => V4L2_PIX_FMT_VP9,
        HwCodec::Av1 => V4L2_PIX_FMT_AV1,
    }
}

fn fourcc_to_codec(fmt: u32) -> Option<HwCodec> {
    match fmt {
        V4L2_PIX_FMT_H264 => Some(HwCodec::H264),
        V4L2_PIX_FMT_HEVC => Some(HwCodec::Hevc),
        V4L2_PIX_FMT_VP9 => Some(HwCodec::Vp9),
        V4L2_PIX_FMT_AV1 => Some(HwCodec::Av1),
        _ => None,
    }
}

struct DeviceMatch {
    path: PathBuf,
    mplane: bool,
    capture_fourcc: u32,
    codecs: Vec<HwCodec>,
}

fn open_v4l2_node(path: &std::path::Path) -> Option<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(O_NONBLOCK)
        .open(path)
        .ok()
}

fn query_device(path: PathBuf) -> Option<DeviceMatch> {
    let file = open_v4l2_node(&path)?;
    let fd = file.as_raw_fd();
    // SAFETY: Plain C struct zero-initialization for `VIDIOC_QUERYCAP`.
    let mut cap: V4l2Capability = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is an open V4L2 device descriptor and `cap` matches `VIDIOC_QUERYCAP`.
    if unsafe { ioctl(fd, VIDIOC_QUERYCAP, &mut cap) } < 0 {
        return None;
    }
    let caps = if (cap.capabilities & V4L2_CAP_DEVICE_CAPS) != 0 {
        cap.device_caps
    } else {
        cap.capabilities
    };
    if (caps & V4L2_CAP_STREAMING) == 0 {
        return None;
    }
    let mplane = (caps & V4L2_CAP_VIDEO_M2M_MPLANE) != 0;
    if !mplane && (caps & V4L2_CAP_VIDEO_M2M) == 0 {
        return None;
    }

    let out_type = if mplane {
        V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE
    } else {
        V4L2_BUF_TYPE_VIDEO_OUTPUT
    };
    let cap_type = if mplane {
        V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE
    } else {
        V4L2_BUF_TYPE_VIDEO_CAPTURE
    };

    let mut codecs = Vec::new();
    for idx in 0..64u32 {
        // SAFETY: Plain C struct zero-initialization for `VIDIOC_ENUM_FMT`.
        let mut desc: V4l2FmtDesc = unsafe { std::mem::zeroed() };
        desc.index = idx;
        desc.buf_type = out_type;
        // SAFETY: `fd` is open and `desc` matches `VIDIOC_ENUM_FMT`.
        if unsafe { ioctl(fd, VIDIOC_ENUM_FMT, &mut desc) } < 0 {
            break;
        }
        if let Some(codec) = fourcc_to_codec(desc.pixelformat)
            && !codecs.contains(&codec)
        {
            codecs.push(codec);
        }
    }
    if codecs.is_empty() {
        return None;
    }

    let mut capture_fourcc = 0u32;
    for idx in 0..64u32 {
        // SAFETY: Plain C struct zero-initialization for `VIDIOC_ENUM_FMT`.
        let mut desc: V4l2FmtDesc = unsafe { std::mem::zeroed() };
        desc.index = idx;
        desc.buf_type = cap_type;
        // SAFETY: `fd` is open and `desc` matches `VIDIOC_ENUM_FMT`.
        if unsafe { ioctl(fd, VIDIOC_ENUM_FMT, &mut desc) } < 0 {
            break;
        }
        if desc.pixelformat == V4L2_PIX_FMT_NV12 || desc.pixelformat == V4L2_PIX_FMT_NV12M {
            capture_fourcc = desc.pixelformat;
            if desc.pixelformat == V4L2_PIX_FMT_NV12 {
                break;
            }
        }
    }
    if capture_fourcc == 0 {
        return None;
    }

    Some(DeviceMatch {
        path,
        mplane,
        capture_fourcc,
        codecs,
    })
}

fn scan_v4l2_decoders() -> Vec<DeviceMatch> {
    let mut matches = Vec::new();
    for idx in 0..32u32 {
        let path = PathBuf::from(format!("/dev/video{idx}"));
        if path.exists()
            && let Some(dev) = query_device(path)
        {
            matches.push(dev);
        }
    }
    matches
}

pub fn supported_codecs() -> Vec<HwCodec> {
    let mut out = Vec::new();
    for dev in scan_v4l2_decoders() {
        for codec in dev.codecs {
            if !out.contains(&codec) {
                out.push(codec);
            }
        }
    }
    out
}

struct MappedPlane {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: `MappedPlane` owns a kernel `mmap` region exclusively tied to `V4l2Decoder` (not aliased).
unsafe impl Send for MappedPlane {}

impl Drop for MappedPlane {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.len > 0 {
            // SAFETY: `self.ptr` and `self.len` come from a successful `mmap` call.
            unsafe {
                munmap(self.ptr.cast::<c_void>(), self.len);
            }
        }
    }
}

struct MappedBuffer {
    planes: Vec<MappedPlane>,
    queued: bool,
}

pub struct V4l2Decoder {
    file: File,
    mplane: bool,
    out_type: u32,
    cap_type: u32,
    timestamps: crate::Timestamps,
    spec: StreamSpec,
    coded_width: u32,
    coded_height: u32,
    y_stride: usize,
    uv_stride: usize,
    out_bufs: Vec<MappedBuffer>,
    cap_bufs: Vec<MappedBuffer>,
    sent_param_sets: bool,
    color: ColorTags,
}

impl V4l2Decoder {
    pub fn new(spec: &StreamSpec) -> Result<Self, String> {
        if spec.bit_depth != 8 {
            return Err(format!(
                "V4L2 M2M currently supports 8-bit 4:2:0 (got {}-bit)",
                spec.bit_depth
            ));
        }
        let dev = scan_v4l2_decoders()
            .into_iter()
            .find(|d| d.codecs.contains(&spec.codec))
            .ok_or("no Linux V4L2 M2M stateful decoder node for codec")?;
        let file = open_v4l2_node(&dev.path)
            .ok_or_else(|| format!("failed to open {}", dev.path.display()))?;
        let fd = file.as_raw_fd();
        let out_type = if dev.mplane {
            V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE
        } else {
            V4L2_BUF_TYPE_VIDEO_OUTPUT
        };
        let cap_type = if dev.mplane {
            V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE
        } else {
            V4L2_BUF_TYPE_VIDEO_CAPTURE
        };

        let width = spec.width.max(16);
        let height = spec.height.max(16);
        let out_size = (width as usize * height as usize * 3 / 2).max(1 << 20) as u32;

        // 1. Configure OUTPUT (compressed bitstream) format.
        // SAFETY: Plain C struct zero-initialization for `VIDIOC_S_FMT`.
        let mut out_fmt: V4l2Format = unsafe { std::mem::zeroed() };
        out_fmt.buf_type = out_type;
        if dev.mplane {
            // SAFETY: `out_fmt` is zero-initialized and `dev.mplane` selects `pix_mp`.
            let mp = unsafe { &mut out_fmt.fmt.pix_mp };
            mp.width = width;
            mp.height = height;
            mp.pixelformat = codec_to_fourcc(spec.codec);
            mp.field = V4L2_FIELD_NONE;
            mp.num_planes = 1;
            mp.plane_fmt[0].sizeimage = out_size;
        } else {
            // SAFETY: `out_fmt` is zero-initialized and `!dev.mplane` selects `pix`.
            let p = unsafe { &mut out_fmt.fmt.pix };
            p.width = width;
            p.height = height;
            p.pixelformat = codec_to_fourcc(spec.codec);
            p.field = V4L2_FIELD_NONE;
            p.sizeimage = out_size;
        }
        // SAFETY: `fd` is open and `out_fmt` matches `VIDIOC_S_FMT`.
        if unsafe { ioctl(fd, VIDIOC_S_FMT, &mut out_fmt) } < 0 {
            return Err("V4L2 VIDIOC_S_FMT(OUTPUT) failed".into());
        }

        // 2. Configure CAPTURE (NV12/NM12) format.
        // SAFETY: Plain C struct zero-initialization for `VIDIOC_S_FMT`.
        let mut cap_fmt: V4l2Format = unsafe { std::mem::zeroed() };
        cap_fmt.buf_type = cap_type;
        if dev.mplane {
            cap_fmt.fmt.pix_mp.width = width;
            cap_fmt.fmt.pix_mp.height = height;
            cap_fmt.fmt.pix_mp.pixelformat = dev.capture_fourcc;
            cap_fmt.fmt.pix_mp.field = V4L2_FIELD_NONE;
            cap_fmt.fmt.pix_mp.num_planes = if dev.capture_fourcc == V4L2_PIX_FMT_NV12M {
                2
            } else {
                1
            };
        } else {
            cap_fmt.fmt.pix.width = width;
            cap_fmt.fmt.pix.height = height;
            cap_fmt.fmt.pix.pixelformat = dev.capture_fourcc;
            cap_fmt.fmt.pix.field = V4L2_FIELD_NONE;
        }
        // SAFETY: `fd` is open and `cap_fmt` matches `VIDIOC_S_FMT`.
        if unsafe { ioctl(fd, VIDIOC_S_FMT, &mut cap_fmt) } < 0 {
            return Err("V4L2 VIDIOC_S_FMT(CAPTURE) failed".into());
        }

        // SAFETY: `fd` is open and `cap_fmt` matches `VIDIOC_G_FMT`.
        let _ = unsafe { ioctl(fd, VIDIOC_G_FMT, &mut cap_fmt) };
        let (coded_width, coded_height, y_stride, uv_stride) = if dev.mplane {
            // SAFETY: `dev.mplane` selects `pix_mp` union variant.
            let mp = unsafe { cap_fmt.fmt.pix_mp };
            if mp.pixelformat != dev.capture_fourcc
                || mp.num_planes
                    != if mp.pixelformat == V4L2_PIX_FMT_NV12M {
                        2
                    } else {
                        1
                    }
            {
                return Err("unexpected V4L2 capture layout".into());
            }
            let cw = mp.width.max(width);
            let ch = mp.height.max(height);
            let ys = (mp.plane_fmt[0].bytesperline as usize).max(cw as usize);
            let uvs = if mp.num_planes >= 2 {
                (mp.plane_fmt[1].bytesperline as usize).max(cw as usize)
            } else {
                ys
            };
            (cw, ch, ys, uvs)
        } else {
            // SAFETY: `!dev.mplane` selects `pix` union variant.
            let p = unsafe { cap_fmt.fmt.pix };
            if p.pixelformat != V4L2_PIX_FMT_NV12 {
                return Err("unexpected V4L2 capture format".into());
            }
            let cw = p.width.max(width);
            let ch = p.height.max(height);
            let ys = (p.bytesperline as usize).max(cw as usize);
            (cw, ch, ys, ys)
        };

        let out_bufs = alloc_mmap_queue(fd, out_type, dev.mplane, OUTPUT_BUF_COUNT, 1)?;
        let cap_planes = if dev.mplane && dev.capture_fourcc == V4L2_PIX_FMT_NV12M {
            2
        } else {
            1
        };
        let mut cap_bufs =
            alloc_mmap_queue(fd, cap_type, dev.mplane, CAPTURE_BUF_COUNT, cap_planes)?;

        for (idx, buf) in cap_bufs.iter_mut().enumerate() {
            qbuf(
                fd,
                cap_type,
                dev.mplane,
                idx as u32,
                capture_usage(buf.planes.len())?,
                0,
            )?;
            buf.queued = true;
        }

        let mut ot = out_type;
        // SAFETY: `fd` is open and `ot` is a valid V4L2 buffer type.
        if unsafe { ioctl(fd, VIDIOC_STREAMON, &mut ot) } < 0 {
            return Err("V4L2 VIDIOC_STREAMON(OUTPUT) failed".into());
        }
        let mut ct = cap_type;
        // SAFETY: `fd` is open and `ct` is a valid V4L2 buffer type.
        if unsafe { ioctl(fd, VIDIOC_STREAMON, &mut ct) } < 0 {
            // SAFETY: Best-effort cleanup of OUTPUT stream on partial startup failure.
            unsafe {
                ioctl(fd, VIDIOC_STREAMOFF, &mut ot);
            }
            return Err("V4L2 VIDIOC_STREAMON(CAPTURE) failed".into());
        }

        Ok(Self {
            file,
            mplane: dev.mplane,
            out_type,
            cap_type,
            timestamps: Default::default(),
            spec: spec.clone(),
            coded_width,
            coded_height,
            y_stride,
            uv_stride,
            out_bufs,
            cap_bufs,
            sent_param_sets: false,
            color: spec.color,
        })
    }

    fn reclaim_output_buffers(&mut self) {
        let fd = self.file.as_raw_fd();
        while let Some(Dequeued { idx, .. }) = dqbuf(fd, self.out_type, self.mplane, 1) {
            if let Some(buf) = self.out_bufs.get_mut(idx as usize) {
                buf.queued = false;
            }
        }
    }

    fn drain_capture(
        &mut self,
        timeout_ms: c_int,
        out: &mut Vec<PlaybackFrame>,
    ) -> Result<bool, String> {
        let fd = self.file.as_raw_fd();
        let mut saw_last = false;
        let mut pfd = PollFd {
            fd,
            events: POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` points to a valid `PollFd` with an open descriptor.
        let ready = unsafe { poll(&mut pfd, 1, timeout_ms) };
        if ready <= 0 {
            return Ok(false);
        }
        let count = self
            .cap_bufs
            .first()
            .ok_or("missing capture buffers")?
            .planes
            .len();
        while let Some(Dequeued {
            idx,
            flags,
            pts,
            planes,
        }) = dqbuf(fd, self.cap_type, self.mplane, count)
        {
            if let Some(buf) = self.cap_bufs.get_mut(idx as usize) {
                buf.queued = false;
                let last = flags & V4L2_BUF_FLAG_LAST != 0;
                if !last || planes[0].bytesused != 0 {
                    let exact = self
                        .timestamps
                        .take(pts)
                        .ok_or("unmatched V4L2 timestamp")?;
                    out.push(self.read_capture_buffer(idx as usize, exact, &planes)?);
                }
                if last {
                    saw_last = true;
                    break;
                } else {
                    qbuf(
                        fd,
                        self.cap_type,
                        self.mplane,
                        idx,
                        capture_usage(count)?,
                        0,
                    )?;
                    self.cap_bufs[idx as usize].queued = true;
                }
            }
        }
        Ok(saw_last)
    }

    fn read_capture_buffer(
        &self,
        idx: usize,
        pts: i64,
        planes: &[V4l2Plane; 2],
    ) -> Result<PlaybackFrame, String> {
        let buf = self.cap_bufs.get(idx).ok_or("invalid capture index")?;
        let payload = |i: usize| -> Result<&[u8], String> {
            let plane = &buf.planes[i];
            let range = payload_range(plane.len, planes[i].data_offset, planes[i].bytesused)?;
            // SAFETY: The buffer is dequeued, the range lies inside the live mapping,
            // and staging finishes before the next QBUF.
            Ok(unsafe { std::slice::from_raw_parts(plane.ptr.add(range.start), range.len()) })
        };
        let y = payload(0)?;
        let (y_slice, uv_slice) = if buf.planes.len() == 2 {
            (y, payload(1)?)
        } else {
            let offset = self
                .y_stride
                .checked_mul(self.coded_height as usize)
                .ok_or("NV12 overflow")?;
            y.split_at_checked(offset).ok_or("short NV12 capture")?
        };
        PlaybackSurface::stage(
            &BiplanarSurface {
                y_plane: y_slice,
                y_stride: self.y_stride,
                uv_plane: uv_slice,
                uv_stride: self.uv_stride,
                coded_width: self.coded_width,
                coded_height: self.coded_height,
                crop: CropRect {
                    left: 0,
                    top: 0,
                    width: self.spec.width.min(self.coded_width),
                    height: self.spec.height.min(self.coded_height),
                },
                color: self.color,
                pts,
            },
            false,
        )
    }
}

impl Drop for V4l2Decoder {
    fn drop(&mut self) {
        let fd = self.file.as_raw_fd();
        let mut ot = self.out_type;
        let mut ct = self.cap_type;
        // SAFETY: Best-effort V4L2 stream teardown before `MappedPlane::drop` unmaps buffers.
        unsafe {
            ioctl(fd, VIDIOC_STREAMOFF, &mut ot);
            ioctl(fd, VIDIOC_STREAMOFF, &mut ct);
        }
    }
}

impl HwDecoder for V4l2Decoder {
    fn backend(&self) -> HardwareBackend {
        HardwareBackend::V4l2
    }

    fn decode_playback(&mut self, packet: &[u8], pts: i64) -> Result<Vec<PlaybackFrame>, String> {
        let annexb_buf;
        let payload: &[u8] = if matches!(self.spec.codec, HwCodec::H264 | HwCodec::Hevc) {
            let prepend_ps = !self.sent_param_sets || self.spec.is_keyframe(packet);
            self.sent_param_sets = true;
            annexb_buf = self.spec.to_annex_b(packet, prepend_ps)?;
            &annexb_buf
        } else {
            packet
        };

        self.reclaim_output_buffers();
        let free_idx = self
            .out_bufs
            .iter()
            .position(|b| !b.queued)
            .ok_or("no free V4L2 OUTPUT buffer")?;

        let plane = self.out_bufs[free_idx]
            .planes
            .first_mut()
            .ok_or("missing V4L2 OUTPUT plane")?;
        if payload.len() > plane.len {
            return Err("packet exceeds V4L2 OUTPUT buffer capacity".into());
        }
        // SAFETY: `plane.ptr` is writable for `plane.len` bytes and buffer is currently dequeued.
        unsafe {
            ptr::copy_nonoverlapping(payload.as_ptr(), plane.ptr, payload.len());
        }
        let fd = self.file.as_raw_fd();
        qbuf(
            fd,
            self.out_type,
            self.mplane,
            free_idx as u32,
            &[u32::try_from(payload.len()).map_err(|_| "V4L2 payload overflow")?],
            self.timestamps.insert(pts),
        )?;
        self.out_bufs[free_idx].queued = true;

        let mut frames = Vec::new();
        // Non-blocking drain while free OUTPUT buffers remain so pipeline startup never stalls
        // 15 ms per packet; block briefly only when OUTPUT queue is full.
        let has_free_output = self.out_bufs.iter().any(|b| !b.queued);
        let timeout_ms = if has_free_output { 0 } else { 15 };
        let _ = self.drain_capture(timeout_ms, &mut frames)?;
        self.reclaim_output_buffers();
        Ok(frames)
    }

    fn flush_playback(&mut self) -> Result<Vec<PlaybackFrame>, crate::VideoError> {
        let fd = self.file.as_raw_fd();
        // SAFETY: Plain C struct zero-initialization for `VIDIOC_DECODER_CMD`.
        let mut cmd: V4l2DecoderCmd = unsafe { std::mem::zeroed() };
        cmd.cmd = V4L2_DEC_CMD_STOP;
        // SAFETY: `fd` is open and `cmd` matches `VIDIOC_DECODER_CMD`.
        if unsafe { ioctl(fd, VIDIOC_DECODER_CMD, &mut cmd) } < 0 {
            return Err(crate::VideoError::Unsupported(
                "V4L2 stop command failed".into(),
            ));
        }

        let mut frames = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1000);
        let mut saw_last = false;
        while std::time::Instant::now() < deadline {
            if self
                .drain_capture(25, &mut frames)
                .map_err(crate::VideoError::Malformed)?
            {
                saw_last = true;
                break;
            }
        }
        if !saw_last {
            return Err(crate::VideoError::Malformed(
                "V4L2 flush timed out waiting for V4L2_BUF_FLAG_LAST".into(),
            ));
        }
        Ok(frames)
    }

    fn reset(&mut self) -> Result<(), String> {
        let fd = self.file.as_raw_fd();
        self.timestamps = Default::default();
        let mut ot = self.out_type;
        let mut ct = self.cap_type;
        // SAFETY: Stopping both queues flushes driver state while keeping `mmap`ped buffers alive.
        unsafe {
            ioctl(fd, VIDIOC_STREAMOFF, &mut ot);
            ioctl(fd, VIDIOC_STREAMOFF, &mut ct);
        }
        for buf in &mut self.out_bufs {
            buf.queued = false;
        }
        for (idx, buf) in self.cap_bufs.iter_mut().enumerate() {
            qbuf(
                fd,
                self.cap_type,
                self.mplane,
                idx as u32,
                capture_usage(buf.planes.len())?,
                0,
            )?;
            buf.queued = true;
        }
        // SAFETY: Restarting OUTPUT queue after reset.
        let out_rc = unsafe { ioctl(fd, VIDIOC_STREAMON, &mut ot) };
        // SAFETY: Restarting CAPTURE queue after reset.
        let cap_rc = unsafe { ioctl(fd, VIDIOC_STREAMON, &mut ct) };
        if out_rc < 0 || cap_rc < 0 {
            return Err("V4L2 VIDIOC_STREAMON after reset failed".into());
        }
        self.sent_param_sets = false;
        Ok(())
    }
}

fn alloc_mmap_queue(
    fd: c_int,
    buf_type: u32,
    mplane: bool,
    count: u32,
    num_planes: usize,
) -> Result<Vec<MappedBuffer>, String> {
    // SAFETY: Plain C struct zero-initialization for `VIDIOC_REQBUFS`.
    let mut req: V4l2RequestBuffers = unsafe { std::mem::zeroed() };
    req.count = count;
    req.buf_type = buf_type;
    req.memory = V4L2_MEMORY_MMAP;
    // SAFETY: `fd` is open and `req` matches `VIDIOC_REQBUFS`.
    if unsafe { ioctl(fd, VIDIOC_REQBUFS, &mut req) } < 0 || req.count == 0 {
        return Err("V4L2 VIDIOC_REQBUFS failed".into());
    }

    let mut bufs = Vec::with_capacity(req.count as usize);
    for idx in 0..req.count {
        // SAFETY: Plain C struct zero-initialization for `VIDIOC_QUERYBUF`.
        let mut vbuf: V4l2Buffer = unsafe { std::mem::zeroed() };
        vbuf.index = idx;
        vbuf.buf_type = buf_type;
        vbuf.memory = V4L2_MEMORY_MMAP;
        // SAFETY: Plain C struct zero-initialization for plane array.
        let mut planes: [V4l2Plane; 2] = unsafe { std::mem::zeroed() };
        if mplane {
            vbuf.length = num_planes as u32;
            vbuf.m.planes = planes.as_mut_ptr();
        }
        // SAFETY: `fd` is open and `vbuf` (with `planes` when mplane) matches `VIDIOC_QUERYBUF`.
        if unsafe { ioctl(fd, VIDIOC_QUERYBUF, &mut vbuf) } < 0 {
            return Err("V4L2 VIDIOC_QUERYBUF failed".into());
        }

        let mut mapped_planes = Vec::new();
        if mplane {
            for plane in planes.iter().take(num_planes) {
                let len = plane.length as usize;
                // SAFETY: `plane.m.mem_offset` was populated by `VIDIOC_QUERYBUF` for `V4L2_MEMORY_MMAP`.
                let off = unsafe { plane.m.mem_offset } as c_long;
                // SAFETY: `fd`, `len`, and `off` come directly from `VIDIOC_QUERYBUF`.
                let ptr = unsafe {
                    mmap(
                        ptr::null_mut(),
                        len,
                        PROT_READ | PROT_WRITE,
                        MAP_SHARED,
                        fd,
                        off,
                    )
                };
                if ptr == MAP_FAILED {
                    return Err("V4L2 mmap failed".into());
                }
                mapped_planes.push(MappedPlane {
                    ptr: ptr.cast::<u8>(),
                    len,
                });
            }
        } else {
            let len = vbuf.length as usize;
            // SAFETY: `vbuf.m.offset` was populated by `VIDIOC_QUERYBUF` for `V4L2_MEMORY_MMAP`.
            let off = unsafe { vbuf.m.offset } as c_long;
            // SAFETY: `fd`, `len`, and `off` come directly from `VIDIOC_QUERYBUF`.
            let ptr = unsafe {
                mmap(
                    ptr::null_mut(),
                    len,
                    PROT_READ | PROT_WRITE,
                    MAP_SHARED,
                    fd,
                    off,
                )
            };
            if ptr == MAP_FAILED {
                return Err("V4L2 mmap failed".into());
            }
            mapped_planes.push(MappedPlane {
                ptr: ptr.cast::<u8>(),
                len,
            });
        }
        bufs.push(MappedBuffer {
            planes: mapped_planes,
            queued: false,
        });
    }
    Ok(bufs)
}

fn qbuf(
    fd: c_int,
    buf_type: u32,
    mplane: bool,
    index: u32,
    plane_bytesused: &[u32],
    pts: i64,
) -> Result<(), String> {
    // SAFETY: Plain C struct zero-initialization for `VIDIOC_QBUF`.
    let mut vbuf: V4l2Buffer = unsafe { std::mem::zeroed() };
    vbuf.index = index;
    vbuf.buf_type = buf_type;
    vbuf.memory = V4L2_MEMORY_MMAP;
    vbuf.timestamp = Timeval {
        tv_sec: (pts / 1_000_000) as c_long,
        tv_usec: (pts % 1_000_000) as c_long,
    };
    // SAFETY: Plain C struct zero-initialization for plane array.
    let mut planes: [V4l2Plane; 2] = unsafe { std::mem::zeroed() };
    if mplane {
        let count = plane_bytesused.len().max(1);
        for (i, &used) in plane_bytesused.iter().enumerate().take(2) {
            planes[i].bytesused = used;
        }
        vbuf.length = count as u32;
        vbuf.m.planes = planes.as_mut_ptr();
    } else if let Some(&used) = plane_bytesused.first() {
        vbuf.bytesused = used;
    }
    // SAFETY: `fd` is open and `vbuf` matches `VIDIOC_QBUF`.
    if unsafe { ioctl(fd, VIDIOC_QBUF, &mut vbuf) } < 0 {
        return Err("V4L2 VIDIOC_QBUF failed".into());
    }
    Ok(())
}

fn capture_usage(n: usize) -> Result<&'static [u32], String> {
    match n {
        1 => Ok(&[0]),
        2 => Ok(&[0, 0]),
        _ => Err("invalid capture plane count".into()),
    }
}
fn payload_range(len: usize, offset: u32, used: u32) -> Result<std::ops::Range<usize>, String> {
    if offset >= used || used as usize > len || used as usize > isize::MAX as usize {
        return Err("invalid V4L2 capture payload".into());
    }
    Ok(offset as usize..used as usize)
}
struct Dequeued {
    idx: u32,
    flags: u32,
    pts: i64,
    planes: [V4l2Plane; 2],
}
fn dqbuf(fd: c_int, buf_type: u32, mplane: bool, count: usize) -> Option<Dequeued> {
    // SAFETY: Plain C struct zero-initialization for `VIDIOC_DQBUF`.
    let mut vbuf: V4l2Buffer = unsafe { std::mem::zeroed() };
    vbuf.buf_type = buf_type;
    vbuf.memory = V4L2_MEMORY_MMAP;
    // SAFETY: Plain C struct zero-initialization for plane array.
    let mut planes: [V4l2Plane; 2] = unsafe { std::mem::zeroed() };
    if mplane {
        vbuf.length = count as u32;
        vbuf.m.planes = planes.as_mut_ptr();
    }
    // SAFETY: `fd` is open and `vbuf` matches `VIDIOC_DQBUF`.
    if unsafe { ioctl(fd, VIDIOC_DQBUF, &mut vbuf) } < 0 {
        return None;
    }
    let pts = (vbuf.timestamp.tv_sec as i64)
        .saturating_mul(1_000_000)
        .saturating_add(vbuf.timestamp.tv_usec as i64);
    if !mplane {
        planes[0].bytesused = vbuf.bytesused;
    }
    Some(Dequeued {
        idx: vbuf.index,
        flags: vbuf.flags,
        pts,
        planes,
    })
}

#[test]
fn capture_plane_count_and_valid_payload_are_bounded() {
    assert_eq!(capture_usage(2).unwrap(), [0, 0]);
    assert_eq!(capture_usage(1).unwrap(), [0]);
    assert!(capture_usage(3).is_err());
    assert_eq!(payload_range(128, 12, 42).unwrap(), 12..42);
    assert!(payload_range(128, 0, 0).is_err());
    assert!(payload_range(128, 42, 12).is_err());
    assert!(payload_range(128, 12, 129).is_err());
}
