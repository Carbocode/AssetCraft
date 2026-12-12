#![deny(unsafe_code)]

//! Offscreen `wgpu` 3D thumbnail renderer for AssetCraft.
//!
//! Renders a [`Scene`] into a reusable offscreen `Rgba8Unorm` + `Depth32Float` target and reads
//! the result back into a [`craft::image_codecs::Image`] using a 256-byte-aligned staging buffer.
//! Completely decoupled from `egui_wgpu::RenderState` so background thumbnail worker threads can
//! run it either with a dedicated headless hardware device ([`SceneGpuThumbRenderer::new_headless`])
//! or sharing an existing `Arc<wgpu::Device>` + `Arc<wgpu::Queue>`
//! ([`SceneGpuThumbRenderer::from_device`]).

use std::{
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

use craft::{
    image_codecs::{ChannelLayout, Image},
    mesh,
};
use eframe::egui_wgpu::wgpu;
use wgpu::util::DeviceExt;

use crate::{
    desktop_models::PbrMaterial,
    desktop_scene_render::{Camera, EYE_DISTANCE, Orbit, Projection, Scene, direction},
};

const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const MAX_THUMB_EDGE: u32 = 2048;
const MAX_THUMB_GPU_BYTES: usize = 128 << 20;
const MAX_TRANSLUCENT_FACES: usize = 16_384;

// SceneUniform: 6 x vec4f = 96 bytes.
const SCENE_UNIFORM_SIZE: usize = 6 * 16;
// MaterialUniform: 4 x vec4f + 3 x UvTransform (2 x vec4f each) = 160 bytes.
const MATERIAL_MAPS: usize = 3;
const MATERIAL_UNIFORM_SIZE: usize = (4 + 2 * MATERIAL_MAPS) * 16;

// Mesh vertex: position(3) + normal(3) + uv(2) + color(4) + has_uv(1) = 13 floats = 52 bytes.
const MESH_VERTEX_STRIDE: usize = 13 * 4;
// Point vertex: position(3) + color(4) = 7 floats = 28 bytes.
const POINT_VERTEX_STRIDE: usize = 7 * 4;

const MESH_ATTRIBUTES: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![
    0 => Float32x3,
    1 => Float32x3,
    2 => Float32x2,
    3 => Float32x4,
    4 => Float32
];
const POINT_ATTRIBUTES: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![
    0 => Float32x3,
    1 => Float32x4
];

const THUMB_WGSL: &str = r#"
struct Scene {
    right: vec4f,
    up: vec4f,
    forward: vec4f,
    model_bounds: vec4f,
    light: vec4f,
    projection: vec4f,
}

struct UvTransform {
    u: vec4f,
    v: vec4f,
}

struct Material {
    base_color: vec4f,
    emissive: vec4f,
    surface: vec4f,
    mode: vec4f,
    uv: array<UvTransform, 3>,
}

@group(0) @binding(0) var<uniform> scene: Scene;

@group(1) @binding(0) var<uniform> material: Material;
@group(1) @binding(1) var base_texture: texture_2d<f32>;
@group(1) @binding(2) var base_sampler: sampler;
@group(1) @binding(3) var mr_texture: texture_2d<f32>;
@group(1) @binding(4) var mr_sampler: sampler;
@group(1) @binding(5) var emissive_texture: texture_2d<f32>;
@group(1) @binding(6) var emissive_sampler: sampler;

const PI: f32 = 3.141592653589793;

fn unit(vector: vec3f) -> vec3f {
    let length_squared = dot(vector, vector);
    if length_squared > 1e-24 && length_squared <= 3.402823e38 {
        return vector * inverseSqrt(length_squared);
    }
    return vec3f(0.0, 0.0, 1.0);
}

fn srgb(linear: vec3f) -> vec3f {
    let c = clamp(linear, vec3f(0.0), vec3f(1.0));
    return select(1.055 * pow(c, vec3f(1.0 / 2.4)) - 0.055, 12.92 * c, c <= vec3f(0.0031308));
}

fn tone(radiance: vec3f) -> vec3f {
    let peak = max(radiance.x, max(radiance.y, radiance.z));
    return srgb(radiance / (1.0 + peak));
}

fn normalize_position(position: vec3f) -> vec3f {
    return (position - scene.model_bounds.xyz) * scene.model_bounds.w;
}

fn project(position: vec3f) -> vec4f {
    let depth = dot(position, scene.forward.xyz);
    let plane = vec2f(
        dot(position, scene.right.xyz) * scene.right.w,
        dot(position, scene.up.xyz) * scene.up.w,
    );
    if scene.projection.z > 0.5 {
        let w = scene.forward.w - depth;
        return vec4f(plane * scene.forward.w + scene.projection.xy * w, w - 0.1, w);
    }
    return vec4f(plane + scene.projection.xy, 0.5 - depth / (2.0 * scene.forward.w), 1.0);
}

struct MeshInput {
    @location(0) position: vec3f,
    @location(1) normal: vec3f,
    @location(2) uv: vec2f,
    @location(3) color: vec4f,
    @location(4) has_uv: f32,
}

struct MeshVertex {
    @builtin(position) clip: vec4f,
    @location(0) world: vec3f,
    @location(1) normal: vec3f,
    @location(2) uv: vec2f,
    @location(3) color: vec4f,
    @location(4) @interpolate(flat) has_uv: f32,
}

@vertex
fn vs_mesh(vertex: MeshInput) -> MeshVertex {
    let world = normalize_position(vertex.position);
    let clip = project(world);
    return MeshVertex(clip, world, vertex.normal, vertex.uv, vertex.color, vertex.has_uv);
}

fn has_texture(slot: u32, has_uv: f32) -> bool {
    return has_uv > 0.5 && material.uv[slot].u.w > 0.5;
}

fn sample_map(image: texture_2d<f32>, map_sampler: sampler, uv: vec2f, slot: u32) -> vec4f {
    let transform = material.uv[slot];
    let point = vec3f(uv, 1.0);
    let coords = vec2f(dot(transform.u.xyz, point), dot(transform.v.xyz, point));
    return textureSampleLevel(image, map_sampler, coords, 0.0);
}

fn shade_pbr(
    base: vec3f,
    normal: vec3f,
    view: vec3f,
    metallic: f32,
    roughness: f32,
    emissive: vec3f,
) -> vec3f {
    let nv = max(dot(normal, view), 1e-4);
    let nl = max(dot(normal, scene.light.xyz), 0.0);
    let f0 = mix(vec3f(0.04), base, metallic);
    var direct = vec3f(0.0);
    if nl > 0.0 && scene.light.w > 0.0 {
        let half_vector = unit(view + scene.light.xyz);
        let nh = max(dot(normal, half_vector), 0.0);
        let vh = max(dot(view, half_vector), 0.0);
        let roughness_squared = roughness * roughness;
        let a2 = roughness_squared * roughness_squared;
        let denominator = nh * nh * (a2 - 1.0) + 1.0;
        let distribution = a2 / max(PI * denominator * denominator, 1e-7);
        let k = (roughness + 1.0) * (roughness + 1.0) * 0.125;
        let geometry = nv / max(nv * (1.0 - k) + k, 1e-5) * nl / max(nl * (1.0 - k) + k, 1e-5);
        let fresnel = mix(f0, vec3f(1.0), pow(clamp(1.0 - vh, 0.0, 1.0), 5.0));
        let specular = distribution * geometry / max(4.0 * nv * nl, 1e-5) * fresnel;
        let diffuse = (1.0 - fresnel) * (1.0 - metallic) * base / PI;
        direct = (diffuse + specular) * scene.light.w * PI * nl;
    }

    let reflection = unit(2.0 * nv * normal - view);
    let smoothness = 1.0 - roughness;
    let fresnel = mix(f0, max(f0, vec3f(smoothness)), pow(clamp(1.0 - nv, 0.0, 1.0), 5.0));
    let sky = vec3f(0.48, 0.52, 0.58);
    let ground = vec3f(0.20, 0.19, 0.18);
    let diffuse_env = mix(ground, sky, clamp(normal.y * 0.5 + 0.5, 0.0, 1.0));
    let softbox = 0.65 * pow(max(dot(reflection, scene.light.xyz), 0.0), 2.0 + 18.0 * smoothness);
    let specular_env = mix(ground * 0.7, sky * 1.1, clamp(reflection.y * 0.5 + 0.5, 0.0, 1.0)) + softbox;

    let ambient = (1.0 - fresnel) * (1.0 - metallic) * base * diffuse_env
                + fresnel * specular_env * (1.0 - 0.5 * roughness);
    return max(direct + ambient + emissive, vec3f(0.0));
}

@fragment
fn fs_mesh(vertex: MeshVertex, @builtin(front_facing) front: bool) -> @location(0) vec4f {
    var base = material.base_color * vertex.color;
    if has_texture(0u, vertex.has_uv) {
        base *= sample_map(base_texture, base_sampler, vertex.uv, 0u);
    }
    let alpha = clamp(base.a, 0.0, 1.0);
    if material.surface.w >= 0.0 && alpha < material.surface.w {
        discard;
    }
    let coverage = select(1.0, alpha, material.mode.x > 0.5);
    if material.surface.z > 0.5 {
        return vec4f(tone(base.rgb), coverage);
    }

    let sign = select(-1.0, 1.0, front);
    let normal = unit(vertex.normal) * sign;

    var metallic = material.surface.x;
    var roughness = material.surface.y;
    if has_texture(1u, vertex.has_uv) {
        let texel = sample_map(mr_texture, mr_sampler, vertex.uv, 1u);
        roughness *= texel.g;
        metallic *= texel.b;
    }
    metallic = clamp(metallic, 0.0, 1.0);
    roughness = clamp(roughness, 0.04, 1.0);

    var emissive = material.emissive.rgb;
    if has_texture(2u, vertex.has_uv) {
        emissive *= sample_map(emissive_texture, emissive_sampler, vertex.uv, 2u).rgb;
    }

    var view = scene.forward.xyz;
    if scene.projection.z > 0.5 {
        view = unit(scene.forward.xyz * scene.forward.w - vertex.world);
    }
    let radiance = shade_pbr(base.rgb, normal, view, metallic, roughness, emissive);
    return vec4f(tone(radiance), coverage);
}

struct PointVertex {
    @builtin(position) clip: vec4f,
    @location(0) color: vec4f,
}

@vertex
fn vs_points(@location(0) position: vec3f, @location(1) color: vec4f) -> PointVertex {
    return PointVertex(project(normalize_position(position)), color);
}

@fragment
fn fs_points(vertex: PointVertex) -> @location(0) vec4f {
    return vertex.color;
}
"#;

/// Offscreen GPU 3D thumbnail renderer backed by `wgpu`.
///
/// Reuses pipelines and per-`edge` offscreen render targets and staging buffers across calls so
/// batch thumbnailing avoids repeated GPU target allocations.
pub(crate) struct SceneGpuThumbRenderer {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    lost: Arc<AtomicBool>,
    pipelines: ThumbPipelines,
    scene_uniform: wgpu::Buffer,
    scene_bind_group: wgpu::BindGroup,
    target: Option<OffscreenTarget>,
    translucent_indices: Option<(usize, wgpu::Buffer)>,
}

struct ThumbPipelines {
    material_layout: wgpu::BindGroupLayout,
    opaque: wgpu::RenderPipeline,
    blend: wgpu::RenderPipeline,
    points: wgpu::RenderPipeline,
    white_view: wgpu::TextureView,
    samplers: WrapSamplers,
}

struct OffscreenTarget {
    edge: u32,
    bytes_per_row: u32,
    color_texture: wgpu::Texture,
    color_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    staging: wgpu::Buffer,
}

struct UploadedScene {
    triangles: Option<wgpu::Buffer>,
    points: Option<wgpu::Buffer>,
    point_count: u32,
    materials: Vec<wgpu::BindGroup>,
    opaque: Vec<(usize, Range<u32>)>,
    translucent: Vec<TranslucentFace>,
}

impl SceneGpuThumbRenderer {
    /// Creates a standalone headless GPU thumbnail renderer.
    ///
    /// Rejects software (`DeviceType::Cpu`) and `Backend::Noop` adapters so software-only hosts
    /// fall back cleanly to CPU rendering in [`crate::desktop_scene_render`].
    pub(crate) fn new_headless() -> Option<Self> {
        let instance = wgpu::Instance::default();
        let adapter =
            futures_executor::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: None,
                ..Default::default()
            }))
            .ok()?;

        let info = adapter.get_info();
        if matches!(info.device_type, wgpu::DeviceType::Cpu) || info.backend == wgpu::Backend::Noop
        {
            return None;
        }

        let limits = wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits());
        let (device, queue) =
            futures_executor::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("AssetCraft 3D thumbnail device"),
                required_features: wgpu::Features::empty(),
                required_limits: limits,
                ..Default::default()
            }))
            .ok()?;

        let lost = Arc::new(AtomicBool::new(false));
        let flag = lost.clone();
        device.set_device_lost_callback(move |_, _| {
            flag.store(true, Ordering::Relaxed);
        });

        Self::init(Arc::new(device), Arc::new(queue), lost)
    }

    /// Creates a GPU thumbnail renderer sharing an existing `wgpu::Device` and `wgpu::Queue`.
    ///
    /// Does not overwrite the device's existing lost callback; GPU errors are caught per-call via
    /// `wgpu` error scopes.
    /// Creates a renderer sharing an existing `wgpu::Device` + `wgpu::Queue`.
    #[allow(dead_code)]
    pub(crate) fn from_device(device: Arc<wgpu::Device>, queue: Arc<wgpu::Queue>) -> Option<Self> {
        Self::init(device, queue, Arc::new(AtomicBool::new(false)))
    }

    fn init(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        lost: Arc<AtomicBool>,
    ) -> Option<Self> {
        let (pipelines, scene_uniform, scene_bind_group) = checked(&device, || {
            let scene_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("3D thumb scene bindings"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            });

            let mut mat_entries = Vec::with_capacity(1 + MATERIAL_MAPS * 2);
            mat_entries.push(wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            });
            for index in 0..MATERIAL_MAPS as u32 {
                mat_entries.push(wgpu::BindGroupLayoutEntry {
                    binding: index * 2 + 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                });
                mat_entries.push(wgpu::BindGroupLayoutEntry {
                    binding: index * 2 + 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                });
            }
            let material_layout =
                device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("3D thumb material bindings"),
                    entries: &mat_entries,
                });

            let mesh_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("3D thumb mesh pipeline layout"),
                bind_group_layouts: &[Some(&scene_layout), Some(&material_layout)],
                immediate_size: 0,
            });
            let point_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("3D thumb point pipeline layout"),
                bind_group_layouts: &[Some(&scene_layout)],
                immediate_size: 0,
            });

            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("AssetCraft 3D thumbnail shader"),
                source: wgpu::ShaderSource::Wgsl(THUMB_WGSL.into()),
            });

            let mesh_buffers = [Some(wgpu::VertexBufferLayout {
                array_stride: MESH_VERTEX_STRIDE as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &MESH_ATTRIBUTES,
            })];
            let point_buffers = [Some(wgpu::VertexBufferLayout {
                array_stride: POINT_VERTEX_STRIDE as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &POINT_ATTRIBUTES,
            })];

            let build_pipeline =
                |label, layout, (vertex, fragment), buffers, topology, depth_write, blend| {
                    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                        label: Some(label),
                        layout: Some(layout),
                        vertex: wgpu::VertexState {
                            module: &shader,
                            entry_point: Some(vertex),
                            buffers,
                            compilation_options: Default::default(),
                        },
                        primitive: wgpu::PrimitiveState {
                            topology,
                            ..Default::default()
                        },
                        depth_stencil: Some(wgpu::DepthStencilState {
                            format: DEPTH_FORMAT,
                            depth_write_enabled: Some(depth_write),
                            depth_compare: Some(wgpu::CompareFunction::Less),
                            stencil: Default::default(),
                            bias: Default::default(),
                        }),
                        multisample: Default::default(),
                        fragment: Some(wgpu::FragmentState {
                            module: &shader,
                            entry_point: Some(fragment),
                            targets: &[Some(wgpu::ColorTargetState {
                                format: COLOR_FORMAT,
                                blend,
                                write_mask: wgpu::ColorWrites::ALL,
                            })],
                            compilation_options: Default::default(),
                        }),
                        multiview_mask: None,
                        cache: None,
                    })
                };

            let opaque = build_pipeline(
                "3D thumb opaque",
                &mesh_layout,
                ("vs_mesh", "fs_mesh"),
                &mesh_buffers,
                wgpu::PrimitiveTopology::TriangleList,
                true,
                None,
            );
            let blend = build_pipeline(
                "3D thumb blend",
                &mesh_layout,
                ("vs_mesh", "fs_mesh"),
                &mesh_buffers,
                wgpu::PrimitiveTopology::TriangleList,
                false,
                Some(wgpu::BlendState::ALPHA_BLENDING),
            );
            let points = build_pipeline(
                "3D thumb points",
                &point_layout,
                ("vs_points", "fs_points"),
                &point_buffers,
                wgpu::PrimitiveTopology::PointList,
                true,
                None,
            );

            let white_view = upload_texture_2d(
                &device,
                &queue,
                "3D thumb texture",
                COLOR_FORMAT,
                [1, 1],
                &[255; 4],
                4,
                &[],
            )
            .create_view(&Default::default());
            let samplers = WrapSamplers::new(&device);

            let scene_uniform = create_buffer(
                &device,
                "3D thumb scene uniform",
                &[0u8; SCENE_UNIFORM_SIZE],
                wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            );
            let scene_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("3D thumb scene bind group"),
                layout: &scene_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: scene_uniform.as_entire_binding(),
                }],
            });

            (
                ThumbPipelines {
                    material_layout,
                    opaque,
                    blend,
                    points,
                    white_view,
                    samplers,
                },
                scene_uniform,
                scene_bind_group,
            )
        })?;

        Some(Self {
            device,
            queue,
            lost,
            pipelines,
            scene_uniform,
            scene_bind_group,
            target: None,
            translucent_indices: None,
        })
    }

    /// Renders `scene` into an `edge x edge` RGBA8 thumbnail image.
    ///
    /// Returns `None` if the GPU device was lost, the scene exceeds GPU resource limits, or
    /// readback fails, allowing the caller to fall back cleanly to CPU rendering.
    pub(crate) fn render_thumbnail(&mut self, scene: &Scene, edge: u32) -> Option<Image> {
        if self.lost.load(Ordering::Relaxed) || edge == 0 {
            return None;
        }
        if scene.points.is_empty() || (scene.faces.is_empty() && scene.standalone.is_empty()) {
            return None;
        }

        let limits = self.device.limits();
        let edge = edge.clamp(1, limits.max_texture_dimension_2d.min(MAX_THUMB_EDGE));

        // Reuse offscreen targets and staging buffer across calls of the same `edge`.
        if self.target.as_ref().is_none_or(|t| t.edge != edge) {
            let new_target = checked(&self.device, || OffscreenTarget::new(&self.device, edge))??;
            self.target = Some(new_target);
        }

        let uploaded = self.upload_scene(scene, &limits)?;
        let (bounds_center, inv_span) = compute_scene_bounds(&scene.points);
        let view = Orbit {
            grid: false,
            ..Orbit::default()
        };
        let camera = Camera::new(view, [edge, edge]);
        let uniform_bytes = pack_scene_uniform(view, &camera, edge, bounds_center, inv_span);

        let translucent_batches =
            if uploaded.triangles.is_some() && !uploaded.translucent.is_empty() {
                let (indices, batches) = sort_translucent(&uploaded.translucent, camera.forward);
                let needs_alloc = self
                    .translucent_indices
                    .as_ref()
                    .is_none_or(|(cap, _)| *cap < indices.len());
                if needs_alloc {
                    let buf = checked(&self.device, || {
                        create_buffer(
                            &self.device,
                            "3D thumb translucent indices",
                            &indices,
                            wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                        )
                    })?;
                    self.translucent_indices = Some((indices.len(), buf));
                } else if let Some((_, buf)) = &self.translucent_indices {
                    checked(&self.device, || {
                        self.queue.write_buffer(buf, 0, &indices);
                    })?;
                }
                Some((indices.len() as u64, batches))
            } else {
                None
            };

        let submitted = {
            let target = self.target.as_ref()?;
            checked(&self.device, || {
                self.queue
                    .write_buffer(&self.scene_uniform, 0, &uniform_bytes);

                let mut encoder =
                    self.device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("3D thumb commands"),
                        });

                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("AssetCraft 3D thumbnail"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target.color_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &target.depth_view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Discard,
                        }),
                        stencil_ops: None,
                    }),
                    ..Default::default()
                });

                if let Some(points) = &uploaded.points {
                    pass.set_pipeline(&self.pipelines.points);
                    pass.set_bind_group(0, &self.scene_bind_group, &[]);
                    pass.set_vertex_buffer(0, points.slice(..));
                    pass.draw(0..uploaded.point_count, 0..1);
                }

                if let Some(triangles) = &uploaded.triangles {
                    pass.set_pipeline(&self.pipelines.opaque);
                    pass.set_bind_group(0, &self.scene_bind_group, &[]);
                    pass.set_vertex_buffer(0, triangles.slice(..));
                    for (material, range) in &uploaded.opaque {
                        pass.set_bind_group(1, &uploaded.materials[*material], &[]);
                        pass.draw(range.clone(), 0..1);
                    }

                    if let Some((index_bytes, batches)) = translucent_batches
                        && let Some((_, index_buffer)) = &self.translucent_indices
                    {
                        pass.set_pipeline(&self.pipelines.blend);
                        pass.set_bind_group(0, &self.scene_bind_group, &[]);
                        pass.set_index_buffer(
                            index_buffer.slice(..index_bytes),
                            wgpu::IndexFormat::Uint32,
                        );
                        for (material, range) in batches {
                            pass.set_bind_group(1, &uploaded.materials[material], &[]);
                            pass.draw_indexed(range, 0, 0..1);
                        }
                    }
                }
                drop(pass);

                encoder.copy_texture_to_buffer(
                    target.color_texture.as_image_copy(),
                    wgpu::TexelCopyBufferInfo {
                        buffer: &target.staging,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(target.bytes_per_row),
                            rows_per_image: Some(edge),
                        },
                    },
                    extent([edge, edge]),
                );

                self.queue.submit([encoder.finish()]);
            })
        };
        submitted?;

        let pixels = {
            let target = self.target.as_ref()?;
            let slice = target.staging.slice(..);
            let (tx, rx) = mpsc::sync_channel(1);
            slice.map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
            if self
                .device
                .poll(wgpu::PollType::wait_indefinitely())
                .is_err()
            {
                None
            } else {
                match rx.recv() {
                    Ok(Ok(())) => {
                        let pixels = slice
                            .get_mapped_range()
                            .ok()
                            .map(|view| strip_row_padding(&view, edge, target.bytes_per_row));
                        target.staging.unmap();
                        pixels
                    }
                    _ => None,
                }
            }
        };
        let Some(pixels) = pixels else {
            // Drop the target so a staging buffer with a pending or failed map is never reused.
            self.target = None;
            return None;
        };

        Image::from_u8(edge, edge, ChannelLayout::Rgba, pixels).ok()
    }

    fn upload_scene(&self, scene: &Scene, limits: &wgpu::Limits) -> Option<UploadedScene> {
        let vertex_bytes = scene.faces.len().checked_mul(3 * MESH_VERTEX_STRIDE)?;
        let point_bytes = scene.standalone.len().checked_mul(POINT_VERTEX_STRIDE)?;
        if vertex_bytes.max(point_bytes) as u64 > limits.max_buffer_size
            || vertex_bytes.checked_add(point_bytes)? > MAX_THUMB_GPU_BYTES
        {
            return None;
        }

        let mut memory = vertex_bytes + point_bytes;
        for texture in scene.textures.iter().flatten() {
            let (size, bytes) = texture.rgba8();
            memory = memory.checked_add(bytes.len())?;
            if memory > MAX_THUMB_GPU_BYTES
                || size.into_iter().max()? > limits.max_texture_dimension_2d
            {
                return None;
            }
        }

        checked(&self.device, || {
            let mut textures = Vec::with_capacity(scene.textures.len());
            for texture in &scene.textures {
                textures.push(texture.as_ref().map(|tex| {
                    let (size, bytes) = tex.rgba8();
                    let srgb = wgpu::TextureFormat::Rgba8UnormSrgb;
                    let image = upload_texture_2d(
                        &self.device,
                        &self.queue,
                        "3D thumb texture",
                        COLOR_FORMAT,
                        size,
                        bytes,
                        4,
                        &[srgb],
                    );
                    [
                        image.create_view(&Default::default()),
                        image.create_view(&wgpu::TextureViewDescriptor {
                            format: Some(srgb),
                            ..Default::default()
                        }),
                    ]
                }));
            }

            let materials = scene
                .materials
                .iter()
                .map(|material| self.build_material_bind_group(material, &textures))
                .collect();

            let mut faces_by_material = vec![Vec::new(); scene.materials.len()];
            for face in &scene.faces {
                if let Some(bucket) = faces_by_material.get_mut(face.material) {
                    bucket.push(face);
                }
            }

            let mut vertices = Vec::with_capacity(vertex_bytes);
            let mut opaque = Vec::new();
            let mut translucent = Vec::new();
            for (material_idx, faces) in faces_by_material.into_iter().enumerate() {
                let start = (vertices.len() / MESH_VERTEX_STRIDE) as u32;
                let blend = scene.materials[material_idx].alpha_mode == mesh::AlphaMode::Blend;
                for face in faces {
                    let positions = face
                        .indices
                        .map(|index| scene.points[index as usize].map(|p| p as f32));
                    if blend {
                        if translucent.len() == MAX_TRANSLUCENT_FACES {
                            return None;
                        }
                        translucent.push(TranslucentFace {
                            material: material_idx,
                            first_vertex: (vertices.len() / MESH_VERTEX_STRIDE) as u32,
                            center: std::array::from_fn(|axis| {
                                (positions[0][axis] + positions[1][axis] + positions[2][axis]) / 3.0
                            }),
                        });
                    }
                    for (corner, position) in positions.into_iter().enumerate() {
                        push_floats(&mut vertices, position);
                        push_floats(&mut vertices, face.normals[corner]);
                        push_floats(&mut vertices, face.uv0[corner]);
                        push_floats(
                            &mut vertices,
                            face.vertex_colors.map_or([1.0; 4], |colors| colors[corner]),
                        );
                        push_floats(&mut vertices, [f32::from(face.has_uv)]);
                    }
                }
                let end = (vertices.len() / MESH_VERTEX_STRIDE) as u32;
                if !blend && start < end {
                    opaque.push((material_idx, start..end));
                }
            }

            let triangles = (!vertices.is_empty()).then(|| {
                create_buffer(
                    &self.device,
                    "3D thumb mesh vertices",
                    &vertices,
                    wgpu::BufferUsages::VERTEX,
                )
            });

            let mut point_vertices = Vec::with_capacity(point_bytes);
            for &point_idx in &scene.standalone {
                push_floats(
                    &mut point_vertices,
                    scene.points[point_idx].map(|v| v as f32),
                );
                push_floats(
                    &mut point_vertices,
                    [32.0 / 255.0, 87.0 / 255.0, 143.0 / 255.0, 1.0],
                );
            }
            let points = (!point_vertices.is_empty()).then(|| {
                create_buffer(
                    &self.device,
                    "3D thumb point vertices",
                    &point_vertices,
                    wgpu::BufferUsages::VERTEX,
                )
            });

            Some(UploadedScene {
                triangles,
                points,
                point_count: scene.standalone.len() as u32,
                materials,
                opaque,
                translucent,
            })
        })?
    }

    fn build_material_bind_group(
        &self,
        material: &PbrMaterial,
        textures: &[Option<[wgpu::TextureView; 2]>],
    ) -> wgpu::BindGroup {
        let slots = [
            (material.base_color_texture, true),
            (material.metallic_roughness_texture, false),
            (material.emissive_texture, true),
        ];
        let [er, eg, eb] = material.emissive;
        let cutoff = match material.alpha_mode {
            mesh::AlphaMode::Mask(value) => value,
            _ => -1.0,
        };
        let blend = material.alpha_mode == mesh::AlphaMode::Blend;

        let mut uniform = Vec::with_capacity(MATERIAL_UNIFORM_SIZE);
        push_floats(&mut uniform, material.base_color);
        push_floats(&mut uniform, [er, eg, eb, 0.0]);
        push_floats(
            &mut uniform,
            [
                material.metallic,
                material.roughness,
                f32::from(material.unlit),
                cutoff,
            ],
        );
        push_floats(&mut uniform, [f32::from(blend), 0.0, 0.0, 0.0]);

        let mut bound = Vec::with_capacity(MATERIAL_MAPS);
        for (slot, srgb) in slots {
            let views = slot.and_then(|s| textures.get(s.image)?.as_ref());
            let present = views.is_some();
            let view = views.map_or(&self.pipelines.white_view, |pair| &pair[usize::from(srgb)]);
            let slot = slot.unwrap_or_default();
            let transform = slot.transform.unwrap_or_default();
            let (sin, cos) = transform.rotation.sin_cos();
            let [sx, sy] = transform.scale;
            let [ox, oy] = transform.offset;
            push_floats(&mut uniform, [cos * sx, sin * sy, ox, f32::from(present)]);
            push_floats(&mut uniform, [-sin * sx, cos * sy, oy, 0.0]);
            bound.push((view, self.pipelines.samplers.get(slot.wrap)));
        }

        let uniform_buf = create_buffer(
            &self.device,
            "3D thumb material uniform",
            &uniform,
            wgpu::BufferUsages::UNIFORM,
        );
        let mut entries = Vec::with_capacity(1 + MATERIAL_MAPS * 2);
        entries.push(wgpu::BindGroupEntry {
            binding: 0,
            resource: uniform_buf.as_entire_binding(),
        });
        for (index, (view, sampler)) in bound.iter().enumerate() {
            let binding = index as u32 * 2 + 1;
            entries.push(wgpu::BindGroupEntry {
                binding,
                resource: wgpu::BindingResource::TextureView(view),
            });
            entries.push(wgpu::BindGroupEntry {
                binding: binding + 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            });
        }

        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("3D thumb material bind group"),
            layout: &self.pipelines.material_layout,
            entries: &entries,
        })
    }
}

