use std::{collections::HashMap, io::Read};

use assetcraft::Format;
use craft::behavior::PixelSize;
use craft::browse::thumbs::ThumbError;
use craft::host::queue::Cancel;
use craft::image_codecs::{AnimationFrame, Image, Limits};
use craft::svg::tree::draw::tiny_skia::{
    FillRule, LineCap, LineJoin, Mask, Paint, Path as ShapePath, PathBuilder, Pixmap, PixmapPaint,
    Rect, Stroke, Transform,
};
use serde_json::Value as Json;

use crate::desktop_documents::{StillPreview, failed, rgba, straight_rgba, zip_preview};

const INPUT_BYTES: usize = 64 << 20;
const LOTTIE_JSON_BYTES: usize = 8 << 20;

pub fn render(
    format: Format,
    bytes: &[u8],
    limits: Limits,
    edge: u32,
    cancel: &Cancel,
) -> StillPreview {
    let edge = edge.clamp(32, 768);
    let result = match format {
        Format::Xcf => xcf(bytes, edge, cancel),
        Format::Gpl => palette(bytes, edge),
        Format::MaterialX => material(bytes, edge),
        Format::Lottie | Format::DotLottie => lottie(bytes, format, edge, cancel),
        Format::Sketch => sketch(bytes, limits),
        Format::Aep | Format::Aepx => after_effects(bytes),
        Format::Ktx | Format::Ktx2 | Format::Basis => {
            crate::desktop_textures::render(bytes, format)
        }
        _ => Err(ThumbError::Unsupported),
    };
    if cancel.is_cancelled() {
        return empty(ThumbError::Cancelled);
    }
    result.unwrap_or_else(|error| {
        let mut preview = empty(error.clone());
        if let ThumbError::Failed(reason) = error {
            preview.property("Preview", reason);
        }
        preview
    })
}

fn empty(error: ThumbError) -> StillPreview {
    StillPreview::new(Err(error))
}

fn metadata_only(reason: &'static str) -> StillPreview {
    let mut preview = empty(ThumbError::Unsupported);
    preview.property("Preview", reason);
    preview
}

fn swatches(colors: &[[u8; 3]], edge: u32) -> Result<Image, ThumbError> {
    if colors.is_empty() {
        return Err(ThumbError::Unsupported);
    }
    let columns = (colors.len() as f64).sqrt().ceil() as usize;
    let rows = colors.len().div_ceil(columns);
    let width = edge as usize;
    let height = (width * rows).div_ceil(columns);
    let mut data = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            let i = (y * rows / height) * columns + x * columns / width;
            let [r, g, b] = colors.get(i).copied().unwrap_or([242, 246, 250]);
            data.extend([r, g, b, 255]);
        }
    }
    rgba(edge, height as u32, data)
}

fn palette(bytes: &[u8], edge: u32) -> Result<StillPreview, ThumbError> {
    let text = std::str::from_utf8(bytes).map_err(failed)?;
    let palette = craft::palette::parse_gpl(text).map_err(failed)?;
    let colors: Vec<_> = palette.colors.iter().map(|color| color.rgb).collect();
    let mut preview = StillPreview::new(swatches(&colors, edge));
    preview.property("Palette", palette.name);
    preview.property("Colors", colors.len().to_string());
    Ok(preview)
}

fn material(bytes: &[u8], edge: u32) -> Result<StillPreview, ThumbError> {
    use craft::materialx::{Document, Value};
    let document = Document::parse(bytes).map_err(failed)?;
    let mut preview = metadata_only("Shader graph rendering is unavailable");
    preview.property("Node graphs", document.nodegraphs().count().to_string());
    if let Ok(material) = document.read_material(None) {
        preview.property("Material", material.name);
        preview.property("Shader", format!("{:?}", material.shader));
        preview.property("Resolved inputs", material.inputs.len().to_string());
        let color = material
            .inputs
            .iter()
            .find_map(|(name, value)| match value {
                Value::Constant { values, colorspace }
                    if name == "base_color" && values.len() >= 3 =>
                {
                    let rgb = [values[0], values[1], values[2]];
                    Some(if colorspace.as_deref() == Some("srgb_texture") {
                        rgb.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
                    } else {
                        rgb.map(craft::color::linear_to_srgb_u8)
                    })
                }
                _ => None,
            });
        if let Some(color) = color {
            preview.image = swatches(&[color], edge);
            preview.properties.retain(|(key, _)| *key != "Preview");
            preview.property("Preview", "Base-color swatch");
        } else if let Some(path) = material
            .inputs
            .iter()
            .find_map(|(name, value)| match value {
                Value::Image(path) if name == "base_color" => Some(path),
                _ => None,
            })
        {
            preview.properties.retain(|(key, _)| *key != "Preview");
            preview.property(
                "Preview",
                format!("Base color references the texture {path}"),
            );
        }
    }
    Ok(preview)
}

fn lottie(
    bytes: &[u8],
    format: Format,
    edge: u32,
    cancel: &Cancel,
) -> Result<StillPreview, ThumbError> {
    let (document, count) = lottie_source(bytes, format)?;
    let Some(document) = document else {
        let mut preview = metadata_only("The selected animation is missing from this package");
        preview.property("Animations", count.to_string());
        return Ok(preview);
    };
    lottie_document(&document, count, edge, cancel)
}

