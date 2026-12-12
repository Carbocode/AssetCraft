//! Shared `wgpu` helpers for desktop GPU viewers (3D scene, thumbnails, video, compressed
//! textures, HDR/EXR, CAD 2D).
//!
//! Centralizes hardware-adapter probing, a single shared device-lost callback (avoiding
//! per-viewer callback overwrites on the shared `egui_wgpu::RenderState` device), `wgpu`
//! error-scope guards, `egui`-registered `Rgba8Unorm` output targets, fullscreen-triangle
//! pipeline/pass helpers, uniform byte packing, cached wrap samplers, and translucent depth sort.

#![deny(unsafe_code)]

use std::{
    ops::Range,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use craft::{egui, mesh};
use eframe::egui_wgpu::{RenderState, wgpu};
use wgpu::util::DeviceExt;

pub(crate) const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

static HW_ADAPTER_OK: OnceLock<bool> = OnceLock::new();
static SHARED_DEVICE_LOST: OnceLock<Arc<AtomicBool>> = OnceLock::new();

/// Returns `true` when `state` is backed by a real hardware GPU adapter (not CPU/Noop).
/// Cached once across all desktop GPU engines to avoid redundant adapter queries.
pub(crate) fn is_hardware_adapter(state: &RenderState) -> bool {
    *HW_ADAPTER_OK.get_or_init(|| {
        let info = state.adapter.get_info();
        !matches!(info.device_type, wgpu::DeviceType::Cpu) && info.backend != wgpu::Backend::Noop
    })
}

/// Returns the shared device-lost flag for the application's `egui_wgpu` device, installing
/// `set_device_lost_callback` once so multiple GPU viewers never overwrite each other's callback.
pub(crate) fn shared_device_lost_flag(state: &RenderState, ctx: &egui::Context) -> Arc<AtomicBool> {
    Arc::clone(SHARED_DEVICE_LOST.get_or_init(|| {
        let lost = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&lost);
        let ctx = ctx.clone();
        state.device.set_device_lost_callback(move |_, _| {
            flag.store(true, Ordering::Relaxed);
            ctx.request_repaint();
        });
        lost
    }))
}

/// Executes `operation` inside `wgpu` `OutOfMemory`, `Internal`, and `Validation` error scopes.
/// Returns `None` if any GPU error was recorded instead of crashing the desktop process.
pub(crate) fn checked<T>(device: &wgpu::Device, operation: impl FnOnce() -> T) -> Option<T> {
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

/// Scales `(disp_w, disp_h)` to fit within `max_edge.clamp(1, cap)` while preserving aspect ratio.
pub(crate) fn fit_edge(disp_w: u32, disp_h: u32, max_edge: u32, cap: u32) -> [u32; 2] {
    let limit = max_edge.clamp(1, cap);
    let longest = disp_w.max(disp_h);
    if longest > limit {
        let scale = f64::from(limit) / f64::from(longest);
        [
            ((f64::from(disp_w) * scale).round() as u32).max(1),
            ((f64::from(disp_h) * scale).round() as u32).max(1),
        ]
    } else {
        [disp_w.max(1), disp_h.max(1)]
    }
}

pub(crate) fn extent_2d([width, height]: [u32; 2]) -> wgpu::Extent3d {
    wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    }
}

pub(crate) fn create_texture_2d(
    device: &wgpu::Device,
    label: &str,
    size: [u32; 2],
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
    view_formats: &[wgpu::TextureFormat],
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: extent_2d(size),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn upload_texture_2d(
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
        extent_2d(size),
    );
    texture
}

