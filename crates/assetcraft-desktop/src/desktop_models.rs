use std::{
    fs::File,
    io::Read,
    path::{Component, Path},
    sync::LazyLock,
};

use assetcraft::Format;
use cap_primitives::fs::{self, OpenOptions, OpenOptionsExt};
use craft::behavior::kurbo::PathEl;
use craft::browse::thumbs::ThumbError;
use craft::host::queue::Cancel;
use craft::image_codecs::{self, ChannelLayout, DecodeOptions, Image};
use craft::mesh::{self, Limits, Scene};
use craft::svg::tree::draw::tiny_skia;

use crate::desktop_documents::StillPreview;

const MAX_EDGE: u32 = 768;
const MAX_VERTICES: usize = 5_000_000;
const MAX_TRIANGLES: usize = 3_000_000;
const MAX_DRAW_WORK: usize = 128_000_000;
const MAX_DEPENDENCY_BYTES: usize = 256 << 20;
pub(crate) const VIEWER_TEXTURE_EDGE: u32 = 1024;
const THUMB_TEXTURE_EDGE: u32 = 256;
const MAX_TEXTURE_COUNT: usize = 64;
const MAX_DECODE_PIXELS: u64 = 16_777_216;
const MAX_DECODE_ALLOC: u64 = 64 << 20;
const MAX_TOTAL_TEXTURE_BYTES: usize = 64 << 20;

static SRGB_TO_LINEAR_LUT: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let s = i as f32 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    })
});

pub(crate) struct Texture {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Texture {
    pub(crate) fn rgba8(&self) -> ([u32; 2], &[u8]) {
        ([self.width, self.height], &self.rgba)
    }

    fn decode(bytes: &[u8], max_edge: u32, budget_left: &mut usize) -> Option<Self> {
        let max_edge = max_edge.clamp(1, VIEWER_TEXTURE_EDGE);
        let options = DecodeOptions {
            limits: image_codecs::Limits {
                max_pixels: MAX_DECODE_PIXELS,
                max_alloc: MAX_DECODE_ALLOC,
                ..Default::default()
            },
            ..Default::default()
        };
        let image = image_codecs::decode_with(bytes, &options).ok()?;
        let (src_w, src_h) = image.dimensions();
        if src_w == 0 || src_h == 0 {
            return None;
        }
        let src_bytes = (src_w as usize)
            .checked_mul(src_h as usize)?
            .checked_mul(4)?;
        let src_rgba = image.to_rgba8();
        if src_rgba.len() != src_bytes {
            return None;
        }
        let (width, height, rgba) = if src_w > max_edge || src_h > max_edge {
            let max_dim = u64::from(src_w.max(src_h));
            let dst_w = ((u64::from(src_w) * u64::from(max_edge)) / max_dim).max(1) as u32;
            let dst_h = ((u64::from(src_h) * u64::from(max_edge)) / max_dim).max(1) as u32;
            let dst_bytes = (dst_w as usize)
                .checked_mul(dst_h as usize)?
                .checked_mul(4)?;
            if dst_bytes > *budget_left {
                return None;
            }
            let downsampled = downsample_rgba8(&src_rgba, src_w, src_h, dst_w, dst_h)?;
            (dst_w, dst_h, downsampled)
        } else {
            if src_rgba.len() > *budget_left {
                return None;
            }
            (src_w, src_h, src_rgba)
        };
        *budget_left = budget_left.checked_sub(rgba.len())?;
        Some(Self {
            width,
            height,
            rgba,
        })
    }

    pub(crate) fn sample_srgb(&self, uv: [f32; 2], tex: &mesh::TextureRef) -> [f32; 4] {
        let lut = &*SRGB_TO_LINEAR_LUT;
        self.sample_inner(uv, tex, |px| {
            [
                lut[px[0] as usize],
                lut[px[1] as usize],
                lut[px[2] as usize],
                f32::from(px[3]) * (1.0 / 255.0),
            ]
        })
    }

    pub(crate) fn sample_linear(&self, uv: [f32; 2], tex: &mesh::TextureRef) -> [f32; 4] {
        self.sample_inner(uv, tex, |px| {
            [
                f32::from(px[0]) * (1.0 / 255.0),
                f32::from(px[1]) * (1.0 / 255.0),
                f32::from(px[2]) * (1.0 / 255.0),
                f32::from(px[3]) * (1.0 / 255.0),
            ]
        })
    }

