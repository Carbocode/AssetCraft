//! GPU-accelerated YCbCr-to-RGBA conversion and bilinear scaling via `wgpu`.
//!
//! Supports NV12, P010, 8-bit planar YCbCr (`R8Unorm` with hardware linear filtering) and 9–16-bit
//! planar YCbCr (`R16Uint` with bilinear shader interpolation, requiring no optional 16-bit norm
//! GPU feature), rendering into an `egui`-registered `Rgba8Unorm` texture in a single fragment
//! pass. Falls back transparently to CPU rendering when no hardware GPU device is available or if
//! the device is lost.

use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};

use assetcraft_hwvideo::PlaybackFrame;
use assetcraft_hwvideo::biplanar::u16_slice_as_ne_bytes;
use craft::egui;
use craft::video::frame::{ColorFamily, Samples};
use eframe::egui_wgpu::{RenderState, wgpu};

use crate::desktop_gpu_common::{
    GpuOutputTarget, build_fullscreen_pipeline, checked, create_linear_sampler, create_texture_2d,
    create_uniform_buffer, encode_fullscreen_pass, extent_2d, fit_edge, is_hardware_adapter,
    pack_f32_array, sampler_bgl_entry, shared_device_lost_flag, tex_bgl_entry, uniform_bgl_entry,
};

pub(crate) const MAX_VIDEO_EDGE: u32 = 4096;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SampleKind {
    U8,
    U16,
    Nv12,
    P010,
}

struct VideoPipelines {
    nv12: wgpu::RenderPipeline,
    p010: wgpu::RenderPipeline,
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

        let uniform_entry = uniform_bgl_entry(0);

        let bgl_u8 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("video-yuv-u8-bgl"),
            entries: &[
                uniform_entry,
                sampler_bgl_entry(1),
                tex_bgl_entry(2, wgpu::TextureSampleType::Float { filterable: true }),
                tex_bgl_entry(3, wgpu::TextureSampleType::Float { filterable: true }),
                tex_bgl_entry(4, wgpu::TextureSampleType::Float { filterable: true }),
            ],
        });
        let layout_u8 = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("video-yuv-u8-layout"),
            bind_group_layouts: &[Some(&bgl_u8)],
            immediate_size: 0,
        });
        let pipeline_u8 = build_fullscreen_pipeline(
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
                tex_bgl_entry(5, wgpu::TextureSampleType::Uint),
                tex_bgl_entry(6, wgpu::TextureSampleType::Uint),
                tex_bgl_entry(7, wgpu::TextureSampleType::Uint),
            ],
        });
        let layout_u16 = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("video-yuv-u16-layout"),
            bind_group_layouts: &[Some(&bgl_u16)],
            immediate_size: 0,
        });
        let pipeline_u16 = build_fullscreen_pipeline(
            device,
            "video-yuv-u16-pipeline",
            &layout_u16,
            &shader,
            "fs_main_u16",
        );

        let sampler = create_linear_sampler(device, "video-yuv-sampler");
        let uniform_buf = create_uniform_buffer(device, "video-yuv-uniforms", 32);
        Self {
            nv12: build_fullscreen_pipeline(
                device,
                "video-nv12",
                &layout_u8,
                &shader,
                "fs_main_nv12",
            ),
            p010: build_fullscreen_pipeline(
                device,
                "video-p010",
                &layout_u16,
                &shader,
                "fs_main_p010",
            ),
            pipeline_u8,
            bgl_u8,
            pipeline_u16,
            bgl_u16,
            sampler,
            uniform_buf,
        }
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

pub(crate) struct VideoGpu {
    state: RenderState,
    lost: Arc<AtomicBool>,
    pipelines: OnceLock<Option<VideoPipelines>>,
    planes: Option<PlaneTextures>,
    output: Option<GpuOutputTarget>,
    #[cfg(target_os = "linux")]
    interop: Option<assetcraft_hwvideo::VulkanCudaInterop>,
}