impl OffscreenTarget {
    fn new(device: &wgpu::Device, edge: u32) -> Option<Self> {
        let bytes_per_row = aligned_bytes_per_row(edge)?;
        let staging_size = u64::from(bytes_per_row).checked_mul(u64::from(edge))?;
        if staging_size > device.limits().max_buffer_size {
            return None;
        }

        let color_texture = create_texture_2d(
            device,
            "3D thumb color",
            [edge, edge],
            COLOR_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            &[],
        );
        let color_view = color_texture.create_view(&Default::default());

        let depth_view = create_texture_2d(
            device,
            "3D thumb depth",
            [edge, edge],
            DEPTH_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
            &[],
        )
        .create_view(&Default::default());

        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("3D thumb staging"),
            size: staging_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        Some(Self {
            edge,
            bytes_per_row,
            color_texture,
            color_view,
            depth_view,
            staging,
        })
    }
}

/// Computes the 256-byte-aligned row pitch (`bytes_per_row`) required by `wgpu` for an RGBA8
/// texture of the given pixel `width`.
pub(crate) fn aligned_bytes_per_row(width: u32) -> Option<u32> {
    let unpadded = width.checked_mul(4)?;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let rem = unpadded % align;
    if rem == 0 {
        Some(unpadded)
    } else {
        unpadded.checked_add(align - rem)
    }
}