    fn sample_inner(
        &self,
        uv: [f32; 2],
        tex: &mesh::TextureRef,
        decode: impl Fn([u8; 4]) -> [f32; 4],
    ) -> [f32; 4] {
        let [u, v] = match tex.transform {
            Some(tf) => tf.apply(uv),
            None => uv,
        };
        if !u.is_finite() || !v.is_finite() {
            return [1.0; 4];
        }
        let u = wrap_coord(u, tex.wrap[0]);
        let v = wrap_coord(v, tex.wrap[1]);
        let ([w, h], rgba) = self.rgba8();
        let (w, h) = (w as usize, h as usize);
        let fx = (u * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
        let fy = (v * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let x0 = fx as usize;
        let y0 = fy as usize;
        let x1 = if tex.wrap[0] == mesh::Wrap::Repeat {
            (x0 + 1) % w
        } else {
            (x0 + 1).min(w - 1)
        };
        let y1 = if tex.wrap[1] == mesh::Wrap::Repeat {
            (y0 + 1) % h
        } else {
            (y0 + 1).min(h - 1)
        };
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;
        let fetch = |x: usize, y: usize| -> [f32; 4] {
            let off = (y * w + x) * 4;
            decode([rgba[off], rgba[off + 1], rgba[off + 2], rgba[off + 3]])
        };
        let c00 = fetch(x0, y0);
        let c10 = fetch(x1, y0);
        let c01 = fetch(x0, y1);
        let c11 = fetch(x1, y1);
        let itx = 1.0 - tx;
        let ity = 1.0 - ty;
        std::array::from_fn(|i| {
            (c00[i] * itx + c10[i] * tx) * ity + (c01[i] * itx + c11[i] * tx) * ty
        })
    }
}

fn wrap_coord(value: f32, mode: mesh::Wrap) -> f32 {
    match mode {
        mesh::Wrap::Repeat => value.rem_euclid(1.0),
        mesh::Wrap::Clamp => value.clamp(0.0, 1.0),
        mesh::Wrap::Mirror => {
            let t = value.rem_euclid(2.0);
            if t <= 1.0 { t } else { 2.0 - t }
        }
    }
}

fn downsample_rgba8(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Option<Vec<u8>> {
    let dst_len = (dst_w as usize)
        .checked_mul(dst_h as usize)?
        .checked_mul(4)?;
    let mut out = vec![0u8; dst_len];
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    for dy in 0..dh {
        let y0 = dy * sh / dh;
        let y1 = ((dy + 1) * sh / dh).max(y0 + 1).min(sh);
        for dx in 0..dw {
            let x0 = dx * sw / dw;
            let x1 = ((dx + 1) * sw / dw).max(x0 + 1).min(sw);
            let mut sum = [0u64; 4];
            let mut count = 0u64;
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let off = (sy * sw + sx) * 4;
                    for c in 0..4 {
                        sum[c] += u64::from(src[off + c]);
                    }
                    count += 1;
                }
            }
            let dst_off = (dy * dw + dx) * 4;
            let half = count / 2;
            for c in 0..4 {
                out[dst_off + c] = ((sum[c] + half) / count.max(1)) as u8;
            }
        }
    }
    Some(out)
}

#[derive(Clone, Debug)]
pub(crate) struct PbrMaterial {
    pub(crate) base_color: [f32; 4],
    pub(crate) metallic: f32,
    pub(crate) roughness: f32,
    pub(crate) emissive: [f32; 3],
    pub(crate) alpha_mode: mesh::AlphaMode,
    pub(crate) unlit: bool,
    pub(crate) normal_scale: f32,
    pub(crate) occlusion_strength: f32,
    pub(crate) base_color_texture: Option<mesh::TextureRef>,
    pub(crate) metallic_roughness_texture: Option<mesh::TextureRef>,
    pub(crate) roughness_texture: Option<mesh::TextureRef>,
    pub(crate) metallic_texture: Option<mesh::TextureRef>,
    pub(crate) specular_texture: Option<mesh::TextureRef>,
    pub(crate) normal_texture: Option<mesh::TextureRef>,
    pub(crate) occlusion_texture: Option<mesh::TextureRef>,
    pub(crate) emissive_texture: Option<mesh::TextureRef>,
}

impl Default for PbrMaterial {
    fn default() -> Self {
        Self {
            base_color: [0.21, 0.36, 0.54, 1.0],
            metallic: 0.0,
            roughness: 0.55,
            emissive: [0.0; 3],
            alpha_mode: mesh::AlphaMode::Opaque,
            unlit: false,
            normal_scale: 1.0,
            occlusion_strength: 1.0,
            base_color_texture: None,
            metallic_roughness_texture: None,
            roughness_texture: None,
            metallic_texture: None,
            specular_texture: None,
            normal_texture: None,
            occlusion_texture: None,
            emissive_texture: None,
        }
    }
}

impl PbrMaterial {
    fn from_mesh(material: &mesh::Material) -> Self {
        let finite = |v: f32, fallback: f32| if v.is_finite() { v } else { fallback };
        Self {
            base_color: [
                finite(material.base_color[0], 1.0).clamp(0.0, 1.0),
                finite(material.base_color[1], 1.0).clamp(0.0, 1.0),
                finite(material.base_color[2], 1.0).clamp(0.0, 1.0),
                finite(material.base_color[3], 1.0).clamp(0.0, 1.0),
            ],
            metallic: finite(material.metallic, 0.0).clamp(0.0, 1.0),
            roughness: finite(material.roughness, 0.55).clamp(0.04, 1.0),
            emissive: [
                finite(material.emissive[0], 0.0).max(0.0),
                finite(material.emissive[1], 0.0).max(0.0),
                finite(material.emissive[2], 0.0).max(0.0),
            ],
            alpha_mode: match material.alpha_mode {
                mesh::AlphaMode::Mask(cutoff) => {
                    mesh::AlphaMode::Mask(finite(cutoff, 0.5).clamp(0.0, 1.0))
                }
                other => other,
            },
            unlit: material.unlit,
            normal_scale: finite(material.normal_scale, 1.0).clamp(0.0, 4.0),
            occlusion_strength: finite(material.occlusion_strength, 1.0).clamp(0.0, 1.0),
            base_color_texture: material.base_color_texture,
            metallic_roughness_texture: material.metallic_roughness_texture,
            roughness_texture: None,
            metallic_texture: None,
            specular_texture: None,
            normal_texture: material.normal_texture,
            occlusion_texture: material.occlusion_texture,
            emissive_texture: material.emissive_texture,
        }
    }