fn lottie_source(bytes: &[u8], format: Format) -> Result<(Option<Json>, usize), ThumbError> {
    let parse = |bytes: &[u8]| {
        if bytes.len() > LOTTIE_JSON_BYTES {
            return Err(failed("Animation JSON exceeds the preview limit"));
        }
        craft::lottie::parse_document(bytes).map_err(failed)
    };
    if format == Format::Lottie {
        return Ok((Some(parse(bytes)?), 1));
    }
    if bytes.len() > INPUT_BYTES {
        return Err(failed("The animation package exceeds the preview limit"));
    }
    let mut archive = craft::zip::Archive::open(
        bytes,
        craft::zip::Limits {
            max_entries: 4096,
            max_total_bytes: INPUT_BYTES as u64,
        },
    )
    .map_err(failed)?;
    if archive.has_duplicate_names() || archive.has_overlapping_files().map_err(failed)? {
        return Err(failed(
            "The animation package has duplicate or overlapping entries",
        ));
    }
    let manifest = archive
        .read("manifest.json", 1 << 20)
        .map_err(failed)?
        .ok_or_else(|| failed("Missing dotLottie manifest"))?;
    let manifest = parse(&manifest)?;
    let entries = manifest
        .get("animations")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| failed("Missing dotLottie animation list"))?;
    let ids = entries.iter().filter_map(|entry| entry["id"].as_str());
    let requested = manifest["initial"]["animation"]
        .as_str()
        .or_else(|| manifest["activeAnimationId"].as_str());
    let id = requested
        .and_then(|requested| ids.clone().find(|&id| id == requested))
        .or_else(|| ids.clone().next())
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 255
                && !id.contains(['/', '\\', '\0'])
                && !matches!(*id, "." | "..")
        })
        .ok_or_else(|| failed("Invalid dotLottie animation ID"))?;
    for directory in ["a", "animations"] {
        if let Some(animation) = archive
            .read(&format!("{directory}/{id}.json"), LOTTIE_JSON_BYTES as u64)
            .map_err(failed)?
        {
            return Ok((Some(parse(&animation)?), entries.len()));
        }
    }
    Ok((None, entries.len()))
}

fn lottie_document(
    document: &Json,
    count: usize,
    edge: u32,
    cancel: &Cancel,
) -> Result<StillPreview, ThumbError> {
    let header = craft::lottie::Header::read(document).map_err(failed)?;
    let mut preview = metadata_only("Lottie rendering is unavailable");
    if header.width >= 1.0
        && header.height >= 1.0
        && header.width <= u32::MAX as f64
        && header.height <= u32::MAX as f64
    {
        preview.dimensions = Some(PixelSize::new(header.width as u32, header.height as u32));
    }
    preview.property("Animations", count.to_string());
    preview.property("Frame rate", format!("{:.3} fps", header.frame_rate));
    preview.property(
        "Duration",
        format!(
            "{:.3} s",
            (header.out_point - header.in_point) / header.frame_rate
        ),
    );
    if let Some(name) = header.name {
        preview.property("Animation", name);
    }
    if let Some(layers) = document.get("layers").and_then(serde_json::Value::as_array) {
        preview.property("Layers", layers.len().to_string());
    }
    let (width, height) = lottie_dimensions(&header, edge)?;
    let mut compositing_pixels_left = 64_000_000;
    let (pixmap, visible) = lottie_frame(
        document,
        &header,
        (width, height),
        header.in_point,
        &mut compositing_pixels_left,
        cancel,
    )?;
    if visible {
        preview.image = straight_rgba(width, height, pixmap.take());
        preview.properties.retain(|(key, _)| *key != "Preview");
        preview.property("Preview", "First frame · supported vector shapes");
    }
    Ok(preview)
}

fn lottie_dimensions(
    header: &craft::lottie::Header<'_>,
    edge: u32,
) -> Result<(u32, u32), ThumbError> {
    if header.width < 1.0 || header.height < 1.0 {
        return Err(failed("Invalid animation canvas"));
    }
    let scale = f64::from(edge) / header.width.max(header.height);
    let width = (header.width * scale).round().max(1.0) as u32;
    let height = (header.height * scale).round().max(1.0) as u32;
    Ok((width, height))
}

pub(crate) fn lottie_frames(
    bytes: &[u8],
    format: Format,
    edge: u32,
    max_alloc: u64,
    max_frames: usize,
    cancel: &Cancel,
) -> Result<Vec<AnimationFrame>, ThumbError> {
    if cancel.is_cancelled() {
        return Err(ThumbError::Cancelled);
    }
    let (document, _) = lottie_source(bytes, format)?;
    let document = document.ok_or(ThumbError::Unsupported)?;
    let header = craft::lottie::Header::read(&document).map_err(failed)?;
    let source_frames = header.out_point - header.in_point;
    let duration = source_frames / header.frame_rate;
    if duration <= 0.0 || duration > 3_600.0 || !duration.is_finite() {
        return Err(failed("Animation duration exceeds the preview limit"));
    }
    // Sample longer clips across their full duration. DetailImage presents frames at no
    // less than 20 ms, so sampling faster would slow the animation.
    let count = (source_frames.ceil().min((duration * 50.0).floor().max(1.0)) as usize)
        .min(max_frames)
        .min(360);
    if count == 0 {
        return Ok(Vec::new());
    }
    let (width, height) = lottie_dimensions(&header, edge.clamp(1, 768))?;
    let frame_pixels = max_alloc / (4 * count as u64);
    if frame_pixels == 0 {
        return Err(failed("Animation exceeds the preview memory limit"));
    }
    let actual_pixels = u64::from(width) * u64::from(height);
    let size = if actual_pixels <= frame_pixels {
        (width, height)
    } else {
        let scale = (frame_pixels as f64 / actual_pixels as f64).sqrt();
        (
            (f64::from(width) * scale)
                .floor()
                .max(1.0)
                .min(frame_pixels as f64) as u32,
            (f64::from(height) * scale)
                .floor()
                .max(1.0)
                .min(frame_pixels as f64) as u32,
        )
    };
    let mut frames = Vec::with_capacity(count);
    let mut visual = false;
    let mut compositing_pixels_left = 300_000_000;
    let step = source_frames / count as f64;
    let step_ms = duration * 1_000.0 / count as f64;
    for i in 0..count {
        let frame = header.in_point + i as f64 * step;
        let (pixmap, visible) = lottie_frame(
            &document,
            &header,
            size,
            frame,
            &mut compositing_pixels_left,
            cancel,
        )?;
        visual |= visible;
        let delay_ms = ((i + 1) as f64 * step_ms).round() - (i as f64 * step_ms).round();
        frames.push(AnimationFrame {
            image: straight_rgba(size.0, size.1, pixmap.take())?,
            delay_ms: delay_ms as u32,
        });
    }
    if visual {
        Ok(frames)
    } else {
        Err(ThumbError::Unsupported)
    }
}

