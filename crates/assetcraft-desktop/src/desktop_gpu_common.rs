//! Shared `wgpu` helpers for desktop GPU viewers (video, compressed textures, HDR/EXR, CAD 2D).
//!
//! Centralizes hardware-adapter probing, a single shared device-lost callback (avoiding
//! per-viewer callback overwrites on the shared `egui_wgpu::RenderState` device), `egui`-registered
//! `Rgba8Unorm` output targets, and fullscreen-triangle pipeline builders.

use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};

use craft::egui;
use eframe::egui_wgpu::{RenderState, wgpu};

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

/// Reusable `Rgba8Unorm` render target registered as a native `egui::TextureId`.
pub(crate) struct GpuOutputTarget {
    size: [u32; 2],
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    texture_id: egui::TextureId,
}

impl GpuOutputTarget {
    /// Ensures `slot` holds a target of `size`, reallocating and updating the `egui` registration
    /// only when dimensions change.
    pub(crate) fn ensure<'a>(
        slot: &'a mut Option<Self>,
        state: &RenderState,
        label: &str,
        size: [u32; 2],
    ) -> &'a Self {
        if slot.as_ref().is_none_or(|o| o.size != size) {
            let device = &state.device;
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: size[0],
                    height: size[1],
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: TARGET_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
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
        slot.as_ref().expect("GpuOutputTarget just initialized")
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
