use craft::color_transform::{SRGB, cct, oklab};
use std::collections::HashMap;

pub const DEFAULT_PALETTE_COLORS: usize = 6;
const MAX_SAMPLE_EDGE: u32 = 128;
const KMEANS_ITERATIONS: usize = 14;
const MERGE_DISTANCE_SQ: f32 = 0.04 * 0.04;

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
pub struct PaletteColor {
    pub rgb: [u8; 3],
    pub hex: String,
    pub oklab: [f32; 3],
    pub weight: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PaletteSummary {
    pub colors: Vec<PaletteColor>,
    pub avg_luma: Option<f32>,
    pub avg_cct: Option<f32>,
}

#[inline]
fn srgb_u8_to_linear(channel: u8) -> f32 {
    let c = f32::from(channel) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_to_srgb_u8(linear: f32) -> u8 {
    let clamped = linear.clamp(0.0, 1.0);
    let s = if clamped <= 0.003_130_8 {
        clamped * 12.92
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

pub fn srgb_to_oklab(rgb: [u8; 3]) -> [f32; 3] {
    let linear = [
        srgb_u8_to_linear(rgb[0]),
        srgb_u8_to_linear(rgb[1]),
        srgb_u8_to_linear(rgb[2]),
    ];
    oklab::from_linear_srgb(linear)
}

pub fn oklab_to_srgb(lab: [f32; 3]) -> [u8; 3] {
    let linear = oklab::to_linear_srgb(lab);
    [
        linear_to_srgb_u8(linear[0]),
        linear_to_srgb_u8(linear[1]),
        linear_to_srgb_u8(linear[2]),
    ]
}

#[inline]
pub fn oklab_distance_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dl = a[0] - b[0];
    let da = a[1] - b[1];
    let db = a[2] - b[2];
    dl * dl + da * da + db * db
}

#[inline]
pub fn oklab_distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    oklab_distance_sq(a, b).sqrt()
}

pub fn format_hex(rgb: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2])
}

pub fn parse_hex_color(input: &str) -> Option<[u8; 3]> {
    let hex = input.trim().strip_prefix('#').unwrap_or(input.trim());
    if !hex.is_ascii() {
        return None;
    }
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some([r, g, b])
        }
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()?;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()?;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()?;
            Some([r * 17, g * 17, b * 17])
        }
        _ => None,
    }
}