fn lottie_frame(
    document: &Json,
    header: &craft::lottie::Header<'_>,
    (width, height): (u32, u32),
    frame: f64,
    compositing_pixels_left: &mut u64,
    cancel: &Cancel,
) -> Result<(Pixmap, bool), ThumbError> {
    if cancel.is_cancelled() {
        return Err(ThumbError::Cancelled);
    }
    let mut pixmap =
        Pixmap::new(width, height).ok_or_else(|| failed("Invalid animation canvas"))?;
    let Some(layers) = document["layers"].as_array() else {
        return Ok((pixmap, false));
    };
    let scale = (f64::from(width) / header.width).min(f64::from(height) / header.height);
    let assets = document["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .take(2048)
        .filter_map(|asset| {
            Some((
                asset["id"].as_str()?,
                asset["layers"].as_array()?.as_slice(),
            ))
        })
        .collect();
    let mut work = LottieWork {
        segments_left: 2048,
        groups: vec![LottieGroup::new(1.0, None)],
    };
    lottie_layers(
        layers,
        &LottieComposition {
            assets,
            frame_rate: header.frame_rate,
            cancel,
        },
        frame,
        LottieScope {
            transform: Transform::from_scale(scale as f32, scale as f32),
            group: 0,
        },
        0,
        &mut work,
    )?;
    composite_lottie_group(
        0,
        &work.groups,
        &mut pixmap,
        compositing_pixels_left,
        cancel,
    )?;
    let visible = pixmap
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| pixel[3] != 0);
    Ok((pixmap, visible))
}

struct LottieComposition<'a> {
    assets: HashMap<&'a str, &'a [Json]>,
    frame_rate: f64,
    cancel: &'a Cancel,
}

fn lottie_layers(
    layers: &[Json],
    composition: &LottieComposition<'_>,
    frame: f64,
    scope: LottieScope,
    depth: usize,
    work: &mut LottieWork,
) -> Result<(), ThumbError> {
    if depth >= 16 || work.segments_left == 0 {
        return Ok(());
    }
    let by_index: HashMap<_, _> = layers
        .iter()
        .take(2048)
        .filter_map(|layer| Some((layer["ind"].as_i64()?, layer)))
        .collect();
    for layer in layers.iter().take(2048) {
        if composition.cancel.is_cancelled() {
            return Err(ThumbError::Cancelled);
        }
        let Some(left) = work.segments_left.checked_sub(1) else {
            break;
        };
        work.segments_left = left;
        if layer["hd"] == true
            || layer["ddd"].as_i64().is_some_and(|value| value != 0)
            || layer["hasMask"] == true
            || layer["masksProperties"]
                .as_array()
                .is_some_and(|masks| !masks.is_empty())
            || layer["tt"].as_i64().is_some_and(|value| value != 0)
            || layer["td"].as_i64().is_some_and(|value| value != 0)
            || layer["ip"].as_f64().is_some_and(|start| frame < start)
            || layer["op"].as_f64().is_some_and(|end| frame >= end)
        {
            continue;
        }
        let (pose, opacity) = lottie_pose(&layer["ks"], frame);
        if opacity <= 0.0 {
            continue;
        }
        let Some(transform) = lottie_parent_pose(layer, &by_index, frame, pose) else {
            continue;
        };
        let transform = transform.post_concat(scope.transform);
        if let Some(shapes) = layer["shapes"].as_array() {
            let group = work.group(scope.group, opacity, None);
            lottie_shapes(
                shapes,
                frame,
                LottieScope { transform, group },
                0,
                work,
                composition.cancel,
            )?;
        } else if layer["ty"] == 0
            && let Some(layers) = layer["refId"]
                .as_str()
                .and_then(|id| composition.assets.get(id))
        {
            let clip = lottie_layer_rect(layer, "w", "h")
                .and_then(|rect| PathBuilder::from_rect(rect).transform(transform));
            let group = work.group(scope.group, opacity, clip);
            let stretch = layer["sr"].as_f64().filter(|v| *v != 0.0).unwrap_or(1.0);
            let start = layer["st"].as_f64().unwrap_or(0.0);
            let local = (frame - start) / stretch;
            let remapped = lottie_scalar(&layer["tm"], local, f32::NAN);
            let local_frame = if remapped.is_finite() {
                f64::from(remapped) * composition.frame_rate
            } else {
                local
            };
            lottie_layers(
                layers,
                composition,
                local_frame,
                LottieScope { transform, group },
                depth + 1,
                work,
            )?;
        } else if layer["ty"] == 1
            && let Some(color) = layer["sc"].as_str()
            && let Some(rect) = lottie_layer_rect(layer, "sw", "sh")
            && let Some(path) = PathBuilder::from_rect(rect).transform(transform)
        {
            let [r, g, b] =
                craft::lottie::hex_color(color).map(|component| (component * 255.0).round() as u8);
            let paint = lottie_paint([r, g, b], opacity);
            work.groups[scope.group]
                .draws
                .push(LottieDraw::Fill(path, paint, FillRule::Winding));
        }
    }
    Ok(())
}

fn lottie_layer_rect(layer: &Json, width: &str, height: &str) -> Option<Rect> {
    Rect::from_xywh(
        0.0,
        0.0,
        layer[width].as_f64()? as f32,
        layer[height].as_f64()? as f32,
    )
}

