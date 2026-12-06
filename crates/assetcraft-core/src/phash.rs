const GRID_W: usize = 9;
const GRID_H: usize = 8;

/// Compute exact area-weighted luminance averages on the 9×8 dHash grid.
///
/// Each cell `(gx, gy)` spans `[gx * w / GRID_W, (gx + 1) * w / GRID_W]` horizontally and
/// `[gy * h / GRID_H, (gy + 1) * h / GRID_H]` vertically. Scaling coordinates by `GRID_W` and
/// `GRID_H` keeps all overlap weights exact integers so exact `k×` pixel-doubled copies produce
/// identical cell averages and flat regions never suffer floating-point rounding drift.
fn compute_dhash_grid_rgba(
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Option<[u128; GRID_W * GRID_H]> {
    if width == 0 || height == 0 {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if rgba.len() < expected {
        return None;
    }

    let mut grid = [0u128; GRID_W * GRID_H];
    let w = width as usize;
    let h = height as usize;

    for gy in 0..GRID_H {
        let cell_y0 = gy * h;
        let cell_y1 = (gy + 1) * h;
        let py_start = cell_y0 / GRID_H;
        let py_end = cell_y1.div_ceil(GRID_H).min(h);
        for gx in 0..GRID_W {
            let cell_x0 = gx * w;
            let cell_x1 = (gx + 1) * w;
            let px_start = cell_x0 / GRID_W;
            let px_end = cell_x1.div_ceil(GRID_W).min(w);

            let mut sum = 0u128;
            for y in py_start..py_end {
                let oy = ((y + 1) * GRID_H).min(cell_y1) - (y * GRID_H).max(cell_y0);
                if oy == 0 {
                    continue;
                }
                let row = y * w * 4;
                for x in px_start..px_end {
                    let ox = ((x + 1) * GRID_W).min(cell_x1) - (x * GRID_W).max(cell_x0);
                    if ox == 0 {
                        continue;
                    }
                    let idx = row + x * 4;
                    let r = u128::from(rgba[idx]);
                    let g = u128::from(rgba[idx + 1]);
                    let b = u128::from(rgba[idx + 2]);
                    let a = u128::from(rgba[idx + 3]);
                    let inv_a = 255 - a;
                    // Composite over mid-gray (128) in exact scaled integer arithmetic
                    // (factor 255 * 10_000).
                    let cr = r * a + 128 * inv_a;
                    let cg = g * a + 128 * inv_a;
                    let cb = b * a + 128 * inv_a;
                    let luma = 2126 * cr + 7152 * cg + 722 * cb;
                    sum += luma * (ox as u128) * (oy as u128);
                }
            }
            grid[gy * GRID_W + gx] = sum;
        }
    }

    Some(grid)
}

/// Compute a 64-bit difference hash (dHash) from an RGBA8 image buffer.
/// Robust against resizing, exact integer upscaling, aspect-preserving scaling, and mild recompression.
pub fn compute_dhash_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<u64> {
    let grid = compute_dhash_grid_rgba(width, height, rgba)?;

    let mut hash = 0u64;
    let mut bit = 0u32;
    for gy in 0..GRID_H {
        let row = gy * GRID_W;
        for gx in 0..(GRID_W - 1) {
            // Every cell has identical total area weight `w * h`.
            if grid[row + gx] > grid[row + gx + 1] {
                hash |= 1u64 << bit;
            }
            bit += 1;
        }
    }
    Some(hash)
}

/// Returns `true` when a dHash has very low directional entropy (e.g. flat solid images
/// or monotonic horizontal ramps that all collapse to `0` or `u64::MAX`), meaning a secondary
/// appearance check should confirm visual similarity before grouping.
#[inline]
pub fn is_low_info_dhash(hash: u64) -> bool {
    let ones = hash.count_ones();
    ones <= 2 || ones >= 62
}

/// Compute a compact 9×8 normalized luminance signature (`0..=255` per cell) for secondary
/// appearance comparison on low-information dHashes.
pub fn compute_luma_grid_rgba(
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Option<[u8; GRID_W * GRID_H]> {
    let grid = compute_dhash_grid_rgba(width, height, rgba)?;
    // Each cell's maximum possible sum is `255 * 255 * 10_000 * w * h`.
    let denom = 255u128
        .checked_mul(10_000)?
        .checked_mul(u128::from(width))?
        .checked_mul(u128::from(height))?;
    let mut out = [0u8; GRID_W * GRID_H];
    for (dst, &sum) in out.iter_mut().zip(grid.iter()) {
        *dst = ((sum + denom / 2) / denom).min(255) as u8;
    }
    Some(out)
}

/// Secondary appearance check for low-information dHashes.
/// Rejects structurally different images that happen to share a degenerate dHash
/// (such as a solid flat image vs. a monotonic black-to-white ramp) while still accepting
/// visually identical copies encoded differently.
pub fn luma_grids_match(a: &[u8; GRID_W * GRID_H], b: &[u8; GRID_W * GRID_H]) -> bool {
    let mut total_diff = 0u32;
    let mut max_diff = 0u32;
    for (&va, &vb) in a.iter().zip(b.iter()) {
        let d = va.abs_diff(vb) as u32;
        total_diff += d;
        max_diff = max_diff.max(d);
    }
    let mean_diff = total_diff / (GRID_W * GRID_H) as u32;
    mean_diff <= 10 && max_diff <= 28
}

#[inline]
pub fn hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}