fn strip_row_padding(padded: &[u8], edge: u32, bytes_per_row: u32) -> Vec<u8> {
    let unpadded_row = edge as usize * 4;
    let padded_row = bytes_per_row as usize;
    let mut pixels = Vec::with_capacity(unpadded_row * edge as usize);
    if padded_row == unpadded_row {
        let total = unpadded_row * edge as usize;
        pixels.extend_from_slice(&padded[..total.min(padded.len())]);
        return pixels;
    }
    for row in 0..edge as usize {
        let start = row * padded_row;
        let end = start + unpadded_row;
        if let Some(slice) = padded.get(start..end) {
            pixels.extend_from_slice(slice);
        }
    }
    pixels
}

/// Computes the bounding-box center and inverse max-extent scale for `points`.
///
/// For scenes already normalized by [`Scene::open`], this evaluates to `([0, 0, 0], 1.0)` so
/// framing matches [`crate::desktop_scene_render`] 1:1. For arbitrary unnormalized scenes it
/// centers and scales the geometry into the same unit bounding volume.
fn compute_scene_bounds(points: &[[f64; 3]]) -> ([f32; 3], f32) {
    let mut min = [f64::INFINITY; 3];
    let mut max = [f64::NEG_INFINITY; 3];
    let mut any = false;
    for &point in points {
        if !point.into_iter().all(f64::is_finite) {
            continue;
        }
        any = true;
        for axis in 0..3 {
            min[axis] = min[axis].min(point[axis]);
            max[axis] = max[axis].max(point[axis]);
        }
    }
    if !any {
        return ([0.0; 3], 1.0);
    }
    let center = std::array::from_fn(|axis| ((min[axis] + max[axis]) * 0.5) as f32);
    let span = (0..3).map(|axis| max[axis] - min[axis]).fold(0.0, f64::max);
    let inv_span = if span.is_finite() && span > 1e-12 {
        (1.0 / span) as f32
    } else {
        1.0
    };
    (center, inv_span)
}