fn lottie_parent_pose<'a>(
    mut layer: &'a Json,
    layers: &HashMap<i64, &'a Json>,
    frame: f64,
    mut transform: Transform,
) -> Option<Transform> {
    for _ in 0..24 {
        let Some(parent) = layer["parent"].as_i64() else {
            return Some(transform);
        };
        layer = layers.get(&parent)?;
        transform = transform.post_concat(lottie_pose(&layer["ks"], frame).0);
    }
    None
}

struct LottieSample<'a> {
    start: &'a Json,
    end: Option<LottieSegment<'a>>,
}

struct LottieSegment<'a> {
    end: &'a Json,
    out_ease: &'a Json,
    in_ease: &'a Json,
    progress: f64,
    spatial_out: &'a Json,
    spatial_in: &'a Json,
}

impl<'a> LottieSample<'a> {
    fn at(property: &'a Json, frame: f64) -> Option<Self> {
        let value = if property.is_object() {
            property.get("k")?
        } else {
            property
        };
        if !craft::lottie::is_animated(property) {
            return Some(Self {
                start: value,
                end: None,
            });
        }
        let keys = value.as_array()?;
        let timestamp = |key: &Json| key["t"].as_f64().unwrap_or(0.0);
        let index = keys
            .partition_point(|key| timestamp(key) <= frame)
            .saturating_sub(1);
        let start = keys.get(index)?;
        let value = start.get("s").or_else(|| {
            let previous = keys.get(index.checked_sub(1)?)?;
            previous.get("e").or_else(|| previous.get("s"))
        })?;
        let end = keys.get(index + 1).and_then(|end| {
            let first = timestamp(start);
            let span = timestamp(end) - first;
            if start["h"] == 1 || span <= 0.0 || frame <= first {
                return None;
            }
            Some(LottieSegment {
                end: end.get("s").or_else(|| start.get("e"))?,
                out_ease: &start["o"],
                in_ease: start.get("i").unwrap_or(&end["i"]),
                progress: ((frame - first) / span).clamp(0.0, 1.0),
                spatial_out: &start["to"],
                spatial_in: &start["ti"],
            })
        });
        Some(Self { start: value, end })
    }

    fn number(&self, dimension: usize, fallback: f32, spatial: bool) -> f32 {
        let read = |value: &Json| {
            if dimension == 0 {
                value.as_f64().or_else(|| value[0].as_f64())
            } else {
                value[dimension].as_f64()
            }
        };
        let Some(start) = read(self.start) else {
            return fallback;
        };
        let Some((segment, end)) = self
            .end
            .as_ref()
            .and_then(|segment| Some((segment, read(segment.end)?)))
        else {
            return start as f32;
        };
        if spatial && segment.spatial_out.is_array() && segment.spatial_in.is_array() {
            let out = segment.spatial_out[dimension].as_f64().unwrap_or(0.0);
            let incoming = segment.spatial_in[dimension].as_f64().unwrap_or(0.0);
            return cubic(start, start + out, end + incoming, end, segment.eased(0)) as f32;
        }
        (start + (end - start) * segment.eased(dimension)) as f32
    }
}

impl LottieSegment<'_> {
    fn eased(&self, dimension: usize) -> f64 {
        let ease = craft::lottie::Tangents::read(self.out_ease, self.in_ease, dimension);
        if ease.is_linear() {
            return self.progress;
        }
        let mut low = 0.0;
        let mut high = 1.0;
        for _ in 0..15 {
            let t = (low + high) * 0.5;
            if cubic(0.0, ease.ox, ease.ix, 1.0, t) < self.progress {
                low = t;
            } else {
                high = t;
            }
        }
        cubic(0.0, ease.oy, ease.iy, 1.0, (low + high) * 0.5)
    }
}

fn cubic(a: f64, b: f64, c: f64, d: f64, t: f64) -> f64 {
    let u = 1.0 - t;
    u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d
}

fn lottie_scalar(value: &Json, frame: f64, fallback: f32) -> f32 {
    LottieSample::at(value, frame).map_or(fallback, |sample| sample.number(0, fallback, false))
}

fn lottie_pair(value: &Json, frame: f64, fallback: [f32; 2]) -> [f32; 2] {
    if value["s"] == true || value["s"] == 1 {
        return [
            lottie_scalar(&value["x"], frame, fallback[0]),
            lottie_scalar(&value["y"], frame, fallback[1]),
        ];
    }
    LottieSample::at(value, frame).map_or(fallback, |sample| {
        [0, 1].map(|i| sample.number(i, fallback[i], true))
    })
}

fn lottie_path(item: &Json, frame: f64, max_segments: usize) -> Option<craft::lottie::Bezier> {
    let value = LottieSample::at(&item["ks"], frame)?;
    let path = |value: &Json| {
        let object = value.as_array().and_then(|a| a.first()).unwrap_or(value);
        let vertices = object["v"].as_array()?;
        if vertices.is_empty()
            || vertices.len() > max_segments
            || ["i", "o"].iter().any(|key| {
                object[*key]
                    .as_array()
                    .is_some_and(|tangents| tangents.len() > max_segments)
            })
        {
            return None;
        }
        craft::lottie::Bezier::from_json(object, item["closed"] == true)
    };
    let mut start = path(value.start)?;
    if let Some(segment) = value.end
        && let Some(end) = path(segment.end)
        && start.closed == end.closed
        && start.vertices.len() == end.vertices.len()
    {
        let t = segment.eased(0);
        for (start, end) in [
            (&mut start.vertices, end.vertices),
            (&mut start.in_tangents, end.in_tangents),
            (&mut start.out_tangents, end.out_tangents),
        ] {
            for (p, q) in start.iter_mut().zip(end) {
                for (a, b) in p.iter_mut().zip(q) {
                    *a += (b - *a) * t;
                }
            }
        }
    }
    Some(start)
}

