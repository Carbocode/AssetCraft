//! Safe conversion from hardware biplanar NV12 / P010 surfaces to planar `craft::video::frame::VideoFrame`.

use std::sync::{Arc, Mutex};

use craft::video::frame::{ColorFamily, ColorTags, Plane, Samples, Subsampling, VideoFrame};

/// Crop rectangle `(left, top, width, height)` in luma pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CropRect {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
}

impl CropRect {
    pub fn full(width: u32, height: u32) -> Self {
        Self {
            left: 0,
            top: 0,
            width,
            height,
        }
    }
}

/// Borrowed view of a decoded biplanar (Y + interleaved UV) surface.
pub struct BiplanarSurface<'a> {
    pub y_plane: &'a [u8],
    pub y_stride: usize,
    pub uv_plane: &'a [u8],
    pub uv_stride: usize,
    pub coded_width: u32,
    pub coded_height: u32,
    pub crop: CropRect,
    pub color: ColorTags,
    pub pts: i64,
}

/// Converts an 8-bit NV12 biplanar surface (Y plane + interleaved CbCr plane) into a planar 4:2:0 `VideoFrame`.
pub fn nv12_to_video_frame(surface: &BiplanarSurface<'_>) -> Result<VideoFrame, String> {
    let (left, top, width, height) =
        normalize_crop(surface.coded_width, surface.coded_height, surface.crop)?;
    let w = usize::try_from(width).map_err(|_| "frame width overflow")?;
    let h = usize::try_from(height).map_err(|_| "frame height overflow")?;
    let left_u = usize::try_from(left).map_err(|_| "crop left overflow")?;
    let top_u = usize::try_from(top).map_err(|_| "crop top overflow")?;

    let y_len = w.checked_mul(h).ok_or("luma plane size overflow")?;
    let mut y_out = vec![0u8; y_len];
    if left_u == 0 && surface.y_stride == w {
        let start = top_u
            .checked_mul(surface.y_stride)
            .ok_or("NV12 luma offset overflow")?;
        let end = start.checked_add(y_len).ok_or("NV12 luma end overflow")?;
        let slice = surface
            .y_plane
            .get(start..end)
            .ok_or("NV12 luma buffer shorter than declared dimensions")?;
        y_out.copy_from_slice(slice);
    } else {
        for (row, dst_row) in y_out.chunks_exact_mut(w).enumerate() {
            let src_row = top_u
                .checked_add(row)
                .and_then(|r| r.checked_mul(surface.y_stride))
                .and_then(|o| o.checked_add(left_u))
                .ok_or("NV12 luma offset overflow")?;
            let end = src_row.checked_add(w).ok_or("NV12 luma end overflow")?;
            let slice = surface
                .y_plane
                .get(src_row..end)
                .ok_or("NV12 luma buffer shorter than declared dimensions")?;
            dst_row.copy_from_slice(slice);
        }
    }

    let cw = width.div_ceil(2);
    let ch = height.div_ceil(2);
    let cw_u = usize::try_from(cw).map_err(|_| "chroma width overflow")?;
    let ch_u = usize::try_from(ch).map_err(|_| "chroma height overflow")?;
    let c_left = left_u / 2;
    let c_top = top_u / 2;
    let c_len = cw_u.checked_mul(ch_u).ok_or("chroma plane size overflow")?;
    let mut cb_out = vec![0u8; c_len];
    let mut cr_out = vec![0u8; c_len];
    let bytes_needed = cw_u.checked_mul(2).ok_or("NV12 chroma row overflow")?;

    for (row, (cb_row, cr_row)) in cb_out
        .chunks_exact_mut(cw_u)
        .zip(cr_out.chunks_exact_mut(cw_u))
        .enumerate()
    {
        let src_row = c_top
            .checked_add(row)
            .and_then(|r| r.checked_mul(surface.uv_stride))
            .and_then(|o| o.checked_add(c_left.checked_mul(2)?))
            .ok_or("NV12 chroma offset overflow")?;
        let end = src_row
            .checked_add(bytes_needed)
            .ok_or("NV12 chroma end overflow")?;
        let slice = surface
            .uv_plane
            .get(src_row..end)
            .ok_or("NV12 chroma buffer shorter than declared dimensions")?;
        for ((pair, cb), cr) in slice
            .as_chunks::<2>()
            .0
            .iter()
            .zip(cb_row.iter_mut())
            .zip(cr_row.iter_mut())
        {
            *cb = pair[0];
            *cr = pair[1];
        }
    }

    let planes = vec![
        Plane::packed(width, height, 8, Samples::U8(y_out)).map_err(|e| e.to_string())?,
        Plane::packed(cw, ch, 8, Samples::U8(cb_out)).map_err(|e| e.to_string())?,
        Plane::packed(cw, ch, 8, Samples::U8(cr_out)).map_err(|e| e.to_string())?,
    ];
    let mut frame = VideoFrame::new(
        width,
        height,
        ColorFamily::YCbCr,
        Subsampling::S420,
        planes,
        None,
    )
    .map_err(|e| e.to_string())?;
    frame.color = surface.color;
    frame.pts = Some(surface.pts);
    Ok(frame)
}

