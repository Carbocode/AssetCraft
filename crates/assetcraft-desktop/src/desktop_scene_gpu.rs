use std::{
    ops::Range,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use craft::{egui, host::queue::Cancel, image_codecs::f16, mesh};
use eframe::egui_wgpu::{RenderState, wgpu};
use wgpu::util::DeviceExt;

use crate::{
    desktop_models::PbrMaterial,
    desktop_scene_render::{
        Camera, EYE_DISTANCE, Environment, Orbit, Projection, SPEC_SAMPLES_H, SPEC_SAMPLES_W,
        Scene, Shading, Studio, direction,
    },
};

const COLOR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const MATERIAL_MAPS: u32 = 8;
const SCENE_UNIFORM_SIZE: usize = 13 * 16;
const MATERIAL_UNIFORM_SIZE: usize = (4 + 2 * MATERIAL_MAPS as usize) * 16;
const MESH_STRIDE: usize = 17 * 4;
const LINE_STRIDE: usize = 7 * 4;
const GRID_VERTICES: u32 = 44;
const MODEL_GPU_BYTES: usize = 256 << 20;
// Depth sorting and draw submission run with egui. Keep them bounded even when
// the faces of a highly translucent mesh alternate between materials.
const MAX_TRANSLUCENT_FACES: usize = 16_384;
const VIEWPORT_EDGE: u32 = 4096;
const MESH_ATTRIBUTES: [wgpu::VertexAttribute; 6] = wgpu::vertex_attr_array![
    0 => Float32x3, 1 => Float32x3, 2 => Float32x2, 3 => Float32x4, 4 => Float32x4, 5 => Float32
];
const LINE_ATTRIBUTES: [wgpu::VertexAttribute; 2] =
    wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x4];

pub(super) struct Graphics {
    state: RenderState,
    lost: Arc<AtomicBool>,
    pipelines: OnceLock<Option<Pipelines>>,
}

impl Graphics {
    pub(super) fn new(state: &RenderState, ctx: &egui::Context) -> Option<Arc<Self>> {
        let adapter = state.adapter.get_info();
        if matches!(adapter.device_type, wgpu::DeviceType::Cpu)
            || adapter.backend == wgpu::Backend::Noop
        {
            return None;
        }
        let lost = Arc::new(AtomicBool::new(false));
        let flag = lost.clone();
        let ctx = ctx.clone();
        state.device.set_device_lost_callback(move |_, _| {
            flag.store(true, Ordering::Relaxed);
            ctx.request_repaint();
        });
        Some(Arc::new(Self {
            state: state.clone(),
            lost,
            pipelines: OnceLock::new(),
        }))
    }

    fn available(&self) -> bool {
        !self.lost.load(Ordering::Relaxed)
    }

    fn pipelines(&self) -> Option<&Pipelines> {
        self.pipelines
            .get_or_init(|| checked(&self.state.device, || Pipelines::new(self)))
            .as_ref()
    }

    fn image(
        &self,
        format: wgpu::TextureFormat,
        size: [u32; 2],
        bytes: &[u8],
        stride: u32,
        view_formats: &[wgpu::TextureFormat],
    ) -> wgpu::Texture {
        let texture = self.state.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("3D image"),
            size: extent(size),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats,
        });
        self.state.queue.write_texture(
            texture.as_image_copy(),
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(size[0] * stride),
                rows_per_image: Some(size[1]),
            },
            extent(size),
        );
        texture
    }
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
    // Native wgpu resolves these scopes when popped, without waiting for draw completion.
    let errors = [validation, internal, oom].map(|scope| futures_executor::block_on(scope.pop()));
    if errors.into_iter().any(|error| error.is_some()) {
        return None;
    }
    Some(value)
}