fn pack_scene_uniform(
    view: Orbit,
    camera: &Camera,
    edge: u32,
    bounds_center: [f32; 3],
    inv_span: f32,
) -> Vec<u8> {
    let side = f64::from(edge);
    let perspective = view.projection == Projection::Perspective;
    let mut uniform = Vec::with_capacity(SCENE_UNIFORM_SIZE);
    push_floats(&mut uniform, vec4(camera.right, 2.0 * camera.scale / side));
    push_floats(&mut uniform, vec4(camera.up, 2.0 * camera.scale / side));
    push_floats(&mut uniform, vec4(camera.forward, EYE_DISTANCE));
    push_floats(
        &mut uniform,
        [
            bounds_center[0],
            bounds_center[1],
            bounds_center[2],
            inv_span,
        ],
    );
    push_floats(
        &mut uniform,
        vec4(
            direction(view.light_azimuth, view.light_elevation),
            view.light_strength,
        ),
    );
    push_floats(
        &mut uniform,
        [
            (camera.center[0] * 2.0 / side - 1.0) as f32,
            (1.0 - camera.center[1] * 2.0 / side) as f32,
            f32::from(perspective),
            0.0,
        ],
    );
    uniform
}

struct WrapSamplers([wgpu::Sampler; 9]);

impl WrapSamplers {
    fn new(device: &wgpu::Device) -> Self {
        const MODES: [wgpu::AddressMode; 3] = [
            wgpu::AddressMode::ClampToEdge,
            wgpu::AddressMode::Repeat,
            wgpu::AddressMode::MirrorRepeat,
        ];
        Self(std::array::from_fn(|i| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                address_mode_u: MODES[i / 3],
                address_mode_v: MODES[i % 3],
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            })
        }))
    }

    fn get(&self, wrap: [mesh::Wrap; 2]) -> &wgpu::Sampler {
        let idx = |mode| match mode {
            mesh::Wrap::Clamp => 0,
            mesh::Wrap::Repeat => 1,
            mesh::Wrap::Mirror => 2,
        };
        &self.0[idx(wrap[0]) * 3 + idx(wrap[1])]
    }
}