/// Converts a 10-bit P010 biplanar surface (little-endian `u16` MSB-aligned samples) into a planar 10-bit 4:2:0 `VideoFrame`.
pub fn p010_to_video_frame(surface: &BiplanarSurface<'_>) -> Result<VideoFrame, String> {
    let (left, top, width, height) =
        normalize_crop(surface.coded_width, surface.coded_height, surface.crop)?;
    let w = usize::try_from(width).map_err(|_| "frame width overflow")?;
    let h = usize::try_from(height).map_err(|_| "frame height overflow")?;
    let left_u = usize::try_from(left).map_err(|_| "crop left overflow")?;
    let top_u = usize::try_from(top).map_err(|_| "crop top overflow")?;

    let y_len = w.checked_mul(h).ok_or("P010 luma size overflow")?;
    let mut y_out = vec![0u16; y_len];
    let y_bytes_needed = w.checked_mul(2).ok_or("P010 luma row overflow")?;
    for (row, dst_row) in y_out.chunks_exact_mut(w).enumerate() {
        let src_row = top_u
            .checked_add(row)
            .and_then(|r| r.checked_mul(surface.y_stride))
            .and_then(|o| o.checked_add(left_u.checked_mul(2)?))
            .ok_or("P010 luma offset overflow")?;
        let end = src_row
            .checked_add(y_bytes_needed)
            .ok_or("P010 luma end overflow")?;
        let slice = surface
            .y_plane
            .get(src_row..end)
            .ok_or("P010 luma buffer shorter than declared dimensions")?;
        for (sample, dst) in slice.as_chunks::<2>().0.iter().zip(dst_row.iter_mut()) {
            *dst = u16::from_le_bytes(*sample) >> 6;
        }
    }

    let cw = width.div_ceil(2);
    let ch = height.div_ceil(2);
    let cw_u = usize::try_from(cw).map_err(|_| "chroma width overflow")?;
    let ch_u = usize::try_from(ch).map_err(|_| "chroma height overflow")?;
    let c_left = left_u / 2;
    let c_top = top_u / 2;
    let c_len = cw_u.checked_mul(ch_u).ok_or("chroma plane size overflow")?;
    let mut cb_out = vec![0u16; c_len];
    let mut cr_out = vec![0u16; c_len];
    let uv_bytes_needed = cw_u.checked_mul(4).ok_or("P010 chroma row overflow")?;

    for (row, (cb_row, cr_row)) in cb_out
        .chunks_exact_mut(cw_u)
        .zip(cr_out.chunks_exact_mut(cw_u))
        .enumerate()
    {
        let src_row = c_top
            .checked_add(row)
            .and_then(|r| r.checked_mul(surface.uv_stride))
            .and_then(|o| o.checked_add(c_left.checked_mul(4)?))
            .ok_or("P010 chroma offset overflow")?;
        let end = src_row
            .checked_add(uv_bytes_needed)
            .ok_or("P010 chroma end overflow")?;
        let slice = surface
            .uv_plane
            .get(src_row..end)
            .ok_or("P010 chroma buffer shorter than declared dimensions")?;
        for ((pair, cb), cr) in slice
            .as_chunks::<4>()
            .0
            .iter()
            .zip(cb_row.iter_mut())
            .zip(cr_row.iter_mut())
        {
            *cb = u16::from_le_bytes([pair[0], pair[1]]) >> 6;
            *cr = u16::from_le_bytes([pair[2], pair[3]]) >> 6;
        }
    }

    let planes = vec![
        Plane::packed(width, height, 10, Samples::U16(y_out)).map_err(|e| e.to_string())?,
        Plane::packed(cw, ch, 10, Samples::U16(cb_out)).map_err(|e| e.to_string())?,
        Plane::packed(cw, ch, 10, Samples::U16(cr_out)).map_err(|e| e.to_string())?,
    ];
    let mut frame = VideoFrame::new(
        width,
        height,
        ColorFamily::YCbCr,
        Subsampling::S420,
        planes,
        None,
    )
    .map_err(|e| e.to_string())?;
    frame.color = surface.color;
    frame.pts = Some(surface.pts);
    Ok(frame)
}