fn lottie_pose(pose: &Json, frame: f64) -> (Transform, f32) {
    let [ax, ay] = lottie_pair(&pose["a"], frame, [0.0; 2]);
    let [px, py] = lottie_pair(&pose["p"], frame, [0.0; 2]);
    let [sx, sy] = lottie_pair(&pose["s"], frame, [100.0; 2]);
    let rotation = lottie_scalar(&pose["r"], frame, 0.0);
    let opacity = lottie_scalar(&pose["o"], frame, 100.0).clamp(0.0, 100.0) / 100.0;
    (
        Transform::from_translate(-ax, -ay)
            .post_scale(sx / 100.0, sy / 100.0)
            .post_rotate(rotation)
            .post_translate(px, py),
        opacity,
    )
}

struct LottieScope {
    transform: Transform,
    group: usize,
}

struct LottieWork {
    segments_left: usize,
    groups: Vec<LottieGroup>,
}

impl LottieWork {
    fn group(&mut self, parent: usize, opacity: f32, clip: Option<ShapePath>) -> usize {
        if opacity >= 1.0 && clip.is_none() {
            return parent;
        }
        let group = self.groups.len();
        self.groups.push(LottieGroup::new(opacity, clip));
        self.groups[parent].draws.push(LottieDraw::Group(group));
        group
    }
}

struct LottiePath {
    shape: ShapePath,
    group: usize,
}

struct LottieGroup {
    opacity: f32,
    clip: Option<ShapePath>,
    draws: Vec<LottieDraw>,
}

impl LottieGroup {
    fn new(opacity: f32, clip: Option<ShapePath>) -> Self {
        Self {
            opacity,
            clip,
            draws: Vec::new(),
        }
    }
}