#[derive(Clone, Copy)]
struct TranslucentFace {
    material: usize,
    first_vertex: u32,
    center: [f32; 3],
}

fn sort_translucent(
    faces: &[TranslucentFace],
    forward: [f64; 3],
) -> (Vec<u8>, Vec<(usize, Range<u32>)>) {
    let mut sorted = faces
        .iter()
        .map(|face| {
            let depth: f64 = face
                .center
                .into_iter()
                .zip(forward)
                .map(|(coord, axis)| f64::from(coord) * axis)
                .sum();
            (depth, face)
        })
        .collect::<Vec<_>>();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut indices = Vec::with_capacity(faces.len() * 12);
    let mut batches: Vec<(usize, Range<u32>)> = Vec::new();
    for (_, face) in sorted {
        let start = (indices.len() / 4) as u32;
        indices.extend((face.first_vertex..face.first_vertex + 3).flat_map(u32::to_le_bytes));
        if let Some((material, range)) = batches.last_mut()
            && *material == face.material
        {
            range.end += 3;
        } else {
            batches.push((face.material, start..start + 3));
        }
    }
    (indices, batches)
}

fn extent([width, height]: [u32; 2]) -> wgpu::Extent3d {
    wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    }
}

fn checked<T>(device: &wgpu::Device, operation: impl FnOnce() -> T) -> Option<T> {
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let value = operation();
    let errors = [validation, internal, oom].map(|scope| futures_executor::block_on(scope.pop()));
    if errors.into_iter().any(|error| error.is_some()) {
        return None;
    }
    Some(value)
}