fn normalize_crop(
    coded_width: u32,
    coded_height: u32,
    crop: CropRect,
) -> Result<(u32, u32, u32, u32), String> {
    if coded_width == 0 || coded_height == 0 {
        return Err("coded frame dimensions must be non-zero".into());
    }
    let left = crop.left.min(coded_width.saturating_sub(1));
    let top = crop.top.min(coded_height.saturating_sub(1));
    let max_w = coded_width.saturating_sub(left);
    let max_h = coded_height.saturating_sub(top);
    let width = if crop.width == 0 {
        max_w
    } else {
        crop.width.min(max_w)
    };
    let height = if crop.height == 0 {
        max_h
    } else {
        crop.height.min(max_h)
    };
    if width == 0 || height == 0 {
        return Err("cropped frame dimensions must be non-zero".into());
    }
    Ok((left, top, width, height))
}

/// Zero-copy native-endian byte view of a `u16` sample slice for direct GPU texture upload.
pub fn u16_slice_as_ne_bytes(samples: &[u16]) -> &[u8] {
    let byte_len = std::mem::size_of_val(samples);
    // SAFETY: `u16` has no padding or uninitialized bytes and `u8` has alignment 1;
    // the returned slice borrows `samples` for the same lifetime.
    unsafe { std::slice::from_raw_parts(samples.as_ptr().cast::<u8>(), byte_len) }
}

/// Shared readback allocation. A decoder may recycle it only after every
/// queued picture and the renderer have released their references.
pub struct PlaybackSurface {
    pub(crate) data: std::sync::Arc<dyn AsRef<[u8]> + Send + Sync>,
    pub(crate) y_offset: usize,
    pub(crate) uv_offset: usize,
    pub(crate) y_stride: usize,
    pub(crate) uv_stride: usize,
    pub(crate) crop: CropRect,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) color: ColorTags,
    pub(crate) pts: i64,
    pub(crate) p010: bool,
}

impl PlaybackSurface {
    pub fn is_p010(&self) -> bool {
        self.p010
    }

    pub fn view(&self) -> BiplanarSurface<'_> {
        let data = self.data.as_ref().as_ref();
        BiplanarSurface {
            y_plane: &data[self.y_offset..self.uv_offset],
            uv_plane: &data[self.uv_offset..],
            y_stride: self.y_stride,
            uv_stride: self.uv_stride,
            coded_width: self.width,
            coded_height: self.height,
            crop: self.crop,
            color: self.color,
            pts: self.pts,
        }
    }

    pub fn to_planar(&self) -> Result<VideoFrame, String> {
        if self.p010 {
            p010_to_video_frame(&self.view())
        } else {
            nv12_to_video_frame(&self.view())
        }
    }
}

const MAX_IDLE_BYTES: usize = 96 << 20;
static FREE: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
struct Staging(Vec<u8>);
impl AsRef<[u8]> for Staging {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}
impl Drop for Staging {
    fn drop(&mut self) {
        if let Ok(mut pool) = FREE.lock()
            && pool.len() < 8
            && pool
                .iter()
                .map(Vec::capacity)
                .sum::<usize>()
                .saturating_add(self.0.capacity())
                <= MAX_IDLE_BYTES
        {
            pool.push(std::mem::take(&mut self.0));
        }
    }
}