fn buffer(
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

fn floats(out: &mut Vec<u8>, values: impl IntoIterator<Item = f32>) {
    out.extend(values.into_iter().flat_map(f32::to_le_bytes));
}

fn vec4(values: [f64; 3], w: f64) -> [f32; 4] {
    [values[0], values[1], values[2], w].map(|value| value as f32)
}

fn sampler(graphics: &Graphics, wrap: [mesh::Wrap; 2]) -> wgpu::Sampler {
    let [address_mode_u, address_mode_v] = wrap.map(|wrap| match wrap {
        mesh::Wrap::Clamp => wgpu::AddressMode::ClampToEdge,
        mesh::Wrap::Repeat => wgpu::AddressMode::Repeat,
        mesh::Wrap::Mirror => wgpu::AddressMode::MirrorRepeat,
    });
    graphics
        .state
        .device
        .create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u,
            address_mode_v,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        })
}

fn layout_entry(binding: u32, ty: wgpu::BindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: if binding == 0 {
            wgpu::ShaderStages::VERTEX_FRAGMENT
        } else {
            wgpu::ShaderStages::FRAGMENT
        },
        ty,
        count: None,
    }
}

fn uniform_binding() -> wgpu::BindingType {
    wgpu::BindingType::Buffer {
        ty: wgpu::BufferBindingType::Uniform,
        has_dynamic_offset: false,
        min_binding_size: None,
    }
}

fn image_binding() -> wgpu::BindingType {
    wgpu::BindingType::Texture {
        sample_type: wgpu::TextureSampleType::Float { filterable: true },
        view_dimension: wgpu::TextureViewDimension::D2,
        multisampled: false,
    }
}

fn sampler_binding() -> wgpu::BindingType {
    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)
}

struct Pipelines {
    scene_layout: wgpu::BindGroupLayout,
    material_layout: wgpu::BindGroupLayout,
    background: wgpu::RenderPipeline,
    opaque: wgpu::RenderPipeline,
    blend: wgpu::RenderPipeline,
    lines: wgpu::RenderPipeline,
    points: wgpu::RenderPipeline,
    white: wgpu::TextureView,
    black: wgpu::TextureView,
    environment_sampler: wgpu::Sampler,
}

impl Pipelines {
    fn new(graphics: &Graphics) -> Self {
        let device = &graphics.state.device;
        let scene_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("3D scene bindings"),
            entries: &[
                layout_entry(0, uniform_binding()),
                layout_entry(1, sampler_binding()),
                layout_entry(2, image_binding()),
                layout_entry(3, image_binding()),
            ],
        });
        let mut maps = vec![layout_entry(0, uniform_binding())];
        for index in 0..MATERIAL_MAPS {
            maps.push(layout_entry(index * 2 + 1, image_binding()));
            maps.push(layout_entry(index * 2 + 2, sampler_binding()));
        }
        let material_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("3D material bindings"),
            entries: &maps,
        });
        let geometry_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("3D mesh pipeline layout"),
            bind_group_layouts: &[Some(&scene_layout), Some(&material_layout)],
            immediate_size: 0,
        });
        let world_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("3D world pipeline layout"),
            bind_group_layouts: &[Some(&scene_layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("AssetCraft 3D viewport"),
            source: wgpu::ShaderSource::Wgsl(include_str!("desktop_scene_gpu.wgsl").into()),
        });
        let pipeline = |label,
                        layout,
                        (vertex, fragment),
                        buffers,
                        topology,
                        depth_write,
                        depth_compare,
                        blend| {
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
                    format: DEPTH,
                    depth_write_enabled: Some(depth_write),
                    depth_compare: Some(depth_compare),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fragment),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: COLOR,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let mesh = [Some(wgpu::VertexBufferLayout {
            array_stride: MESH_STRIDE as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &MESH_ATTRIBUTES,
        })];
        let lines = [Some(wgpu::VertexBufferLayout {
            array_stride: LINE_STRIDE as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &LINE_ATTRIBUTES,
        })];
        let triangles = wgpu::PrimitiveTopology::TriangleList;
        let less = wgpu::CompareFunction::Less;
        let line_pipeline = |label, topology| {
            pipeline(
                label,
                &world_layout,
                ("vs_lines", "fs_lines"),
                &lines,
                topology,
                true,
                less,
                None,
            )
        };
        Self {
            background: pipeline(
                "3D HDR background",
                &world_layout,
                ("vs_environment", "fs_environment"),
                &[],
                triangles,
                false,
                wgpu::CompareFunction::Always,
                None,
            ),
            opaque: pipeline(
                "3D opaque surfaces",
                &geometry_layout,
                ("vs_mesh", "fs_mesh"),
                &mesh,
                triangles,
                true,
                less,
                None,
            ),
            blend: pipeline(
                "3D translucent surfaces",
                &geometry_layout,
                ("vs_mesh", "fs_mesh"),
                &mesh,
                triangles,
                false,
                less,
                Some(wgpu::BlendState::ALPHA_BLENDING),
            ),
            lines: line_pipeline("3D floor", wgpu::PrimitiveTopology::LineList),
            points: line_pipeline("3D points", wgpu::PrimitiveTopology::PointList),
            scene_layout,
            material_layout,
            white: graphics
                .image(COLOR, [1, 1], &[255; 4], 4, &[])
                .create_view(&Default::default()),
            black: graphics
                .image(COLOR, [1, 1], &[0; 4], 4, &[])
                .create_view(&Default::default()),
            environment_sampler: sampler(graphics, [mesh::Wrap::Repeat, mesh::Wrap::Clamp]),
        }
    }
}

