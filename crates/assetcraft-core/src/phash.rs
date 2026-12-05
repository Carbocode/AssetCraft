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

    let mut grid = [(0u128, 0u128); GRID_W * GRID_H];
    let w = width as usize;
    let h = height as usize;

    for gy in 0..GRID_H {
        let y0 = gy * h / GRID_H;
        let y1 = ((gy + 1) * h / GRID_H).max(y0 + 1).min(h);
        for gx in 0..GRID_W {
            let x0 = gx * w / GRID_W;
            let x1 = ((gx + 1) * w / GRID_W).max(x0 + 1).min(w);

            let mut sum = 0u128;
            let mut count = 0u128;
            for y in y0..y1 {
                let row = y * w * 4;
                for x in x0..x1 {
                    let idx = row + x * 4;
                    let r = u128::from(rgba[idx]);
                    let g = u128::from(rgba[idx + 1]);
                    let b = u128::from(rgba[idx + 2]);
                    let a = u128::from(rgba[idx + 3]);
                    let inv_a = 255 - a;
                    // Composite over mid-gray (128) in exact scaled integer arithmetic
                    // (factor 255 * 10_000) so flat regions never suffer f64 rounding drift.
                    let cr = r * a + 128 * inv_a;
                    let cg = g * a + 128 * inv_a;
                    let cb = b * a + 128 * inv_a;
                    sum += 2126 * cr + 7152 * cg + 722 * cb;
                    count += 1;
                }
            }
            grid[gy * GRID_W + gx] = (sum, count);
        }
    }

    let mut hash = 0u64;
    let mut bit = 0u32;
    for gy in 0..GRID_H {
        let row = gy * GRID_W;
        for gx in 0..(GRID_W - 1) {
            let (left_sum, left_cnt) = grid[row + gx];
            let (right_sum, right_cnt) = grid[row + gx + 1];
            if left_sum * right_cnt > right_sum * left_cnt {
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
