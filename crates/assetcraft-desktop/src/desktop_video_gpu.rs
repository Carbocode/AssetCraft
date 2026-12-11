//! GPU-accelerated YCbCr-to-RGBA conversion and bilinear scaling via `wgpu`.
//!
//! Uploads 8-bit planar Y, Cb, Cr planes directly as `R8Unorm` textures and renders them into an
//! `egui`-registered `Rgba8Unorm` texture in a single fragment pass, avoiding CPU color conversion
//! and CPU downscaling during video playback. Falls back transparently to CPU rendering when no
//! hardware GPU device is available or if the device is lost.

use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};

use craft::egui;
use craft::video::frame::{ColorFamily, Samples, VideoFrame};
use eframe::egui_wgpu::{RenderState, wgpu};

const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const MAX_VIDEO_EDGE: u32 = 4096;

struct VideoPipeline {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform_buf: wgpu::Buffer,
}

impl VideoPipeline {
    fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("video-yuv-to-rgb"),
            source: wgpu::ShaderSource::Wgsl(include_str!("desktop_video_gpu.wgsl").into()),
        });
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video-yuv-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                tex_entry(2),
                tex_entry(3),
                tex_entry(4),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("video-yuv-layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("video-yuv-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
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
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("video-yuv-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("video-yuv-uniforms"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            pipeline,
            bind_group_layout,
            sampler,
            uniform_buf,
        }
    }
}

fn tex_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

struct PlaneTextures {
    y_size: [u32; 2],
    uv_size: [u32; 2],
    y: wgpu::Texture,
    u: wgpu::Texture,
    v: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

struct OutputTarget {
    size: [u32; 2],
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    texture_id: egui::TextureId,
}

pub(crate) struct VideoGpu {
    state: RenderState,
    lost: Arc<AtomicBool>,
    pipeline: OnceLock<VideoPipeline>,
    planes: Option<PlaneTextures>,
    output: Option<OutputTarget>,
}

impl VideoGpu {
    pub(crate) fn new(state: &RenderState, ctx: &egui::Context) -> Option<Self> {
        let info = state.adapter.get_info();
        if matches!(info.device_type, wgpu::DeviceType::Cpu) || info.backend == wgpu::Backend::Noop
        {
            return None;
        }
        let lost = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&lost);
        let ctx = ctx.clone();
        state.device.set_device_lost_callback(move |_, _| {
            flag.store(true, Ordering::Relaxed);
            ctx.request_repaint();
        });
        Some(Self {
            state: state.clone(),
            lost,
            pipeline: OnceLock::new(),
            planes: None,
            output: None,
        })
    }

    pub(crate) fn clear(&mut self) {
        if let Some(output) = self.output.take() {
            self.state.renderer.write().free_texture(&output.texture_id);
        }
        self.planes = None;
    }