pub(super) struct GpuEnvironment {
    sharp: wgpu::TextureView,
    rough: wgpu::TextureView,
    diffuse: [[f32; 3]; 6],
}

impl GpuEnvironment {
    pub(super) fn prepare(
        graphics: &Graphics,
        environment: &Environment,
        cancel: &Cancel,
    ) -> Option<Self> {
        if !graphics.available()
            || environment.width > graphics.state.device.limits().max_texture_dimension_2d as usize
        {
            return None;
        }
        checked(&graphics.state.device, || {
            let upload = |width: usize, height: usize, pixels: &[[f32; 3]]| {
                let mut bytes = Vec::with_capacity(width * height * 8);
                for row in pixels.chunks_exact(width) {
                    if cancel.is_cancelled() {
                        return None;
                    }
                    bytes.extend(row.iter().flat_map(|&[r, g, b]| {
                        [r, g, b, 1.0]
                            .into_iter()
                            .flat_map(|channel| f16::from_f32(channel).to_le_bytes())
                    }));
                }
                Some(
                    graphics
                        .image(
                            wgpu::TextureFormat::Rgba16Float,
                            [width as u32, height as u32],
                            &bytes,
                            8,
                            &[],
                        )
                        .create_view(&Default::default()),
                )
            };
            Some(Self {
                sharp: upload(environment.width, environment.height, &environment.pixels)?,
                rough: upload(SPEC_SAMPLES_W, SPEC_SAMPLES_H, &environment.specular_rough)?,
                diffuse: environment.diffuse,
            })
        })?
    }
}

#[derive(Clone, Copy)]
struct TranslucentFace {
    material: usize,
    first_vertex: u32,
    center: [f32; 3],
}

pub(super) struct GpuScene {
    triangles: Option<wgpu::Buffer>,
    points: Option<wgpu::Buffer>,
    point_count: u32,
    materials: Vec<wgpu::BindGroup>,
    opaque: Vec<(usize, Range<u32>)>,
    translucent: Vec<TranslucentFace>,
    floor: f32,
}

impl GpuScene {
    pub(super) fn prepare(graphics: &Graphics, scene: &Scene, cancel: &Cancel) -> Option<Self> {
        if !graphics.available() || cancel.is_cancelled() {
            return None;
        }
        let vertex_bytes = scene.faces.len().checked_mul(3 * MESH_STRIDE)?;
        let point_bytes = scene.standalone.len().checked_mul(LINE_STRIDE)?;
        let limits = graphics.state.device.limits();
        if vertex_bytes.max(point_bytes) as u64 > limits.max_buffer_size
            || vertex_bytes.checked_add(point_bytes)? > MODEL_GPU_BYTES
        {
            return None;
        }
        let mut memory = vertex_bytes + point_bytes;
        for texture in scene.textures.iter().flatten() {
            let (size, bytes) = texture.rgba8();
            memory = memory.checked_add(bytes.len())?;
            if memory > MODEL_GPU_BYTES || size.into_iter().max()? > limits.max_texture_dimension_2d
            {
                return None;
            }
        }
        let pipelines = graphics.pipelines()?;
        checked(&graphics.state.device, || {
            Self::upload(
                graphics,
                pipelines,
                scene,
                vertex_bytes,
                point_bytes,
                cancel,
            )
        })?
    }