enum LottieDraw {
    Fill(ShapePath, Paint<'static>, FillRule),
    Stroke(ShapePath, Paint<'static>, Stroke),
    Group(usize),
}

fn composite_lottie_group(
    index: usize,
    groups: &[LottieGroup],
    destination: &mut Pixmap,
    pixels_left: &mut u64,
    cancel: &Cancel,
) -> Result<(), ThumbError> {
    let group = &groups[index];
    if group.draws.is_empty() {
        return Ok(());
    }
    // Paint the group's contents, including child groups, before applying its opacity.
    let mut layer = if group.opacity < 1.0 || group.clip.is_some() {
        let (width, height) = (destination.width(), destination.height());
        let surfaces = 1 + u64::from(group.clip.is_some());
        *pixels_left = pixels_left
            .checked_sub(u64::from(width) * u64::from(height) * surfaces)
            .ok_or_else(|| failed("Lottie groups exceed the compositing budget"))?;
        Some(Pixmap::new(width, height).ok_or_else(|| failed("Invalid animation group canvas"))?)
    } else {
        None
    };
    let target = layer.as_mut().unwrap_or(destination);
    for draw in group.draws.iter().rev() {
        if cancel.is_cancelled() {
            return Err(ThumbError::Cancelled);
        }
        match draw {
            LottieDraw::Fill(path, paint, rule) => {
                lottie_raster_budget(path, target, 0.0, pixels_left)?;
                target.fill_path(path, paint, *rule, Transform::identity(), None);
            }
            LottieDraw::Stroke(path, paint, stroke) => {
                lottie_raster_budget(path, target, stroke.width, pixels_left)?;
                target.stroke_path(path, paint, stroke, Transform::identity(), None);
            }
            LottieDraw::Group(child) => {
                composite_lottie_group(*child, groups, target, pixels_left, cancel)?;
            }
        }
    }
    if let Some(layer) = layer {
        let mask = group
            .clip
            .as_ref()
            .map(|path| {
                let mut mask = Mask::new(layer.width(), layer.height())
                    .ok_or_else(|| failed("Invalid Lottie clip size"))?;
                mask.fill_path(path, FillRule::Winding, true, Transform::identity());
                Ok(mask)
            })
            .transpose()?;
        destination.draw_pixmap(
            0,
            0,
            layer.as_ref(),
            &PixmapPaint {
                opacity: group.opacity,
                ..PixmapPaint::default()
            },
            Transform::identity(),
            mask.as_ref(),
        );
    }
    Ok(())
}

fn lottie_raster_budget(
    path: &ShapePath,
    output: &Pixmap,
    padding: f32,
    left: &mut u64,
) -> Result<(), ThumbError> {
    let bounds = path.bounds();
    let extent = |start: f32, end: f32, limit: u32| {
        let edge = |value: f32| value.clamp(0.0, limit as f32);
        (edge(end.ceil() + padding) - edge(start.floor() - padding)) as u64
    };
    let width = extent(bounds.left(), bounds.right(), output.width());
    let height = extent(bounds.top(), bounds.bottom(), output.height());
    *left = left
        .checked_sub(width * height)
        .ok_or_else(|| failed("Lottie shapes exceed the preview rendering budget"))?;
    Ok(())
}

fn lottie_paint([r, g, b]: [u8; 3], opacity: f32) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(r, g, b, (opacity.clamp(0.0, 1.0) * 255.0).round() as u8);
    paint
}

fn lottie_stroke(item: &Json, frame: f64, transform: Transform) -> Option<Stroke> {
    let scale = (transform.sx * transform.sy - transform.kx * transform.ky)
        .abs()
        .sqrt();
    let width = lottie_scalar(&item["w"], frame, 0.0) * scale;
    if !width.is_finite() || !(0.0..=1536.0).contains(&width) || width == 0.0 {
        return None;
    }
    let line_cap = match item["lc"].as_u64() {
        Some(2) => LineCap::Round,
        Some(3) => LineCap::Square,
        _ => LineCap::Butt,
    };
    let line_join = match item["lj"].as_u64() {
        Some(2) => LineJoin::Round,
        Some(3) => LineJoin::Bevel,
        _ => LineJoin::Miter,
    };
    Some(Stroke {
        width,
        miter_limit: lottie_scalar(&item["ml"], frame, 4.0).clamp(1.0, 100.0),
        line_cap,
        line_join,
        ..Stroke::default()
    })
}

fn lottie_shapes(
    items: &[Json],
    frame: f64,
    scope: LottieScope,
    depth: usize,
    work: &mut LottieWork,
    cancel: &Cancel,
) -> Result<Vec<LottiePath>, ThumbError> {
    if depth >= 24 {
        return Ok(Vec::new());
    }
    let mut paths: Vec<LottiePath> = Vec::new();
    let transformed = |shape: ShapePath| {
        shape.transform(scope.transform).map(|shape| LottiePath {
            shape,
            group: scope.group,
        })
    };
    for item in items {
        if cancel.is_cancelled() {
            return Err(ThumbError::Cancelled);
        }
        let Some(left) = work.segments_left.checked_sub(1) else {
            break;
        };
        work.segments_left = left;
        if item["hd"] == true {
            continue;
        }
        match item["ty"].as_str() {
            Some(kind @ ("el" | "rc")) => {
                let [x, y] = lottie_pair(&item["p"], frame, [0.0; 2]);
                let [w, h] = lottie_pair(&item["s"], frame, [0.0; 2]);
                if let Some(rect) = Rect::from_xywh(x - w / 2.0, y - h / 2.0, w, h) {
                    let mut path = PathBuilder::new();
                    if kind == "el" {
                        path.push_oval(rect);
                    } else {
                        path.push_rect(rect);
                    }
                    paths.extend(path.finish().and_then(transformed));
                }
            }
            Some(kind @ ("fl" | "st")) => {
                let Some(rgb) = LottieSample::at(&item["c"], frame) else {
                    continue;
                };
                let stroke = if kind == "st" {
                    let Some(stroke) = lottie_stroke(item, frame, scope.transform) else {
                        continue;
                    };
                    Some(stroke)
                } else {
                    None
                };
                let segments = paths.iter().map(|path| path.shape.verbs().len()).sum();
                let Some(left) = work.segments_left.checked_sub(segments) else {
                    break;
                };
                work.segments_left = left;
                let rgb = [0, 1, 2]
                    .map(|i| (rgb.number(i, 0.0, false).clamp(0.0, 1.0) * 255.0).round() as u8);
                let alpha = lottie_scalar(&item["o"], frame, 100.0).clamp(0.0, 100.0) / 100.0;
                let paint = lottie_paint(rgb, alpha);
                let rule = if item["r"] == 2 {
                    FillRule::EvenOdd
                } else {
                    FillRule::Winding
                };
                for run in paths.chunk_by(|a, b| a.group == b.group) {
                    let mut combined = PathBuilder::new();
                    for path in run {
                        combined.push_path(&path.shape);
                    }
                    if let Some(path) = combined.finish() {
                        let draw = if let Some(stroke) = &stroke {
                            LottieDraw::Stroke(path, paint.clone(), stroke.clone())
                        } else {
                            LottieDraw::Fill(path, paint.clone(), rule)
                        };
                        work.groups[run[0].group].draws.push(draw);
                    }
                }
            }
            Some("sh") => {
                if let Some(path) = lottie_path(item, frame, work.segments_left)
                    && let Some(&[x, y]) = path.vertices.first()
                {
                    work.segments_left -= path.vertices.len();
                    let mut builder = PathBuilder::new();
                    builder.move_to(x as f32, y as f32);
                    let segments = path.vertices.len() - usize::from(!path.closed);
                    for i in 0..segments {
                        let next = (i + 1) % path.vertices.len();
                        let [ax, ay] = path.vertices[i];
                        let [bx, by] = path.vertices[next];
                        let [ox, oy] = path.out_tangents[i];
                        let [ix, iy] = path.in_tangents[next];
                        builder.cubic_to(
                            (ax + ox) as f32,
                            (ay + oy) as f32,
                            (bx + ix) as f32,
                            (by + iy) as f32,
                            bx as f32,
                            by as f32,
                        );
                    }
                    if path.closed {
                        builder.close();
                    }
                    paths.extend(builder.finish().and_then(transformed));
                }
            }
            Some("gr") => {
                if let Some(children) = item["it"].as_array() {
                    let mut transform_item = None;
                    let mut exhausted = false;
                    for child in children {
                        if cancel.is_cancelled() {
                            return Err(ThumbError::Cancelled);
                        }
                        let Some(left) = work.segments_left.checked_sub(1) else {
                            exhausted = true;
                            break;
                        };
                        work.segments_left = left;
                        if child["ty"] == "tr" {
                            transform_item = Some(child);
                            break;
                        }
                    }
                    if exhausted {
                        break;
                    }
                    let (pose, alpha) = transform_item
                        .map_or((Transform::identity(), 1.0), |child| {
                            lottie_pose(child, frame)
                        });
                    if alpha <= 0.0 {
                        continue;
                    }
                    let group = work.group(scope.group, alpha, None);
                    paths.extend(lottie_shapes(
                        children,
                        frame,
                        LottieScope {
                            transform: pose.post_concat(scope.transform),
                            group,
                        },
                        depth + 1,
                        work,
                        cancel,
                    )?);
                }
            }
            _ => {}
        }
    }
    Ok(paths)
}

fn sketch(bytes: &[u8], limits: Limits) -> Result<StillPreview, ThumbError> {
    let archive = craft::sketch::Archive::open(bytes).map_err(failed)?;
    let mut preview = metadata_only("No saved Sketch preview is embedded");
    preview.property("Pages", archive.pages.len().to_string());
    preview.property("Sketch format version", archive.version.to_string());
    match zip_preview(
        bytes,
        &["previews/preview.png", "preview.png", "thumbnail.png"],
        limits,
    ) {
        Ok(image) => {
            preview.image = Ok(image);
            preview.properties.retain(|(key, _)| *key != "Preview");
        }
        Err(ThumbError::Unsupported) => {}
        Err(error) => preview.image = Err(error),
    }
    Ok(preview)
}

fn after_effects(bytes: &[u8]) -> Result<StillPreview, ThumbError> {
    let file = craft::aep::parse_any(bytes).map_err(failed)?;
    let mut preview = metadata_only("After Effects composition rendering is unavailable");
    if let Some(project) = craft::aep::Project::new(&file) {
        let mut pending: Vec<_> = project.items().take(25_000).collect();
        let mut items = 0;
        let mut compositions = 0;
        while let Some(item) = pending.pop() {
            items += 1;
            if item.kind() == Some(craft::aep::ItemKind::Composition) {
                compositions += 1;
            }
            if items == 25_000 {
                preview.property("Project items", "At least 25000");
                return Ok(preview);
            }
            pending.extend(item.children().take(25_000 - items - pending.len()));
        }
        preview.property("Project items", items.to_string());
        preview.property("Compositions", compositions.to_string());
    }
    Ok(preview)
}

fn xcf(bytes: &[u8], edge: u32, cancel: &Cancel) -> Result<StillPreview, ThumbError> {
    let mut inflated = Vec::new();
    let bytes = if bytes.starts_with(b"\x1f\x8b") {
        flate2::read::GzDecoder::new(bytes)
            .take(INPUT_BYTES as u64 + 1)
            .read_to_end(&mut inflated)
            .map_err(failed)?;
        if inflated.len() > INPUT_BYTES {
            return Err(failed("Expanded XCF exceeds the preview read limit"));
        }
        &inflated
    } else {
        bytes
    };
    let keep_going = || !cancel.is_cancelled();
    let xcf = craft::xcf::Xcf::parse_with(bytes, &keep_going).map_err(failed)?;
    let image = xcf.image();
    let mut preview = metadata_only("No visible XCF layers could be rendered");
    preview.property("Layers", image.layers.len().to_string());
    preview.property("XCF version", image.version.to_string());
    preview.dimensions = Some(PixelSize::new(image.width, image.height));
    let scale = (f64::from(edge) / f64::from(image.width.max(image.height))).min(1.0);
    let width = (f64::from(image.width) * scale).round().max(1.0) as u32;
    let height = (f64::from(image.height) * scale).round().max(1.0) as u32;
    let mut canvas = vec![[0.0; 4]; (width * height) as usize];
    let mut budget = 256 << 20;
    let hidden_groups: std::collections::HashSet<_> = image
        .layers
        .iter()
        .filter(|layer| layer.group && !layer.visible && !layer.item_path.is_empty())
        .map(|layer| layer.item_path.as_slice())
        .collect();
    let mut approximate = image.icc_profile.is_some();
    let mut drew = false;
    let mut work = 20_000_000usize;
    for (index, layer) in image.layers.iter().enumerate().rev() {
        if !keep_going() {
            return Err(ThumbError::Cancelled);
        }
        if !layer.visible
            || layer.floating_selection
            || (1..layer.item_path.len())
                .any(|depth| hidden_groups.contains(&layer.item_path[..depth]))
        {
            continue;
        }
        if layer.group {
            approximate |= layer.opacity != 1.0 || layer.has_mask();
            continue;
        }
        let Some(left) = work.checked_sub(canvas.len()) else {
            preview.property(
                "Preview detail",
                "Some layers exceeded the compositing budget",
            );
            break;
        };
        work = left;
        let pixels = match xcf.layer_pixels(index, &mut budget, &keep_going) {
            Ok(Some(pixels)) => pixels,
            Ok(None) => continue,
            Err(error) => {
                preview.property("Preview detail", error.to_string());
                break;
            }
        };
        let mask = if layer.apply_mask && layer.has_mask() {
            match xcf.layer_mask(index, &mut budget, &keep_going) {
                Ok(mask) => mask.map(|(_, pixels)| pixels),
                Err(_) if !keep_going() => return Err(ThumbError::Cancelled),
                Err(error) => {
                    preview.property("Preview detail", error.to_string());
                    break;
                }
            }
        } else {
            None
        };
        approximate |= !matches!(layer.mode, 0 | 28) || layer.clipped || layer.effects != 0;
        blend_xcf(
            &mut canvas,
            (width, height),
            scale,
            layer,
            &pixels,
            mask.as_ref(),
        );
        drew = true;
    }
    if drew {
        let mut data = Vec::with_capacity(canvas.len() * 4);
        for [r, g, b, alpha] in canvas {
            let rgb = if alpha > 0.0 {
                [r / alpha, g / alpha, b / alpha]
            } else {
                [0.0; 3]
            };
            if image.precision.linear {
                data.extend(rgb.map(craft::color::linear_to_srgb_u8));
            } else {
                data.extend(rgb.map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8));
            }
            data.push((alpha * 255.0).round() as u8);
        }
        preview.image = rgba(width, height, data);
        preview.properties.retain(|(key, _)| *key != "Preview");
        if approximate {
            preview.property("Preview", "Approximate composite of visible layers");
        }
    }
    Ok(preview)
}

