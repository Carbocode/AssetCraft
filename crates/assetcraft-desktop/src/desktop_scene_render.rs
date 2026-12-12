use std::{
    f64::consts::{PI, TAU},
    io::Read,
    path::Path,
};

use assetcraft::{Format, local_file};
use craft::browse::thumbs::ThumbError;
use craft::host::queue::Cancel;
use craft::image_codecs::{self, DecodeOptions, Image};
use craft::mesh;

use crate::desktop_documents::{failed, rgba};
use crate::desktop_models::{Model, PbrMaterial, Poster, Texture, VIEWER_TEXTURE_EDGE, load_model};

const FILE_BUDGET: usize = 512 << 20;
const VERTEX_BUDGET: usize = 5_000_000;
const TRIANGLE_BUDGET: usize = 3_000_000;
const MAX_SAMPLE_EDGE: u32 = 3072;
// The normalized model and floor grid both fit in front of this eye position.
pub(super) const EYE_DISTANCE: f64 = 2.5;
type Point = [f64; 3];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Projection {
    Orthographic,
    #[default]
    Perspective,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    Interactive,
    Settled,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Studio {
    pub background: [u8; 3],
    pub grid: [u8; 3],
    pub axis: [u8; 3],
}

impl Default for Studio {
    fn default() -> Self {
        Self {
            background: [242, 246, 250],
            grid: [169, 185, 202],
            axis: [102, 120, 143],
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Shading {
    #[default]
    Pbr,
    BaseColor,
    Normals,
    Wireframe,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Orbit {
    pub projection: Projection,
    pub shading: Shading,
    pub studio: Studio,
    pub azimuth: f64,
    pub elevation: f64,
    pub zoom: f64,
    pub offset: [f64; 2],
    pub grid: bool,
    pub wire: bool,
    pub light_azimuth: f64,
    pub light_elevation: f64,
    pub light_strength: f64,
    pub environment_rotation: f64,
    pub exposure: f64,
    pub show_environment: bool,
}

impl Default for Orbit {
    fn default() -> Self {
        Self {
            projection: Projection::default(),
            shading: Shading::default(),
            studio: Studio::default(),
            azimuth: 45.0,
            elevation: 24.0,
            zoom: 1.0,
            offset: [0.0; 2],
            grid: true,
            wire: false,
            light_azimuth: 35.0,
            light_elevation: 55.0,
            light_strength: 1.0,
            environment_rotation: 0.0,
            exposure: 0.0,
            show_environment: true,
        }
    }
}

impl Orbit {
    /// Screen directions and camera depth for the positive X, Y, and Z axes.
    pub fn projected_axes(self) -> [[f64; 3]; 3] {
        let camera = Camera::new(self, [1; 2]);
        [0, 1, 2].map(|i| [camera.right[i], -camera.up[i], camera.forward[i]])
    }
}

pub(super) struct Face {
    pub(super) indices: [u32; 3],
    face_normal: [f32; 3],
    pub(super) normals: [[f32; 3]; 3],
    pub(super) uv0: [[f32; 2]; 3],
    pub(super) has_uv: bool,
    pub(super) tangent: [f32; 4],
    pub(super) vertex_colors: Option<[[f32; 4]; 3]>,
    pub(super) material: usize,
}

#[derive(Default)]
pub struct Scene {
    pub(super) points: Vec<Point>,
    pub(super) faces: Vec<Face>,
    pub(super) standalone: Vec<usize>,
    pub(super) materials: Vec<PbrMaterial>,
    pub(super) textures: Vec<Option<Texture>>,
    pub(super) floor: f64,
}

impl Scene {
    pub fn open(path: &Path, format: Format, cancel: &Cancel) -> Result<Self, ThumbError> {
        let bytes = local_bytes(path)?;
        let model = load_model(path, format, &bytes, VIEWER_TEXTURE_EDGE, cancel)?;
        Self::from_model(model, cancel)
    }

    pub(crate) fn from_model(model: Model, cancel: &Cancel) -> Result<Self, ThumbError> {
        let mut result = Self {
            materials: model.materials,
            textures: model.textures,
            ..Self::default()
        };
        let default_material_idx = result.materials.len();
        result.materials.push(PbrMaterial::default());
        let mut min = [f64::INFINITY; 3];
        let mut max = [f64::NEG_INFINITY; 3];
        let mut triangles_left = TRIANGLE_BUDGET;
        for (index, matrix) in model.instances {
            cancelled(cancel)?;
            let Some(geometry) = model.scene.meshes.get(index) else {
                return Err(failed("The model references an out-of-range mesh"));
            };
            let triangle_count = geometry.triangle_count();
            triangles_left = triangles_left
                .checked_sub(triangle_count)
                .ok_or_else(|| failed("Instanced geometry exceeds the 3D viewer budget"))?;
            if geometry.positions.len() > VERTEX_BUDGET.saturating_sub(result.points.len()) {
                return Err(failed("Instanced geometry exceeds the 3D viewer budget"));
            }
            result.points.reserve(geometry.positions.len());
            result.faces.reserve(triangle_count);
            let transform = mesh::mat_mul(&model.axis, &matrix);
            let identity = transform == mesh::IDENTITY;
            let mirrored = mesh::is_mirror(&transform);
            let first = result.points.len() as u32;
            for (i, &point) in geometry.positions.iter().enumerate() {
                if i.is_multiple_of(4096) {
                    cancelled(cancel)?;
                }
                let [x, y, z] = if identity {
                    point
                } else {
                    mesh::transform_point(&transform, point)
                };
                let coords = if model.z_up { [x, z, -y] } else { [x, y, z] };
                if !coords.into_iter().all(f64::is_finite) {
                    return Err(failed("The model contains non-finite coordinates"));
                }
                for i in 0..3 {
                    min[i] = min[i].min(coords[i]);
                    max[i] = max[i].max(coords[i]);
                }
                result.points.push(coords);
            }
            let transformed_normals: Vec<[f32; 3]> = geometry
                .normals
                .iter()
                .map(|&n| {
                    let [x, y, z] = if identity {
                        n
                    } else {
                        mesh::transform_normal(&transform, n)
                    };
                    let mapped = if model.z_up { [x, z, -y] } else { [x, y, z] };
                    normalize3([mapped[0] as f32, mapped[1] as f32, mapped[2] as f32])
                })
                .collect();
            let transformed_tangents: Vec<[f32; 4]> = geometry
                .tangents
                .iter()
                .map(|&t| {
                    let dir = [t[0], t[1], t[2]];
                    let [x, y, z] = if identity {
                        dir
                    } else {
                        transform_vector(&transform, dir)
                    };
                    let mapped = if model.z_up { [x, z, -y] } else { [x, y, z] };
                    let v = normalize3([mapped[0] as f32, mapped[1] as f32, mapped[2] as f32]);
                    let handedness = if t[3] < 0.0 { -1.0 } else { 1.0 };
                    [
                        v[0],
                        v[1],
                        v[2],
                        if mirrored { -handedness } else { handedness },
                    ]
                })
                .collect();
            let uv_set0 = geometry.uv_sets.first().map(Vec::as_slice).unwrap_or(&[]);
            let has_colors = geometry.colors.len() == geometry.positions.len();
            if geometry.parts.is_empty() {
                result
                    .standalone
                    .extend(first as usize..result.points.len());
            }
            for part in &geometry.parts {
                let material_idx = part
                    .material
                    .filter(|&i| i < default_material_idx)
                    .unwrap_or(default_material_idx);
                let mut push = |i: usize, face: [mesh::Corner; 3]| -> Result<(), ThumbError> {
                    if i.is_multiple_of(512) {
                        cancelled(cancel)?;
                    }
                    let raw_pos = face.map(|c| c.position);
                    if raw_pos
                        .iter()
                        .any(|&i| i as usize >= geometry.positions.len())
                    {
                        return Ok(());
                    }
                    let indices = raw_pos.map(|i| first + i);
                    let points = indices.map(|i| result.points[i as usize]);
                    let Some(fnorm64) = mesh::face_normal(points) else {
                        return Ok(());
                    };
                    let face_normal =
                        normalize3([fnorm64[0] as f32, fnorm64[1] as f32, fnorm64[2] as f32]);
                    let normals = face.map(|c| {
                        if c.normal != mesh::NONE {
                            transformed_normals
                                .get(c.normal as usize)
                                .copied()
                                .filter(|n| dot3(*n, *n) > 1e-6)
                                .unwrap_or(face_normal)
                        } else {
                            face_normal
                        }
                    });
                    let (uv0, has_uv) = if !uv_set0.is_empty()
                        && face
                            .iter()
                            .all(|c| c.uv != mesh::NONE && (c.uv as usize) < uv_set0.len())
                    {
                        (face.map(|c| uv_set0[c.uv as usize]), true)
                    } else {
                        ([[0.0; 2]; 3], false)
                    };
                    let tangent = if part.has_tangents
                        && raw_pos
                            .iter()
                            .all(|&idx| (idx as usize) < transformed_tangents.len())
                    {
                        let t0 = transformed_tangents[raw_pos[0] as usize];
                        let t1 = transformed_tangents[raw_pos[1] as usize];
                        let t2 = transformed_tangents[raw_pos[2] as usize];
                        let avg = [
                            t0[0] + t1[0] + t2[0],
                            t0[1] + t1[1] + t2[1],
                            t0[2] + t1[2] + t2[2],
                        ];
                        let orth = orthogonalize_tangent(avg, face_normal);
                        if dot3(orth, orth) > 1e-6 {
                            [orth[0], orth[1], orth[2], t0[3]]
                        } else {
                            fallback_tangent(face_normal)
                        }
                    } else if has_uv {
                        compute_triangle_tangent(points, uv0, face_normal)
                    } else {
                        fallback_tangent(face_normal)
                    };
                    let vertex_colors = if has_colors {
                        Some(raw_pos.map(|idx| geometry.colors[idx as usize]))
                    } else {
                        None
                    };
                    result.faces.push(Face {
                        indices,
                        face_normal,
                        normals,
                        uv0,
                        has_uv,
                        tangent,
                        vertex_colors,
                        material: material_idx,
                    });
                    Ok(())
                };
                if part.face_sizes.is_empty() {
                    for (i, &face) in part.corners.as_chunks::<3>().0.iter().enumerate() {
                        push(i, face)?;
                    }
                } else {
                    for (i, face) in part.triangles_in(&geometry.positions).enumerate() {
                        push(i, face)?;
                    }
                }
            }
        }
        if result.points.is_empty() || (result.faces.is_empty() && result.standalone.is_empty()) {
            return Err(ThumbError::Unsupported);
        }
        let span = (0..3).map(|i| max[i] - min[i]).fold(0.0, f64::max);
        if !span.is_finite() {
            return Err(failed("The model bounds exceed the preview range"));
        }
        if span > 0.0 {
            let center = std::array::from_fn::<_, 3, _>(|i| (max[i] - min[i]) * 0.5);
            for point in &mut result.points {
                for i in 0..3 {
                    point[i] = ((point[i] - min[i]) - center[i]) / span;
                }
            }
            result.floor = -center[1] / span;
        } else {
            result.points.fill([0.0; 3]);
        }
        Ok(result)
    }

    pub fn render(
        &self,
        view: Orbit,
        environment: Option<&Environment>,
        size: [u32; 2],
        quality: Quality,
        cancel: &Cancel,
    ) -> Result<Image, ThumbError> {
        let size = size.map(|side| side.clamp(1, 2048));
        let long = size[0].max(size[1]);
        let scaled = |edge: u32| size.map(|side| (side * edge).div_ceil(long));
        let work_budget = |[width, height]: [u32; 2]| {
            (width as usize * height as usize)
                .saturating_mul(32)
                .max(48_000_000)
        };
        let output = scaled(long.max(96));
        if quality == Quality::Settled {
            let samples = scaled((long.max(96) * 2).min(MAX_SAMPLE_EDGE));
            match self.draw(view, environment, samples, work_budget(samples), cancel) {
                Ok(pixels) => {
                    return rgba(
                        output[0],
                        output[1],
                        resolve(&pixels, samples, output, cancel)?,
                    );
                }
                Err(ThumbError::Failed(_)) => {}
                Err(error) => return Err(error),
            }
        }
        let mut last_size = None;
        for reduced in [long, long * 3 / 4, long / 2, long / 4] {
            let size = scaled(reduced.max(96));
            if last_size.replace(size) == Some(size) {
                continue;
            }
            match self.draw(view, environment, size, work_budget(size), cancel) {
                Err(ThumbError::Failed(_)) => continue,
                output => return rgba(size[0], size[1], output?),
            }
        }
        Err(failed("Visible geometry exceeds the 3D rendering budget"))
    }

    fn draw(
        &self,
        view: Orbit,
        environment: Option<&Environment>,
        size: [u32; 2],
        work: usize,
        cancel: &Cancel,
    ) -> Result<Vec<u8>, ThumbError> {
        cancelled(cancel)?;
        let camera = Camera::new(view, size);
        let [r, g, b] = view.studio.background;
        let mut poster = Poster::with_work_budget(size, work, [r, g, b, 255]);
        if view.grid {
            let studio = if environment.is_some() && view.show_environment {
                Studio::default()
            } else {
                view.studio
            };
            let y = self.floor - 0.003;
            let limit = 5;
            for i in -limit..=limit {
                let line = f64::from(i) * 0.25;
                let end = f64::from(limit) * 0.25;
                let color = if i == 0 { studio.axis } else { studio.grid };
                draw_grid_line(
                    &mut poster,
                    &camera,
                    [[-end, y, line], [end, y, line]],
                    color,
                    size,
                );
                draw_grid_line(
                    &mut poster,
                    &camera,
                    [[line, y, -end], [line, y, end]],
                    color,
                    size,
                );
            }
        }
        let projected: Vec<_> = self.points.iter().map(|&p| camera.project(p)).collect();
        for &i in &self.standalone {
            let [x, y, z] = projected[i];
            if x >= 0.0 && y >= 0.0 && x < f64::from(size[0]) && y < f64::from(size[1]) {
                poster.pixel(x as usize, y as usize, z, [32, 87, 143]);
            }
        }
        let ctx = ShadeContext {
            camera: &camera,
            eye: [
                (camera.forward[0] * EYE_DISTANCE) as f32,
                (camera.forward[1] * EYE_DISTANCE) as f32,
                (camera.forward[2] * EYE_DISTANCE) as f32,
            ],
            forward: [
                camera.forward[0] as f32,
                camera.forward[1] as f32,
                camera.forward[2] as f32,
            ],
            light: {
                let d = direction(view.light_azimuth, view.light_elevation);
                [d[0] as f32, d[1] as f32, d[2] as f32]
            },
            light_strength: view.light_strength as f32,
            rotation: -view.environment_rotation.to_radians(),
            exposure: 2f32.powf(view.exposure as f32),
            environment,
            shading: view.shading,
            wire: view.wire || view.shading == Shading::Wireframe,
            perspective: view.projection == Projection::Perspective,
        };
        let mut transparent: Vec<(f64, usize)> = Vec::new();
        for (i, face) in self.faces.iter().enumerate() {
            if i.is_multiple_of(256) {
                cancelled(cancel)?;
            }
            let material = &self.materials[face.material];
            if matches!(material.alpha_mode, mesh::AlphaMode::Blend) {
                let p0 = self.points[face.indices[0] as usize];
                let p1 = self.points[face.indices[1] as usize];
                let p2 = self.points[face.indices[2] as usize];
                let center = [
                    (p0[0] + p1[0] + p2[0]) / 3.0,
                    (p0[1] + p1[1] + p2[1]) / 3.0,
                    (p0[2] + p1[2] + p2[2]) / 3.0,
                ];
                transparent.push((dot(center, camera.forward), i));
                continue;
            }
            self.draw_face(&mut poster, &projected, face, material, &ctx, false)?;
        }
        if view.show_environment
            && let Some(environment) = environment
        {
            environment.background(&mut poster, &camera, size, view, cancel)?;
        }
        if !transparent.is_empty() {
            transparent.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (step, (_, face_idx)) in transparent.into_iter().enumerate() {
                if step.is_multiple_of(256) {
                    cancelled(cancel)?;
                }
                let face = &self.faces[face_idx];
                let material = &self.materials[face.material];
                self.draw_face(&mut poster, &projected, face, material, &ctx, true)?;
            }
        }
        Ok(poster.color)
    }

    fn draw_face(
        &self,
        poster: &mut Poster,
        projected: &[Point],
        face: &Face,
        material: &PbrMaterial,
        ctx: &ShadeContext<'_>,
        blend: bool,
    ) -> Result<(), ThumbError> {
        let vertices = face.indices.map(|i| projected[i as usize]);
        let world_pts = face.indices.map(|i| {
            let p = self.points[i as usize];
            [p[0] as f32, p[1] as f32, p[2] as f32]
        });
        let face_normal64 = [
            f64::from(face.face_normal[0]),
            f64::from(face.face_normal[1]),
            f64::from(face.face_normal[2]),
        ];
        let flip = ctx
            .camera
            .faces_away(face_normal64, self.points[face.indices[0] as usize]);
        let mask_cutoff = match material.alpha_mode {
            mesh::AlphaMode::Mask(cutoff) => Some(cutoff),
            _ => None,
        };
        let lookup = |slot: Option<mesh::TextureRef>| -> Option<(mesh::TextureRef, &Texture)> {
            let slot = slot?;
            let tex = self.textures.get(slot.image)?.as_ref()?;
            Some((slot, tex))
        };
        let base_tex = if face.has_uv {
            lookup(material.base_color_texture)
        } else {
            None
        };
        let mr_tex = if face.has_uv {
            lookup(material.metallic_roughness_texture)
        } else {
            None
        };
        let rough_tex = if face.has_uv {
            lookup(material.roughness_texture)
        } else {
            None
        };
        let metal_tex = if face.has_uv {
            lookup(material.metallic_texture)
        } else {
            None
        };
        let spec_tex = if face.has_uv {
            lookup(material.specular_texture)
        } else {
            None
        };
        let normal_tex = if face.has_uv {
            lookup(material.normal_texture)
        } else {
            None
        };
        let ao_tex = if face.has_uv {
            lookup(material.occlusion_texture)
        } else {
            None
        };
        let emissive_tex = if face.has_uv {
            lookup(material.emissive_texture)
        } else {
            None
        };

        poster.triangle_shaded(vertices, ctx.perspective, ctx.wire, blend, |w| {
            let uv = if face.has_uv {
                [
                    face.uv0[0][0] * w[0] + face.uv0[1][0] * w[1] + face.uv0[2][0] * w[2],
                    face.uv0[0][1] * w[0] + face.uv0[1][1] * w[1] + face.uv0[2][1] * w[2],
                ]
            } else {
                [0.0; 2]
            };
            let vcolor = match face.vertex_colors {
                Some(c) => {
                    std::array::from_fn(|ch| c[0][ch] * w[0] + c[1][ch] * w[1] + c[2][ch] * w[2])
                }
                None => [1.0; 4],
            };
            let base_sample = match base_tex {
                Some((slot, tex)) => tex.sample_srgb(uv, &slot),
                None => [1.0; 4],
            };
            let alpha = (material.base_color[3] * base_sample[3] * vcolor[3]).clamp(0.0, 1.0);
            if let Some(cutoff) = mask_cutoff
                && alpha < cutoff
            {
                return None;
            }
            let base_color = [
                material.base_color[0] * base_sample[0] * vcolor[0],
                material.base_color[1] * base_sample[1] * vcolor[1],
                material.base_color[2] * base_sample[2] * vcolor[2],
            ];
            if ctx.shading == Shading::BaseColor {
                let rgb = base_color.map(|c| craft::color::linear_to_srgb_u8(c.clamp(0.0, 1.0)));
                return Some((rgb, alpha));
            }
            let mut n = normalize3([
                face.normals[0][0] * w[0] + face.normals[1][0] * w[1] + face.normals[2][0] * w[2],
                face.normals[0][1] * w[0] + face.normals[1][1] * w[1] + face.normals[2][1] * w[2],
                face.normals[0][2] * w[0] + face.normals[1][2] * w[1] + face.normals[2][2] * w[2],
            ]);
            if flip {
                n = [-n[0], -n[1], -n[2]];
            }
            if let Some((slot, tex)) = normal_tex {
                let sampled = tex.sample_linear(uv, &slot);
                let ts = normalize3([
                    (sampled[0] * 2.0 - 1.0) * material.normal_scale,
                    (sampled[1] * 2.0 - 1.0) * material.normal_scale,
                    sampled[2] * 2.0 - 1.0,
                ]);
                let t =
                    orthogonalize_tangent([face.tangent[0], face.tangent[1], face.tangent[2]], n);
                if dot3(t, t) > 1e-6 {
                    let b_raw = cross3(n, t);
                    let h = if flip {
                        -face.tangent[3]
                    } else {
                        face.tangent[3]
                    };
                    let b = [b_raw[0] * h, b_raw[1] * h, b_raw[2] * h];
                    n = normalize3([
                        t[0] * ts[0] + b[0] * ts[1] + n[0] * ts[2],
                        t[1] * ts[0] + b[1] * ts[1] + n[1] * ts[2],
                        t[2] * ts[0] + b[2] * ts[1] + n[2] * ts[2],
                    ]);
                }
            }
            if ctx.shading == Shading::Normals {
                let rgb = n.map(|c| ((c * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8);
                return Some((rgb, alpha));
            }
            if ctx.shading == Shading::Wireframe {
                let ndotl = dot3(n, ctx.light).max(0.0) * ctx.light_strength;
                let shade = (0.35 + 0.55 * ndotl).clamp(0.0, 1.0);
                let rgb = [0.72, 0.78, 0.85]
                    .map(|c| craft::color::linear_to_srgb_u8((c * shade).clamp(0.0, 1.0)));
                return Some((rgb, alpha));
            }
            if material.unlit {
                return Some((tone(base_color), alpha));
            }
            let mut metallic = material.metallic;
            let mut roughness = material.roughness;
            if let Some((slot, tex)) = mr_tex {
                let mr = tex.sample_linear(uv, &slot);
                // glTF 2.0: green = roughness, blue = metallic.
                roughness *= mr[1];
                metallic *= mr[2];
            } else {
                if let Some((slot, tex)) = rough_tex {
                    roughness *= tex.sample_linear(uv, &slot)[0];
                }
                if let Some((slot, tex)) = metal_tex {
                    metallic *= tex.sample_linear(uv, &slot)[0];
                } else if let Some((slot, tex)) = spec_tex {
                    let s = tex.sample_linear(uv, &slot);
                    let spec_luma = 0.2126 * s[0] + 0.7152 * s[1] + 0.0722 * s[2];
                    roughness = (roughness * (1.0 - 0.5 * spec_luma)).clamp(0.04, 1.0);
                }
            }
            metallic = metallic.clamp(0.0, 1.0);
            roughness = roughness.clamp(0.04, 1.0);
            let ao = match ao_tex {
                Some((slot, tex)) => {
                    let occ = tex.sample_linear(uv, &slot)[0];
                    (1.0 + material.occlusion_strength * (occ - 1.0)).clamp(0.0, 1.0)
                }
                None => 1.0,
            };
            let emissive = match emissive_tex {
                Some((slot, tex)) => {
                    let em = tex.sample_srgb(uv, &slot);
                    [
                        material.emissive[0] * em[0],
                        material.emissive[1] * em[1],
                        material.emissive[2] * em[2],
                    ]
                }
                None => material.emissive,
            };
            let v = if ctx.perspective {
                let pos = [
                    world_pts[0][0] * w[0] + world_pts[1][0] * w[1] + world_pts[2][0] * w[2],
                    world_pts[0][1] * w[0] + world_pts[1][1] * w[1] + world_pts[2][1] * w[2],
                    world_pts[0][2] * w[0] + world_pts[1][2] * w[1] + world_pts[2][2] * w[2],
                ];
                normalize3([
                    ctx.eye[0] - pos[0],
                    ctx.eye[1] - pos[1],
                    ctx.eye[2] - pos[2],
                ])
            } else {
                ctx.forward
            };
            let radiance = shade_pbr(
                &SurfaceSample {
                    base_color,
                    metallic,
                    roughness,
                    ao,
                    emissive,
                    normal: n,
                    view: v,
                },
                ctx,
            );
            Some((tone(radiance), alpha))
        })
    }
}

struct ShadeContext<'a> {
    camera: &'a Camera,
    eye: [f32; 3],
    forward: [f32; 3],
    light: [f32; 3],
    light_strength: f32,
    rotation: f64,
    exposure: f32,
    environment: Option<&'a Environment>,
    shading: Shading,
    wire: bool,
    perspective: bool,
}

struct SurfaceSample {
    base_color: [f32; 3],
    metallic: f32,
    roughness: f32,
    ao: f32,
    emissive: [f32; 3],
    normal: [f32; 3],
    view: [f32; 3],
}

fn shade_pbr(sample: &SurfaceSample, ctx: &ShadeContext<'_>) -> [f32; 3] {
    let base_color = sample.base_color;
    let metallic = sample.metallic;
    let roughness = sample.roughness;
    let ao = sample.ao;
    let emissive = sample.emissive;
    let n = sample.normal;
    let v = sample.view;
    let ndotv = dot3(n, v).max(1e-4);
    let ndotl = dot3(n, ctx.light).max(0.0);
    let f0: [f32; 3] = std::array::from_fn(|i| 0.04 * (1.0 - metallic) + base_color[i] * metallic);

    let mut direct = [0.0f32; 3];
    if ndotl > 0.0 && ctx.light_strength > 0.0 {
        let h = normalize3([
            v[0] + ctx.light[0],
            v[1] + ctx.light[1],
            v[2] + ctx.light[2],
        ]);
        let ndoth = dot3(n, h).max(0.0);
        let vdoth = dot3(v, h).max(0.0);
        let a = roughness * roughness;
        let a2 = a * a;
        let denom = ndoth * ndoth * (a2 - 1.0) + 1.0;
        let d = a2 / (std::f32::consts::PI * denom * denom).max(1e-7);
        let k = (roughness + 1.0) * (roughness + 1.0) * 0.125;
        let g1_v = ndotv / (ndotv * (1.0 - k) + k).max(1e-5);
        let g1_l = ndotl / (ndotl * (1.0 - k) + k).max(1e-5);
        let g = g1_v * g1_l;
        let f_pow = (1.0 - vdoth).clamp(0.0, 1.0).powi(5);
        let spec_scale = (d * g) / (4.0 * ndotv * ndotl).max(1e-5);
        let light_rad = ctx.light_strength * std::f32::consts::PI * ndotl;
        for i in 0..3 {
            let f = f0[i] + (1.0 - f0[i]) * f_pow;
            let kd = (1.0 - f) * (1.0 - metallic);
            let diffuse = kd * base_color[i] / std::f32::consts::PI;
            let specular = spec_scale * f;
            direct[i] = (diffuse + specular) * light_rad;
        }
    }

    let r_vec = normalize3([
        2.0 * ndotv * n[0] - v[0],
        2.0 * ndotv * n[1] - v[1],
        2.0 * ndotv * n[2] - v[2],
    ]);
    let f_ibl_pow = (1.0 - ndotv).clamp(0.0, 1.0).powi(5);
    let smooth = 1.0 - roughness;
    let f_ibl: [f32; 3] = std::array::from_fn(|i| {
        let max_f = f0[i].max(smooth);
        f0[i] + (max_f - f0[i]) * f_ibl_pow
    });

    let (irradiance, spec_env) = if let Some(env) = ctx.environment {
        let n_rot = rotate_y(
            [f64::from(n[0]), f64::from(n[1]), f64::from(n[2])],
            ctx.rotation,
        );
        let r_rot = rotate_y(
            [
                f64::from(r_vec[0]),
                f64::from(r_vec[1]),
                f64::from(r_vec[2]),
            ],
            ctx.rotation,
        );
        let diff = env
            .diffuse(n_rot)
            .map(|c| (c * ctx.exposure).min(8.0) + 0.08);
        let spec = env
            .specular(r_rot, roughness)
            .map(|c| (c * ctx.exposure).min(12.0));
        (diff, spec)
    } else {
        let sky_t = (n[1] * 0.5 + 0.5).clamp(0.0, 1.0);
        let sky = [0.48, 0.52, 0.58];
        let ground = [0.20, 0.19, 0.18];
        let diff = std::array::from_fn(|i| ground[i] + (sky[i] - ground[i]) * sky_t);
        let r_t = (r_vec[1] * 0.5 + 0.5).clamp(0.0, 1.0);
        let softbox = dot3(r_vec, ctx.light).max(0.0).powf(2.0 + 18.0 * smooth) * 0.65;
        let spec = std::array::from_fn(|i| {
            ground[i] * 0.7 + (sky[i] * 1.1 - ground[i] * 0.7) * r_t + softbox
        });
        (diff, spec)
    };

    let spec_weight = 1.0 - 0.5 * roughness;
    std::array::from_fn(|i| {
        let kd_ibl = (1.0 - f_ibl[i]) * (1.0 - metallic);
        let ambient =
            (kd_ibl * base_color[i] * irradiance[i] + f_ibl[i] * spec_env[i] * spec_weight) * ao;
        (direct[i] + ambient + emissive[i]).max(0.0)
    })
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = dot3(v, v).sqrt();
    if len.is_finite() && len > 1e-12 {
        [v[0] / len, v[1] / len, v[2] / len]
    } else {
        [0.0, 0.0, 1.0]
    }
}

fn orthogonalize_tangent(t: [f32; 3], n: [f32; 3]) -> [f32; 3] {
    let proj = dot3(t, n);
    let orth = [t[0] - n[0] * proj, t[1] - n[1] * proj, t[2] - n[2] * proj];
    let len = dot3(orth, orth).sqrt();
    if len.is_finite() && len > 1e-8 {
        [orth[0] / len, orth[1] / len, orth[2] / len]
    } else {
        [0.0; 3]
    }
}

fn fallback_tangent(n: [f32; 3]) -> [f32; 4] {
    let up = if n[1].abs() < 0.999 {
        [0.0, 1.0, 0.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let t = normalize3(cross3(up, n));
    [t[0], t[1], t[2], 1.0]
}

fn compute_triangle_tangent(points: [Point; 3], uvs: [[f32; 2]; 3], normal: [f32; 3]) -> [f32; 4] {
    let dp1 = [
        (points[1][0] - points[0][0]) as f32,
        (points[1][1] - points[0][1]) as f32,
        (points[1][2] - points[0][2]) as f32,
    ];
    let dp2 = [
        (points[2][0] - points[0][0]) as f32,
        (points[2][1] - points[0][1]) as f32,
        (points[2][2] - points[0][2]) as f32,
    ];
    let du1 = uvs[1][0] - uvs[0][0];
    let dv1 = uvs[1][1] - uvs[0][1];
    let du2 = uvs[2][0] - uvs[0][0];
    let dv2 = uvs[2][1] - uvs[0][1];
    let det = du1 * dv2 - du2 * dv1;
    if !det.is_finite() || det.abs() < 1e-8 {
        return fallback_tangent(normal);
    }
    let inv = 1.0 / det;
    let t_raw = [
        (dp1[0] * dv2 - dp2[0] * dv1) * inv,
        (dp1[1] * dv2 - dp2[1] * dv1) * inv,
        (dp1[2] * dv2 - dp2[2] * dv1) * inv,
    ];
    let b_raw = [
        (dp2[0] * du1 - dp1[0] * du2) * inv,
        (dp2[1] * du1 - dp1[1] * du2) * inv,
        (dp2[2] * du1 - dp1[2] * du2) * inv,
    ];
    let t = orthogonalize_tangent(t_raw, normal);
    if dot3(t, t) <= 1e-6 {
        return fallback_tangent(normal);
    }
    let handedness = if dot3(cross3(normal, t), b_raw) < 0.0 {
        -1.0
    } else {
        1.0
    };
    [t[0], t[1], t[2], handedness]
}

fn transform_vector(m: &mesh::Mat4, v: Point) -> Point {
    [0, 1, 2].map(|r| m[r] * v[0] + m[4 + r] * v[1] + m[8 + r] * v[2])
}

/// Box-filter the sample grid. Integer overlap weights also cover the fractional ratio
/// used when the sample buffer reaches its size limit.
fn resolve(
    source: &[u8],
    samples: [u32; 2],
    size: [u32; 2],
    cancel: &Cancel,
) -> Result<Vec<u8>, ThumbError> {
    let [sample_width, sample_height] = samples.map(|side| side as usize);
    let [width, height] = size.map(|side| side as usize);
    let mut pixels = Vec::with_capacity(width * height * 4);
    if sample_width == width * 2 && sample_height == height * 2 {
        let stride = sample_width * 4;
        for pair in source.chunks_exact(stride * 2) {
            cancelled(cancel)?;
            let (top, bottom) = pair.split_at(stride);
            for (top, bottom) in top.as_chunks::<8>().0.iter().zip(bottom.as_chunks::<8>().0) {
                let [r, g, b] = [0, 1, 2].map(|i| {
                    let sum = u16::from(top[i])
                        + u16::from(top[i + 4])
                        + u16::from(bottom[i])
                        + u16::from(bottom[i + 4]);
                    ((sum + 2) / 4) as u8
                });
                pixels.extend_from_slice(&[r, g, b, 255]);
            }
        }
        return Ok(pixels);
    }
    let spans = |sample_edge: usize, edge: usize| {
        (0..edge)
            .map(|index| {
                let start = index * sample_edge;
                let end = start + sample_edge;
                (start / edge..end.div_ceil(edge))
                    .map(|sample| {
                        let overlap = ((sample + 1) * edge).min(end) - (sample * edge).max(start);
                        (sample, overlap as u32)
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };
    let rows = spans(sample_height, height);
    let columns = spans(sample_width, width);
    let weight = (sample_width * sample_height) as u32;
    for rows in &rows {
        cancelled(cancel)?;
        for columns in &columns {
            let mut sum = [0u32; 3];
            for &(sy, wy) in rows {
                for &(sx, wx) in columns {
                    let offset = (sy * sample_width + sx) * 4;
                    for (channel, value) in sum.iter_mut().zip(&source[offset..offset + 3]) {
                        *channel += u32::from(*value) * wx * wy;
                    }
                }
            }
            let [r, g, b] = sum.map(|channel| ((channel + weight / 2) / weight) as u8);
            pixels.extend_from_slice(&[r, g, b, 255]);
        }
    }
    Ok(pixels)
}

fn cancelled(cancel: &Cancel) -> Result<(), ThumbError> {
    if cancel.is_cancelled() {
        Err(ThumbError::Cancelled)
    } else {
        Ok(())
    }
}

fn local_bytes(path: &Path) -> Result<Vec<u8>, ThumbError> {
    let file = local_file::open_read(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            ThumbError::Missing
        } else {
            failed(error)
        }
    })?;
    let metadata = file.metadata().map_err(failed)?;
    if !metadata.is_file() {
        return Err(ThumbError::Missing);
    }
    if metadata.len() > FILE_BUDGET as u64 {
        return Err(failed("Original exceeds the 3D viewer read limit"));
    }
    let mut bytes = Vec::new();
    file.take(FILE_BUDGET as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    if bytes.len() > FILE_BUDGET {
        return Err(failed("Original exceeds the 3D viewer read limit"));
    }
    Ok(bytes)
}

pub(super) struct Camera {
    projection: Projection,
    pub(super) right: Point,
    pub(super) up: Point,
    pub(super) forward: Point,
    pub(super) scale: f64,
    pub(super) center: [f64; 2],
}

fn dot(a: Point, b: Point) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub(super) fn direction(yaw: f64, pitch: f64) -> Point {
    let (sy, cy) = yaw.to_radians().sin_cos();
    let (sp, cp) = pitch.to_radians().sin_cos();
    [sy * cp, sp, cy * cp]
}

impl Camera {
    pub(super) fn new(view: Orbit, size: [u32; 2]) -> Self {
        let (sy, cy) = view.azimuth.to_radians().sin_cos();
        let (sp, cp) = view.elevation.to_radians().sin_cos();
        let [width, height] = size.map(f64::from);
        let short = width.min(height);
        let [pan_x, pan_y] = view.offset.map(|offset| offset * short);
        Self {
            projection: view.projection,
            right: [cy, 0.0, -sy],
            up: [-sy * sp, cp, -cy * sp],
            forward: direction(view.azimuth, view.elevation),
            scale: 0.55 * short * view.zoom,
            center: [0.5 * width + pan_x, 0.5 * height + pan_y],
        }
    }

    fn project(&self, point: Point) -> Point {
        let depth = dot(point, self.forward);
        let (scale, depth) = match self.projection {
            Projection::Orthographic => (self.scale, depth),
            Projection::Perspective => {
                // Reciprocal depth interpolates linearly across screen-space triangles.
                let reciprocal = (EYE_DISTANCE - depth).recip();
                (self.scale * EYE_DISTANCE * reciprocal, reciprocal)
            }
        };
        [
            self.center[0] + dot(point, self.right) * scale,
            self.center[1] - dot(point, self.up) * scale,
            depth,
        ]
    }

    fn faces_away(&self, normal: Point, point: Point) -> bool {
        let facing = dot(normal, self.forward);
        match self.projection {
            Projection::Orthographic => facing < 0.0,
            Projection::Perspective => facing * EYE_DISTANCE < dot(normal, point),
        }
    }
}

fn draw_grid_line(
    poster: &mut Poster,
    camera: &Camera,
    points: [Point; 2],
    color: [u8; 3],
    size: [u32; 2],
) {
    let [a, b] = points.map(|p| camera.project(p));
    let n = ((b[0] - a[0]).abs().max((b[1] - a[1]).abs()).ceil() as u32)
        .clamp(1, size[0].max(size[1]) * 16);
    for i in 0..=n {
        let t = f64::from(i) / f64::from(n);
        let [x, y, z] = std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t);
        if x >= 0.0 && y >= 0.0 && x < f64::from(size[0]) && y < f64::from(size[1]) {
            poster.pixel(x as usize, y as usize, z, color);
        }
    }
}

const LIGHT_SAMPLES_W: usize = 384;
const LIGHT_SAMPLES_H: usize = LIGHT_SAMPLES_W / 2;
const LOBES: [Point; 6] = [
    [1., 0., 0.],
    [-1., 0., 0.],
    [0., 1., 0.],
    [0., -1., 0.],
    [0., 0., 1.],
    [0., 0., -1.],
];

pub(super) const SPEC_SAMPLES_W: usize = 64;
pub(super) const SPEC_SAMPLES_H: usize = SPEC_SAMPLES_W / 2;

pub struct Environment {
    pub(super) pixels: Vec<[f32; 3]>,
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) diffuse: [[f32; 3]; 6],
    pub(super) specular_rough: Vec<[f32; 3]>,
}

impl Environment {
    pub fn open(path: &Path, cancel: &Cancel) -> Result<Self, ThumbError> {
        let bytes = local_bytes(path)?;
        let limits = image_codecs::Limits {
            max_pixels: 68_000_000,
            max_alloc: 512 << 20,
            ..Default::default()
        };
        let image = image_codecs::decode_with(
            &bytes,
            &DecodeOptions {
                limits,
                ..Default::default()
            },
        )
        .map_err(failed)?;
        let (w, h) = image.dimensions();
        if !(1.9..=2.1).contains(&(f64::from(w) / f64::from(h))) {
            return Err(failed("Choose a 2:1 equirectangular HDR or EXR panorama"));
        }
        let channels = image.layout().channels();
        let gray = matches!(
            image.layout(),
            image_codecs::ChannelLayout::Gray | image_codecs::ChannelLayout::GrayA
        );
        let width = (w as usize).min(4096);
        let height = (h as usize * width / w as usize).max(1);
        let mut env = Self {
            pixels: Vec::with_capacity(width * height),
            width,
            height,
            diffuse: [[0.; 3]; 6],
            specular_rough: vec![[0.0; 3]; SPEC_SAMPLES_W * SPEC_SAMPLES_H],
        };
        for y in 0..height {
            cancelled(cancel)?;
            for x in 0..width {
                let i = (y * h as usize / height * w as usize + x * w as usize / width) * channels;
                let rgb = std::array::from_fn(|channel| {
                    let value = image.sample_normalized(i + if gray { 0 } else { channel });
                    if value.is_finite() {
                        value.clamp(0.0, 65_504.0)
                    } else {
                        0.0
                    }
                });
                env.pixels.push(rgb);
            }
        }
        let mut weights = [0.0; 6];
        for y in 0..LIGHT_SAMPLES_H {
            cancelled(cancel)?;
            let v = (y as f64 + 0.5) / LIGHT_SAMPLES_H as f64;
            let theta = PI * v;
            let solid_angle = theta.sin();
            for x in 0..LIGHT_SAMPLES_W {
                let u = (x as f64 + 0.5) / LIGHT_SAMPLES_W as f64;
                let rgb = env.sample(u, v);
                let phi = TAU * u - PI;
                let point = [
                    phi.sin() * solid_angle,
                    theta.cos(),
                    phi.cos() * solid_angle,
                ];
                for (k, lobe) in LOBES.into_iter().enumerate() {
                    let weight = (dot(point, lobe).max(0.0) * solid_angle) as f32;
                    weights[k] += weight;
                    for (sum, sample) in env.diffuse[k].iter_mut().zip(rgb) {
                        *sum += sample * weight;
                    }
                }
            }
        }
        for (lobe, weight) in env.diffuse.iter_mut().zip(weights) {
            *lobe = lobe.map(|value| value / weight.max(1.0));
        }
        let mut coarse = vec![[0.0f32; 3]; SPEC_SAMPLES_W * SPEC_SAMPLES_H];
        for y in 0..SPEC_SAMPLES_H {
            let v = (y as f64 + 0.5) / SPEC_SAMPLES_H as f64;
            for x in 0..SPEC_SAMPLES_W {
                let u = (x as f64 + 0.5) / SPEC_SAMPLES_W as f64;
                coarse[y * SPEC_SAMPLES_W + x] = env.sample(u, v);
            }
        }
        for y in 0..SPEC_SAMPLES_H {
            for x in 0..SPEC_SAMPLES_W {
                let mut sum = [0.0f32; 3];
                let mut wsum = 0.0f32;
                for dy in -1isize..=1 {
                    let sy = (y as isize + dy).clamp(0, (SPEC_SAMPLES_H - 1) as isize) as usize;
                    for dx in -1isize..=1 {
                        let sx = (x as isize + dx).rem_euclid(SPEC_SAMPLES_W as isize) as usize;
                        let weight = if dx == 0 && dy == 0 {
                            4.0
                        } else if dx == 0 || dy == 0 {
                            2.0
                        } else {
                            1.0
                        };
                        let px = coarse[sy * SPEC_SAMPLES_W + sx];
                        for c in 0..3 {
                            sum[c] += px[c] * weight;
                        }
                        wsum += weight;
                    }
                }
                env.specular_rough[y * SPEC_SAMPLES_W + x] = sum.map(|c| c / wsum);
            }
        }
        Ok(env)
    }

    fn sample_rough(&self, u: f64, v: f64) -> [f32; 3] {
        let x = (u * SPEC_SAMPLES_W as f64 - 0.5).rem_euclid(SPEC_SAMPLES_W as f64);
        let y = (v * SPEC_SAMPLES_H as f64 - 0.5).clamp(0.0, (SPEC_SAMPLES_H - 1) as f64);
        let x0 = x as usize % SPEC_SAMPLES_W;
        let x1 = (x0 + 1) % SPEC_SAMPLES_W;
        let y0 = y as usize;
        let y1 = (y0 + 1).min(SPEC_SAMPLES_H - 1);
        let [tx, ty] = [x.fract() as f32, y.fract() as f32];
        let pixel = |col, row: usize| self.specular_rough[row * SPEC_SAMPLES_W + col];
        let [a, b, c, d] = [pixel(x0, y0), pixel(x1, y0), pixel(x0, y1), pixel(x1, y1)];
        std::array::from_fn(|i| {
            (a[i] + (b[i] - a[i]) * tx) * (1.0 - ty) + (c[i] + (d[i] - c[i]) * tx) * ty
        })
    }

    fn specular(&self, direction: Point, roughness: f32) -> [f32; 3] {
        let len = dot(direction, direction).sqrt().max(1e-12);
        let u = ((direction[0].atan2(direction[2]) + PI) / TAU).rem_euclid(1.0);
        let v = (direction[1] / len).clamp(-1.0, 1.0).acos() / PI;
        if roughness <= 0.5 {
            let t = roughness * 2.0;
            let sharp = self.sample(u, v);
            let rough = self.sample_rough(u, v);
            std::array::from_fn(|i| sharp[i] + (rough[i] - sharp[i]) * t)
        } else {
            let t = (roughness - 0.5) * 2.0;
            let rough = self.sample_rough(u, v);
            let diff = self.diffuse(direction);
            std::array::from_fn(|i| rough[i] + (diff[i] - rough[i]) * t)
        }
    }

    fn sample(&self, u: f64, v: f64) -> [f32; 3] {
        let x = (u * self.width as f64 - 0.5).rem_euclid(self.width as f64);
        let y = (v * self.height as f64 - 0.5).clamp(0.0, (self.height - 1) as f64);
        let x0 = x as usize % self.width;
        let x1 = (x0 + 1) % self.width;
        let y0 = y as usize;
        let y1 = (y0 + 1).min(self.height - 1);
        let [tx, ty] = [x.fract() as f32, y.fract() as f32];
        let pixel = |col, row: usize| self.pixels[row * self.width + col];
        let [a, b, c, d] = [pixel(x0, y0), pixel(x1, y0), pixel(x0, y1), pixel(x1, y1)];
        std::array::from_fn(|i| {
            (a[i] + (b[i] - a[i]) * tx) * (1.0 - ty) + (c[i] + (d[i] - c[i]) * tx) * ty
        })
    }

    fn diffuse(&self, direction: Point) -> [f32; 3] {
        let mut rgb = [0.0; 3];
        for (axis, coordinate) in direction.into_iter().enumerate() {
            let lobe = axis * 2 + usize::from(coordinate < 0.0);
            for (value, light) in rgb.iter_mut().zip(self.diffuse[lobe]) {
                *value += (coordinate * coordinate) as f32 * light;
            }
        }
        rgb
    }

    fn background(
        &self,
        poster: &mut Poster,
        camera: &Camera,
        size: [u32; 2],
        view: Orbit,
        cancel: &Cancel,
    ) -> Result<(), ThumbError> {
        let angle = -view.environment_rotation.to_radians();
        let exposure = 2f32.powf(view.exposure as f32);
        let [right, up, forward] =
            [camera.right, camera.up, camera.forward].map(|p| rotate_y(p, angle));
        let [width, height] = size;
        let ([cx, cy], focal) = match camera.projection {
            Projection::Orthographic => (
                size.map(|side| f64::from(side) * 0.5),
                f64::from(width.min(height)),
            ),
            Projection::Perspective => (camera.center, camera.scale * EYE_DISTANCE),
        };
        let inverse_focal = focal.recip();
        for y in 0..height {
            if y.is_multiple_of(16) {
                cancelled(cancel)?;
            }
            let dy = (cy - f64::from(y)) * inverse_focal;
            for x in 0..width {
                if poster.covered(x as usize, y as usize) {
                    continue;
                }
                let dx = (f64::from(x) - cx) * inverse_focal;
                let dir =
                    std::array::from_fn::<_, 3, _>(|i| -forward[i] + right[i] * dx + up[i] * dy);
                let u = ((dir[0].atan2(dir[2]) + PI) / TAU).rem_euclid(1.0);
                let v = (dir[1] / dot(dir, dir).sqrt()).clamp(-1.0, 1.0).acos() / PI;
                let offset = ((y * width + x) * 4) as usize;
                poster.color[offset..offset + 3]
                    .copy_from_slice(&tone(self.sample(u, v).map(|v| v * exposure)));
            }
        }
        Ok(())
    }
}

fn rotate_y([x, y, z]: Point, angle: f64) -> Point {
    let (sin, cos) = angle.sin_cos();
    [cos * x + sin * z, y, -sin * x + cos * z]
}

fn tone(rgb: [f32; 3]) -> [u8; 3] {
    let peak = rgb.into_iter().fold(0.0, f32::max);
    rgb.map(|value| craft::color::linear_to_srgb_u8(value / (1.0 + peak)))
}