    fn upload(
        graphics: &Graphics,
        pipelines: &Pipelines,
        scene: &Scene,
        vertex_bytes: usize,
        point_bytes: usize,
        cancel: &Cancel,
    ) -> Option<Self> {
        let device = &graphics.state.device;
        let mut textures = Vec::with_capacity(scene.textures.len());
        for texture in &scene.textures {
            if cancel.is_cancelled() {
                return None;
            }
            textures.push(texture.as_ref().map(|texture| {
                let (size, bytes) = texture.rgba8();
                let srgb = wgpu::TextureFormat::Rgba8UnormSrgb;
                let image = graphics.image(COLOR, size, bytes, 4, &[srgb]);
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
            .map(|material| material_binding(graphics, pipelines, material, &textures))
            .collect();

        let mut faces_by_material = vec![Vec::new(); scene.materials.len()];
        for (index, face) in scene.faces.iter().enumerate() {
            if index.is_multiple_of(4096) && cancel.is_cancelled() {
                return None;
            }
            faces_by_material[face.material].push(face);
        }
        let mut vertices = Vec::with_capacity(vertex_bytes);
        let mut opaque = Vec::new();
        let mut translucent = Vec::new();
        for (material, faces) in faces_by_material.into_iter().enumerate() {
            let start = (vertices.len() / MESH_STRIDE) as u32;
            let blend = scene.materials[material].alpha_mode == mesh::AlphaMode::Blend;
            for (index, face) in faces.into_iter().enumerate() {
                if index.is_multiple_of(4096) && cancel.is_cancelled() {
                    return None;
                }
                let positions = face
                    .indices
                    .map(|index| scene.points[index as usize].map(|p| p as f32));
                if blend {
                    if translucent.len() == MAX_TRANSLUCENT_FACES {
                        return None;
                    }
                    translucent.push(TranslucentFace {
                        material,
                        first_vertex: (vertices.len() / MESH_STRIDE) as u32,
                        center: std::array::from_fn(|axis| {
                            (positions[0][axis] + positions[1][axis] + positions[2][axis]) / 3.0
                        }),
                    });
                }
                for (corner, position) in positions.into_iter().enumerate() {
                    floats(&mut vertices, position);
                    floats(&mut vertices, face.normals[corner]);
                    floats(&mut vertices, face.uv0[corner]);
                    floats(&mut vertices, face.tangent);
                    floats(
                        &mut vertices,
                        face.vertex_colors.map_or([1.0; 4], |colors| colors[corner]),
                    );
                    floats(&mut vertices, [f32::from(face.has_uv)]);
                }
            }
            let end = (vertices.len() / MESH_STRIDE) as u32;
            if !blend && start < end {
                opaque.push((material, start..end));
            }
        }
        let triangles = (!vertices.is_empty()).then(|| {
            buffer(
                device,
                "3D mesh vertices",
                &vertices,
                wgpu::BufferUsages::VERTEX,
            )
        });
        let mut point_vertices = Vec::with_capacity(point_bytes);
        for (index, &point) in scene.standalone.iter().enumerate() {
            if index.is_multiple_of(4096) && cancel.is_cancelled() {
                return None;
            }
            floats(
                &mut point_vertices,
                scene.points[point].map(|value| value as f32),
            );
            floats(
                &mut point_vertices,
                [32.0 / 255.0, 87.0 / 255.0, 143.0 / 255.0, 1.0],
            );
        }
        let points = (!point_vertices.is_empty()).then(|| {
            buffer(
                device,
                "3D model points",
                &point_vertices,
                wgpu::BufferUsages::VERTEX,
            )
        });
        Some(Self {
            triangles,
            points,
            point_count: scene.standalone.len() as u32,
            materials,
            opaque,
            translucent,
            floor: scene.floor as f32 - 0.003,
        })
    }
}

fn material_binding(
    graphics: &Graphics,
    pipelines: &Pipelines,
    material: &PbrMaterial,
    textures: &[Option<[wgpu::TextureView; 2]>],
) -> wgpu::BindGroup {
    let slots = [
        material.base_color_texture,
        material.metallic_roughness_texture,
        material.roughness_texture,
        material.metallic_texture,
        material.specular_texture,
        material.normal_texture,
        material.occlusion_texture,
        material.emissive_texture,
    ];
    let [r, g, b] = material.emissive;
    let cutoff = match material.alpha_mode {
        mesh::AlphaMode::Mask(value) => value,
        _ => -1.0,
    };
    let blend = material.alpha_mode == mesh::AlphaMode::Blend;
    let mut uniform = Vec::with_capacity(MATERIAL_UNIFORM_SIZE);
    floats(&mut uniform, material.base_color);
    floats(&mut uniform, [r, g, b, 0.0]);
    floats(
        &mut uniform,
        [
            material.metallic,
            material.roughness,
            material.normal_scale,
            material.occlusion_strength,
        ],
    );
    floats(
        &mut uniform,
        [f32::from(material.unlit), cutoff, f32::from(blend), 0.0],
    );

    let mut images = Vec::with_capacity(slots.len());
    for (index, slot) in slots.into_iter().enumerate() {
        let view = slot.and_then(|slot| textures.get(slot.image)?.as_ref());
        let present = view.is_some();
        let srgb = index == 0 || index == 7;
        let view = view.map_or(&pipelines.white, |views| &views[usize::from(srgb)]);
        let slot = slot.unwrap_or_default();
        let transform = slot.transform.unwrap_or_default();
        let (sin, cos) = transform.rotation.sin_cos();
        let [sx, sy] = transform.scale;
        let [x, y] = transform.offset;
        floats(&mut uniform, [cos * sx, sin * sy, x, f32::from(present)]);
        floats(&mut uniform, [-sin * sx, cos * sy, y, 0.0]);
        images.push((view, sampler(graphics, slot.wrap)));
    }

    let device = &graphics.state.device;
    let uniform = buffer(device, "3D material", &uniform, wgpu::BufferUsages::UNIFORM);
    let mut entries = vec![wgpu::BindGroupEntry {
        binding: 0,
        resource: uniform.as_entire_binding(),
    }];
    for (index, (view, sampler)) in images.iter().enumerate() {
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
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("3D material"),
        layout: &pipelines.material_layout,
        entries: &entries,
    })
}

pub(super) struct Viewport {
    pub(super) graphics: Arc<Graphics>,
    output: Option<Output>,
}

struct Output {
    size: [u32; 2],
    color: wgpu::TextureView,
    depth: wgpu::TextureView,
    texture_id: Option<egui::TextureId>,
    uniform: wgpu::Buffer,
    grid: wgpu::Buffer,
}

impl Viewport {
    pub(super) fn new(graphics: Arc<Graphics>) -> Self {
        Self {
            graphics,
            output: None,
        }
    }

    pub(super) fn clear(&mut self) {
        if let Some(output) = self.output.take()
            && let Some(id) = output.texture_id
        {
            self.graphics.state.renderer.write().free_texture(&id);
        }
    }

    pub(super) fn render(
        &mut self,
        scene: &GpuScene,
        environment: Option<&GpuEnvironment>,
        view: Orbit,
        pixels: egui::Vec2,
        dirty: bool,
    ) -> Option<egui::TextureId> {
        if !self.graphics.available() {
            self.clear();
            return None;
        }
        let edge = self
            .graphics
            .state
            .device
            .limits()
            .max_texture_dimension_2d
            .min(VIEWPORT_EDGE);
        let scale = (edge as f32 / pixels.x.max(pixels.y)).min(1.0);
        let size = [
            (pixels.x * scale).round() as u32,
            (pixels.y * scale).round() as u32,
        ]
        .map(|side| side.max(1));
        let state = &self.graphics.state;
        let pipelines = self.graphics.pipelines()?;
        let resize = self
            .output
            .as_ref()
            .is_none_or(|output| output.size != size);
        if !resize && !dirty {
            return self.output.as_ref()?.texture_id;
        }

        let new_output = checked(&state.device, || {
            let new_output = resize.then(|| Output::new(&state.device, size));
            if let Some(output) = new_output.as_ref().or(self.output.as_ref()) {
                output.draw(state, pipelines, scene, environment, view);
            }
            new_output
        })?;
        if let Some(mut output) = new_output {
            let mut renderer = state.renderer.write();
            output.texture_id = Some(renderer.register_native_texture(
                &state.device,
                &output.color,
                wgpu::FilterMode::Linear,
            ));
            if let Some(previous) = self.output.replace(output)
                && let Some(id) = previous.texture_id
            {
                renderer.free_texture(&id);
            }
        }
        self.output.as_ref()?.texture_id
    }
}

impl Drop for Viewport {
    fn drop(&mut self) {
        self.clear();
    }
}

impl Output {
    fn new(device: &wgpu::Device, size: [u32; 2]) -> Self {
        let target = |label, format, usage| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: extent(size),
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | usage,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        Self {
            size,
            color: target(
                "3D viewport color",
                COLOR,
                wgpu::TextureUsages::TEXTURE_BINDING,
            ),
            depth: target("3D viewport depth", DEPTH, wgpu::TextureUsages::empty()),
            texture_id: None,
            uniform: buffer(
                device,
                "3D camera and lighting",
                &[0; SCENE_UNIFORM_SIZE],
                wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            ),
            grid: buffer(
                device,
                "3D floor vertices",
                &[0; GRID_VERTICES as usize * LINE_STRIDE],
                wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            ),
        }
    }

    fn draw(
        &self,
        state: &RenderState,
        pipelines: &Pipelines,
        scene: &GpuScene,
        environment: Option<&GpuEnvironment>,
        view: Orbit,
    ) {
        let camera = Camera::new(view, self.size);
        let uniform = camera_uniform(view, &camera, self.size, environment);
        state.queue.write_buffer(&self.uniform, 0, &uniform);
        if view.grid {
            let studio = if environment.is_some() && view.show_environment {
                Studio::default()
            } else {
                view.studio
            };
            state
                .queue
                .write_buffer(&self.grid, 0, &floor_vertices(scene.floor, studio));
        }
        let (sharp, rough) = environment.map_or((&pipelines.black, &pipelines.black), |env| {
            (&env.sharp, &env.rough)
        });
        let camera_binding = state.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("3D camera and environment"),
            layout: &pipelines.scene_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&pipelines.environment_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(sharp),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(rough),
                },
            ],
        });
        let mut encoder = state
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("3D viewport commands"),
            });
        let [r, g, b] = view.studio.background.map(|byte| f64::from(byte) / 255.0);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("AssetCraft 3D viewport"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.color,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a: 1.0 }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        if environment.is_some() && view.show_environment {
            pass.set_pipeline(&pipelines.background);
            pass.set_bind_group(0, &camera_binding, &[]);
            pass.draw(0..3, 0..1);
        }
        if view.grid {
            pass.set_pipeline(&pipelines.lines);
            pass.set_bind_group(0, &camera_binding, &[]);
            pass.set_vertex_buffer(0, self.grid.slice(..));
            pass.draw(0..GRID_VERTICES, 0..1);
        }
        if let Some(points) = &scene.points {
            pass.set_pipeline(&pipelines.points);
            pass.set_bind_group(0, &camera_binding, &[]);
            pass.set_vertex_buffer(0, points.slice(..));
            pass.draw(0..scene.point_count, 0..1);
        }
        if let Some(triangles) = &scene.triangles {
            pass.set_pipeline(&pipelines.opaque);
            pass.set_bind_group(0, &camera_binding, &[]);
            pass.set_vertex_buffer(0, triangles.slice(..));
            for (material, range) in &scene.opaque {
                pass.set_bind_group(1, &scene.materials[*material], &[]);
                pass.draw(range.clone(), 0..1);
            }
            if !scene.translucent.is_empty() {
                let (indices, batches) =
                    translucent_order(&scene.translucent, Camera::new(view, self.size).forward);
                let index_buffer = buffer(
                    &state.device,
                    "3D translucent triangle order",
                    &indices,
                    wgpu::BufferUsages::INDEX,
                );
                pass.set_pipeline(&pipelines.blend);
                pass.set_bind_group(0, &camera_binding, &[]);
                pass.set_index_buffer(index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                for (material, range) in batches {
                    pass.set_bind_group(1, &scene.materials[material], &[]);
                    pass.draw_indexed(range, 0, 0..1);
                }
            }
        }
        drop(pass);
        state.queue.submit([encoder.finish()]);
    }
}

