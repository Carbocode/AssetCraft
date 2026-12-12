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
use craft::image_codecs::{ChannelLayout, Image, SampleType, f16};
use eframe::egui_wgpu::{RenderState, wgpu};

use crate::desktop_gpu_common::{
    GpuOutputTarget, build_fullscreen_pipeline, checked, create_linear_sampler, create_texture_2d,
    create_uniform_buffer, fit_edge, is_hardware_adapter, pack_u32x4, sampler_bgl_entry,
    shared_device_lost_flag, submit_fullscreen_pass, tex_bgl_entry, uniform_bgl_entry,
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

enum PreparedHdrBytes {
    Image(Box<Image>),
    Packed(Vec<u8>),
}

impl PreparedHdrBytes {
    fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Image(img) => img.data(),
            Self::Packed(bytes) => bytes.as_slice(),
        }
    }
}

/// CPU-decoded and `Rgba16Float`-packed HDR image ready for VRAM upload.
pub(crate) struct PreparedHdrImage {
    pub(crate) width: u32,
    pub(crate) height: u32,
    bytes: PreparedHdrBytes,
}

/// Packs a decoded `craft::image_codecs::Image` into finite `Rgba16Float` bytes off the UI thread.
pub(crate) fn prepare_hdr_image(image: Image) -> Option<PreparedHdrImage> {
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    let pixel_count = (width as usize).checked_mul(height as usize)?;
    let rgba16f_bytes_len = pixel_count.checked_mul(8)?;

    let bytes = match (image.layout(), image.sample_type()) {
        (ChannelLayout::Rgba, SampleType::F16) => {
            let raw = image.data();
            if raw.len() != rgba16f_bytes_len {
                return None;
            }
            if contains_non_finite_f16(raw) {
                PreparedHdrBytes::Packed(sanitize_f16_bytes(raw))
            } else {
                PreparedHdrBytes::Image(Box::new(image))
            }
        }
        (ChannelLayout::Rgb, SampleType::F16) => {
            let raw = image.data();
            if raw.len() != pixel_count.saturating_mul(6) {
                return None;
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
            PreparedHdrBytes::Packed(packed)
        }
        (ChannelLayout::Rgba, SampleType::F32) => {
            let raw = image.data();
            if raw.len() != pixel_count.saturating_mul(16) {
                return None;
            }
            let mut packed = Vec::with_capacity(rgba16f_bytes_len);
            for ch in raw.chunks_exact(4) {
                let v = f32::from_ne_bytes([ch[0], ch[1], ch[2], ch[3]]);
                packed.extend_from_slice(&f32_to_f16(v).to_ne_bytes());
            }
            PreparedHdrBytes::Packed(packed)
        }
        (ChannelLayout::Rgb, SampleType::F32) => {
            let raw = image.data();
            if raw.len() != pixel_count.saturating_mul(12) {
                return None;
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
            PreparedHdrBytes::Packed(packed)
        }
        _ => {
            let converted = image.converted(ChannelLayout::Rgba, SampleType::F16);
            let raw = converted.data();
            if raw.len() != rgba16f_bytes_len {
                return None;
            }
            if contains_non_finite_f16(raw) {
                PreparedHdrBytes::Packed(sanitize_f16_bytes(raw))
            } else {
                PreparedHdrBytes::Image(Box::new(converted.into_owned()))
            }
        }
    };

    Some(PreparedHdrImage {
        width,
        height,
        bytes,
    })
}

pub(crate) struct HdrImageGpu {
    state: RenderState,
    lost: Arc<AtomicBool>,
    pipeline: OnceLock<Option<HdrPipeline>>,
    source: Option<SourceTexture>,
    output: Option<GpuOutputTarget>,
    last_render: Option<(HdrViewParams, [u32; 2])>,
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
            last_render: None,
        })
    }

    fn pipeline(&self) -> Option<&HdrPipeline> {
        self.pipeline
            .get_or_init(|| checked(&self.state.device, || HdrPipeline::new(&self.state.device)))
            .as_ref()
    }

    pub(crate) fn clear(&mut self) {
        GpuOutputTarget::clear(&mut self.output, &self.state);
        self.source = None;
        self.last_render = None;
    }

    /// Uploads a pre-packed [`PreparedHdrImage`] into the resident `Rgba16Float` GPU texture.
    pub(crate) fn upload_prepared(&mut self, prepared: &PreparedHdrImage) -> bool {
        if self.lost.load(Ordering::Relaxed) {
            return false;
        }
        self.upload_rgba16f_bytes(prepared.width, prepared.height, prepared.bytes.as_bytes())
    }

    fn upload_rgba16f_bytes(&mut self, width: u32, height: u32, bytes: &[u8]) -> bool {
        let max_dim = self.state.device.limits().max_texture_dimension_2d;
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

        if self.pipeline().is_none() {
            return false;
        }
        let size = [width, height];
        let rebuild = self.source.as_ref().is_none_or(|s| s.size != size);
        let device = &self.state.device;
        let Some(pipe) = self.pipeline.get().and_then(Option::as_ref) else {
            return false;
        };

        if rebuild {
            let Some(new_source) = checked(device, || {
                let texture = create_texture_2d(
                    device,
                    "hdr-source-rgba16f",
                    size,
                    SOURCE_FORMAT,
                    wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    &[],
                );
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
                SourceTexture {
                    size,
                    texture,
                    bind_group,
                }
            }) else {
                return false;
            };
            self.source = Some(new_source);
        }

        let Some(source) = self.source.as_ref() else {
            return false;
        };
        let ok = checked(device, || {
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
        })
        .is_some();
        if ok {
            self.last_render = None;
        }
        ok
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

        let max_gpu_edge = self
            .state
            .device
            .limits()
            .max_texture_dimension_2d
            .min(MAX_HDR_EDGE);
        let out_size = fit_edge(disp_w, disp_h, max_edge, max_gpu_edge);

        let exposure = if params.exposure_ev.is_finite() {
            params.exposure_ev.clamp(-30.0, 30.0)
        } else {
            0.0
        };
        let normalized = HdrViewParams {
            exposure_ev: exposure,
            tonemap: params.tonemap,
            rotation: rot,
            show_checkerboard: params.show_checkerboard,
        };
        if self.last_render == Some((normalized, out_size))
            && let Some(output) = self.output.as_ref()
        {
            return Some((output.texture_id(), out_size));
        }

        let _ = self.pipeline()?;
        let _ = GpuOutputTarget::ensure(&mut self.output, &self.state, "hdr-rgba8-out", out_size)?;
        let pipe = self.pipeline.get()?.as_ref()?;
        let source = self.source.as_ref()?;
        let output = self.output.as_ref()?;

        let mut flags = FLAG_APPLY_SRGB_OETF;
        if params.show_checkerboard {
            flags |= FLAG_SHOW_CHECKERBOARD;
        }

        let uniform_bytes = pack_u32x4([
            exposure.to_bits(),
            params.tonemap.as_u32(),
            u32::from(rot),
            flags,
        ]);
        let device = &self.state.device;
        let queue = &self.state.queue;
        checked(device, || {
            queue.write_buffer(&pipe.uniform_buf, 0, &uniform_bytes);
            submit_fullscreen_pass(
                device,
                queue,
                "hdr-tonemap-pass",
                output.view(),
                wgpu::Color::TRANSPARENT,
                &pipe.pipeline,
                &source.bind_group,
            );
        })?;

        let texture_id = output.texture_id();
        self.last_render = Some((normalized, out_size));
        Some((texture_id, out_size))
    }
}

impl Drop for HdrImageGpu {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Converts an `f32` to a finite IEEE-754 binary16 (`f16`) bit pattern using
/// `craft::image_codecs::f16::from_f32`, clamping `NaN` to `+0.0` (`0x0000`) and `±Inf` /
/// overflow to `±65504.0` (`0x7BFF` / `0xFBFF`) so hardware linear filtering never propagates
/// non-finite values across neighbouring texels.
fn f32_to_f16(value: f32) -> u16 {
    sanitize_f16_bits(f16::from_f32(value).to_bits())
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
