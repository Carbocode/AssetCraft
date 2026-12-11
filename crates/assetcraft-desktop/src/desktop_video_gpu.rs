//! GPU-accelerated YCbCr-to-RGBA conversion and bilinear scaling via `wgpu`.
//!
//! Supports both 8-bit planar YCbCr (`R8Unorm` with hardware linear filtering) and 9–16-bit
//! planar YCbCr (`R16Uint` with bilinear shader interpolation, requiring no optional 16-bit norm
//! GPU feature), rendering into an `egui`-registered `Rgba8Unorm` texture in a single fragment
//! pass. Falls back transparently to CPU rendering when no hardware GPU device is available or if
//! the device is lost.

use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};

use craft::egui;
use craft::video::frame::{ColorFamily, Samples, VideoFrame};
use eframe::egui_wgpu::{RenderState, wgpu};

const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const MAX_VIDEO_EDGE: u32 = 4096;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SampleKind {
    U8,
    U16,
}

struct VideoPipelines {
    pipeline_u8: wgpu::RenderPipeline,
    bgl_u8: wgpu::BindGroupLayout,
    pipeline_u16: wgpu::RenderPipeline,
    bgl_u16: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform_buf: wgpu::Buffer,
}

impl VideoPipelines {
    fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("video-yuv-to-rgb"),
            source: wgpu::ShaderSource::Wgsl(include_str!("desktop_video_gpu.wgsl").into()),
        });

        let uniform_entry = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };

        let bgl_u8 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video-yuv-u8-bgl"),
            entries: &[
                uniform_entry,
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                tex_entry(2, wgpu::TextureSampleType::Float { filterable: true }),
                tex_entry(3, wgpu::TextureSampleType::Float { filterable: true }),
                tex_entry(4, wgpu::TextureSampleType::Float { filterable: true }),
            ],
        });
        let layout_u8 = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("video-yuv-u8-layout"),
            bind_group_layouts: &[Some(&bgl_u8)],
            immediate_size: 0,
        });
        let pipeline_u8 = build_pipeline(
            device,
            "video-yuv-u8-pipeline",
            &layout_u8,
            &shader,
            "fs_main",
        );

        let bgl_u16 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video-yuv-u16-bgl"),
            entries: &[
                uniform_entry,
                tex_entry(5, wgpu::TextureSampleType::Uint),
                tex_entry(6, wgpu::TextureSampleType::Uint),
                tex_entry(7, wgpu::TextureSampleType::Uint),
            ],
        });
        let layout_u16 = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("video-yuv-u16-layout"),
            bind_group_layouts: &[Some(&bgl_u16)],
            immediate_size: 0,
        });
        let pipeline_u16 = build_pipeline(
            device,
            "video-yuv-u16-pipeline",
            &layout_u16,
            &shader,
            "fs_main_u16",
        );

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
            pipeline_u8,
            bgl_u8,
            pipeline_u16,
            bgl_u16,
            sampler,
            uniform_buf,
        }
    }
}