    /// Uploads an 8-bit planar YCbCr `VideoFrame` to the GPU, runs the YUV→RGB + rotation +
    /// scaling shader pass, and returns the `egui::TextureId` and display pixel dimensions.
    /// Returns `None` for formats handled by the CPU path (10-bit, alpha, RGB, or lost GPU).
    pub(crate) fn upload_frame(
        &mut self,
        frame: &VideoFrame,
        rotation: u8,
        max_edge: u32,
    ) -> Option<(egui::TextureId, [u32; 2])> {
        if self.lost.load(Ordering::Relaxed) {
            return None;
        }
        if frame.family() != ColorFamily::YCbCr || frame.alpha().is_some() {
            return None;
        }
        let planes = frame.planes();
        if planes.len() != 3 || planes.iter().any(|p| p.bit_depth() != 8) {
            return None;
        }
        let (Samples::U8(y_data), Samples::U8(u_data), Samples::U8(v_data)) = (
            planes[0].samples(),
            planes[1].samples(),
            planes[2].samples(),
        ) else {
            return None;
        };

        let y_size = [planes[0].width(), planes[0].height()];
        let uv_size = [planes[1].width(), planes[1].height()];
        if y_size[0] == 0
            || y_size[1] == 0
            || uv_size[0] == 0
            || uv_size[1] == 0
            || uv_size != [planes[2].width(), planes[2].height()]
        {
            return None;
        }

        let rot = rotation % 4;
        let (disp_w, disp_h) = if rot.is_multiple_of(2) {
            (y_size[0], y_size[1])
        } else {
            (y_size[1], y_size[0])
        };
        let limit = max_edge.clamp(1, MAX_VIDEO_EDGE);
        let longest = disp_w.max(disp_h);
        let (out_w, out_h) = if longest > limit {
            let scale = f64::from(limit) / f64::from(longest);
            (
                ((f64::from(disp_w) * scale).round() as u32).max(1),
                ((f64::from(disp_h) * scale).round() as u32).max(1),
            )
        } else {
            (disp_w, disp_h)
        };

        let device = &self.state.device;
        let queue = &self.state.queue;
        let pipe = self.pipeline.get_or_init(|| VideoPipeline::new(device));

        let rebuild_planes = self
            .planes
            .as_ref()
            .is_none_or(|p| p.y_size != y_size || p.uv_size != uv_size);
        if rebuild_planes {
            let make_plane = |label, size: [u32; 2]| {
                device.create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: size[0],
                        height: size[1],
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::R8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                })
            };
            let y = make_plane("video-y", y_size);
            let u = make_plane("video-u", uv_size);
            let v = make_plane("video-v", uv_size);
            let y_view = y.create_view(&wgpu::TextureViewDescriptor::default());
            let u_view = u.create_view(&wgpu::TextureViewDescriptor::default());
            let v_view = v.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("video-yuv-bg"),
                layout: &pipe.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: pipe.uniform_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&pipe.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&y_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&u_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(&v_view),
                    },
                ],
            });
            self.planes = Some(PlaneTextures {
                y_size,
                uv_size,
                y,
                u,
                v,
                bind_group,
            });
        }

        let out_size = [out_w, out_h];
        if self.output.as_ref().is_none_or(|o| o.size != out_size) {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("video-rgba-out"),
                size: wgpu::Extent3d {
                    width: out_w,
                    height: out_h,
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
            let mut renderer = self.state.renderer.write();
            let texture_id =
                renderer.register_native_texture(device, &view, wgpu::FilterMode::Linear);
            if let Some(prev) = self.output.replace(OutputTarget {
                size: out_size,
                _texture: texture,
                view,
                texture_id,
            }) {
                renderer.free_texture(&prev.texture_id);
            }
        }

        let plane_tex = self.planes.as_ref()?;
        let output = self.output.as_ref()?;

        upload_plane(queue, &plane_tex.y, y_data, y_size, planes[0].stride());
        upload_plane(queue, &plane_tex.u, u_data, uv_size, planes[1].stride());
        upload_plane(queue, &plane_tex.v, v_data, uv_size, planes[2].stride());

        let (y_off, y_scale, c_off, c_scale) = if frame.color.full_range {
            (0.0f32, 1.0f32, 128.0 / 255.0, 1.0f32)
        } else {
            (16.0 / 255.0, 255.0 / 219.0, 128.0 / 255.0, 255.0 / 224.0)
        };
        let (kr, kb) = match frame.color.matrix {
            1 => (0.2126f32, 0.0722f32),      // BT.709
            9 | 10 => (0.2627f32, 0.0593f32), // BT.2020
            5 | 6 => (0.299f32, 0.114f32),    // BT.601
            _ => {
                if y_size[0] >= 1280 || y_size[1] >= 720 {
                    (0.2126, 0.0722)
                } else {
                    (0.299, 0.114)
                }
            }
        };
        let uniforms: [f32; 8] = [y_off, y_scale, c_off, c_scale, kr, kb, f32::from(rot), 0.0];
        let mut uniform_bytes = [0u8; 32];
        for (chunk, val) in uniform_bytes.chunks_exact_mut(4).zip(uniforms) {
            chunk.copy_from_slice(&val.to_ne_bytes());
        }
        queue.write_buffer(&pipe.uniform_buf, 0, &uniform_bytes);

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("video-yuv-encoder"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("video-yuv-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &output.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipe.pipeline);
            pass.set_bind_group(0, &plane_tex.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit(Some(encoder.finish()));

        Some((output.texture_id, out_size))
    }
}

impl Drop for VideoGpu {
    fn drop(&mut self) {
        self.clear();
    }
}

fn upload_plane(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    data: &[u8],
    size: [u32; 2],
    stride: usize,
) {
    queue.write_texture(
        texture.as_image_copy(),
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(stride as u32),
            rows_per_image: Some(size[1]),
        },
        wgpu::Extent3d {
            width: size[0],
            height: size[1],
            depth_or_array_layers: 1,
        },
    );
}

#[cfg(test)]
mod tests {
    use eframe::egui_wgpu::wgpu::naga;

    #[test]
    fn video_yuv_shader_validates() {
        let module = naga::front::wgsl::parse_str(include_str!("desktop_video_gpu.wgsl"))
            .expect("video WGSL shader should parse");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("video WGSL shader should validate");
    }
}