impl VideoGpu {
    pub(crate) fn new(state: &RenderState, ctx: &egui::Context) -> Option<Self> {
        if !is_hardware_adapter(state) {
            return None;
        }
        Some(Self {
            #[cfg(target_os = "linux")]
            interop: assetcraft_hwvideo::VulkanCudaInterop::new(&state.device),
            state: state.clone(),
            lost: shared_device_lost_flag(state, ctx),
            pipelines: OnceLock::new(),
            planes: None,
            output: None,
        })
    }

    fn pipelines(&self) -> Option<&VideoPipelines> {
        self.pipelines
            .get_or_init(|| {
                checked(&self.state.device, || {
                    VideoPipelines::new(&self.state.device)
                })
            })
            .as_ref()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn gpu_interop(&self) -> Option<assetcraft_hwvideo::VulkanCudaInterop> {
        self.interop.clone()
    }

    pub(crate) fn clear(&mut self) {
        GpuOutputTarget::clear(&mut self.output, &self.state);
        self.planes = None;
    }

    /// Uploads planar YCbCr, NV12 or P010 to the GPU, runs the YUV→RGB +
    /// rotation + bilinear scaling shader pass, and returns the `egui::TextureId` and display
    /// pixel dimensions. Returns `None` for formats handled by the CPU path (alpha, RGB, or lost GPU).
    pub(crate) fn upload_frame(
        &mut self,
        frame: &PlaybackFrame,
        rotation: u8,
        max_edge: u32,
    ) -> Option<(egui::TextureId, [u32; 2])> {
        if self.lost.load(Ordering::Relaxed) {
            return None;
        }
        let (kind, bit_depth, y_size, uv_size, color) = match frame {
            #[cfg(target_os = "linux")]
            PlaybackFrame::GpuBuffer(gpu_frame) => {
                let (kind, depth) = if gpu_frame.is_p010() {
                    (SampleKind::P010, 10u8)
                } else {
                    (SampleKind::Nv12, 8u8)
                };
                (
                    kind,
                    depth,
                    [gpu_frame.width, gpu_frame.height],
                    [gpu_frame.width.div_ceil(2), gpu_frame.height.div_ceil(2)],
                    gpu_frame.color,
                )
            }
            PlaybackFrame::Biplanar(surface) => {
                let view = surface.view();
                let (kind, depth) = if surface.is_p010() {
                    (SampleKind::P010, 10u8)
                } else {
                    (SampleKind::Nv12, 8u8)
                };
                (
                    kind,
                    depth,
                    [view.coded_width, view.coded_height],
                    [view.coded_width.div_ceil(2), view.coded_height.div_ceil(2)],
                    view.color,
                )
            }
            PlaybackFrame::Planar(frame) => {
                if frame.family() != ColorFamily::YCbCr || frame.alpha().is_some() {
                    return None;
                }
                let planes = frame.planes();
                if planes.len() != 3 {
                    return None;
                }
                let bit_depth = planes[0].bit_depth();
                if !(8..=16).contains(&bit_depth)
                    || planes.iter().any(|p| p.bit_depth() != bit_depth)
                {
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

                (kind, bit_depth, y_size, uv_size, frame.color)
            }
        };
        let rot = rotation % 4;
        let (disp_w, disp_h) = if rot.is_multiple_of(2) {
            (y_size[0], y_size[1])
        } else {
            (y_size[1], y_size[0])
        };
        let out_size = fit_edge(disp_w, disp_h, max_edge, MAX_VIDEO_EDGE);

        let _ = self.pipelines()?;

        let rebuild_planes = self
            .planes
            .as_ref()
            .is_none_or(|p| p.kind != kind || p.y_size != y_size || p.uv_size != uv_size);
        if rebuild_planes {
            let device = &self.state.device;
            let pipes = self.pipelines.get()?.as_ref()?;
            let new_planes = checked(device, || {
                let fmt = match kind {
                    SampleKind::U8 | SampleKind::Nv12 => wgpu::TextureFormat::R8Unorm,
                    SampleKind::U16 | SampleKind::P010 => wgpu::TextureFormat::R16Uint,
                };
                let usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
                let y = create_texture_2d(device, "video-y", y_size, fmt, usage, &[]);
                let uv_fmt = match kind {
                    SampleKind::Nv12 => wgpu::TextureFormat::Rg8Unorm,
                    SampleKind::P010 => wgpu::TextureFormat::Rg16Uint,
                    _ => fmt,
                };
                let u = create_texture_2d(device, "video-u", uv_size, uv_fmt, usage, &[]);
                // The shared layout requires a V binding even when the shader reads only UV.
                let v = if uv_fmt == fmt {
                    create_texture_2d(device, "video-v", uv_size, fmt, usage, &[])
                } else {
                    u.clone()
                };
                let y_view = y.create_view(&wgpu::TextureViewDescriptor::default());
                let u_view = u.create_view(&wgpu::TextureViewDescriptor::default());
                let v_view = v.create_view(&wgpu::TextureViewDescriptor::default());
                let bind_group = match kind {
                    SampleKind::U8 | SampleKind::Nv12 => {
                        device.create_bind_group(&wgpu::BindGroupDescriptor {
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
                        })
                    }
                    SampleKind::U16 | SampleKind::P010 => {
                        device.create_bind_group(&wgpu::BindGroupDescriptor {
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
                        })
                    }
                };
                PlaneTextures {
                    kind,
                    y_size,
                    uv_size,
                    y,
                    u,
                    v,
                    bind_group,
                }
            })?;
            self.planes = Some(new_planes);
        }

        let _ = GpuOutputTarget::ensure(&mut self.output, &self.state, "video-rgba-out", out_size)?;
        let device = &self.state.device;
        let queue = &self.state.queue;
        let pipes = self.pipelines.get()?.as_ref()?;
        let plane_tex = self.planes.as_ref()?;
        let output = self.output.as_ref()?;

        let max_sample = ((1u32 << bit_depth) - 1) as f32;
        let (y_off, y_scale, c_off, c_scale) = if color.full_range {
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
        let (kr, kb) = match color.matrix {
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
            if kind == SampleKind::P010 {
                max_sample * 64.0
            } else {
                max_sample
            },
        ];
        let uniform_bytes = pack_f32_array::<32>(&uniforms);

        checked(device, || -> Option<()> {
            match frame {
                #[cfg(target_os = "linux")]
                PlaybackFrame::GpuBuffer(_) => {
                    // Zero-copy VRAM path: encoded directly via `copy_buffer_to_texture` below.
                }
                PlaybackFrame::Biplanar(surface) => {
                    let view = surface.view();
                    upload_plane_bytes(queue, &plane_tex.y, view.y_plane, y_size, view.y_stride);
                    upload_plane_bytes(queue, &plane_tex.u, view.uv_plane, uv_size, view.uv_stride);
                }
                PlaybackFrame::Planar(frame) => {
                    let planes = frame.planes();
                    match (
                        planes[0].samples(),
                        planes[1].samples(),
                        planes[2].samples(),
                    ) {
                        (Samples::U8(y_data), Samples::U8(u_data), Samples::U8(v_data)) => {
                            upload_plane_bytes(
                                queue,
                                &plane_tex.y,
                                y_data,
                                y_size,
                                planes[0].stride(),
                            );
                            upload_plane_bytes(
                                queue,
                                &plane_tex.u,
                                u_data,
                                uv_size,
                                planes[1].stride(),
                            );
                            upload_plane_bytes(
                                queue,
                                &plane_tex.v,
                                v_data,
                                uv_size,
                                planes[2].stride(),
                            );
                        }
                        (Samples::U16(y_data), Samples::U16(u_data), Samples::U16(v_data)) => {
                            upload_plane_u16(
                                queue,
                                &plane_tex.y,
                                y_data,
                                y_size,
                                planes[0].stride(),
                            );
                            upload_plane_u16(
                                queue,
                                &plane_tex.u,
                                u_data,
                                uv_size,
                                planes[1].stride(),
                            );
                            upload_plane_u16(
                                queue,
                                &plane_tex.v,
                                v_data,
                                uv_size,
                                planes[2].stride(),
                            );
                        }
                        _ => return None,
                    }
                }
            }

            queue.write_buffer(&pipes.uniform_buf, 0, &uniform_bytes);

            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("video-yuv-encoder"),
            });
            #[cfg(target_os = "linux")]
            if let PlaybackFrame::GpuBuffer(gpu_frame) = frame {
                encoder.copy_buffer_to_texture(
                    wgpu::TexelCopyBufferInfo {
                        buffer: gpu_frame.buffer(),
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(gpu_frame.pitch()),
                            rows_per_image: Some(y_size[1]),
                        },
                    },
                    plane_tex.y.as_image_copy(),
                    extent_2d(y_size),
                );
                encoder.copy_buffer_to_texture(
                    wgpu::TexelCopyBufferInfo {
                        buffer: gpu_frame.buffer(),
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: gpu_frame.uv_offset(),
                            bytes_per_row: Some(gpu_frame.pitch()),
                            rows_per_image: Some(uv_size[1]),
                        },
                    },
                    plane_tex.u.as_image_copy(),
                    extent_2d(uv_size),
                );
            }
            let pipeline = match kind {
                SampleKind::Nv12 => &pipes.nv12,
                SampleKind::P010 => &pipes.p010,
                SampleKind::U8 => &pipes.pipeline_u8,
                SampleKind::U16 => &pipes.pipeline_u16,
            };
            encode_fullscreen_pass(
                &mut encoder,
                "video-yuv-pass",
                output.view(),
                wgpu::Color::BLACK,
                pipeline,
                &plane_tex.bind_group,
            );
            queue.submit(Some(encoder.finish()));
            Some(())
        })??;