    pub(crate) fn referenced_images(&self) -> impl Iterator<Item = usize> {
        [
            self.base_color_texture,
            self.metallic_roughness_texture,
            self.roughness_texture,
            self.metallic_texture,
            self.specular_texture,
            self.normal_texture,
            self.occlusion_texture,
            self.emissive_texture,
        ]
        .into_iter()
        .flatten()
        .map(|slot| slot.image)
    }
}

pub fn render(
    path: &Path,
    format: Format,
    bytes: &[u8],
    edge: u32,
    cancel: &Cancel,
) -> StillPreview {
    let edge = edge.clamp(64, MAX_EDGE);
    let result = if format.is_cad() {
        cad(format, bytes, edge, cancel)
    } else {
        model(path, format, bytes, edge, cancel)
    };
    if cancel.is_cancelled() {
        return StillPreview::new(Err(ThumbError::Cancelled));
    }
    result.unwrap_or_else(|error| error_preview(format, bytes, error))
}

fn failed(error: impl std::fmt::Display) -> ThumbError {
    ThumbError::Failed(error.to_string())
}

fn error_preview(format: Format, bytes: &[u8], error: ThumbError) -> StillPreview {
    let description = match &error {
        ThumbError::Failed(message) => Some(message.clone()),
        _ => None,
    };
    let mut preview = StillPreview::new(Err(error));
    if let Some(description) = description {
        preview.properties.push(("Preview", description));
    }
    if format == Format::Dwg
        && let Some(version) = craft::dwg::version(bytes)
    {
        preview.properties.push(("DWG version", version));
    }
    preview
}

fn cancellation(cancel: &Cancel) -> Result<(), ThumbError> {
    if cancel.is_cancelled() {
        Err(ThumbError::Cancelled)
    } else {
        Ok(())
    }
}

fn sibling(root: &File, name: &str, remaining: &mut usize, cancel: &Cancel) -> Option<Vec<u8>> {
    if cancel.is_cancelled() || name.contains([':', '\\', '\0']) {
        return None;
    }
    let relative = Path::new(name);
    if relative
        .components()
        .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    options.custom_flags(0o4000);
    #[cfg(target_os = "macos")]
    options.custom_flags(0x0004);
    #[cfg(windows)]
    options.share_mode(0x0000_0001);
    let file = fs::open(root, relative, &options).ok()?;
    let stat = file.metadata().ok()?;
    if !stat.is_file() || stat.len() > *remaining as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(*remaining as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    *remaining = remaining.checked_sub(bytes.len())?;
    Some(bytes)
}

fn model(
    path: &Path,
    format: Format,
    bytes: &[u8],
    edge: u32,
    cancel: &Cancel,
) -> Result<StillPreview, ThumbError> {
    let model = load_model(path, format, bytes, THUMB_TEXTURE_EDGE, cancel)?;
    let vertices: usize = model
        .scene
        .meshes
        .iter()
        .map(|mesh| mesh.positions.len())
        .sum();
    let triangles: usize = model
        .scene
        .meshes
        .iter()
        .map(mesh::Mesh::triangle_count)
        .sum();
    let mut preview = StillPreview::new(Err(ThumbError::Unsupported));
    for (name, count) in [
        ("Meshes", model.scene.meshes.len()),
        ("Vertices", vertices),
        ("Triangles", triangles),
        ("Instances", model.instances.len()),
    ] {
        preview.properties.push((name, count.to_string()));
    }
    if let Some(units) = &model.units {
        preview.properties.push(("Model units", units.clone()));
    }
    if !model.scene.external.is_empty() {
        preview
            .properties
            .push(("Linked resources", model.scene.external.len().to_string()));
    }
    if !model.scene.warnings.is_empty() {
        preview
            .properties
            .push(("Model warnings", model.scene.warnings.join(" · ")));
    }
    if let Ok(mut geometry) = project_scene(
        &model.scene,
        &model.instances,
        model.z_up,
        &model.axis,
        cancel,
    ) {
        if let Some([x, y, z]) = geometry.world.extent() {
            preview
                .properties
                .push(("Model size", format!("{x:.4} × {y:.4} × {z:.4}")));
        }
        if let Some(gpu_mutex) = gpu_thumb_renderer() {
            preview.image = match crate::desktop_scene_render::Scene::from_model(model, cancel) {
                Ok(render_scene) => {
                    let gpu_img = gpu_mutex
                        .lock()
                        .ok()
                        .and_then(|mut gpu| gpu.render_thumbnail(&render_scene, edge));
                    match gpu_img {
                        Some(img) => Ok(img),
                        None => render_scene.render(
                            crate::desktop_scene_render::Orbit::default(),
                            None,
                            [edge, edge],
                            crate::desktop_scene_render::Quality::Interactive,
                            cancel,
                        ),
                    }
                }
                Err(error) => Err(error),
            };
        } else {
            let Model {
                scene,
                materials,
                textures,
                ..
            } = model;
            preview.image =
                raster_model(&scene, &materials, &textures, &mut geometry, edge, cancel);
        }
    } else if let Err(error) = project_scene(
        &model.scene,
        &model.instances,
        model.z_up,
        &model.axis,
        cancel,
    ) {
        preview.image = Err(error);
    }
    record_preview_error(&mut preview);
    Ok(preview)
}

fn gpu_thumb_renderer()
-> Option<&'static std::sync::Mutex<crate::desktop_scene_gpu_thumb::SceneGpuThumbRenderer>> {
    use std::sync::{Mutex, OnceLock};
    if std::env::var_os("ASSETCRAFT_DISABLE_GPU_THUMBS").is_some() {
        return None;
    }
    static RENDERER: OnceLock<
        Option<Mutex<crate::desktop_scene_gpu_thumb::SceneGpuThumbRenderer>>,
    > = OnceLock::new();
    RENDERER
        .get_or_init(|| {
            crate::desktop_scene_gpu_thumb::SceneGpuThumbRenderer::new_headless().map(Mutex::new)
        })
        .as_ref()
}

pub(crate) struct Model {
    pub(crate) scene: Scene,
    units: Option<String>,
    pub(crate) axis: mesh::Mat4,
    pub(crate) z_up: bool,
    pub(crate) instances: Vec<(usize, mesh::Mat4)>,
    pub(crate) materials: Vec<PbrMaterial>,
    pub(crate) textures: Vec<Option<Texture>>,
}

pub(crate) fn load_model(
    path: &Path,
    format: Format,
    bytes: &[u8],
    max_texture_edge: u32,
    cancel: &Cancel,
) -> Result<Model, ThumbError> {
    let limits = Limits {
        max_vertices: MAX_VERTICES,
        max_triangles: MAX_TRIANGLES,
        max_face_corners: 256,
        max_meshes: 4096,
        max_parts: 8192,
        max_materials: 4096,
        max_nodes: 8192,
        max_data_bytes: 64 << 20,
        max_extras: 1024,
        ..Limits::default()
    };
    let root = path
        .parent()
        .and_then(|path| fs::open_ambient_dir(path, cap_primitives::ambient_authority()).ok());
    let mut bytes_left = MAX_DEPENDENCY_BYTES;
    let mut files_left = 64usize;
    let mut units = None;
    let mut axis = mesh::IDENTITY;
    let mut scene = {
        let resolve = &mut |name: &str| {
            files_left = files_left.checked_sub(1)?;
            sibling(root.as_ref()?, name, &mut bytes_left, cancel)
        };
        match format {
            Format::Glb | Format::Gltf => {
                units = Some("Metres".to_owned());
                mesh::gltf::read(bytes, &limits, resolve)
            }
            Format::Obj => mesh::obj::read(bytes, &limits, resolve),
            Format::Stl => mesh::stl::read(bytes, &limits),
            Format::Ply => mesh::ply::read(bytes, &limits),
            Format::ThreeMf => mesh::threemf::read_model(bytes, &limits).map(|model| {
                units = Some(format!("{:?}", model.unit));
                model.scene
            }),
            Format::Fbx => mesh::fbx::read(bytes, &limits, resolve),
            Format::Dae => mesh::dae::read_document(bytes, &limits).map(|document| {
                axis = document.up_axis.to_y_up();
                units = Some(format!("{} m per model unit", document.meter));
                document.scene
            }),
            Format::Abc => mesh::abc::read(bytes, &limits),
            Format::Usd => {
                let (scene, up_axis, meters) = usd_scene(bytes, &limits, cancel)?;
                axis = match up_axis.as_deref() {
                    Some("Z") => mesh::dae::UpAxis::ZUp.to_y_up(),
                    Some("X") => mesh::dae::UpAxis::XUp.to_y_up(),
                    _ => mesh::IDENTITY,
                };
                units = meters.map(|meters| format!("{meters} m per model unit"));
                Ok(scene)
            }
            _ => return Err(ThumbError::Unsupported),
        }
        .map_err(failed)?
    };
    cancellation(cancel)?;
    let instances = scene.instances(&limits).map_err(failed)?;
    let mut materials: Vec<PbrMaterial> =
        scene.materials.iter().map(PbrMaterial::from_mesh).collect();
    if format == Format::Obj {
        augment_obj_mtl_maps(
            bytes,
            root.as_ref(),
            &mut scene,
            &mut materials,
            &mut bytes_left,
            &mut files_left,
            cancel,
        );
    }
    let textures = decode_scene_textures(
        &scene,
        &materials,
        root.as_ref(),
        max_texture_edge,
        &mut bytes_left,
        cancel,
    )?;
    let z_up = matches!(format, Format::Stl | Format::Ply | Format::ThreeMf);
    Ok(Model {
        scene,
        units,
        axis,
        z_up,
        instances,
        materials,
        textures,
    })
}

fn augment_obj_mtl_maps(
    obj_bytes: &[u8],
    root: Option<&File>,
    scene: &mut Scene,
    materials: &mut [PbrMaterial],
    bytes_left: &mut usize,
    files_left: &mut usize,
    cancel: &Cancel,
) {
    let Some(root) = root else {
        return;
    };
    let text = String::from_utf8_lossy(obj_bytes);
    let mut seen = std::collections::HashSet::new();
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let Some((key, rest)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        if key != "mtllib" {
            continue;
        }
        let lib_name = rest.trim();
        if lib_name.is_empty() || !seen.insert(lib_name.to_string()) {
            continue;
        }
        let Some(next_files) = files_left.checked_sub(1) else {
            break;
        };
        *files_left = next_files;
        let Some(mtl_bytes) = sibling(root, lib_name, bytes_left, cancel) else {
            continue;
        };
        let mtl_text = String::from_utf8_lossy(&mtl_bytes);
        let mut current: Option<usize> = None;
        for mtl_raw in mtl_text.lines() {
            let mtl_line = mtl_raw.split('#').next().unwrap_or("").trim();
            let Some((mkey, mrest)) = mtl_line.split_once(char::is_whitespace) else {
                continue;
            };
            let mrest = mrest.trim();
            if mkey == "newmtl" {
                current = scene.materials.iter().position(|m| m.name == mrest);
                continue;
            }
            let Some(mat_idx) = current else {
                continue;
            };
            let Some(mat) = materials.get_mut(mat_idx) else {
                continue;
            };
            let slot = match mkey {
                "map_Pr" | "map_Ns" => &mut mat.roughness_texture,
                "map_Pm" => &mut mat.metallic_texture,
                "map_Ks" => &mut mat.specular_texture,
                _ => continue,
            };
            if slot.is_some() {
                continue;
            }
            let tex_name = mtl_map_filename(mrest);
            if tex_name.is_empty() {
                continue;
            }
            let image_idx = if let Some(idx) = scene
                .images
                .iter()
                .position(|img| img.uri.as_deref() == Some(tex_name))
            {
                idx
            } else {
                if scene.images.len() >= 4096 {
                    continue;
                }
                scene.images.push(mesh::Image {
                    name: tex_name.to_string(),
                    uri: Some(tex_name.to_string()),
                    ..Default::default()
                });
                scene.images.len() - 1
            };
            *slot = Some(mesh::TextureRef {
                image: image_idx,
                ..Default::default()
            });
        }
    }
}

fn mtl_map_filename(rest: &str) -> &str {
    let mut parts = rest.split_whitespace().peekable();
    while let Some(tok) = parts.peek().copied() {
        if !tok.starts_with('-') {
            break;
        }
        parts.next();
        let skip = match tok {
            "-o" | "-s" | "-t" => 3,
            "-mm" => 2,
            "-bm" | "-boost" | "-clamp" | "-imfchan" | "-texres" | "-blendu" | "-blendv"
            | "-cc" => 1,
            _ => 0,
        };
        for _ in 0..skip {
            if parts
                .peek()
                .is_some_and(|next| next.parse::<f32>().is_ok() || matches!(*next, "on" | "off"))
            {
                parts.next();
            }
        }
    }
    parts.next().unwrap_or("")
}

fn decode_scene_textures(
    scene: &Scene,
    materials: &[PbrMaterial],
    root: Option<&File>,
    max_texture_edge: u32,
    bytes_left: &mut usize,
    cancel: &Cancel,
) -> Result<Vec<Option<Texture>>, ThumbError> {
    if scene.images.is_empty() {
        return Ok(Vec::new());
    }
    let mut referenced = vec![false; scene.images.len()];
    for material in materials {
        for image_idx in material.referenced_images() {
            if let Some(slot) = referenced.get_mut(image_idx) {
                *slot = true;
            }
        }
    }
    let mut decoded: Vec<Option<Texture>> = (0..scene.images.len()).map(|_| None).collect();
    let mut budget_left = MAX_TOTAL_TEXTURE_BYTES;
    let mut decoded_count = 0usize;
    for (idx, image) in scene.images.iter().enumerate() {
        cancellation(cancel)?;
        if !referenced[idx] || decoded_count >= MAX_TEXTURE_COUNT || budget_left == 0 {
            continue;
        }
        let external_bytes;
        let encoded: &[u8] = if let Some(data) = image.data.as_deref() {
            data
        } else if let (Some(root), Some(uri)) = (root, image.uri.as_deref()) {
            let Some(bytes) = sibling(root, uri, bytes_left, cancel) else {
                continue;
            };
            external_bytes = bytes;
            &external_bytes
        } else {
            continue;
        };
        if let Some(texture) = Texture::decode(encoded, max_texture_edge, &mut budget_left) {
            decoded[idx] = Some(texture);
            decoded_count += 1;
        }
    }
    Ok(decoded)
}

fn usd_scene(
    bytes: &[u8],
    limits: &Limits,
    cancel: &Cancel,
) -> Result<(Scene, Option<String>, Option<f64>), ThumbError> {
    use craft::usd::scene::{Budget, PrimSpec, Val, read_layer_with_budget};
    let layer =
        read_layer_with_budget(bytes, &mut Budget::with_limit(256 << 20)).map_err(failed)?;
    let numbers = |prim: &PrimSpec, name: &str| -> Option<Vec<f64>> {
        match prim.props.get(name)?.value.as_ref()? {
            Val::Num(values) => Some(values.clone()),
            _ => None,
        }
    };
    let mut meshes = Vec::new();
    let mut vertices_left = limits.max_vertices;
    let mut triangles_left = limits.max_triangles;
    let mut skipped = 0;
    let mut pending = vec![(0, [0.0; 3], [1.0; 3])];
    let mut budget = limits.max_nodes;
    while let Some((index, offset, scale)) = pending.pop() {
        cancellation(cancel)?;
        budget = budget
            .checked_sub(1)
            .ok_or_else(|| failed("USD exceeds the prim preview budget"))?;
        let Some(prim) = layer.prims.get(index) else {
            continue;
        };
        if prim.active == Some(false) {
            continue;
        }
        let translate = numbers(prim, "xformOp:translate")
            .and_then(|v| <[f64; 3]>::try_from(v).ok())
            .unwrap_or([0.0; 3]);
        let factor = numbers(prim, "xformOp:scale")
            .and_then(|v| <[f64; 3]>::try_from(v).ok())
            .unwrap_or([1.0; 3]);
        let offset = std::array::from_fn::<_, 3, _>(|i| offset[i] + translate[i] * scale[i]);
        let scale = std::array::from_fn::<_, 3, _>(|i| factor[i] * scale[i]);
        skipped += usize::from(
            !prim.references.is_empty()
                || prim.props.keys().any(|key| {
                    key.starts_with("xformOp:")
                        && !matches!(key.as_str(), "xformOp:translate" | "xformOp:scale")
                }),
        );
        if prim.children.len() > budget.saturating_sub(pending.len()) {
            return Err(failed("USD exceeds the prim preview budget"));
        }
        pending.extend(
            prim.children
                .iter()
                .rev()
                .map(|&child| (child, offset, scale)),
        );
        if prim.type_name != "Mesh" {
            continue;
        }
        let (Some(points), Some(counts), Some(indices)) = (
            numbers(prim, "points"),
            numbers(prim, "faceVertexCounts"),
            numbers(prim, "faceVertexIndices"),
        ) else {
            skipped += 1;
            continue;
        };
        if !points.len().is_multiple_of(3)
            || meshes.len() >= limits.max_meshes
            || indices.len() > triangles_left.saturating_mul(3)
        {
            return Err(failed("USD exceeds the mesh preview budget"));
        }
        let sizes = counts
            .into_iter()
            .map(|count| {
                (count.fract() == 0.0 && count >= 3.0 && count <= limits.max_face_corners as f64)
                    .then_some(count as u32)
                    .ok_or_else(|| failed("Unsupported USD face size"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if sizes.iter().map(|&n| n as usize).sum::<usize>() != indices.len() {
            return Err(failed("USD face counts do not match the index array"));
        }
        vertices_left = vertices_left
            .checked_sub(points.len() / 3)
            .ok_or_else(|| failed("USD exceeds the vertex preview budget"))?;
        triangles_left = triangles_left
            .checked_sub(sizes.iter().map(|&n| n as usize - 2).sum())
            .ok_or_else(|| failed("USD exceeds the triangle preview budget"))?;
        let count = points.len() / 3;
        let corners = indices
            .into_iter()
            .map(|index| {
                (index.fract() == 0.0 && index >= 0.0 && index < count as f64)
                    .then_some(mesh::Corner::at(index as u32))
                    .ok_or_else(|| failed("USD face references an invalid vertex"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        meshes.push(mesh::Mesh {
            name: prim.name.clone(),
            positions: points
                .as_chunks::<3>()
                .0
                .iter()
                .map(|point| std::array::from_fn(|i| point[i] * scale[i] + offset[i]))
                .collect(),
            parts: vec![mesh::Part {
                face_sizes: sizes,
                corners,
                ..Default::default()
            }],
            ..Default::default()
        });
    }
    if meshes.is_empty() {
        return Err(failed("This USD layer has no complete local static mesh"));
    }
    let mut scene = Scene::from_meshes(meshes, Vec::new());
    scene.warnings = layer.warnings;
    if skipped != 0 {
        scene
            .warnings
            .push("Some USD geometry, references or transforms were omitted".into());
    }
    Ok((scene, layer.up_axis, layer.meters_per_unit))
}

#[derive(Clone, Copy)]
struct Bounds {
    min: [f64; 3],
    max: [f64; 3],
}

impl Bounds {
    fn new() -> Self {
        Self {
            min: [f64::INFINITY; 3],
            max: [f64::NEG_INFINITY; 3],
        }
    }

    fn include(&mut self, point: [f64; 3]) -> Result<(), ThumbError> {
        if !point.into_iter().all(f64::is_finite) {
            return Err(failed("The model contains non-finite coordinates"));
        }
        for (axis, coordinate) in point.into_iter().enumerate() {
            self.min[axis] = self.min[axis].min(coordinate);
            self.max[axis] = self.max[axis].max(coordinate);
        }
        Ok(())
    }

    fn extent(self) -> Option<[f64; 3]> {
        let extent = std::array::from_fn(|axis| self.max[axis] - self.min[axis]);
        extent
            .iter()
            .all(|size| size.is_finite() && *size >= 0.0)
            .then_some(extent)
    }
}

struct Geometry {
    world: Bounds,
    view: Bounds,
    instances: Vec<(usize, Vec<[f64; 3]>)>,
}

fn project_scene(
    scene: &Scene,
    instances: &[(usize, mesh::Mat4)],
    z_up: bool,
    axis: &mesh::Mat4,
    cancel: &Cancel,
) -> Result<Geometry, ThumbError> {
    let mut geometry = Geometry {
        world: Bounds::new(),
        view: Bounds::new(),
        instances: Vec::with_capacity(instances.len()),
    };
    let mut vertices_left = MAX_VERTICES;
    let mut faces_left = MAX_TRIANGLES;
    for &(index, matrix) in instances {
        cancellation(cancel)?;
        let Some(mesh) = scene.meshes.get(index) else {
            return Err(failed("Model references an out-of-range mesh"));
        };
        vertices_left = vertices_left
            .checked_sub(mesh.positions.len())
            .ok_or_else(|| failed("Instanced vertices exceed the preview limit"))?;
        faces_left = faces_left
            .checked_sub(mesh.triangle_count())
            .ok_or_else(|| failed("Instanced triangles exceed the preview limit"))?;
        let points = mesh
            .positions
            .iter()
            .map(|&position| {
                let world = mesh::transform_point(&matrix, position);
                geometry.world.include(world)?;
                let [x, y, z] = mesh::transform_point(axis, world);
                let (right, up, forward) = if z_up { (x, z, -y) } else { (x, y, z) };
                // Orthographic three-quarter view with a Y-up or Z-up file convention.
                let across = std::f64::consts::FRAC_1_SQRT_2 * (right - forward);
                let toward = std::f64::consts::FRAC_1_SQRT_2 * (right + forward);
                let view = [
                    across,
                    up * 0.866_025_403_784_438_6 - toward * 0.5,
                    up * 0.5 + toward * 0.866_025_403_784_438_6,
                ];
                geometry.view.include(view)?;
                Ok(view)
            })
            .collect::<Result<Vec<_>, ThumbError>>()?;
        geometry.instances.push((index, points));
    }
    Ok(geometry)
}

pub(crate) struct Poster {
    size: [usize; 2],
    pub(crate) color: Vec<u8>,
    depth: Vec<f32>,
    work_left: usize,
}

impl Poster {
    pub(crate) fn new(edge: u32) -> Self {
        Self::with_work_budget([edge; 2], MAX_DRAW_WORK, [0; 4])
    }

    pub(crate) fn with_work_budget(size: [u32; 2], work_left: usize, background: [u8; 4]) -> Self {
        let size = size.map(|side| side as usize);
        let pixels = size[0] * size[1];
        Self {
            size,
            color: background.repeat(pixels),
            depth: vec![f32::NEG_INFINITY; pixels],
            work_left,
        }
    }

    pub(crate) fn pixel(&mut self, x: usize, y: usize, depth: f64, rgb: [u8; 3]) {
        let i = y * self.size[0] + x;
        let depth = depth as f32;
        if self.depth[i] < depth {
            self.depth[i] = depth;
            self.color[i * 4..i * 4 + 3].copy_from_slice(&rgb);
            self.color[i * 4 + 3] = 255;
        }
    }

    pub(crate) fn pixel_blend(&mut self, x: usize, y: usize, depth: f64, rgb: [u8; 3], alpha: f32) {
        let i = y * self.size[0] + x;
        let depth = depth as f32;
        if self.depth[i] >= depth || alpha <= 0.0 {
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        let inv = 1.0 - a;
        let off = i * 4;
        for (c, &src) in rgb.iter().enumerate() {
            let blended = f32::from(src) * a + f32::from(self.color[off + c]) * inv;
            self.color[off + c] = blended.round().clamp(0.0, 255.0) as u8;
        }
        self.color[off + 3] = 255;
    }

    pub(crate) fn covered(&self, x: usize, y: usize) -> bool {
        self.depth[y * self.size[0] + x].is_finite()
    }

    pub(crate) fn triangle_shaded(
        &mut self,
        [a, b, c]: [[f64; 3]; 3],
        perspective: bool,
        wire: bool,
        blend: bool,
        mut shade: impl FnMut([f32; 3]) -> Option<([u8; 3], f32)>,
    ) -> Result<(), ThumbError> {
        let signed_area = |a: [f64; 3], b: [f64; 3], x: f64, y: f64| {
            (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0])
        };
        let area = signed_area(a, b, c[0], c[1]);
        if area.abs() < 1e-9 {
            return Ok(());
        }
        let range = |axis| {
            let low = [a, b, c]
                .map(|p: [f64; 3]| p[axis])
                .into_iter()
                .fold(f64::INFINITY, f64::min);
            let high = [a, b, c]
                .map(|p: [f64; 3]| p[axis])
                .into_iter()
                .fold(f64::NEG_INFINITY, f64::max);
            let start = (low - 0.5).ceil().max(0.0);
            let end = (high - 0.5).floor().min((self.size[axis] - 1) as f64);
            (start <= end).then_some((start as usize, end as usize))
        };
        let (Some((x0, x1)), Some((y0, y1))) = (range(0), range(1)) else {
            return Ok(());
        };
        self.work_left = self
            .work_left
            .checked_sub((x1 - x0 + 1) * (y1 - y0 + 1))
            .ok_or_else(|| failed("Model rasterization exceeds the preview work limit"))?;
        let edge_thresholds = if wire {
            [(b, c), (c, a), (a, b)]
                .map(|(start, end)| (end[0] - start[0]).hypot(end[1] - start[1]) / area.abs())
        } else {
            [0.0; 3]
        };
        let step_u = (b[1] - c[1]) / area;
        let step_v = (c[1] - a[1]) / area;
        let first_x = x0 as f64 + 0.5;
        for y in y0..=y1 {
            let py = y as f64 + 0.5;
            let mut u = signed_area(b, c, first_x, py) / area;
            let mut v = signed_area(c, a, first_x, py) / area;
            for x in x0..=x1 {
                let w = 1.0 - u - v;
                if u >= 0.0 && v >= 0.0 && w >= 0.0 {
                    let depth = u * a[2] + v * b[2] + w * c[2];
                    let idx = y * self.size[0] + x;
                    if self.depth[idx] < depth as f32 {
                        let weights = if perspective {
                            let inv_w = depth;
                            if inv_w > 1e-12 {
                                let wu = (u * a[2] / inv_w) as f32;
                                let wv = (v * b[2] / inv_w) as f32;
                                [wu, wv, (1.0 - wu - wv).clamp(0.0, 1.0)]
                            } else {
                                [u as f32, v as f32, w as f32]
                            }
                        } else {
                            [u as f32, v as f32, w as f32]
                        };
                        if let Some((rgb, alpha)) = shade(weights) {
                            let outline = wire
                                && [u, v, w]
                                    .into_iter()
                                    .zip(edge_thresholds)
                                    .any(|(weight, threshold)| weight <= threshold);
                            let pixel = if outline { [32, 42, 55] } else { rgb };
                            if blend {
                                self.pixel_blend(x, y, depth, pixel, alpha);
                            } else {
                                self.depth[idx] = depth as f32;
                                self.color[idx * 4..idx * 4 + 3].copy_from_slice(&pixel);
                                self.color[idx * 4 + 3] = 255;
                            }
                        }
                    }
                }
                u += step_u;
                v += step_v;
            }
        }
        Ok(())
    }

    pub(crate) fn triangle(
        &mut self,
        [a, b, c]: [[f64; 3]; 3],
        color: impl FnOnce() -> [u8; 3],
        wire: bool,
    ) -> Result<(), ThumbError> {
        let signed_area = |a: [f64; 3], b: [f64; 3], x: f64, y: f64| {
            (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0])
        };
        let area = signed_area(a, b, c[0], c[1]);
        if area.abs() < 1e-9 {
            return Ok(());
        }
        let range = |axis| {
            let low = [a, b, c]
                .map(|p: [f64; 3]| p[axis])
                .into_iter()
                .fold(f64::INFINITY, f64::min);
            let high = [a, b, c]
                .map(|p: [f64; 3]| p[axis])
                .into_iter()
                .fold(f64::NEG_INFINITY, f64::max);
            let start = (low - 0.5).ceil().max(0.0);
            let end = (high - 0.5).floor().min((self.size[axis] - 1) as f64);
            (start <= end).then_some((start as usize, end as usize))
        };
        let (Some((x0, x1)), Some((y0, y1))) = (range(0), range(1)) else {
            return Ok(());
        };
        self.work_left = self
            .work_left
            .checked_sub((x1 - x0 + 1) * (y1 - y0 + 1))
            .ok_or_else(|| failed("Model rasterization exceeds the preview work limit"))?;
        let color = color();
        let edge_thresholds = if wire {
            [(b, c), (c, a), (a, b)]
                .map(|(start, end)| (end[0] - start[0]).hypot(end[1] - start[1]) / area.abs())
        } else {
            [0.0; 3]
        };
        let step_u = (b[1] - c[1]) / area;
        let step_v = (c[1] - a[1]) / area;
        let first_x = x0 as f64 + 0.5;
        for y in y0..=y1 {
            let py = y as f64 + 0.5;
            let mut u = signed_area(b, c, first_x, py) / area;
            let mut v = signed_area(c, a, first_x, py) / area;
            for x in x0..=x1 {
                let w = 1.0 - u - v;
                if u >= 0.0 && v >= 0.0 && w >= 0.0 {
                    let outline = wire
                        && [u, v, w]
                            .into_iter()
                            .zip(edge_thresholds)
                            .any(|(weight, threshold)| weight <= threshold);
                    let pixel = if outline { [32, 42, 55] } else { color };
                    self.pixel(x, y, u * a[2] + v * b[2] + w * c[2], pixel);
                }
                u += step_u;
                v += step_v;
            }
        }
        Ok(())
    }
}

fn raster_model(
    scene: &Scene,
    materials: &[PbrMaterial],
    textures: &[Option<Texture>],
    geometry: &mut Geometry,
    edge: u32,
    cancel: &Cancel,
) -> Result<Image, ThumbError> {
    let [w, h, d] = geometry.view.extent().ok_or(ThumbError::Unsupported)?;
    let span = w.max(h).max(d);
    let scale = f64::from(edge) * 0.83;
    let center = [w, h, d].map(|span| span * 0.5);
    let middle = f64::from(edge) * 0.5;
    let mut poster = Poster::new(edge);
    let default_material = PbrMaterial {
        base_color: [0.16, 0.37, 0.58, 1.0],
        ..PbrMaterial::default()
    };
    for (index, positions) in &mut geometry.instances {
        cancellation(cancel)?;
        let mesh = &scene.meshes[*index];
        for point in positions.iter_mut() {
            for axis in 0..3 {
                point[axis] = if span > 0.0 {
                    (((point[axis] - geometry.view.min[axis]) - center[axis]) / span) * scale
                } else {
                    0.0
                };
            }
            point[0] += middle;
            point[1] = middle - point[1];
        }
        if mesh.parts.is_empty() {
            for &[x, y, depth] in positions.iter() {
                poster.pixel(x as usize, y as usize, depth, [44, 94, 146]);
            }
        }
        for part in &mesh.parts {
            let material = part
                .material
                .and_then(|index| materials.get(index))
                .unwrap_or(&default_material);
            let base = material.base_color;
            let base_tex = material
                .base_color_texture
                .and_then(|slot| Some((slot, textures.get(slot.image)?.as_ref()?)));
            let emissive_tex = material
                .emissive_texture
                .and_then(|slot| Some((slot, textures.get(slot.image)?.as_ref()?)));
            let mask_cutoff = match material.alpha_mode {
                mesh::AlphaMode::Mask(cutoff) => Some(cutoff),
                _ => None,
            };
            let needs_per_pixel = base_tex.is_some() || emissive_tex.is_some();
            for (i, corners) in part.triangles_in(&mesh.positions).enumerate() {
                if i.is_multiple_of(512) {
                    cancellation(cancel)?;
                }
                let [Some(a), Some(b), Some(c)] =
                    corners.map(|corner| positions.get(corner.position as usize))
                else {
                    continue;
                };
                let normal = mesh::face_normal([*a, *b, *c]).unwrap_or([0.0, 0.0, 0.0]);
                let lighting = (0.35
                    + 0.65 * (0.3 * normal[0] - 0.4 * normal[1] + 0.866 * normal[2]).abs())
                    as f32;
                let uvs = if needs_per_pixel {
                    let uv_set = base_tex
                        .map(|(slot, _)| slot.uv_set)
                        .or_else(|| emissive_tex.map(|(slot, _)| slot.uv_set))
                        .unwrap_or(0) as usize;
                    mesh.uv_sets.get(uv_set).and_then(|set| {
                        let u0 = set.get(corners[0].uv as usize)?;
                        let u1 = set.get(corners[1].uv as usize)?;
                        let u2 = set.get(corners[2].uv as usize)?;
                        Some([*u0, *u1, *u2])
                    })
                } else {
                    None
                };
                if let Some(uvs) = uvs {
                    poster.triangle_shaded([*a, *b, *c], false, false, false, |[wu, wv, ww]| {
                        let uv = [
                            uvs[0][0] * wu + uvs[1][0] * wv + uvs[2][0] * ww,
                            uvs[0][1] * wu + uvs[1][1] * wv + uvs[2][1] * ww,
                        ];
                        let sampled = match base_tex {
                            Some((slot, tex)) => tex.sample_srgb(uv, &slot),
                            None => [1.0; 4],
                        };
                        let alpha = base[3] * sampled[3];
                        if let Some(cutoff) = mask_cutoff
                            && alpha < cutoff
                        {
                            return None;
                        }
                        let em_sample = match emissive_tex {
                            Some((slot, tex)) => tex.sample_srgb(uv, &slot),
                            None => [1.0; 4],
                        };
                        let rgb = std::array::from_fn(|ch| {
                            let lit = base[ch] * sampled[ch] * lighting
                                + material.emissive[ch] * em_sample[ch];
                            craft::color::linear_to_srgb_u8(lit.clamp(0.0, 1.0))
                        });
                        Some((rgb, alpha))
                    })?;
                } else {
                    if let Some(cutoff) = mask_cutoff
                        && base[3] < cutoff
                    {
                        continue;
                    }
                    let rgb = std::array::from_fn(|ch| {
                        let lit = base[ch] * lighting + material.emissive[ch];
                        craft::color::linear_to_srgb_u8(lit.clamp(0.0, 1.0))
                    });
                    poster.triangle([*a, *b, *c], || rgb, false)?;
                }
            }
        }
    }
    if poster.depth.iter().all(|depth| !depth.is_finite()) {
        return Err(ThumbError::Unsupported);
    }
    rgba(edge, poster.color)
}

fn cad(
    format: Format,
    bytes: &[u8],
    edge: u32,
    cancel: &Cancel,
) -> Result<StillPreview, ThumbError> {
    let converted;
    let mut notes = Vec::new();
    let dxf = if format == Format::Dwg {
        let (payload, warnings) = craft::dwg::decode(
            bytes,
            craft::dwg::Limits {
                max_dwg_bytes: 64 << 20,
                max_dxf_bytes: 64 << 20,
            },
        )
        .map_err(failed)?;
        converted = payload;
        notes = warnings;
        converted.as_slice()
    } else {
        bytes
    };
    cancellation(cancel)?;
    let drawing = craft::dxf::paths::import(dxf).map_err(failed)?;
    let mut preview = StillPreview::new(Err(ThumbError::Unsupported));
    if format == Format::Dwg
        && let Some(version) = craft::dwg::version(bytes)
    {
        preview.properties.push(("DWG version", version));
    }
    preview
        .properties
        .push(("Drawable paths", drawing.paths.len().to_string()));
    if let Some(bounds) = drawing.bounds {
        preview.properties.push((
            "Drawing size",
            format!("{:.4} × {:.4}", bounds.width(), bounds.height()),
        ));
        preview.properties.push((
            "Millimetres per drawing unit",
            drawing.unit_to_mm.to_string(),
        ));
        preview.image = draw_cad(&drawing, bounds, edge, cancel);
    }
    notes.extend(drawing.warnings);
    if !notes.is_empty() {
        preview
            .properties
            .push(("Drawing warnings", notes.join(" · ")));
    }
    record_preview_error(&mut preview);
    Ok(preview)
}

fn draw_cad(
    drawing: &craft::dxf::paths::Imported,
    bounds: craft::behavior::kurbo::Rect,
    edge: u32,
    cancel: &Cancel,
) -> Result<Image, ThumbError> {
    let span = bounds.width().max(bounds.height());
    if !span.is_finite() || span <= 0.0 {
        return Err(ThumbError::Unsupported);
    }
    let edge_f = f64::from(edge);
    let scale = edge_f * 0.84 / span;
    let offset_x = (edge_f - bounds.width() * scale) * 0.5;
    let offset_y = (edge_f - bounds.height() * scale) * 0.5;
    let point = |point: craft::behavior::kurbo::Point| {
        (
            ((point.x - bounds.x0) * scale + offset_x) as f32,
            ((bounds.y1 - point.y) * scale + offset_y) as f32,
        )
    };
    let mut pixmap = tiny_skia::Pixmap::new(edge, edge)
        .ok_or_else(|| failed("Drawing preview allocation failed"))?;
    pixmap.fill(tiny_skia::Color::WHITE);
    let mut paint = tiny_skia::Paint {
        anti_alias: true,
        ..Default::default()
    };
    paint.set_color_rgba8(37, 66, 92, 255);
    let stroke = tiny_skia::Stroke {
        width: (edge as f32 / 200.0).max(1.0),
        ..Default::default()
    };
    for (i, line) in drawing.paths.iter().enumerate() {
        if i.is_multiple_of(64) {
            cancellation(cancel)?;
        }
        let mut path = tiny_skia::PathBuilder::new();
        for element in line.elements() {
            match *element {
                PathEl::MoveTo(p) => {
                    let (x, y) = point(p);
                    path.move_to(x, y);
                }
                PathEl::LineTo(p) => {
                    let (x, y) = point(p);
                    path.line_to(x, y);
                }
                PathEl::QuadTo(a, b) => {
                    let (x, y) = point(a);
                    let (u, v) = point(b);
                    path.quad_to(x, y, u, v);
                }
                PathEl::CurveTo(a, b, c) => {
                    let (x, y) = point(a);
                    let (u, v) = point(b);
                    let (s, t) = point(c);
                    path.cubic_to(x, y, u, v, s, t);
                }
                PathEl::ClosePath => path.close(),
            }
        }
        if let Some(path) = path.finish() {
            pixmap.stroke_path(
                &path,
                &paint,
                &stroke,
                tiny_skia::Transform::identity(),
                None,
            );
        }
    }
    rgba(edge, pixmap.take())
}

fn record_preview_error(preview: &mut StillPreview) {
    if let Err(ThumbError::Failed(reason)) = &preview.image {
        preview.properties.push(("Preview", reason.clone()));
    }
}

fn rgba(edge: u32, bytes: Vec<u8>) -> Result<Image, ThumbError> {
    Image::from_u8(edge, edge, ChannelLayout::Rgba, bytes).map_err(failed)
}