impl PlaybackSurface {
    /// Pack visible rows while the native mapping is locked. The GPU uploader
    /// expects the visible origin at byte zero and no coded border.
    pub(crate) fn stage(
        src: &BiplanarSurface<'_>,
        p010: bool,
    ) -> Result<crate::PlaybackFrame, String> {
        let (x, y, width, height) = normalize_crop(src.coded_width, src.coded_height, src.crop)?;
        let b = if p010 { 2 } else { 1 };
        let row = |w: u32, bytes: usize| (w as usize).checked_mul(bytes).ok_or("row overflow");
        let y_stride = row(width, b)?;
        let uv_stride = row(width.div_ceil(2), 2 * b)?;
        let h = height as usize;
        let uv_offset = y_stride.checked_mul(h).ok_or("luma overflow")?;
        let size = uv_stride
            .checked_mul(h.div_ceil(2))
            .and_then(|n| n.checked_add(uv_offset))
            .ok_or("surface overflow")?;
        let planes = [
            (
                src.y_plane,
                src.y_stride,
                row(x, b)?,
                y as usize,
                y_stride,
                h,
            ),
            (
                src.uv_plane,
                src.uv_stride,
                row(x / 2, 2 * b)?,
                y as usize / 2,
                uv_stride,
                h.div_ceil(2),
            ),
        ];
        for (src, stride, left, top, n, rows) in planes {
            let end = left.checked_add(n).ok_or("row overflow")?;
            if end > stride
                || (top + rows - 1)
                    .checked_mul(stride)
                    .and_then(|v| v.checked_add(end))
                    .is_none_or(|v| v > src.len())
            {
                return Err("truncated biplanar surface".into());
            }
        }
        let mut data = FREE
            .lock()
            .ok()
            .and_then(|mut pool| {
                // A tiny preview should not pin a previous 8K allocation.
                let i = pool
                    .iter()
                    .position(|v| v.capacity() >= size && v.capacity() <= size.saturating_mul(2))?;
                Some(pool.swap_remove(i))
            })
            .unwrap_or_default();
        data.clear();
        data.try_reserve_exact(size).map_err(|e| e.to_string())?;
        for (src, stride, left, top, n, rows) in planes {
            for i in top..top + rows {
                let start = i * stride + left;
                data.extend_from_slice(&src[start..start + n]);
            }
        }
        Ok(crate::PlaybackFrame::Biplanar(Self {
            data: Arc::new(Staging(data)),
            y_offset: 0,
            uv_offset,
            y_stride,
            uv_stride,
            width,
            height,
            crop: CropRect::full(width, height),
            color: src.color,
            pts: src.pts,
            p010,
        }))
    }
}

#[test]
fn playback_uses_offsets_independent_strides_and_visible_crop() {
    for p010 in [false, true] {
        let scale = if p010 { 2 } else { 1 };
        let mut bytes = vec![0; 64 * scale];
        for (i, v) in [
            (17, 11u8),
            (18, 12),
            (24, 13),
            (25, 14),
            (44, 90),
            (45, 180),
        ] {
            if p010 {
                bytes[2 * i..2 * i + 2].copy_from_slice(&(u16::from(v) << 6).to_le_bytes())
            } else {
                bytes[i] = v
            }
        }
        let src = PlaybackSurface {
            data: Arc::new(bytes),
            y_offset: scale,
            uv_offset: 33 * scale,
            y_stride: 7 * scale,
            uv_stride: 9 * scale,
            width: 4,
            height: 4,
            crop: CropRect {
                left: 2,
                top: 2,
                width: 2,
                height: 2,
            },
            color: ColorTags::UNSPECIFIED,
            pts: -301,
            p010,
        };
        let view = src.view();
        assert_eq!(view.y_stride, 7 * scale);
        assert_eq!(view.uv_stride, 9 * scale);
        let crate::PlaybackFrame::Biplanar(staged) = PlaybackSurface::stage(&view, p010).unwrap()
        else {
            panic!()
        };
        assert_eq!(staged.view().crop, CropRect::full(2, 2));
        let frame = staged.to_planar().unwrap();
        assert_eq!(frame.pts, Some(-301));
        assert_eq!(src.to_planar().unwrap().planes(), frame.planes());
        if p010 {
            assert_eq!(
                frame.planes()[0].samples(),
                &Samples::U16(vec![11, 12, 13, 14])
            );
            assert_eq!(frame.planes()[2].samples(), &Samples::U16(vec![180]));
        } else {
            assert_eq!(
                frame.planes()[0].samples(),
                &Samples::U8(vec![11, 12, 13, 14])
            );
            assert_eq!(frame.planes()[1].samples(), &Samples::U8(vec![90]));
        }
        assert!(
            PlaybackSurface::stage(
                &BiplanarSurface {
                    uv_plane: &[],
                    ..view
                },
                p010
            )
            .is_err()
        );
    }
}