fn create_buffer(
    device: &wgpu::Device,
    label: &str,
    contents: &[u8],
    usage: wgpu::BufferUsages,
) -> wgpu::Buffer {
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents,
        usage,
    })
}

fn create_texture_2d(
    device: &wgpu::Device,
    label: &str,
    size: [u32; 2],
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
    view_formats: &[wgpu::TextureFormat],
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: extent(size),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats,
    })
}

#[allow(clippy::too_many_arguments)]
fn upload_texture_2d(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    format: wgpu::TextureFormat,
    size: [u32; 2],
    bytes: &[u8],
    bytes_per_pixel: u32,
    view_formats: &[wgpu::TextureFormat],
) -> wgpu::Texture {
    let texture = create_texture_2d(
        device,
        label,
        size,
        format,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats,
    );
    queue.write_texture(
        texture.as_image_copy(),
        bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size[0] * bytes_per_pixel),
            rows_per_image: Some(size[1]),
        },
        extent(size),
    );
    texture
}

fn push_floats(out: &mut Vec<u8>, values: impl IntoIterator<Item = f32>) {
    out.extend(values.into_iter().flat_map(f32::to_le_bytes));
}

fn vec4(values: [f64; 3], w: f64) -> [f32; 4] {
    [values[0], values[1], values[2], w].map(|value| value as f32)
}

