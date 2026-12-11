//! Safe conversion from hardware biplanar NV12 / P010 surfaces to planar `craft::video::frame::VideoFrame`.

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
            .chunks_exact(2)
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
        for (sample, dst) in slice.chunks_exact(2).zip(dst_row.iter_mut()) {
            *dst = u16::from_le_bytes([sample[0], sample[1]]) >> 6;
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
            .chunks_exact(4)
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