/// Extract a deterministic dominant color palette in OkLab space from an RGBA8 image.
pub fn extract_palette_rgba(
    width: u32,
    height: u32,
    rgba: &[u8],
    max_colors: usize,
) -> PaletteSummary {
    if width == 0 || height == 0 || max_colors == 0 {
        return PaletteSummary::default();
    }
    let Some(expected_bytes) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
    else {
        return PaletteSummary::default();
    };
    if rgba.len() < expected_bytes {
        return PaletteSummary::default();
    }

    let step_x = (width.div_ceil(MAX_SAMPLE_EDGE)).max(1);
    let step_y = (height.div_ceil(MAX_SAMPLE_EDGE)).max(1);

    let mut samples: Vec<[f32; 3]> = Vec::new();
    let mut sum_linear = [0.0f64; 3];
    let mut sum_luma = 0.0f64;

    let mut y = 0u32;
    while y < height {
        let row_offset = (y as usize) * (width as usize) * 4;
        let mut x = 0u32;
        while x < width {
            let idx = row_offset + (x as usize) * 4;
            let a = rgba[idx + 3];
            if a >= 128 {
                let rgb = [rgba[idx], rgba[idx + 1], rgba[idx + 2]];
                let lin = [
                    srgb_u8_to_linear(rgb[0]),
                    srgb_u8_to_linear(rgb[1]),
                    srgb_u8_to_linear(rgb[2]),
                ];
                let lab = oklab::from_linear_srgb(lin);
                sum_linear[0] += f64::from(lin[0]);
                sum_linear[1] += f64::from(lin[1]);
                sum_linear[2] += f64::from(lin[2]);
                sum_luma += f64::from(lab[0]);
                samples.push(lab);
            }
            x = x.saturating_add(step_x);
        }
        y = y.saturating_add(step_y);
    }

    if samples.is_empty() {
        return PaletteSummary::default();
    }

    let count = samples.len() as f64;
    let avg_luma = Some((sum_luma / count) as f32);
    let avg_linear = [
        sum_linear[0] / count,
        sum_linear[1] / count,
        sum_linear[2] / count,
    ];
    let avg_cct = estimate_cct(avg_linear);

    let k = max_colors.min(samples.len()).min(12);
    let mut centroids = init_centroids_deterministic(&samples, k);
    let mut assignments = vec![0usize; samples.len()];

    for _ in 0..KMEANS_ITERATIONS {
        let mut sums = vec![[0.0f64; 3]; centroids.len()];
        let mut counts = vec![0usize; centroids.len()];
        let mut changed = false;

        for (i, &sample) in samples.iter().enumerate() {
            let mut best_idx = 0usize;
            let mut best_dist = f32::MAX;
            for (c_idx, &centroid) in centroids.iter().enumerate() {
                let d = oklab_distance_sq(sample, centroid);
                if d < best_dist {
                    best_dist = d;
                    best_idx = c_idx;
                }
            }
            if assignments[i] != best_idx {
                assignments[i] = best_idx;
                changed = true;
            }
            sums[best_idx][0] += f64::from(sample[0]);
            sums[best_idx][1] += f64::from(sample[1]);
            sums[best_idx][2] += f64::from(sample[2]);
            counts[best_idx] += 1;
        }

        for (c_idx, centroid) in centroids.iter_mut().enumerate() {
            if counts[c_idx] > 0 {
                let n = counts[c_idx] as f64;
                *centroid = [
                    (sums[c_idx][0] / n) as f32,
                    (sums[c_idx][1] / n) as f32,
                    (sums[c_idx][2] / n) as f32,
                ];
            }
        }

        if !changed {
            break;
        }
    }

    let mut cluster_counts = vec![0usize; centroids.len()];
    for &c_idx in &assignments {
        cluster_counts[c_idx] += 1;
    }

    let mut weighted: Vec<([f32; 3], usize)> = centroids
        .into_iter()
        .zip(cluster_counts)
        .filter(|(_, c)| *c > 0)
        .collect();
    weighted.sort_by_key(|b| std::cmp::Reverse(b.1));

    // Merge near-identical clusters so solid/simple graphics don't emit duplicate swatches.
    let mut merged: Vec<([f32; 3], usize)> = Vec::with_capacity(weighted.len());
    for (lab, cnt) in weighted {
        if let Some(existing) = merged
            .iter_mut()
            .find(|(m_lab, _)| oklab_distance_sq(*m_lab, lab) < MERGE_DISTANCE_SQ)
        {
            let total = (existing.1 + cnt) as f32;
            let w1 = existing.1 as f32 / total;
            let w2 = cnt as f32 / total;
            existing.0 = [
                existing.0[0] * w1 + lab[0] * w2,
                existing.0[1] * w1 + lab[1] * w2,
                existing.0[2] * w1 + lab[2] * w2,
            ];
            existing.1 += cnt;
        } else {
            merged.push((lab, cnt));
        }
    }
    merged.sort_by_key(|b| std::cmp::Reverse(b.1));
    merged.truncate(max_colors);

    let total_weight: usize = merged.iter().map(|(_, c)| *c).sum();
    let total_f = (total_weight.max(1)) as f32;

    let colors = merged
        .into_iter()
        .map(|(lab, cnt)| {
            let rgb = oklab_to_srgb(lab);
            PaletteColor {
                rgb,
                hex: format_hex(rgb),
                oklab: srgb_to_oklab(rgb),
                weight: (cnt as f32 / total_f).clamp(1e-6, 1.0),
            }
        })
        .collect();

    PaletteSummary {
        colors,
        avg_luma,
        avg_cct,
    }
}