#[cfg(test)]
mod tests {
    use wgpu::naga::{
        self, TypeInner,
        valid::{Capabilities, ValidationFlags, Validator},
    };

    use super::*;

    #[test]
    fn thumb_shader_validates_with_naga_and_matches_uniform_layouts() {
        let module = naga::front::wgsl::parse_str(THUMB_WGSL).expect("parse THUMB_WGSL");
        Validator::new(ValidationFlags::all(), Capabilities::empty())
            .validate(&module)
            .expect("validate THUMB_WGSL without optional device features");

        let uniform_span = |group| {
            let uniform = module
                .global_variables
                .iter()
                .map(|(_, variable)| variable)
                .find(|variable| {
                    variable
                        .binding
                        .as_ref()
                        .is_some_and(|binding| binding.group == group && binding.binding == 0)
                })
                .expect("find uniform binding");
            let TypeInner::Struct { span, .. } = module.types[uniform.ty].inner else {
                panic!("uniform binding must have a struct layout");
            };
            span as usize
        };

        let orbit = Orbit::default();
        let edge = 256;
        let packed = pack_scene_uniform(
            orbit,
            &Camera::new(orbit, [edge, edge]),
            edge,
            [0.0; 3],
            1.0,
        );
        assert_eq!(packed.len(), SCENE_UNIFORM_SIZE);
        assert_eq!(uniform_span(0), SCENE_UNIFORM_SIZE);
        assert_eq!(uniform_span(1), MATERIAL_UNIFORM_SIZE);

        let limits = wgpu::Limits::downlevel_defaults();
        let textures = module.global_variables.iter().filter(|(_, variable)| {
            matches!(module.types[variable.ty].inner, TypeInner::Image { .. })
        });
        let samplers = module.global_variables.iter().filter(|(_, variable)| {
            matches!(module.types[variable.ty].inner, TypeInner::Sampler { .. })
        });
        assert!(textures.count() <= limits.max_sampled_textures_per_shader_stage as usize);
        assert!(samplers.count() <= limits.max_samplers_per_shader_stage as usize);
    }

