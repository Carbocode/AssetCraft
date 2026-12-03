/// Compute a 64-bit difference hash (dHash) from an RGBA8 image buffer.
/// Robust against resizing, aspect-preserving scaling, and mild recompression.
pub fn compute_dhash_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<u64> {
    if width == 0 || height == 0 {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if rgba.len() < expected {
        return None;
    }

    const GRID_W: usize = 9;
    const GRID_H: usize = 8;

    let mut grid = [0.0f64; GRID_W * GRID_H];
    let w = width as usize;
    let h = height as usize;

    for gy in 0..GRID_H {
        let y0 = gy * h / GRID_H;
        let y1 = ((gy + 1) * h / GRID_H).max(y0 + 1).min(h);
        for gx in 0..GRID_W {
            let x0 = gx * w / GRID_W;
            let x1 = ((gx + 1) * w / GRID_W).max(x0 + 1).min(w);

            let mut sum = 0.0f64;
            let mut count = 0usize;
            for y in y0..y1 {
                let row = y * w * 4;
                for x in x0..x1 {
                    let idx = row + x * 4;
                    let r = f64::from(rgba[idx]);
                    let g = f64::from(rgba[idx + 1]);
                    let b = f64::from(rgba[idx + 2]);
                    let a = f64::from(rgba[idx + 3]) / 255.0;
                    // Composite over mid-gray (128) so transparent icons hash stably.
                    let cr = r * a + 128.0 * (1.0 - a);
                    let cg = g * a + 128.0 * (1.0 - a);
                    let cb = b * a + 128.0 * (1.0 - a);
                    sum += 0.2126 * cr + 0.7152 * cg + 0.0722 * cb;
                    count += 1;
                }
            }
            if count > 0 {
                grid[gy * GRID_W + gx] = sum / (count as f64);
            }
        }
    }

    let mut hash = 0u64;
    let mut bit = 0u32;
    for gy in 0..GRID_H {
        let row = gy * GRID_W;
        for gx in 0..(GRID_W - 1) {
            if grid[row + gx] > grid[row + gx + 1] {
                hash |= 1u64 << bit;
            }
            bit += 1;
        }
    }
    Some(hash)
}

#[inline]
pub fn hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}