fn camera_uniform(
    view: Orbit,
    camera: &Camera,
    size: [u32; 2],
    environment: Option<&GpuEnvironment>,
) -> Vec<u8> {
    let [width, height] = size.map(f64::from);
    let perspective = view.projection == Projection::Perspective;
    let focal = if perspective {
        camera.scale * EYE_DISTANCE
    } else {
        width.min(height)
    };
    let shading = match view.shading {
        Shading::Pbr => 0.0,
        Shading::BaseColor => 1.0,
        Shading::Normals => 2.0,
        Shading::Wireframe => 3.0,
    };
    let mut uniform = Vec::with_capacity(SCENE_UNIFORM_SIZE);
    floats(&mut uniform, vec4(camera.right, 2.0 * camera.scale / width));
    floats(&mut uniform, vec4(camera.up, 2.0 * camera.scale / height));
    floats(&mut uniform, vec4(camera.forward, EYE_DISTANCE));
    floats(
        &mut uniform,
        [
            (camera.center[0] * 2.0 / width - 1.0) as f32,
            (1.0 - camera.center[1] * 2.0 / height) as f32,
            f32::from(perspective),
            f32::from(view.show_environment),
        ],
    );
    floats(
        &mut uniform,
        vec4(
            direction(view.light_azimuth, view.light_elevation),
            view.light_strength,
        ),
    );
    floats(
        &mut uniform,
        [
            shading,
            f32::from(view.wire || view.shading == Shading::Wireframe),
            -view.environment_rotation.to_radians() as f32,
            2.0_f32.powf(view.exposure as f32),
        ],
    );
    floats(
        &mut uniform,
        [
            f32::from(environment.is_some()),
            (width / (2.0 * focal)) as f32,
            (height / (2.0 * focal)) as f32,
            0.0,
        ],
    );
    for [r, g, b] in environment.map_or([[0.0; 3]; 6], |environment| environment.diffuse) {
        floats(&mut uniform, [r, g, b, 0.0]);
    }
    uniform
}