        // CUDA may reuse this slot only after Vulkan has read both planes.
        #[cfg(target_os = "linux")]
        if let PlaybackFrame::GpuBuffer(shared) = frame {
            queue.on_submitted_work_done(release_on_completion(shared.clone()));
        }

        Some((output.texture_id(), out_size))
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
        extent_2d(size),
    );
}

fn upload_plane_u16(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    data: &[u16],
    size: [u32; 2],
    stride_samples: usize,
) {
    // Zero-copy native-endian byte view passed directly to `wgpu::Queue::write_texture`,
    // avoiding per-sample byte packing on the UI thread.
    let bytes = u16_slice_as_ne_bytes(data);
    upload_plane_bytes(queue, texture, bytes, size, stride_samples * 2);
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

#[cfg(target_os = "linux")]
fn release_on_completion<T: Send + 'static>(frame: T) -> impl FnOnce() + Send + 'static {
    move || drop(frame)
}

#[cfg(target_os = "linux")]
#[test]
fn pending_copies_hold_slots_until_their_own_completion() {
    use std::sync::Arc;
    let slots = [(); 4].map(|_| Arc::new(()));
    let mut callbacks = slots
        .each_ref()
        .map(|slot| release_on_completion(slot.clone()))
        .into_iter();
    assert!(slots.iter().all(|slot| Arc::strong_count(slot) == 2));
    callbacks.next().unwrap()();
    assert_eq!(Arc::strong_count(&slots[0]), 1);
    assert!(slots[1..].iter().all(|slot| Arc::strong_count(slot) == 2));
    for complete in callbacks {
        complete();
    }
    assert!(slots.iter().all(|slot| Arc::strong_count(slot) == 1));
}
