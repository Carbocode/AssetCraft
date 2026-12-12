//! GPU-accelerated HDR / OpenEXR / Radiance RGBE / high-bit-depth image renderer via `wgpu`.
//!
//! Uploads linear pixel data once into an `Rgba16Float` texture (which supports hardware linear
//! filtering on all GPUs without requiring `FLOAT32_FILTERABLE`) and renders exposure-adjusted,
//! tonemapped, rotated, and bilinearly scaled output into an `egui`-registered `Rgba8Unorm`
//! texture in a single fragment pass. Changing exposure EV, tonemapper, rotation, or checkerboard
//! visibility re-renders directly from the resident GPU texture without re-uploading.

#![deny(unsafe_code)]

use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};

use craft::egui;
use craft::image_codecs::{ChannelLayout, Image, SampleType};
use eframe::egui_wgpu::{RenderState, wgpu};

use crate::desktop_gpu_common::{
    GpuOutputTarget, build_fullscreen_pipeline, create_linear_sampler, create_uniform_buffer,
    fit_edge, is_hardware_adapter, sampler_bgl_entry, shared_device_lost_flag, tex_bgl_entry,
    uniform_bgl_entry,
};

const SOURCE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const MAX_HDR_EDGE: u32 = 4096;
const F16_ONE_BITS: u16 = 0x3C00;
const F16_MAX_FINITE_MAG: u16 = 0x7BFF;
const FLAG_APPLY_SRGB_OETF: u32 = 1 << 0;
const FLAG_SHOW_CHECKERBOARD: u32 = 1 << 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TonemapMode {
    #[default]
    Aces,
    Agx,
    Reinhard,
    Linear,
}