pub(crate) fn create_buffer_init(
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

/// Reusable `Rgba8Unorm` render target registered as a native `egui::TextureId`.
pub(crate) struct GpuOutputTarget {
    size: [u32; 2],
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    texture_id: egui::TextureId,
}

impl GpuOutputTarget {
    /// Ensures `slot` holds a target of `size`, reallocating and updating the `egui` registration
    /// only when dimensions change. Returns `None` if GPU texture allocation fails.
    pub(crate) fn ensure<'a>(
        slot: &'a mut Option<Self>,
        state: &RenderState,
        label: &str,
        size: [u32; 2],
    ) -> Option<&'a Self> {
        if slot.as_ref().is_none_or(|o| o.size != size) {
            let device = &state.device;
            let (texture, view) = checked(device, || {
                let texture = create_texture_2d(
                    device,
                    label,
                    size,
                    TARGET_FORMAT,
                    wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                    &[],
                );
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                (texture, view)
            })?;
            let mut renderer = state.renderer.write();
            let texture_id =
                renderer.register_native_texture(device, &view, wgpu::FilterMode::Linear);
            if let Some(prev) = slot.replace(Self {
                size,
                _texture: texture,
                view,
                texture_id,
            }) {
                renderer.free_texture(&prev.texture_id);
            }
        }
        slot.as_ref()
    }

    /// Frees any registered `egui::TextureId` in `slot`.
    pub(crate) fn clear(slot: &mut Option<Self>, state: &RenderState) {
        if let Some(output) = slot.take() {
            state.renderer.write().free_texture(&output.texture_id);
        }
    }

    pub(crate) fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    pub(crate) fn texture_id(&self) -> egui::TextureId {
        self.texture_id
    }
}

pub(crate) fn uniform_bgl_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

pub(crate) fn sampler_bgl_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

pub(crate) fn tex_bgl_entry(
    binding: u32,
    sample_type: wgpu::TextureSampleType,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

pub(crate) fn build_fullscreen_pipeline(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    frag_entry: &str,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(frag_entry),
            targets: &[Some(wgpu::ColorTargetState {
                format: TARGET_FORMAT,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

pub(crate) fn encode_fullscreen_pass(
    encoder: &mut wgpu::CommandEncoder,
    label: &str,
    target_view: &wgpu::TextureView,
    clear: wgpu::Color,
    pipeline: &wgpu::RenderPipeline,
    bind_group: &wgpu::BindGroup,
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target_view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(clear),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, bind_group, &[]);
    pass.draw(0..3, 0..1);
}

pub(crate) fn submit_fullscreen_pass(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    target_view: &wgpu::TextureView,
    clear: wgpu::Color,
    pipeline: &wgpu::RenderPipeline,
    bind_group: &wgpu::BindGroup,
) {
    let mut encoder =
        device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
    encode_fullscreen_pass(
        &mut encoder,
        label,
        target_view,
        clear,
        pipeline,
        bind_group,
    );
    queue.submit(Some(encoder.finish()));
}

pub(crate) fn create_linear_sampler(device: &wgpu::Device, label: &str) -> wgpu::Sampler {
    device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some(label),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Linear,
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        ..Default::default()
    })
}

pub(crate) fn create_uniform_buffer(device: &wgpu::Device, label: &str, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

pub(crate) fn pack_u32x4(words: [u32; 4]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (chunk, word) in out.chunks_exact_mut(4).zip(words) {
        chunk.copy_from_slice(&word.to_ne_bytes());
    }
    out
}

pub(crate) fn pack_f32_array<const BYTES: usize>(values: &[f32]) -> [u8; BYTES] {
    debug_assert_eq!(values.len() * 4, BYTES);
    let mut out = [0u8; BYTES];
    for (chunk, &val) in out.chunks_exact_mut(4).zip(values) {
        chunk.copy_from_slice(&val.to_ne_bytes());
    }
    out
}

pub(crate) fn push_floats(out: &mut Vec<u8>, values: impl IntoIterator<Item = f32>) {
    out.extend(values.into_iter().flat_map(f32::to_le_bytes));
}

pub(crate) fn vec4(values: [f64; 3], w: f64) -> [f32; 4] {
    [values[0], values[1], values[2], w].map(|value| value as f32)
}

/// Pre-allocated cache of all 9 `[mesh::Wrap; 2]` linear sampler combinations.
pub(crate) struct WrapSamplers([wgpu::Sampler; 9]);

impl WrapSamplers {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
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

    pub(crate) fn get(&self, wrap: [mesh::Wrap; 2]) -> &wgpu::Sampler {
        let idx = |mode| match mode {
            mesh::Wrap::Clamp => 0,
            mesh::Wrap::Repeat => 1,
            mesh::Wrap::Mirror => 2,
        };
        &self.0[idx(wrap[0]) * 3 + idx(wrap[1])]
    }
}

#[derive(Clone, Copy)]
pub(crate) struct TranslucentFace {
    pub(crate) material: usize,
    pub(crate) first_vertex: u32,
    pub(crate) center: [f32; 3],
}

pub(crate) fn sort_translucent(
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