/// Deterministic K-means++ initialization in OkLab with mild chroma preference so
/// small accent colors on neutral backgrounds are preserved.
fn init_centroids_deterministic(samples: &[[f32; 3]], k: usize) -> Vec<[f32; 3]> {
    let mut centroids = Vec::with_capacity(k);
    // Start with the pixel closest to the overall mean color.
    let mut mean = [0.0f64; 3];
    for &s in samples {
        mean[0] += f64::from(s[0]);
        mean[1] += f64::from(s[1]);
        mean[2] += f64::from(s[2]);
    }
    let n = samples.len() as f64;
    let mean_lab = [
        (mean[0] / n) as f32,
        (mean[1] / n) as f32,
        (mean[2] / n) as f32,
    ];
    let first = samples
        .iter()
        .copied()
        .min_by(|a, b| oklab_distance_sq(*a, mean_lab).total_cmp(&oklab_distance_sq(*b, mean_lab)))
        .unwrap_or(samples[0]);
    centroids.push(first);

    let mut min_dists = vec![f32::MAX; samples.len()];
    for _ in 1..k {
        let last = centroids[centroids.len() - 1];
        let mut best_sample = None;
        let mut best_score = -1.0f32;
        for (i, &sample) in samples.iter().enumerate() {
            let d = oklab_distance_sq(sample, last);
            if d < min_dists[i] {
                min_dists[i] = d;
            }
            let chroma = (sample[1] * sample[1] + sample[2] * sample[2]).sqrt();
            let score = min_dists[i] * (1.0 + 0.5 * chroma);
            if score > best_score {
                best_score = score;
                best_sample = Some(sample);
            }
        }
        if let Some(next) = best_sample {
            if best_score <= 1e-7 {
                break;
            }
            centroids.push(next);
        } else {
            break;
        }
    }
    centroids
}

fn estimate_cct(avg_linear_srgb: [f64; 3]) -> Option<f32> {
    let xyz = SRGB.to_xyz().apply(avg_linear_srgb);
    let sum = xyz[0] + xyz[1] + xyz[2];
    if !sum.is_finite() || sum <= 1e-6 {
        return None;
    }
    let xy = craft::color_transform::Xy {
        x: xyz[0] / sum,
        y: xyz[1] / sum,
    };
    let (temp, _) = cct::xy_to_temp_tint(xy);
    if temp.is_finite() && temp > 500.0 && temp < 50_000.0 {
        Some(temp as f32)
    } else {
        None
    }
}

/// Extract exact vector colors from SVG markup (hex `#rrggbb` / `#rgb` and `rgb(r,g,b)`).
pub fn extract_svg_palette(svg_text: &str, max_colors: usize) -> Vec<PaletteColor> {
    if max_colors == 0 {
        return Vec::new();
    }
    let mut counts: HashMap<[u8; 3], usize> = HashMap::new();
    let bytes = svg_text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_hexdigit() && end - start < 8 {
                end += 1;
            }
            let len = end - start;
            if (len == 6 || len == 3)
                && let Ok(slice) = std::str::from_utf8(&bytes[start..end])
                && let Some(rgb) = parse_hex_color(slice)
            {
                *counts.entry(rgb).or_default() += 1;
            }
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"rgb(")
            && let Some(close_rel) = bytes[i + 4..].iter().position(|&b| b == b')')
        {
            if let Ok(inner) = std::str::from_utf8(&bytes[i + 4..i + 4 + close_rel]) {
                let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
                if parts.len() == 3
                    && let (Ok(r), Ok(g), Ok(b)) = (
                        parts[0].parse::<u8>(),
                        parts[1].parse::<u8>(),
                        parts[2].parse::<u8>(),
                    )
                {
                    *counts.entry([r, g, b]).or_default() += 1;
                }
            }
            i += 4 + close_rel + 1;
            continue;
        }
        i += 1;
    }

    let mut ranked: Vec<([u8; 3], usize)> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(max_colors);

    let total: usize = ranked.iter().map(|(_, c)| *c).sum();
    let total_f = (total.max(1)) as f32;
    ranked
        .into_iter()
        .map(|(rgb, cnt)| PaletteColor {
            rgb,
            hex: format_hex(rgb),
            oklab: srgb_to_oklab(rgb),
            weight: (cnt as f32 / total_f).clamp(1e-6, 1.0),
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteExportFormat {
    Gpl,
    Css,
    Tailwind,
    Json,
}

impl PaletteExportFormat {
    pub const ALL: [Self; 4] = [Self::Css, Self::Tailwind, Self::Gpl, Self::Json];

    pub fn from_cli_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "gpl" | "gimp" => Some(Self::Gpl),
            "css" => Some(Self::Css),
            "tailwind" | "tw" => Some(Self::Tailwind),
            "json" | "craft" | "swatches" => Some(Self::Json),
            _ => None,
        }
    }

    pub fn cli_name(self) -> &'static str {
        match self {
            Self::Gpl => "gpl",
            Self::Css => "css",
            Self::Tailwind => "tailwind",
            Self::Json => "json",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Gpl => "gpl",
            Self::Css | Self::Tailwind => "css",
            Self::Json => "json",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Gpl => "GIMP Palette (.gpl)",
            Self::Css => "CSS variables (.css)",
            Self::Tailwind => "Tailwind @theme (.css)",
            Self::Json => "Craft Swatches (.json)",
        }
    }

    pub fn filter_name(self) -> &'static str {
        match self {
            Self::Gpl => "GIMP Palette",
            Self::Css | Self::Tailwind => "CSS Stylesheet",
            Self::Json => "Craft Swatches JSON",
        }
    }
}