impl TonemapMode {
    fn as_u32(self) -> u32 {
        match self {
            Self::Aces => 0,
            Self::Agx => 1,
            Self::Reinhard => 2,
            Self::Linear => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct HdrViewParams {
    pub exposure_ev: f32,
    pub tonemap: TonemapMode,
    pub rotation: u8,
    pub show_checkerboard: bool,
}

impl Default for HdrViewParams {
    fn default() -> Self {
        Self {
            exposure_ev: 0.0,
            tonemap: TonemapMode::Aces,
            rotation: 0,
            show_checkerboard: true,
        }
    }
}

struct HdrPipeline {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform_buf: wgpu::Buffer,
}

impl HdrPipeline {
    fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hdr-tonemap-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("desktop_hdr_gpu.wgsl").into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hdr-tonemap-bgl"),
            entries: &[
                uniform_bgl_entry(0),
                sampler_bgl_entry(1),
                tex_bgl_entry(2, wgpu::TextureSampleType::Float { filterable: true }),
            ],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hdr-tonemap-layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline =
            build_fullscreen_pipeline(device, "hdr-tonemap-pipeline", &layout, &shader, "fs_main");
        let sampler = create_linear_sampler(device, "hdr-tonemap-sampler");
        let uniform_buf = create_uniform_buffer(device, "hdr-tonemap-uniforms", 16);

        Self {
            pipeline,
            bind_group_layout,
            sampler,
            uniform_buf,
        }
    }
}

struct SourceTexture {
    size: [u32; 2],
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

pub(crate) struct HdrImageGpu {
    state: RenderState,
    lost: Arc<AtomicBool>,
    pipeline: OnceLock<HdrPipeline>,
    source: Option<SourceTexture>,
    output: Option<GpuOutputTarget>,
}

impl HdrImageGpu {
    pub(crate) fn new(state: &RenderState, ctx: &egui::Context) -> Option<Self> {
        if !is_hardware_adapter(state) {
            return None;
        }
        Some(Self {
            state: state.clone(),
            lost: shared_device_lost_flag(state, ctx),
            pipeline: OnceLock::new(),
            source: None,
            output: None,
        })
    }

    pub(crate) fn clear(&mut self) {
        GpuOutputTarget::clear(&mut self.output, &self.state);
        self.source = None;
    }

    /// Packs linear RGBA `f32` pixels into IEEE-754 half-float (`Rgba16Float`) bytes in pure safe
    /// Rust and uploads them once to the GPU.
    #[allow(dead_code)]
    pub(crate) fn upload_rgba_f32(&mut self, width: u32, height: u32, rgba_f32: &[f32]) -> bool {
        if self.lost.load(Ordering::Relaxed) || width == 0 || height == 0 {
            return false;
        }
        let Some(expected_samples) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
        else {
            return false;
        };
        if rgba_f32.len() != expected_samples {
            return false;
        }
        let Some(byte_len) = expected_samples.checked_mul(2) else {
            return false;
        };
        let mut packed = Vec::with_capacity(byte_len);
        for &v in rgba_f32 {
            packed.extend_from_slice(&f32_to_f16(v).to_ne_bytes());
        }
        self.upload_rgba16f_bytes(width, height, &packed)
    }

    /// Uploads a decoded `craft::image_codecs::Image` (any `ChannelLayout` and `SampleType`,
    /// including `F16`, `F32`, `U16`, and `U8`) into the resident `Rgba16Float` GPU texture.
    pub(crate) fn upload_from_craft_image(&mut self, image: &Image) -> bool {
        if self.lost.load(Ordering::Relaxed) {
            return false;
        }
        let (width, height) = image.dimensions();
        if width == 0 || height == 0 {
            return false;
        }
        let Some(pixel_count) = (width as usize).checked_mul(height as usize) else {
            return false;
        };
        let Some(rgba16f_bytes_len) = pixel_count.checked_mul(8) else {
            return false;
        };

        match (image.layout(), image.sample_type()) {
            (ChannelLayout::Rgba, SampleType::F16) => {
                let raw = image.data();
                if raw.len() != rgba16f_bytes_len {
                    return false;
                }
                if contains_non_finite_f16(raw) {
                    let sanitized = sanitize_f16_bytes(raw);
                    self.upload_rgba16f_bytes(width, height, &sanitized)
                } else {
                    self.upload_rgba16f_bytes(width, height, raw)
                }
            }
            (ChannelLayout::Rgb, SampleType::F16) => {
                let raw = image.data();
                if raw.len() != pixel_count.saturating_mul(6) {
                    return false;
                }
                let one = F16_ONE_BITS.to_ne_bytes();
                let mut packed = Vec::with_capacity(rgba16f_bytes_len);
                for px in raw.chunks_exact(6) {
                    for ch in px.chunks_exact(2) {
                        let bits = sanitize_f16_bits(u16::from_ne_bytes([ch[0], ch[1]]));
                        packed.extend_from_slice(&bits.to_ne_bytes());
                    }
                    packed.extend_from_slice(&one);
                }
                self.upload_rgba16f_bytes(width, height, &packed)
            }
            (ChannelLayout::Rgba, SampleType::F32) => {
                let raw = image.data();
                if raw.len() != pixel_count.saturating_mul(16) {
                    return false;
                }
                let mut packed = Vec::with_capacity(rgba16f_bytes_len);
                for ch in raw.chunks_exact(4) {
                    let v = f32::from_ne_bytes([ch[0], ch[1], ch[2], ch[3]]);
                    packed.extend_from_slice(&f32_to_f16(v).to_ne_bytes());
                }
                self.upload_rgba16f_bytes(width, height, &packed)
            }
            (ChannelLayout::Rgb, SampleType::F32) => {
                let raw = image.data();
                if raw.len() != pixel_count.saturating_mul(12) {
                    return false;
                }
                let one = F16_ONE_BITS.to_ne_bytes();
                let mut packed = Vec::with_capacity(rgba16f_bytes_len);
                for px in raw.chunks_exact(12) {
                    for ch in px.chunks_exact(4) {
                        let v = f32::from_ne_bytes([ch[0], ch[1], ch[2], ch[3]]);
                        packed.extend_from_slice(&f32_to_f16(v).to_ne_bytes());
                    }
                    packed.extend_from_slice(&one);
                }
                self.upload_rgba16f_bytes(width, height, &packed)
            }
            _ => {
                let converted = image.converted(ChannelLayout::Rgba, SampleType::F16);
                let raw = converted.data();
                if raw.len() != rgba16f_bytes_len {
                    return false;
                }
                if contains_non_finite_f16(raw) {
                    let sanitized = sanitize_f16_bytes(raw);
                    self.upload_rgba16f_bytes(width, height, &sanitized)
                } else {
                    self.upload_rgba16f_bytes(width, height, raw)
                }
            }
        }
    }

    fn upload_rgba16f_bytes(&mut self, width: u32, height: u32, bytes: &[u8]) -> bool {
        let device = &self.state.device;
        let max_dim = device.limits().max_texture_dimension_2d;
        if width > max_dim || height > max_dim {
            return false;
        }
        let Some(bytes_per_row) = width.checked_mul(8) else {
            return false;
        };
        let Some(expected_len) = (bytes_per_row as usize).checked_mul(height as usize) else {
            return false;
        };
        if bytes.len() != expected_len {
            return false;
        }

        let pipe = self.pipeline.get_or_init(|| HdrPipeline::new(device));
        let size = [width, height];
        let rebuild = self.source.as_ref().is_none_or(|s| s.size != size);
        if rebuild {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("hdr-source-rgba16f"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: SOURCE_FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("hdr-tonemap-bg"),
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
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                ],
            });
            self.source = Some(SourceTexture {
                size,
                texture,
                bind_group,
            });
        }

        let Some(source) = self.source.as_ref() else {
            return false;
        };
        self.state.queue.write_texture(
            source.texture.as_image_copy(),
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        true
    }

    /// Re-renders the resident HDR texture with the requested exposure, tonemapper, rotation,
    /// and maximum output edge without re-uploading source pixels.
    pub(crate) fn render(
        &mut self,
        params: HdrViewParams,
        max_edge: u32,
    ) -> Option<(egui::TextureId, [u32; 2])> {
        if self.lost.load(Ordering::Relaxed) {
            return None;
        }
        let source_size = self.source.as_ref()?.size;

        let rot = params.rotation % 4;
        let (disp_w, disp_h) = if rot.is_multiple_of(2) {
            (source_size[0], source_size[1])
        } else {
            (source_size[1], source_size[0])
        };

        let device = &self.state.device;
        let queue = &self.state.queue;
        let max_gpu_edge = device.limits().max_texture_dimension_2d.min(MAX_HDR_EDGE);
        let out_size = fit_edge(disp_w, disp_h, max_edge, max_gpu_edge);

        let pipe = self.pipeline.get_or_init(|| HdrPipeline::new(device));
        let output =
            GpuOutputTarget::ensure(&mut self.output, &self.state, "hdr-rgba8-out", out_size);

        let source = self.source.as_ref()?;

        let exposure = if params.exposure_ev.is_finite() {
            params.exposure_ev.clamp(-30.0, 30.0)
        } else {
            0.0
        };
        let mut flags = FLAG_APPLY_SRGB_OETF;
        if params.show_checkerboard {
            flags |= FLAG_SHOW_CHECKERBOARD;
        }

        let mut uniform_bytes = [0u8; 16];
        uniform_bytes[0..4].copy_from_slice(&exposure.to_ne_bytes());
        uniform_bytes[4..8].copy_from_slice(&params.tonemap.as_u32().to_ne_bytes());
        uniform_bytes[8..12].copy_from_slice(&u32::from(rot).to_ne_bytes());
        uniform_bytes[12..16].copy_from_slice(&flags.to_ne_bytes());
        queue.write_buffer(&pipe.uniform_buf, 0, &uniform_bytes);

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("hdr-tonemap-encoder"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("hdr-tonemap-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: output.view(),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipe.pipeline);
            pass.set_bind_group(0, &source.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit(Some(encoder.finish()));

        Some((output.texture_id(), out_size))
    }
}

impl Drop for HdrImageGpu {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Converts an `f32` to an IEEE-754 binary16 (`f16`) bit pattern using round-to-nearest-even.
///
/// `NaN` is clamped to `+0.0` (`0x0000`), and `±Inf` or values overflowing the finite half-float
/// range are clamped to `±65504.0` (`0x7BFF` / `0xFBFF`) so hardware linear filtering never
/// propagates `NaN` or `Inf` across neighbouring texels.
fn f32_to_f16(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;

    if exp == 0xFF {
        // NaN -> +0.0; ±Inf -> ±65504.0
        return if mant != 0 {
            0x0000
        } else {
            sign | F16_MAX_FINITE_MAG
        };
    }

    let unbiased = exp - 127;
    if unbiased > 15 {
        return sign | F16_MAX_FINITE_MAG;
    }

    if unbiased >= -14 {
        let mut h_exp = (unbiased + 15) as u16;
        let lsb = (mant >> 13) & 1;
        let rounded = mant + 0x0FFF + lsb;
        let h_mant = if (rounded & 0x0080_0000) != 0 {
            h_exp += 1;
            if h_exp >= 31 {
                return sign | F16_MAX_FINITE_MAG;
            }
            0
        } else {
            (rounded >> 13) as u16
        };
        return sign | (h_exp << 10) | h_mant;
    }

    if unbiased >= -25 {
        let full_mant = mant | 0x0080_0000;
        let shift = (-1 - unbiased) as u32; // 14..=24
        let lsb = (full_mant >> shift) & 1;
        let half_minus_one = (1u32 << (shift - 1)) - 1;
        let h_mant = ((full_mant + half_minus_one + lsb) >> shift) as u16;
        return sign | h_mant;
    }

    sign
}

fn sanitize_f16_bits(bits: u16) -> u16 {
    if (bits & 0x7C00) == 0x7C00 {
        if (bits & 0x03FF) != 0 {
            0x0000
        } else {
            (bits & 0x8000) | F16_MAX_FINITE_MAG
        }
    } else {
        bits
    }
}

fn contains_non_finite_f16(raw: &[u8]) -> bool {
    raw.chunks_exact(2)
        .any(|c| (u16::from_ne_bytes([c[0], c[1]]) & 0x7C00) == 0x7C00)
}

fn sanitize_f16_bytes(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    for c in raw.chunks_exact(2) {
        let bits = sanitize_f16_bits(u16::from_ne_bytes([c[0], c[1]]));
        out.extend_from_slice(&bits.to_ne_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui_wgpu::wgpu::naga;

    #[test]
    fn hdr_tonemap_shader_validates() {
        let module = naga::front::wgsl::parse_str(include_str!("desktop_hdr_gpu.wgsl"))
            .expect("HDR WGSL shader should parse");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("HDR WGSL shader should validate");
    }

    #[test]
    fn f32_to_f16_standard_values() {
        assert_eq!(f32_to_f16(0.0), 0x0000);
        assert_eq!(f32_to_f16(-0.0), 0x8000);
        assert_eq!(f32_to_f16(1.0), 0x3C00);
        assert_eq!(f32_to_f16(-1.0), 0xBC00);
        assert_eq!(f32_to_f16(0.5), 0x3800);
        assert_eq!(f32_to_f16(2.0), 0x4000);
        assert_eq!(f32_to_f16(65504.0), 0x7BFF);
        assert_eq!(f32_to_f16(-65504.0), 0xFBFF);
    }

    #[test]
    fn f32_to_f16_subnormals_and_underflow() {
        // Smallest positive f16 normal: 2^-14 -> 0x0400
        assert_eq!(f32_to_f16(2.0f32.powi(-14)), 0x0400);
        // Largest f16 subnormal: (1023 / 1024) * 2^-14 -> 0x03FF
        assert_eq!(f32_to_f16((1023.0 / 1024.0) * 2.0f32.powi(-14)), 0x03FF);
        // Mid subnormal: 2^-15 -> 0x0200
        assert_eq!(f32_to_f16(2.0f32.powi(-15)), 0x0200);
        // Smallest positive f16 subnormal: 2^-24 -> 0x0001
        assert_eq!(f32_to_f16(2.0f32.powi(-24)), 0x0001);
        assert_eq!(f32_to_f16(-2.0f32.powi(-24)), 0x8001);
        // Exact halfway to 0x0001 (2^-25) rounds to even (0)
        assert_eq!(f32_to_f16(2.0f32.powi(-25)), 0x0000);
        // Strictly above halfway rounds up to 0x0001
        assert_eq!(f32_to_f16(2.0f32.powi(-25) * 1.1), 0x0001);
        // Deep underflow preserves sign of zero
        assert_eq!(f32_to_f16(1e-20), 0x0000);
        assert_eq!(f32_to_f16(-1e-20), 0x8000);
        assert_eq!(f32_to_f16(f32::MIN_POSITIVE), 0x0000);
    }

    #[test]
    fn f32_to_f16_clamps_overflow_inf_and_nan() {
        assert_eq!(f32_to_f16(65520.0), 0x7BFF);
        assert_eq!(f32_to_f16(100_000.0), 0x7BFF);
        assert_eq!(f32_to_f16(-100_000.0), 0xFBFF);
        assert_eq!(f32_to_f16(f32::INFINITY), 0x7BFF);
        assert_eq!(f32_to_f16(f32::NEG_INFINITY), 0xFBFF);
        assert_eq!(f32_to_f16(f32::NAN), 0x0000);
        assert_eq!(f32_to_f16(-f32::NAN), 0x0000);
    }

    #[test]
    fn sanitize_f16_bits_handles_specials() {
        assert_eq!(sanitize_f16_bits(0x3C00), 0x3C00);
        assert_eq!(sanitize_f16_bits(0x7C00), 0x7BFF);
        assert_eq!(sanitize_f16_bits(0xFC00), 0xFBFF);
        assert_eq!(sanitize_f16_bits(0x7E00), 0x0000);
        assert_eq!(sanitize_f16_bits(0xFE01), 0x0000);
    }
}