fn blend_xcf(
    canvas: &mut [[f32; 4]],
    (width, height): (u32, u32),
    scale: f64,
    layer: &craft::xcf::Layer,
    pixels: &craft::xcf::Pixels,
    mask: Option<&craft::xcf::Pixels>,
) {
    for y in 0..height {
        let sy = (f64::from(y) / scale) as i64 - i64::from(layer.y);
        if !(0..i64::from(pixels.height)).contains(&sy) {
            continue;
        }
        for x in 0..width {
            let sx = (f64::from(x) / scale) as i64 - i64::from(layer.x);
            if !(0..i64::from(pixels.width)).contains(&sx) {
                continue;
            }
            let index = (sy as usize * pixels.width as usize + sx as usize) * pixels.channels;
            let Some(sample) = pixels.data.get(index..index + pixels.channels) else {
                continue;
            };
            let (rgb, alpha) = match sample {
                [g] => ([*g; 3], 1.0),
                [g, a] => ([*g; 3], *a),
                [r, g, b] => ([*r, *g, *b], 1.0),
                [r, g, b, a] => ([*r, *g, *b], *a),
                _ => continue,
            };
            let mask = mask.map_or(1.0, |mask| {
                if sx < i64::from(mask.width) && sy < i64::from(mask.height) {
                    mask.data
                        .get(sy as usize * mask.width as usize + sx as usize)
                        .copied()
                        .unwrap_or(0.0)
                } else {
                    0.0
                }
            });
            let alpha = (alpha * layer.opacity * mask).clamp(0.0, 1.0);
            if !alpha.is_finite() {
                continue;
            }
            let dest = &mut canvas[(y * width + x) as usize];
            for i in 0..3 {
                let src = if rgb[i].is_finite() { rgb[i] } else { 0.0 };
                dest[i] = src * alpha + dest[i] * (1.0 - alpha);
            }
            dest[3] = alpha + dest[3] * (1.0 - alpha);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moving_shape() -> Json {
        serde_json::json!({
            "w": 64, "h": 64, "fr": 12, "ip": 0, "op": 12,
            "layers": [{
                "ty": 4, "ip": 1, "op": 12,
                "ks": { "p": { "a": 1, "k": [
                    {"t": 0, "s": [10, 32], "o": {"x": 0.3, "y": 0}, "i": {"x": 0.7, "y": 1}},
                    {"t": 10, "s": [50, 32]}
                ] } },
                "shapes": [
                    {"ty": "el", "p": {"k": [0, 0]}, "s": {"k": [12, 12]}},
                    {"ty": "fl", "c": {"k": [0.2, 0.6, 1, 1]}, "o": {"k": 100}}
                ]
            }]
        })
    }

    fn alpha(image: &Image, x: usize, y: usize) -> u8 {
        let (width, _) = image.dimensions();
        image.to_rgba8()[(y * width as usize + x) * 4 + 3]
    }

    #[test]
    fn lottie_frames_sample_motion_and_keep_transparent_intro() {
        let bytes = serde_json::to_vec(&moving_shape()).unwrap();
        let frames =
            lottie_frames(&bytes, Format::Lottie, 64, 1 << 20, 12, &Cancel::new()).unwrap();
        assert_eq!(frames.len(), 12);
        assert_eq!(frames.iter().map(|frame| frame.delay_ms).sum::<u32>(), 1000);
        assert!(
            frames[0]
                .image
                .to_rgba8()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[3] == 0)
        );
        assert_eq!(alpha(&frames[5].image, 30, 32), 255);
        assert_eq!(alpha(&frames[5].image, 10, 32), 0);
        assert_eq!(alpha(&frames[10].image, 50, 32), 255);
    }

    #[test]
    fn dotlottie_renders_manifest_selection_in_both_package_layouts() {
        let mut selected = moving_shape();
        selected["layers"][0]["ip"] = 0.into();
        let selected = serde_json::to_vec(&selected).unwrap();
        for (directory, manifest) in [
            (
                "animations",
                serde_json::json!({
                    "version": "1", "activeAnimationId": "selected",
                    "animations": [{"id": "default"}, {"id": "selected"}]
                }),
            ),
            (
                "a",
                serde_json::json!({
                    "version": "2", "initial": {"animation": "selected"},
                    "animations": [{"id": "default"}, {"id": "selected"}]
                }),
            ),
        ] {
            let bytes = craft::lottie::zip::try_store_with_compression(
                &[
                    (
                        "manifest.json".into(),
                        serde_json::to_vec(&manifest).unwrap(),
                    ),
                    (format!("{directory}/default.json"), b"{}".to_vec()),
                    (format!("{directory}/selected.json"), selected.clone()),
                ],
                craft::lottie::zip::Compression::Deflated,
            )
            .unwrap();
            let frames =
                lottie_frames(&bytes, Format::DotLottie, 128, 4096, 4, &Cancel::new()).unwrap();
            assert_eq!(frames.len(), 4);
            assert!(
                frames
                    .iter()
                    .map(|frame| frame.image.to_rgba8().len())
                    .sum::<usize>()
                    <= 4096
            );
            assert_eq!(frames.iter().map(|frame| frame.delay_ms).sum::<u32>(), 1000);
            let poster = lottie(&bytes, Format::DotLottie, 64, &Cancel::new()).unwrap();
            assert_eq!(alpha(&poster.image.unwrap(), 10, 32), 255);
        }
    }

    #[test]
    fn lottie_precomp_clips_parented_layers() {
        let inner = serde_json::json!({
            "id": "content",
            "layers": [
                {"ind": 1, "ty": 3, "ks": {"p": {"k": [12, 0]}}},
                {"ind": 2, "parent": 1, "ty": 1, "sw": 30, "sh": 20, "sc": "#55aaff"}
            ]
        });
        let document = serde_json::json!({
            "w": 64, "h": 64, "fr": 12, "ip": 0, "op": 2,
            "assets": [inner],
            "layers": [{
                "ty": 0, "refId": "content", "w": 20, "h": 20,
                "ks": {"p": {"k": [16, 16]}}
            }]
        });
        let bytes = serde_json::to_vec(&document).unwrap();
        let frames = lottie_frames(&bytes, Format::Lottie, 64, 1 << 20, 2, &Cancel::new()).unwrap();
        let image = &frames[0].image;
        assert_eq!(alpha(image, 20, 20), 0);
        assert_eq!(alpha(image, 30, 20), 255);
        assert_eq!(alpha(image, 40, 20), 0);
    }
}