pub fn palette_slug(name: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !slug.is_empty() && !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        return "palette".to_owned();
    }
    if slug.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        format!("c-{slug}")
    } else {
        slug
    }
}

pub fn palette_to_gpl(name: &str, colors: &[PaletteColor]) -> String {
    let clean_name: String = name
        .trim()
        .chars()
        .map(|ch| if ch == '\n' || ch == '\r' { ' ' } else { ch })
        .collect();
    let label = if clean_name.is_empty() {
        "AssetCraft Palette"
    } else {
        clean_name.as_str()
    };
    let mut out = format!("GIMP Palette\nName: {label}\n#\n");
    for color in colors {
        out.push_str(&format!(
            "{:3} {:3} {:3}\t{}\n",
            color.rgb[0], color.rgb[1], color.rgb[2], color.hex
        ));
    }
    out
}

pub fn palette_to_css(colors: &[PaletteColor]) -> String {
    let mut out = String::from(":root {\n");
    for (idx, color) in colors.iter().enumerate() {
        out.push_str(&format!("  --palette-{}: {};\n", idx + 1, color.hex));
    }
    out.push('}');
    out
}

pub fn palette_to_tailwind(name: &str, colors: &[PaletteColor]) -> String {
    let slug = palette_slug(name);
    let mut out = String::from("@theme {\n");
    for (idx, color) in colors.iter().enumerate() {
        out.push_str(&format!("  --color-{slug}-{}: {};\n", idx + 1, color.hex));
    }
    out.push('}');
    out
}

#[derive(serde::Serialize)]
struct CraftSwatchesDocument<'a> {
    version: u32,
    name: &'a str,
    colors: Vec<CraftSwatchEntry<'a>>,
}

#[derive(serde::Serialize)]
struct CraftSwatchEntry<'a> {
    hex: &'a str,
    rgb: [u8; 3],
    oklab: [f32; 3],
    weight: f32,
}

pub fn palette_to_json(name: &str, colors: &[PaletteColor]) -> String {
    let label = name.trim();
    let label = if label.is_empty() {
        "AssetCraft Palette"
    } else {
        label
    };
    let doc = CraftSwatchesDocument {
        version: 1,
        name: label,
        colors: colors
            .iter()
            .map(|c| CraftSwatchEntry {
                hex: c.hex.as_str(),
                rgb: c.rgb,
                oklab: c.oklab,
                weight: c.weight,
            })
            .collect(),
    };
    serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned())
}

pub fn format_palette(format: PaletteExportFormat, name: &str, colors: &[PaletteColor]) -> String {
    match format {
        PaletteExportFormat::Gpl => palette_to_gpl(name, colors),
        PaletteExportFormat::Css => palette_to_css(colors),
        PaletteExportFormat::Tailwind => palette_to_tailwind(name, colors),
        PaletteExportFormat::Json => palette_to_json(name, colors),
    }
}