    #[test]
    fn row_pitch_alignment_respects_256_byte_wgpu_boundary() {
        assert_eq!(aligned_bytes_per_row(0), Some(0));
        assert_eq!(aligned_bytes_per_row(1), Some(256));
        assert_eq!(aligned_bytes_per_row(63), Some(256));
        assert_eq!(aligned_bytes_per_row(64), Some(256));
        assert_eq!(aligned_bytes_per_row(65), Some(512));
        assert_eq!(aligned_bytes_per_row(128), Some(512));
        assert_eq!(aligned_bytes_per_row(256), Some(1024));
        assert_eq!(aligned_bytes_per_row(300), Some(1280));
        assert_eq!(aligned_bytes_per_row(u32::MAX), None);

        // Verify strip_row_padding removes trailing bytes from each 256-byte row.
        let edge = 3;
        let pitch = aligned_bytes_per_row(edge).unwrap();
        assert_eq!(pitch, 256);
        let mut padded = vec![0xAAu8; pitch as usize * edge as usize];
        for row in 0..edge as usize {
            for col in 0..edge as usize {
                let off = row * pitch as usize + col * 4;
                padded[off..off + 4].copy_from_slice(&[row as u8, col as u8, 42, 255]);
            }
        }
        let stripped = strip_row_padding(&padded, edge, pitch);
        assert_eq!(stripped.len(), (edge * edge * 4) as usize);
        for row in 0..edge as usize {
            for col in 0..edge as usize {
                let off = (row * edge as usize + col) * 4;
                assert_eq!(&stripped[off..off + 4], &[row as u8, col as u8, 42, 255]);
            }
        }
    }

    #[test]
    fn scene_bounds_preserves_normalized_scenes_and_frames_arbitrary_meshes() {
        let (center, inv_span) = compute_scene_bounds(&[[-0.5, -0.5, -0.5], [0.5, 0.5, 0.5]]);
        assert_eq!(center, [0.0, 0.0, 0.0]);
        assert!((inv_span - 1.0).abs() < 1e-6);

        let (center, inv_span) = compute_scene_bounds(&[[10.0, 20.0, 30.0], [14.0, 22.0, 30.0]]);
        assert_eq!(center, [12.0, 21.0, 30.0]);
        assert!((inv_span - 0.25).abs() < 1e-6);

        let (center, inv_span) = compute_scene_bounds(&[]);
        assert_eq!(center, [0.0, 0.0, 0.0]);
        assert_eq!(inv_span, 1.0);
    }

    #[test]
    fn renderer_is_send_for_background_worker_threads() {
        fn assert_send<T: Send>() {}
        assert_send::<SceneGpuThumbRenderer>();
    }
}