fn build_pipeline(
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

fn tex_entry(binding: u32, sample_type: wgpu::TextureSampleType) -> wgpu::BindGroupLayoutEntry {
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

struct PlaneTextures {
    kind: SampleKind,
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
    pipelines: OnceLock<VideoPipelines>,
    planes: Option<PlaneTextures>,
    output: Option<OutputTarget>,
    u16_scratch: Vec<u8>,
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
            pipelines: OnceLock::new(),
            planes: None,
            output: None,
            u16_scratch: Vec::new(),
        })
    }

    pub(crate) fn clear(&mut self) {
        if let Some(output) = self.output.take() {
            self.state.renderer.write().free_texture(&output.texture_id);
        }
        self.planes = None;
        self.u16_scratch.clear();
    }

    /// Uploads an 8-bit or 9–16-bit planar YCbCr `VideoFrame` to the GPU, runs the YUV→RGB +
    /// rotation + bilinear scaling shader pass, and returns the `egui::TextureId` and display
    /// pixel dimensions. Returns `None` for formats handled by the CPU path (alpha, RGB, or lost GPU).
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
        if planes.len() != 3 {
            return None;
        }
        let bit_depth = planes[0].bit_depth();
        if !(8..=16).contains(&bit_depth) || planes.iter().any(|p| p.bit_depth() != bit_depth) {
            return None;
        }

        let kind = match (
            planes[0].samples(),
            planes[1].samples(),
            planes[2].samples(),
        ) {
            (Samples::U8(_), Samples::U8(_), Samples::U8(_)) => SampleKind::U8,
            (Samples::U16(_), Samples::U16(_), Samples::U16(_)) => SampleKind::U16,
            _ => return None,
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
        let pipes = self.pipelines.get_or_init(|| VideoPipelines::new(device));

        let rebuild_planes = self
            .planes
            .as_ref()
            .is_none_or(|p| p.kind != kind || p.y_size != y_size || p.uv_size != uv_size);
        if rebuild_planes {
            let fmt = match kind {
                SampleKind::U8 => wgpu::TextureFormat::R8Unorm,
                SampleKind::U16 => wgpu::TextureFormat::R16Uint,
            };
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
                    format: fmt,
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
            let bind_group = match kind {
                SampleKind::U8 => device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("video-yuv-u8-bg"),
                    layout: &pipes.bgl_u8,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: pipes.uniform_buf.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&pipes.sampler),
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
                }),
                SampleKind::U16 => device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("video-yuv-u16-bg"),
                    layout: &pipes.bgl_u16,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: pipes.uniform_buf.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 5,
                            resource: wgpu::BindingResource::TextureView(&y_view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 6,
                            resource: wgpu::BindingResource::TextureView(&u_view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 7,
                            resource: wgpu::BindingResource::TextureView(&v_view),
                        },
                    ],
                }),
            };
            self.planes = Some(PlaneTextures {
                kind,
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

        match (
            planes[0].samples(),
            planes[1].samples(),
            planes[2].samples(),
        ) {
            (Samples::U8(y_data), Samples::U8(u_data), Samples::U8(v_data)) => {
                upload_plane_bytes(queue, &plane_tex.y, y_data, y_size, planes[0].stride());
                upload_plane_bytes(queue, &plane_tex.u, u_data, uv_size, planes[1].stride());
                upload_plane_bytes(queue, &plane_tex.v, v_data, uv_size, planes[2].stride());
            }
            (Samples::U16(y_data), Samples::U16(u_data), Samples::U16(v_data)) => {
                upload_plane_u16(
                    queue,
                    &plane_tex.y,
                    y_data,
                    y_size,
                    planes[0].stride(),
                    &mut self.u16_scratch,
                );
                upload_plane_u16(
                    queue,
                    &plane_tex.u,
                    u_data,
                    uv_size,
                    planes[1].stride(),
                    &mut self.u16_scratch,
                );
                upload_plane_u16(
                    queue,
                    &plane_tex.v,
                    v_data,
                    uv_size,
                    planes[2].stride(),
                    &mut self.u16_scratch,
                );
            }
            _ => return None,
        }

        let max_sample = ((1u32 << bit_depth) - 1) as f32;
        let (y_off, y_scale, c_off, c_scale) = if frame.color.full_range {
            (
                0.0f32,
                1.0f32,
                (1u32 << (bit_depth - 1)) as f32 / max_sample,
                1.0f32,
            )
        } else {
            let shift = bit_depth - 8;
            let y_min = (16u32 << shift) as f32 / max_sample;
            let y_span = (219u32 << shift) as f32 / max_sample;
            let c_mid = (128u32 << shift) as f32 / max_sample;
            let c_span = (224u32 << shift) as f32 / max_sample;
            (y_min, 1.0 / y_span, c_mid, 1.0 / c_span)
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
        let uniforms: [f32; 8] = [
            y_off,
            y_scale,
            c_off,
            c_scale,
            kr,
            kb,
            f32::from(rot),
            max_sample,
        ];
        let mut uniform_bytes = [0u8; 32];
        for (chunk, val) in uniform_bytes.chunks_exact_mut(4).zip(uniforms) {
            chunk.copy_from_slice(&val.to_ne_bytes());
        }
        queue.write_buffer(&pipes.uniform_buf, 0, &uniform_bytes);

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
            let pipeline = match kind {
                SampleKind::U8 => &pipes.pipeline_u8,
                SampleKind::U16 => &pipes.pipeline_u16,
            };
            pass.set_pipeline(pipeline);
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

fn upload_plane_bytes(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    data: &[u8],
    size: [u32; 2],
    stride_bytes: usize,
) {
    queue.write_texture(
        texture.as_image_copy(),
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(stride_bytes as u32),
            rows_per_image: Some(size[1]),
        },
        wgpu::Extent3d {
            width: size[0],
            height: size[1],
            depth_or_array_layers: 1,
        },
    );
}

fn upload_plane_u16(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    data: &[u16],
    size: [u32; 2],
    stride_samples: usize,
    scratch: &mut Vec<u8>,
) {
    let w = size[0] as usize;
    let h = size[1] as usize;
    scratch.clear();
    scratch.reserve(w * h * 2);
    for row in 0..h {
        let start = row * stride_samples;
        if let Some(slice) = data.get(start..start + w) {
            for &sample in slice {
                scratch.extend_from_slice(&sample.to_ne_bytes());
            }
        }
    }
    upload_plane_bytes(queue, texture, scratch, size, w * 2);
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