fn floor_vertices(y: f32, studio: Studio) -> Vec<u8> {
    let mut grid = Vec::with_capacity(GRID_VERTICES as usize * LINE_STRIDE);
    let end = 1.25;
    for line in -5..=5 {
        let color = if line == 0 { studio.axis } else { studio.grid };
        let [r, g, b] = color.map(|byte| f32::from(byte) / 255.0);
        let at = line as f32 * 0.25;
        for point in [[-end, y, at], [end, y, at], [at, y, -end], [at, y, end]] {
            floats(&mut grid, point);
            floats(&mut grid, [r, g, b, 1.0]);
        }
    }
    grid
}

fn translucent_order(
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
                .map(|(coordinate, axis)| f64::from(coordinate) * axis)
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

#[cfg(test)]
mod tests {
    use wgpu::naga::{
        self, TypeInner,
        valid::{Capabilities, ValidationFlags, Validator},
    };

    use super::*;

    #[test]
    fn viewport_shader_matches_the_uniform_buffers_and_portable_binding_limits() {
        let module = naga::front::wgsl::parse_str(include_str!("desktop_scene_gpu.wgsl"))
            .expect("parse the viewport shader");
        Validator::new(ValidationFlags::all(), Capabilities::empty())
            .validate(&module)
            .expect("validate the viewport shader without optional device features");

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
        let size = [800, 450];
        let packed = camera_uniform(orbit, &Camera::new(orbit, size), size, None);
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
}
