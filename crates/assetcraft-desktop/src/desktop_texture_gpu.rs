//! Native GPU-compressed texture renderer (`wgpu`) for DDS, KTX 1.0, KTX2, and Basis Universal.
//!
//! Uploads block-compressed mip chains (BC1–BC7, ETC2/EAC, ASTC) directly into VRAM without
//! CPU RGBA decompression, and renders the requested mip level, channel visualization, normal-map
//! Z reconstruction, and HDR ACES Filmic tonemapping into an `egui`-registered `Rgba8Unorm`
//! target in a single fragment pass. Returns `None` cleanly whenever a GPU or compression feature
//! is unavailable so the CPU fallback path runs transparently.

#![deny(unsafe_code)]

use std::{
    ops::Range,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use assetcraft::Format;
use basisu::{DecodeFlags, SourceFormat, TargetFormat, Transcoder};
use craft::egui;
use eframe::egui_wgpu::{RenderState, wgpu};

use crate::desktop_gpu_common::{
    GpuOutputTarget, build_fullscreen_pipeline, checked, create_uniform_buffer, fit_edge,
    is_hardware_adapter, pack_u32x4, sampler_bgl_entry, shared_device_lost_flag,
    submit_fullscreen_pass, tex_bgl_entry, uniform_bgl_entry,
};
const MAX_OUTPUT_EDGE: u32 = 8192;
const MAX_KTX2_INFLATION_BYTES: u64 = 256 << 20;

const FLAG_FLIP_X: u32 = 1 << 0;
const FLAG_FLIP_Y: u32 = 1 << 1;
const FLAG_IS_HDR: u32 = 1 << 2;
const FLAG_IS_SRGB: u32 = 1 << 3;
const FLAG_FORCE_OPAQUE: u32 = 1 << 4;
const FLAG_IS_SNORM: u32 = 1 << 5;

const KTX1_MAGIC: [u8; 12] = [
    0xAB, 0x4B, 0x54, 0x58, 0x20, 0x31, 0x31, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TextureChannelMode {
    #[default]
    Rgba,
    Rgb,
    Red,
    Green,
    Blue,
    Alpha,
    NormalMap,
}

impl TextureChannelMode {
    fn as_u32(self) -> u32 {
        match self {
            Self::Rgba => 0,
            Self::Rgb => 1,
            Self::Red => 2,
            Self::Green => 3,
            Self::Blue => 4,
            Self::Alpha => 5,
            Self::NormalMap => 6,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TextureViewParams {
    pub mip_level: u32,
    pub channel_mode: TextureChannelMode,
    pub exposure_ev: f32,
}

impl Default for TextureViewParams {
    fn default() -> Self {
        Self {
            mip_level: 0,
            channel_mode: TextureChannelMode::Rgba,
            exposure_ev: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GpuTextureInfo {
    pub width: u32,
    pub height: u32,
    pub mip_count: u32,
    pub format_label: &'static str,
    pub is_hdr: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CompressedFormatSpec {
    wgpu_format: wgpu::TextureFormat,
    label: &'static str,
    is_hdr: bool,
    force_opaque: bool,
    is_snorm: bool,
}

impl CompressedFormatSpec {
    const fn new(wgpu_format: wgpu::TextureFormat, label: &'static str) -> Self {
        Self {
            wgpu_format,
            label,
            is_hdr: false,
            force_opaque: false,
            is_snorm: false,
        }
    }

    const fn opaque(mut self) -> Self {
        self.force_opaque = true;
        self
    }

    const fn hdr(mut self) -> Self {
        self.is_hdr = true;
        self
    }

    const fn snorm(mut self) -> Self {
        self.is_snorm = true;
        self
    }

    const fn astc(block: wgpu::AstcBlock, channel: wgpu::AstcChannel, label: &'static str) -> Self {
        Self::new(wgpu::TextureFormat::Astc { block, channel }, label)
    }
}

enum MipPayload<'a> {
    Borrowed(&'a [u8]),
    Owned(Vec<u8>),
}

impl MipPayload<'_> {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Borrowed(slice) => slice,
            Self::Owned(vec) => vec.as_slice(),
        }
    }
}

struct ParsedCompressedTexture<'a> {
    width: u32,
    height: u32,
    spec: CompressedFormatSpec,
    flip_x: bool,
    flip_y: bool,
    mips: Vec<MipPayload<'a>>,
}

enum OwnedMipData {
    Range(Range<usize>),
    Owned(Vec<u8>),
}

/// CPU-parsed (and for Basis/KTX2-Basis, transcoded) compressed texture ready for VRAM upload.
pub(crate) struct PreparedCompressedTexture {
    source_bytes: Vec<u8>,
    width: u32,
    height: u32,
    spec: CompressedFormatSpec,
    flip_x: bool,
    flip_y: bool,
    mips: Vec<OwnedMipData>,
}

impl PreparedCompressedTexture {
    fn mip_slice<'a>(&'a self, mip: &'a OwnedMipData) -> Option<&'a [u8]> {
        match mip {
            OwnedMipData::Range(range) => self.source_bytes.get(range.clone()),
            OwnedMipData::Owned(vec) => Some(vec.as_slice()),
        }
    }
}

/// Parses and validates a compressed texture (and transcodes Basis payloads) off the UI thread.
pub(crate) fn prepare_compressed(
    bytes: Vec<u8>,
    format: Format,
    features: wgpu::Features,
    max_dim: u32,
) -> Option<PreparedCompressedTexture> {
    let base_ptr = bytes.as_ptr() as usize;
    let (width, height, spec, flip_x, flip_y, uses_source, mips) = {
        let parsed = parse_for_format(&bytes, format, features, max_dim)?;
        let wgpu_format = parsed.spec.wgpu_format;
        if !features.contains(wgpu_format.required_features()) {
            return None;
        }
        let (bw, bh) = wgpu_format.block_dimensions();
        let _block_bytes = wgpu_format.block_copy_size(None)?;
        if parsed.width == 0
            || parsed.height == 0
            || parsed.width > max_dim
            || parsed.height > max_dim
            || !parsed.width.is_multiple_of(bw)
            || !parsed.height.is_multiple_of(bh)
            || parsed.mips.is_empty()
        {
            return None;
        }
        let max_mips = max_mip_count(parsed.width, parsed.height);
        let mip_count = (parsed.mips.len() as u32).min(max_mips);
        if mip_count == 0 {
            return None;
        }

        let mut uses_source = false;
        let mut mips = Vec::with_capacity(mip_count as usize);
        for mip in parsed.mips.into_iter().take(mip_count as usize) {
            match mip {
                MipPayload::Borrowed(slice) => {
                    let start = (slice.as_ptr() as usize).checked_sub(base_ptr)?;
                    let end = start.checked_add(slice.len())?;
                    if end > bytes.len() {
                        return None;
                    }
                    uses_source = true;
                    mips.push(OwnedMipData::Range(start..end));
                }
                MipPayload::Owned(vec) => mips.push(OwnedMipData::Owned(vec)),
            }
        }
        (
            parsed.width,
            parsed.height,
            parsed.spec,
            parsed.flip_x,
            parsed.flip_y,
            uses_source,
            mips,
        )
    };

    Some(PreparedCompressedTexture {
        source_bytes: if uses_source { bytes } else { Vec::new() },
        width,
        height,
        spec,
        flip_x,
        flip_y,
        mips,
    })
}

fn parse_for_format<'a>(
    bytes: &'a [u8],
    format: Format,
    features: wgpu::Features,
    max_dim: u32,
) -> Option<ParsedCompressedTexture<'a>> {
    match format {
        Format::Dds => parse_dds(bytes),
        Format::Ktx => parse_ktx1(bytes),
        Format::Ktx2 => parse_ktx2(bytes, features, max_dim),
        Format::Basis => parse_basis(bytes, features, max_dim, false, false),
        _ => None,
    }
}

struct TexturePipeline {
    pipeline: wgpu::RenderPipeline,
    bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform_buf: wgpu::Buffer,
}

impl TexturePipeline {
    fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("texture-compressed-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("desktop_texture_gpu.wgsl").into()),
        });

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("texture-compressed-bgl"),
            entries: &[
                uniform_bgl_entry(0),
                sampler_bgl_entry(1),
                tex_bgl_entry(2, wgpu::TextureSampleType::Float { filterable: true }),
            ],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("texture-compressed-layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });

        let pipeline = build_fullscreen_pipeline(
            device,
            "texture-compressed-pipeline",
            &layout,
            &shader,
            "fs_main",
        );

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("texture-compressed-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        let uniform_buf = create_uniform_buffer(device, "texture-compressed-uniforms", 16);

        Self {
            pipeline,
            bgl,
            sampler,
            uniform_buf,
        }
    }
}

struct LoadedSource {
    info: GpuTextureInfo,
    base_flags: u32,
    _texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

pub(crate) struct TextureGpu {
    state: RenderState,
    lost: Arc<AtomicBool>,
    pipeline: OnceLock<Option<TexturePipeline>>,
    source: Option<LoadedSource>,
    output: Option<GpuOutputTarget>,
    last_render: Option<(TextureViewParams, [u32; 2])>,
}

impl TextureGpu {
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

    pub(crate) fn capabilities(&self) -> Option<(wgpu::Features, u32)> {
        if self.lost.load(Ordering::Relaxed) {
            return None;
        }
        Some((
            self.state.device.features(),
            self.state.device.limits().max_texture_dimension_2d,
        ))
    }

    fn pipeline(&self) -> Option<&TexturePipeline> {
        self.pipeline
            .get_or_init(|| {
                checked(&self.state.device, || {
                    TexturePipeline::new(&self.state.device)
                })
            })
            .as_ref()
    }

    pub(crate) fn clear(&mut self) {
        GpuOutputTarget::clear(&mut self.output, &self.state);
        self.source = None;
        self.last_render = None;
    }

    /// Uploads a pre-parsed [`PreparedCompressedTexture`] directly to VRAM.
    pub(crate) fn upload_prepared(
        &mut self,
        prepared: PreparedCompressedTexture,
    ) -> Option<GpuTextureInfo> {
        if self.lost.load(Ordering::Relaxed) {
            return None;
        }
        let mut mips = Vec::with_capacity(prepared.mips.len());
        for mip in &prepared.mips {
            mips.push(MipPayload::Borrowed(prepared.mip_slice(mip)?));
        }
        let parsed = ParsedCompressedTexture {
            width: prepared.width,
            height: prepared.height,
            spec: prepared.spec,
            flip_x: prepared.flip_x,
            flip_y: prepared.flip_y,
            mips,
        };
        self.upload_parsed(&parsed)
    }

    /// Parses a DDS, KTX 1.0, KTX2, or Basis Universal asset and uploads all valid compressed
    /// mip levels directly to VRAM. Returns `None` if the format is not block-compressed, the
    /// active GPU lacks the required compression feature, or the dimensions are incompatible with
    /// hardware block-compressed upload so the caller can fall back to CPU decoding.
    #[allow(dead_code)]
    pub(crate) fn load_compressed(
        &mut self,
        bytes: &[u8],
        format: Format,
    ) -> Option<GpuTextureInfo> {
        if self.lost.load(Ordering::Relaxed) {
            return None;
        }
        let (features, max_dim) = self.capabilities()?;
        let parsed = parse_for_format(bytes, format, features, max_dim)?;
        self.upload_parsed(&parsed)
    }

    fn upload_parsed(&mut self, parsed: &ParsedCompressedTexture<'_>) -> Option<GpuTextureInfo> {
        let device = &self.state.device;
        let queue = &self.state.queue;
        let features = device.features();
        let max_dim = device.limits().max_texture_dimension_2d;

        let wgpu_format = parsed.spec.wgpu_format;
        if !features.contains(wgpu_format.required_features()) {
            return None;
        }

        let (bw, bh) = wgpu_format.block_dimensions();
        let block_bytes = wgpu_format.block_copy_size(None)?;
        if parsed.width == 0
            || parsed.height == 0
            || parsed.width > max_dim
            || parsed.height > max_dim
            || !parsed.width.is_multiple_of(bw)
            || !parsed.height.is_multiple_of(bh)
            || parsed.mips.is_empty()
        {
            return None;
        }

        let max_mips = max_mip_count(parsed.width, parsed.height);
        let mip_count = (parsed.mips.len() as u32).min(max_mips);
        if mip_count == 0 {
            return None;
        }

        let pipe = self.pipeline()?;
        let (texture, bind_group) = checked(device, || {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("texture-compressed-src"),
                size: wgpu::Extent3d {
                    width: parsed.width,
                    height: parsed.height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: mip_count,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu_format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });

            for (level_idx, mip) in parsed.mips.iter().take(mip_count as usize).enumerate() {
                let level = level_idx as u32;
                let (mip_w, mip_h) = mip_dimensions(parsed.width, parsed.height, level);
                let blocks_x = mip_w.div_ceil(bw);
                let blocks_y = mip_h.div_ceil(bh);
                let bytes_per_row = blocks_x.checked_mul(block_bytes)?;
                let expected_len = (bytes_per_row as usize).checked_mul(blocks_y as usize)?;
                let data = mip.as_slice().get(..expected_len)?;

                let phys_w = mip_w.next_multiple_of(bw);
                let phys_h = mip_h.next_multiple_of(bh);

                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture,
                        mip_level: level,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    data,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(bytes_per_row),
                        rows_per_image: Some(blocks_y),
                    },
                    wgpu::Extent3d {
                        width: phys_w,
                        height: phys_h,
                        depth_or_array_layers: 1,
                    },
                );
            }

            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("texture-compressed-bg"),
                layout: &pipe.bgl,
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
            Some((texture, bind_group))
        })??;

        let mut base_flags = 0u32;
        if parsed.flip_x {
            base_flags |= FLAG_FLIP_X;
        }
        if parsed.flip_y {
            base_flags |= FLAG_FLIP_Y;
        }
        if parsed.spec.is_hdr {
            base_flags |= FLAG_IS_HDR;
        }
        if wgpu_format.is_srgb() {
            base_flags |= FLAG_IS_SRGB;
        }
        if parsed.spec.force_opaque {
            base_flags |= FLAG_FORCE_OPAQUE;
        }
        if parsed.spec.is_snorm {
            base_flags |= FLAG_IS_SNORM;
        }

        let info = GpuTextureInfo {
            width: parsed.width,
            height: parsed.height,
            mip_count,
            format_label: parsed.spec.label,
            is_hdr: parsed.spec.is_hdr,
        };

        self.source = Some(LoadedSource {
            info,
            base_flags,
            _texture: texture,
            bind_group,
        });
        self.last_render = None;

        Some(info)
    }

    /// Re-renders the currently loaded compressed texture with updated mip level, channel mode,
    /// or HDR exposure without re-uploading any texture blocks.
    pub(crate) fn render(
        &mut self,
        params: TextureViewParams,
        max_edge: u32,
    ) -> Option<(egui::TextureId, [u32; 2])> {
        if self.lost.load(Ordering::Relaxed) {
            return None;
        }
        let source = self.source.as_ref()?;
        let max_dim = self
            .state
            .device
            .limits()
            .max_texture_dimension_2d
            .min(MAX_OUTPUT_EDGE);
        let out_size = fit_edge(source.info.width, source.info.height, max_edge, max_dim);

        let clamped_mip = params
            .mip_level
            .min(source.info.mip_count.saturating_sub(1));
        let exposure_ev = if params.exposure_ev.is_finite() {
            params.exposure_ev
        } else {
            0.0
        };
        let normalized = TextureViewParams {
            mip_level: clamped_mip,
            channel_mode: params.channel_mode,
            exposure_ev,
        };
        if self.last_render == Some((normalized, out_size))
            && let Some(output) = self.output.as_ref()
        {
            return Some((output.texture_id(), out_size));
        }

        let _ = self.pipeline()?;
        let _ = GpuOutputTarget::ensure(
            &mut self.output,
            &self.state,
            "texture-compressed-out",
            out_size,
        )?;
        let pipe = self.pipeline.get()?.as_ref()?;
        let source = self.source.as_ref()?;
        let output = self.output.as_ref()?;

        let uniform_bytes = pack_u32x4([
            (clamped_mip as f32).to_bits(),
            params.channel_mode.as_u32(),
            exposure_ev.to_bits(),
            source.base_flags,
        ]);
        let device = &self.state.device;
        let queue = &self.state.queue;
        checked(device, || {
            queue.write_buffer(&pipe.uniform_buf, 0, &uniform_bytes);
            submit_fullscreen_pass(
                device,
                queue,
                "texture-compressed-pass",
                output.view(),
                wgpu::Color::BLACK,
                &pipe.pipeline,
                &source.bind_group,
            );
        })?;

        let texture_id = output.texture_id();
        self.last_render = Some((normalized, out_size));
        Some((texture_id, out_size))
    }
}

impl Drop for TextureGpu {
    fn drop(&mut self) {
        self.clear();
    }
}

fn max_mip_count(width: u32, height: u32) -> u32 {
    let max_dim = width.max(height);
    if max_dim == 0 { 0 } else { max_dim.ilog2() + 1 }
}

fn mip_dimensions(width: u32, height: u32, level: u32) -> (u32, u32) {
    let shift = level.min(31);
    ((width >> shift).max(1), (height >> shift).max(1))
}

fn compressed_mip_byte_size(
    width: u32,
    height: u32,
    level: u32,
    format: wgpu::TextureFormat,
) -> Option<usize> {
    let (mip_w, mip_h) = mip_dimensions(width, height, level);
    let (bw, bh) = format.block_dimensions();
    let block_bytes = format.block_copy_size(None)? as usize;
    let blocks_x = mip_w.div_ceil(bw) as usize;
    let blocks_y = mip_h.div_ceil(bh) as usize;
    blocks_x.checked_mul(blocks_y)?.checked_mul(block_bytes)
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

// ---------------------------------------------------------------------------
// DDS parser (legacy FourCC + DX10 extended header)
// ---------------------------------------------------------------------------

fn dds_fourcc_format(fourcc: &[u8; 4]) -> Option<CompressedFormatSpec> {
    use wgpu::TextureFormat as Tf;
    Some(match fourcc {
        b"DXT1" => CompressedFormatSpec::new(Tf::Bc1RgbaUnorm, "BC1 (DXT1)"),
        b"DXT2" | b"DXT3" => CompressedFormatSpec::new(Tf::Bc2RgbaUnorm, "BC2 (DXT3)"),
        b"DXT4" | b"DXT5" => CompressedFormatSpec::new(Tf::Bc3RgbaUnorm, "BC3 (DXT5)"),
        b"ATI1" | b"BC4U" => CompressedFormatSpec::new(Tf::Bc4RUnorm, "BC4").opaque(),
        b"BC4S" => CompressedFormatSpec::new(Tf::Bc4RSnorm, "BC4 SNORM")
            .opaque()
            .snorm(),
        b"ATI2" | b"BC5U" => CompressedFormatSpec::new(Tf::Bc5RgUnorm, "BC5").opaque(),
        b"BC5S" => CompressedFormatSpec::new(Tf::Bc5RgSnorm, "BC5 SNORM")
            .opaque()
            .snorm(),
        _ => return None,
    })
}

fn dxgi_format_spec(dxgi_format: u32) -> Option<CompressedFormatSpec> {
    use wgpu::TextureFormat as Tf;
    Some(match dxgi_format {
        70 | 71 => CompressedFormatSpec::new(Tf::Bc1RgbaUnorm, "BC1"),
        72 => CompressedFormatSpec::new(Tf::Bc1RgbaUnormSrgb, "BC1 sRGB"),
        73 | 74 => CompressedFormatSpec::new(Tf::Bc2RgbaUnorm, "BC2"),
        75 => CompressedFormatSpec::new(Tf::Bc2RgbaUnormSrgb, "BC2 sRGB"),
        76 | 77 => CompressedFormatSpec::new(Tf::Bc3RgbaUnorm, "BC3"),
        78 => CompressedFormatSpec::new(Tf::Bc3RgbaUnormSrgb, "BC3 sRGB"),
        79 | 80 => CompressedFormatSpec::new(Tf::Bc4RUnorm, "BC4").opaque(),
        81 => CompressedFormatSpec::new(Tf::Bc4RSnorm, "BC4 SNORM")
            .opaque()
            .snorm(),
        82 | 83 => CompressedFormatSpec::new(Tf::Bc5RgUnorm, "BC5").opaque(),
        84 => CompressedFormatSpec::new(Tf::Bc5RgSnorm, "BC5 SNORM")
            .opaque()
            .snorm(),
        94 | 95 => CompressedFormatSpec::new(Tf::Bc6hRgbUfloat, "BC6H (UF16)")
            .hdr()
            .opaque(),
        96 => CompressedFormatSpec::new(Tf::Bc6hRgbFloat, "BC6H (SF16)")
            .hdr()
            .opaque(),
        97 | 98 => CompressedFormatSpec::new(Tf::Bc7RgbaUnorm, "BC7"),
        99 => CompressedFormatSpec::new(Tf::Bc7RgbaUnormSrgb, "BC7 sRGB"),
        _ => return None,
    })
}

fn parse_dds(bytes: &[u8]) -> Option<ParsedCompressedTexture<'_>> {
    if bytes.get(..4) != Some(b"DDS ") || bytes.len() < 128 {
        return None;
    }
    let header_size = read_u32_le(bytes, 4)?;
    if header_size != 124 {
        return None;
    }
    let flags = read_u32_le(bytes, 8)?;
    let height = read_u32_le(bytes, 12)?;
    let width = read_u32_le(bytes, 16)?;
    if width == 0 || height == 0 {
        return None;
    }
    let raw_mips = read_u32_le(bytes, 28)?;
    let declared_mips = if (flags & 0x20000) != 0 && raw_mips > 0 {
        raw_mips
    } else {
        1
    };

    let pf_flags = read_u32_le(bytes, 80)?;
    if (pf_flags & 0x4) == 0 {
        // Not a FourCC compressed format.
        return None;
    }
    let fourcc: [u8; 4] = bytes.get(84..88)?.try_into().ok()?;

    let (spec, data_offset) = if &fourcc == b"DX10" {
        if bytes.len() < 148 {
            return None;
        }
        let dxgi_format = read_u32_le(bytes, 128)?;
        let resource_dim = read_u32_le(bytes, 132)?;
        if resource_dim != 3 {
            // Only 2D textures (D3D10_RESOURCE_DIMENSION_TEXTURE2D = 3).
            return None;
        }
        (dxgi_format_spec(dxgi_format)?, 148usize)
    } else {
        (dds_fourcc_format(&fourcc)?, 128usize)
    };

    let mip_limit = declared_mips.min(max_mip_count(width, height));
    let mut mips = Vec::with_capacity(mip_limit as usize);
    let mut offset = data_offset;
    for level in 0..mip_limit {
        let size = compressed_mip_byte_size(width, height, level, spec.wgpu_format)?;
        let end = offset.checked_add(size)?;
        let Some(slice) = bytes.get(offset..end) else {
            break;
        };
        mips.push(MipPayload::Borrowed(slice));
        offset = end;
    }
    if mips.is_empty() {
        return None;
    }

    Some(ParsedCompressedTexture {
        width,
        height,
        spec,
        flip_x: false,
        flip_y: false,
        mips,
    })
}

// ---------------------------------------------------------------------------
// KTX 1.0 parser (OpenGL internal formats: BC1-BC7, ETC2/EAC, ASTC)
// ---------------------------------------------------------------------------

fn gl_compressed_format_spec(gl_internal_format: u32) -> Option<CompressedFormatSpec> {
    use wgpu::{AstcBlock as Ab, AstcChannel as Ac, TextureFormat as Tf};
    Some(match gl_internal_format {
        // S3TC / BC1-BC3
        0x83F0 => CompressedFormatSpec::new(Tf::Bc1RgbaUnorm, "BC1 (RGB)").opaque(),
        0x8C4C => CompressedFormatSpec::new(Tf::Bc1RgbaUnormSrgb, "BC1 sRGB (RGB)").opaque(),
        0x83F1 => CompressedFormatSpec::new(Tf::Bc1RgbaUnorm, "BC1 (RGBA)"),
        0x8C4D => CompressedFormatSpec::new(Tf::Bc1RgbaUnormSrgb, "BC1 sRGB (RGBA)"),
        0x83F2 => CompressedFormatSpec::new(Tf::Bc2RgbaUnorm, "BC2"),
        0x8C4E => CompressedFormatSpec::new(Tf::Bc2RgbaUnormSrgb, "BC2 sRGB"),
        0x83F3 => CompressedFormatSpec::new(Tf::Bc3RgbaUnorm, "BC3"),
        0x8C4F => CompressedFormatSpec::new(Tf::Bc3RgbaUnormSrgb, "BC3 sRGB"),
        // RGTC / BC4-BC5
        0x8DBB => CompressedFormatSpec::new(Tf::Bc4RUnorm, "BC4").opaque(),
        0x8DBC => CompressedFormatSpec::new(Tf::Bc4RSnorm, "BC4 SNORM")
            .opaque()
            .snorm(),
        0x8DBD => CompressedFormatSpec::new(Tf::Bc5RgUnorm, "BC5").opaque(),
        0x8DBE => CompressedFormatSpec::new(Tf::Bc5RgSnorm, "BC5 SNORM")
            .opaque()
            .snorm(),
        // BPTC / BC6H-BC7
        0x8E8E => CompressedFormatSpec::new(Tf::Bc6hRgbFloat, "BC6H (SF16)")
            .hdr()
            .opaque(),
        0x8E8F => CompressedFormatSpec::new(Tf::Bc6hRgbUfloat, "BC6H (UF16)")
            .hdr()
            .opaque(),
        0x8E8C => CompressedFormatSpec::new(Tf::Bc7RgbaUnorm, "BC7"),
        0x8E8D => CompressedFormatSpec::new(Tf::Bc7RgbaUnormSrgb, "BC7 sRGB"),
        // ETC2 / EAC
        0x9274 => CompressedFormatSpec::new(Tf::Etc2Rgb8Unorm, "ETC2 RGB8").opaque(),
        0x9275 => CompressedFormatSpec::new(Tf::Etc2Rgb8UnormSrgb, "ETC2 sRGB8").opaque(),
        0x9276 => CompressedFormatSpec::new(Tf::Etc2Rgb8A1Unorm, "ETC2 RGB8A1"),
        0x9277 => CompressedFormatSpec::new(Tf::Etc2Rgb8A1UnormSrgb, "ETC2 sRGB8A1"),
        0x9278 => CompressedFormatSpec::new(Tf::Etc2Rgba8Unorm, "ETC2 RGBA8"),
        0x9279 => CompressedFormatSpec::new(Tf::Etc2Rgba8UnormSrgb, "ETC2 sRGB8A8"),
        0x9270 => CompressedFormatSpec::new(Tf::EacR11Unorm, "EAC R11").opaque(),
        0x9271 => CompressedFormatSpec::new(Tf::EacR11Snorm, "EAC R11 SNORM")
            .opaque()
            .snorm(),
        0x9272 => CompressedFormatSpec::new(Tf::EacRg11Unorm, "EAC RG11").opaque(),
        0x9273 => CompressedFormatSpec::new(Tf::EacRg11Snorm, "EAC RG11 SNORM")
            .opaque()
            .snorm(),
        // ASTC LDR UNORM
        0x93B0 => CompressedFormatSpec::astc(Ab::B4x4, Ac::Unorm, "ASTC 4x4"),
        0x93B1 => CompressedFormatSpec::astc(Ab::B5x4, Ac::Unorm, "ASTC 5x4"),
        0x93B2 => CompressedFormatSpec::astc(Ab::B5x5, Ac::Unorm, "ASTC 5x5"),
        0x93B3 => CompressedFormatSpec::astc(Ab::B6x5, Ac::Unorm, "ASTC 6x5"),
        0x93B4 => CompressedFormatSpec::astc(Ab::B6x6, Ac::Unorm, "ASTC 6x6"),
        0x93B5 => CompressedFormatSpec::astc(Ab::B8x5, Ac::Unorm, "ASTC 8x5"),
        0x93B6 => CompressedFormatSpec::astc(Ab::B8x6, Ac::Unorm, "ASTC 8x6"),
        0x93B7 => CompressedFormatSpec::astc(Ab::B8x8, Ac::Unorm, "ASTC 8x8"),
        0x93B8 => CompressedFormatSpec::astc(Ab::B10x5, Ac::Unorm, "ASTC 10x5"),
        0x93B9 => CompressedFormatSpec::astc(Ab::B10x6, Ac::Unorm, "ASTC 10x6"),
        0x93BA => CompressedFormatSpec::astc(Ab::B10x8, Ac::Unorm, "ASTC 10x8"),
        0x93BB => CompressedFormatSpec::astc(Ab::B10x10, Ac::Unorm, "ASTC 10x10"),
        0x93BC => CompressedFormatSpec::astc(Ab::B12x10, Ac::Unorm, "ASTC 12x10"),
        0x93BD => CompressedFormatSpec::astc(Ab::B12x12, Ac::Unorm, "ASTC 12x12"),
        // ASTC LDR sRGB
        0x93D0 => CompressedFormatSpec::astc(Ab::B4x4, Ac::UnormSrgb, "ASTC 4x4 sRGB"),
        0x93D1 => CompressedFormatSpec::astc(Ab::B5x4, Ac::UnormSrgb, "ASTC 5x4 sRGB"),
        0x93D2 => CompressedFormatSpec::astc(Ab::B5x5, Ac::UnormSrgb, "ASTC 5x5 sRGB"),
        0x93D3 => CompressedFormatSpec::astc(Ab::B6x5, Ac::UnormSrgb, "ASTC 6x5 sRGB"),
        0x93D4 => CompressedFormatSpec::astc(Ab::B6x6, Ac::UnormSrgb, "ASTC 6x6 sRGB"),
        0x93D5 => CompressedFormatSpec::astc(Ab::B8x5, Ac::UnormSrgb, "ASTC 8x5 sRGB"),
        0x93D6 => CompressedFormatSpec::astc(Ab::B8x6, Ac::UnormSrgb, "ASTC 8x6 sRGB"),
        0x93D7 => CompressedFormatSpec::astc(Ab::B8x8, Ac::UnormSrgb, "ASTC 8x8 sRGB"),
        0x93D8 => CompressedFormatSpec::astc(Ab::B10x5, Ac::UnormSrgb, "ASTC 10x5 sRGB"),
        0x93D9 => CompressedFormatSpec::astc(Ab::B10x6, Ac::UnormSrgb, "ASTC 10x6 sRGB"),
        0x93DA => CompressedFormatSpec::astc(Ab::B10x8, Ac::UnormSrgb, "ASTC 10x8 sRGB"),
        0x93DB => CompressedFormatSpec::astc(Ab::B10x10, Ac::UnormSrgb, "ASTC 10x10 sRGB"),
        0x93DC => CompressedFormatSpec::astc(Ab::B12x10, Ac::UnormSrgb, "ASTC 12x10 sRGB"),
        0x93DD => CompressedFormatSpec::astc(Ab::B12x12, Ac::UnormSrgb, "ASTC 12x12 sRGB"),
        _ => return None,
    })
}

fn parse_ktx1_orientation(mut data: &[u8], endian: fn([u8; 4]) -> u32) -> (bool, bool) {
    while let Some((length, rest)) = data.split_first_chunk::<4>() {
        let size = endian(*length) as usize;
        let Some(value) = rest.get(..size) else {
            break;
        };
        if let Some(raw) = value.strip_prefix(b"KTXorientation\0") {
            return (
                raw.windows(3).any(|part| part == b"S=l"),
                raw.windows(3).any(|part| part == b"T=u"),
            );
        }
        let Some(next) = size
            .checked_next_multiple_of(4)
            .and_then(|skip| rest.get(skip..))
        else {
            break;
        };
        data = next;
    }
    (false, false)
}

fn parse_ktx1(bytes: &[u8]) -> Option<ParsedCompressedTexture<'_>> {
    let header = bytes.get(..64)?;
    if header.get(..12) != Some(KTX1_MAGIC.as_slice()) {
        return None;
    }
    let endian: fn([u8; 4]) -> u32 = match &header[12..16] {
        [1, 2, 3, 4] => u32::from_le_bytes,
        [4, 3, 2, 1] => u32::from_be_bytes,
        _ => return None,
    };
    let field = |offset: usize| -> u32 { endian(std::array::from_fn(|i| header[offset + i])) };

    let gl_type = field(16);
    if gl_type != 0 {
        // Uncompressed KTX1 is handled by the CPU path.
        return None;
    }

    let spec = gl_compressed_format_spec(field(28))?;
    let width = field(36);
    let height = field(40).max(1);
    if width == 0 {
        return None;
    }
    let raw_array_elements = field(48);
    let raw_faces = field(52);
    let declared_mips = field(56).max(1);
    let metadata_len = field(60) as usize;
    let base = 64usize.checked_add(metadata_len)?;
    if base > bytes.len() {
        return None;
    }
    let (flip_x, flip_y) = parse_ktx1_orientation(&bytes[64..base], endian);

    let mip_limit = declared_mips.min(max_mip_count(width, height));
    let is_non_array_cubemap = raw_array_elements == 0 && raw_faces == 6;

    let mut mips = Vec::with_capacity(mip_limit as usize);
    let mut offset = base;
    for level in 0..mip_limit {
        let size_bytes: [u8; 4] = match bytes.get(offset..offset + 4) {
            Some(s) => s.try_into().ok()?,
            None => break,
        };
        let image_size = endian(size_bytes) as usize;
        let expected_mip = compressed_mip_byte_size(width, height, level, spec.wgpu_format)?;
        if image_size < expected_mip {
            break;
        }
        let data_start = offset.checked_add(4)?;
        let Some(slice) = bytes.get(data_start..data_start.checked_add(expected_mip)?) else {
            break;
        };
        mips.push(MipPayload::Borrowed(slice));

        let Some(padded) = image_size.checked_next_multiple_of(4) else {
            break;
        };
        let level_stride = if is_non_array_cubemap {
            match padded.checked_mul(6) {
                Some(total) => total,
                None => break,
            }
        } else {
            padded
        };
        let Some(next_offset) = data_start.checked_add(level_stride) else {
            break;
        };
        offset = next_offset;
    }

    if mips.is_empty() {
        return None;
    }

    Some(ParsedCompressedTexture {
        width,
        height,
        spec,
        flip_x,
        flip_y,
        mips,
    })
}

// ---------------------------------------------------------------------------
// KTX2 parser (Vulkan BC1-BC7, ETC2/EAC, ASTC, plus Basis Universal payload)
// ---------------------------------------------------------------------------

fn vk_compressed_format_spec(format: ktx2::Format) -> Option<CompressedFormatSpec> {
    use ktx2::Format as Vk;
    use wgpu::{AstcBlock as Ab, AstcChannel as Ac, TextureFormat as Tf};
    Some(match format {
        // BC1-BC7
        Vk::BC1_RGB_UNORM_BLOCK => {
            CompressedFormatSpec::new(Tf::Bc1RgbaUnorm, "BC1 (RGB)").opaque()
        }
        Vk::BC1_RGB_SRGB_BLOCK => {
            CompressedFormatSpec::new(Tf::Bc1RgbaUnormSrgb, "BC1 sRGB (RGB)").opaque()
        }
        Vk::BC1_RGBA_UNORM_BLOCK => CompressedFormatSpec::new(Tf::Bc1RgbaUnorm, "BC1 (RGBA)"),
        Vk::BC1_RGBA_SRGB_BLOCK => {
            CompressedFormatSpec::new(Tf::Bc1RgbaUnormSrgb, "BC1 sRGB (RGBA)")
        }
        Vk::BC2_UNORM_BLOCK => CompressedFormatSpec::new(Tf::Bc2RgbaUnorm, "BC2"),
        Vk::BC2_SRGB_BLOCK => CompressedFormatSpec::new(Tf::Bc2RgbaUnormSrgb, "BC2 sRGB"),
        Vk::BC3_UNORM_BLOCK => CompressedFormatSpec::new(Tf::Bc3RgbaUnorm, "BC3"),
        Vk::BC3_SRGB_BLOCK => CompressedFormatSpec::new(Tf::Bc3RgbaUnormSrgb, "BC3 sRGB"),
        Vk::BC4_UNORM_BLOCK => CompressedFormatSpec::new(Tf::Bc4RUnorm, "BC4").opaque(),
        Vk::BC4_SNORM_BLOCK => CompressedFormatSpec::new(Tf::Bc4RSnorm, "BC4 SNORM")
            .opaque()
            .snorm(),
        Vk::BC5_UNORM_BLOCK => CompressedFormatSpec::new(Tf::Bc5RgUnorm, "BC5").opaque(),
        Vk::BC5_SNORM_BLOCK => CompressedFormatSpec::new(Tf::Bc5RgSnorm, "BC5 SNORM")
            .opaque()
            .snorm(),
        Vk::BC6H_UFLOAT_BLOCK => CompressedFormatSpec::new(Tf::Bc6hRgbUfloat, "BC6H (UF16)")
            .hdr()
            .opaque(),
        Vk::BC6H_SFLOAT_BLOCK => CompressedFormatSpec::new(Tf::Bc6hRgbFloat, "BC6H (SF16)")
            .hdr()
            .opaque(),
        Vk::BC7_UNORM_BLOCK => CompressedFormatSpec::new(Tf::Bc7RgbaUnorm, "BC7"),
        Vk::BC7_SRGB_BLOCK => CompressedFormatSpec::new(Tf::Bc7RgbaUnormSrgb, "BC7 sRGB"),
        // ETC2 / EAC
        Vk::ETC2_R8G8B8_UNORM_BLOCK => {
            CompressedFormatSpec::new(Tf::Etc2Rgb8Unorm, "ETC2 RGB8").opaque()
        }
        Vk::ETC2_R8G8B8_SRGB_BLOCK => {
            CompressedFormatSpec::new(Tf::Etc2Rgb8UnormSrgb, "ETC2 sRGB8").opaque()
        }
        Vk::ETC2_R8G8B8A1_UNORM_BLOCK => {
            CompressedFormatSpec::new(Tf::Etc2Rgb8A1Unorm, "ETC2 RGB8A1")
        }
        Vk::ETC2_R8G8B8A1_SRGB_BLOCK => {
            CompressedFormatSpec::new(Tf::Etc2Rgb8A1UnormSrgb, "ETC2 sRGB8A1")
        }
        Vk::ETC2_R8G8B8A8_UNORM_BLOCK => {
            CompressedFormatSpec::new(Tf::Etc2Rgba8Unorm, "ETC2 RGBA8")
        }
        Vk::ETC2_R8G8B8A8_SRGB_BLOCK => {
            CompressedFormatSpec::new(Tf::Etc2Rgba8UnormSrgb, "ETC2 sRGB8A8")
        }
        Vk::EAC_R11_UNORM_BLOCK => CompressedFormatSpec::new(Tf::EacR11Unorm, "EAC R11").opaque(),
        Vk::EAC_R11_SNORM_BLOCK => CompressedFormatSpec::new(Tf::EacR11Snorm, "EAC R11 SNORM")
            .opaque()
            .snorm(),
        Vk::EAC_R11G11_UNORM_BLOCK => {
            CompressedFormatSpec::new(Tf::EacRg11Unorm, "EAC RG11").opaque()
        }
        Vk::EAC_R11G11_SNORM_BLOCK => CompressedFormatSpec::new(Tf::EacRg11Snorm, "EAC RG11 SNORM")
            .opaque()
            .snorm(),
        // ASTC LDR UNORM
        Vk::ASTC_4x4_UNORM_BLOCK => CompressedFormatSpec::astc(Ab::B4x4, Ac::Unorm, "ASTC 4x4"),
        Vk::ASTC_5x4_UNORM_BLOCK => CompressedFormatSpec::astc(Ab::B5x4, Ac::Unorm, "ASTC 5x4"),
        Vk::ASTC_5x5_UNORM_BLOCK => CompressedFormatSpec::astc(Ab::B5x5, Ac::Unorm, "ASTC 5x5"),
        Vk::ASTC_6x5_UNORM_BLOCK => CompressedFormatSpec::astc(Ab::B6x5, Ac::Unorm, "ASTC 6x5"),
        Vk::ASTC_6x6_UNORM_BLOCK => CompressedFormatSpec::astc(Ab::B6x6, Ac::Unorm, "ASTC 6x6"),
        Vk::ASTC_8x5_UNORM_BLOCK => CompressedFormatSpec::astc(Ab::B8x5, Ac::Unorm, "ASTC 8x5"),
        Vk::ASTC_8x6_UNORM_BLOCK => CompressedFormatSpec::astc(Ab::B8x6, Ac::Unorm, "ASTC 8x6"),
        Vk::ASTC_8x8_UNORM_BLOCK => CompressedFormatSpec::astc(Ab::B8x8, Ac::Unorm, "ASTC 8x8"),
        Vk::ASTC_10x5_UNORM_BLOCK => CompressedFormatSpec::astc(Ab::B10x5, Ac::Unorm, "ASTC 10x5"),
        Vk::ASTC_10x6_UNORM_BLOCK => CompressedFormatSpec::astc(Ab::B10x6, Ac::Unorm, "ASTC 10x6"),
        Vk::ASTC_10x8_UNORM_BLOCK => CompressedFormatSpec::astc(Ab::B10x8, Ac::Unorm, "ASTC 10x8"),
        Vk::ASTC_10x10_UNORM_BLOCK => {
            CompressedFormatSpec::astc(Ab::B10x10, Ac::Unorm, "ASTC 10x10")
        }
        Vk::ASTC_12x10_UNORM_BLOCK => {
            CompressedFormatSpec::astc(Ab::B12x10, Ac::Unorm, "ASTC 12x10")
        }
        Vk::ASTC_12x12_UNORM_BLOCK => {
            CompressedFormatSpec::astc(Ab::B12x12, Ac::Unorm, "ASTC 12x12")
        }
        // ASTC LDR sRGB
        Vk::ASTC_4x4_SRGB_BLOCK => {
            CompressedFormatSpec::astc(Ab::B4x4, Ac::UnormSrgb, "ASTC 4x4 sRGB")
        }
        Vk::ASTC_5x4_SRGB_BLOCK => {
            CompressedFormatSpec::astc(Ab::B5x4, Ac::UnormSrgb, "ASTC 5x4 sRGB")
        }
        Vk::ASTC_5x5_SRGB_BLOCK => {
            CompressedFormatSpec::astc(Ab::B5x5, Ac::UnormSrgb, "ASTC 5x5 sRGB")
        }
        Vk::ASTC_6x5_SRGB_BLOCK => {
            CompressedFormatSpec::astc(Ab::B6x5, Ac::UnormSrgb, "ASTC 6x5 sRGB")
        }
        Vk::ASTC_6x6_SRGB_BLOCK => {
            CompressedFormatSpec::astc(Ab::B6x6, Ac::UnormSrgb, "ASTC 6x6 sRGB")
        }
        Vk::ASTC_8x5_SRGB_BLOCK => {
            CompressedFormatSpec::astc(Ab::B8x5, Ac::UnormSrgb, "ASTC 8x5 sRGB")
        }
        Vk::ASTC_8x6_SRGB_BLOCK => {
            CompressedFormatSpec::astc(Ab::B8x6, Ac::UnormSrgb, "ASTC 8x6 sRGB")
        }
        Vk::ASTC_8x8_SRGB_BLOCK => {
            CompressedFormatSpec::astc(Ab::B8x8, Ac::UnormSrgb, "ASTC 8x8 sRGB")
        }
        Vk::ASTC_10x5_SRGB_BLOCK => {
            CompressedFormatSpec::astc(Ab::B10x5, Ac::UnormSrgb, "ASTC 10x5 sRGB")
        }
        Vk::ASTC_10x6_SRGB_BLOCK => {
            CompressedFormatSpec::astc(Ab::B10x6, Ac::UnormSrgb, "ASTC 10x6 sRGB")
        }
        Vk::ASTC_10x8_SRGB_BLOCK => {
            CompressedFormatSpec::astc(Ab::B10x8, Ac::UnormSrgb, "ASTC 10x8 sRGB")
        }
        Vk::ASTC_10x10_SRGB_BLOCK => {
            CompressedFormatSpec::astc(Ab::B10x10, Ac::UnormSrgb, "ASTC 10x10 sRGB")
        }
        Vk::ASTC_12x10_SRGB_BLOCK => {
            CompressedFormatSpec::astc(Ab::B12x10, Ac::UnormSrgb, "ASTC 12x10 sRGB")
        }
        Vk::ASTC_12x12_SRGB_BLOCK => {
            CompressedFormatSpec::astc(Ab::B12x12, Ac::UnormSrgb, "ASTC 12x12 sRGB")
        }
        // ASTC HDR (SFLOAT)
        Vk::ASTC_4x4_SFLOAT_BLOCK => {
            CompressedFormatSpec::astc(Ab::B4x4, Ac::Hdr, "ASTC 4x4 HDR").hdr()
        }
        Vk::ASTC_5x4_SFLOAT_BLOCK => {
            CompressedFormatSpec::astc(Ab::B5x4, Ac::Hdr, "ASTC 5x4 HDR").hdr()
        }
        Vk::ASTC_5x5_SFLOAT_BLOCK => {
            CompressedFormatSpec::astc(Ab::B5x5, Ac::Hdr, "ASTC 5x5 HDR").hdr()
        }
        Vk::ASTC_6x5_SFLOAT_BLOCK => {
            CompressedFormatSpec::astc(Ab::B6x5, Ac::Hdr, "ASTC 6x5 HDR").hdr()
        }
        Vk::ASTC_6x6_SFLOAT_BLOCK => {
            CompressedFormatSpec::astc(Ab::B6x6, Ac::Hdr, "ASTC 6x6 HDR").hdr()
        }
        Vk::ASTC_8x5_SFLOAT_BLOCK => {
            CompressedFormatSpec::astc(Ab::B8x5, Ac::Hdr, "ASTC 8x5 HDR").hdr()
        }
        Vk::ASTC_8x6_SFLOAT_BLOCK => {
            CompressedFormatSpec::astc(Ab::B8x6, Ac::Hdr, "ASTC 8x6 HDR").hdr()
        }
        Vk::ASTC_8x8_SFLOAT_BLOCK => {
            CompressedFormatSpec::astc(Ab::B8x8, Ac::Hdr, "ASTC 8x8 HDR").hdr()
        }
        Vk::ASTC_10x5_SFLOAT_BLOCK => {
            CompressedFormatSpec::astc(Ab::B10x5, Ac::Hdr, "ASTC 10x5 HDR").hdr()
        }
        Vk::ASTC_10x6_SFLOAT_BLOCK => {
            CompressedFormatSpec::astc(Ab::B10x6, Ac::Hdr, "ASTC 10x6 HDR").hdr()
        }
        Vk::ASTC_10x8_SFLOAT_BLOCK => {
            CompressedFormatSpec::astc(Ab::B10x8, Ac::Hdr, "ASTC 10x8 HDR").hdr()
        }
        Vk::ASTC_10x10_SFLOAT_BLOCK => {
            CompressedFormatSpec::astc(Ab::B10x10, Ac::Hdr, "ASTC 10x10 HDR").hdr()
        }
        Vk::ASTC_12x10_SFLOAT_BLOCK => {
            CompressedFormatSpec::astc(Ab::B12x10, Ac::Hdr, "ASTC 12x10 HDR").hdr()
        }
        Vk::ASTC_12x12_SFLOAT_BLOCK => {
            CompressedFormatSpec::astc(Ab::B12x12, Ac::Hdr, "ASTC 12x12 HDR").hdr()
        }
        _ => return None,
    })
}

fn parse_ktx2<'a>(
    bytes: &'a [u8],
    features: wgpu::Features,
    max_dim: u32,
) -> Option<ParsedCompressedTexture<'a>> {
    let reader = ktx2::Reader::new(bytes).ok()?;
    let head = reader.header();
    let width = head.pixel_width;
    let height = head.pixel_height.max(1);
    if width == 0 {
        return None;
    }

    let orientation = reader
        .key_value_data()
        .find_map(|(key, value)| (key == "KTXorientation").then_some(value));
    let flip_x = orientation.and_then(|v| v.first()) == Some(&b'l');
    let flip_y = orientation.and_then(|v| v.get(1)) == Some(&b'u');

    if head.format.is_none() {
        let total_inflated = reader.levels().try_fold(0u64, |total, level| {
            total.checked_add(level.uncompressed_byte_length)
        })?;
        if head.pixel_height == 0 || total_inflated > MAX_KTX2_INFLATION_BYTES {
            return None;
        }
        return parse_basis(bytes, features, max_dim, flip_x, flip_y);
    }

    if head.supercompression_scheme.is_some() {
        return None;
    }

    let base_ptr = bytes.as_ptr() as usize;
    let spec = vk_compressed_format_spec(head.format?)?;
    let mip_limit = max_mip_count(width, height) as usize;
    let mut mips = Vec::new();
    for (idx, level) in reader.levels().take(mip_limit).enumerate() {
        let expected = compressed_mip_byte_size(width, height, idx as u32, spec.wgpu_format)?;
        let Some(slice) = level.data.get(..expected) else {
            break;
        };
        let start = (slice.as_ptr() as usize).checked_sub(base_ptr)?;
        let end = start.checked_add(expected)?;
        let borrowed = bytes.get(start..end)?;
        mips.push(MipPayload::Borrowed(borrowed));
    }
    if mips.is_empty() {
        return None;
    }

    Some(ParsedCompressedTexture {
        width,
        height,
        spec,
        flip_x,
        flip_y,
        mips,
    })
}

// ---------------------------------------------------------------------------
// Basis Universal GPU transcoder (direct to BC7 / BC6H / ASTC / ETC2 blocks)
// ---------------------------------------------------------------------------

fn select_basis_gpu_target(
    source_format: SourceFormat,
    features: wgpu::Features,
) -> Option<(TargetFormat, CompressedFormatSpec)> {
    use wgpu::{AstcBlock as Ab, AstcChannel as Ac, Features as F, TextureFormat as Tf};

    let is_hdr = matches!(
        source_format,
        SourceFormat::UastcHdr4x4 | SourceFormat::AstcHdr6x6 | SourceFormat::UastcHdr6x6
    );

    if is_hdr {
        if features.contains(F::TEXTURE_COMPRESSION_BC) {
            return Some((
                TargetFormat::Bc6h,
                CompressedFormatSpec::new(Tf::Bc6hRgbUfloat, "Basis -> BC6H")
                    .hdr()
                    .opaque(),
            ));
        }
        if features.contains(F::TEXTURE_COMPRESSION_ASTC_HDR) {
            return match source_format {
                SourceFormat::UastcHdr4x4 => Some((
                    TargetFormat::AstcHdr4x4Rgba,
                    CompressedFormatSpec::new(
                        Tf::Astc {
                            block: Ab::B4x4,
                            channel: Ac::Hdr,
                        },
                        "Basis -> ASTC 4x4 HDR",
                    )
                    .hdr(),
                )),
                SourceFormat::AstcHdr6x6 | SourceFormat::UastcHdr6x6 => Some((
                    TargetFormat::AstcHdr6x6Rgba,
                    CompressedFormatSpec::new(
                        Tf::Astc {
                            block: Ab::B6x6,
                            channel: Ac::Hdr,
                        },
                        "Basis -> ASTC 6x6 HDR",
                    )
                    .hdr(),
                )),
                _ => None,
            };
        }
        return None;
    }

    if features.contains(F::TEXTURE_COMPRESSION_BC) {
        Some((
            TargetFormat::Bc7Rgba,
            CompressedFormatSpec::new(Tf::Bc7RgbaUnorm, "Basis -> BC7"),
        ))
    } else if features.contains(F::TEXTURE_COMPRESSION_ASTC) {
        Some((
            TargetFormat::Astc4x4Rgba,
            CompressedFormatSpec::new(
                Tf::Astc {
                    block: Ab::B4x4,
                    channel: Ac::Unorm,
                },
                "Basis -> ASTC 4x4",
            ),
        ))
    } else if features.contains(F::TEXTURE_COMPRESSION_ETC2) {
        Some((
            TargetFormat::Etc2Rgba,
            CompressedFormatSpec::new(Tf::Etc2Rgba8Unorm, "Basis -> ETC2"),
        ))
    } else {
        None
    }
}

fn parse_basis<'a>(
    bytes: &'a [u8],
    features: wgpu::Features,
    max_dim: u32,
    flip_x: bool,
    flip_y: bool,
) -> Option<ParsedCompressedTexture<'a>> {
    let decoder = Transcoder::new(bytes).ok()?;
    let (target, spec) = select_basis_gpu_target(decoder.source_format(), features)?;
    let level0 = decoder.image_level_info(0).ok()?;
    let width = level0.width;
    let height = level0.height;
    let (bw, bh) = spec.wgpu_format.block_dimensions();
    if width == 0
        || height == 0
        || width > max_dim
        || height > max_dim
        || !width.is_multiple_of(bw)
        || !height.is_multiple_of(bh)
    {
        return None;
    }

    let level_count = decoder.level_count().min(max_mip_count(width, height));
    let mut mips = Vec::with_capacity(level_count as usize);
    for level in 0..level_count {
        let Ok(info) = decoder.image_level_info(level) else {
            break;
        };
        let (expected_w, expected_h) = mip_dimensions(width, height, level);
        if info.width != expected_w || info.height != expected_h {
            break;
        }
        let Ok(blocks) = decoder.transcode(level, target, DecodeFlags::NONE) else {
            break;
        };
        let expected_len = compressed_mip_byte_size(width, height, level, spec.wgpu_format)?;
        if blocks.len() < expected_len {
            break;
        }
        mips.push(MipPayload::Owned(blocks));
    }

    if mips.is_empty() {
        return None;
    }

    Some(ParsedCompressedTexture {
        width,
        height,
        spec,
        flip_x,
        flip_y,
        mips,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui_wgpu::wgpu::naga;

    #[test]
    fn texture_compressed_shader_validates() {
        let module = naga::front::wgsl::parse_str(include_str!("desktop_texture_gpu.wgsl"))
            .expect("compressed texture WGSL shader should parse");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("compressed texture WGSL shader should validate");
    }

    #[test]
    fn dds_fourcc_and_dxgi_mappings_cover_bc1_through_bc7() {
        assert_eq!(
            dds_fourcc_format(b"DXT1").map(|s| s.wgpu_format),
            Some(wgpu::TextureFormat::Bc1RgbaUnorm)
        );
        assert_eq!(
            dds_fourcc_format(b"DXT3").map(|s| s.wgpu_format),
            Some(wgpu::TextureFormat::Bc2RgbaUnorm)
        );
        assert_eq!(
            dds_fourcc_format(b"DXT5").map(|s| s.wgpu_format),
            Some(wgpu::TextureFormat::Bc3RgbaUnorm)
        );
        assert_eq!(
            dds_fourcc_format(b"ATI1").map(|s| s.wgpu_format),
            Some(wgpu::TextureFormat::Bc4RUnorm)
        );
        assert_eq!(
            dds_fourcc_format(b"ATI2").map(|s| s.wgpu_format),
            Some(wgpu::TextureFormat::Bc5RgUnorm)
        );

        let bc6h_uf16 = dxgi_format_spec(95).expect("DXGI BC6H_UF16 should map");
        assert_eq!(bc6h_uf16.wgpu_format, wgpu::TextureFormat::Bc6hRgbUfloat);
        assert!(bc6h_uf16.is_hdr);

        let bc6h_sf16 = dxgi_format_spec(96).expect("DXGI BC6H_SF16 should map");
        assert_eq!(bc6h_sf16.wgpu_format, wgpu::TextureFormat::Bc6hRgbFloat);
        assert!(bc6h_sf16.is_hdr);

        let bc7 = dxgi_format_spec(98).expect("DXGI BC7_UNORM should map");
        assert_eq!(bc7.wgpu_format, wgpu::TextureFormat::Bc7RgbaUnorm);
        assert!(!bc7.is_hdr);

        let bc7_srgb = dxgi_format_spec(99).expect("DXGI BC7_UNORM_SRGB should map");
        assert_eq!(bc7_srgb.wgpu_format, wgpu::TextureFormat::Bc7RgbaUnormSrgb);
    }

    #[test]
    fn dds_dx10_parser_extracts_mip_chain() {
        // 8x8 BC7 texture with 2 mip levels: level 0 = 2x2 blocks (64B), level 1 = 1x1 block (16B).
        let mut dds = vec![0u8; 148 + 64 + 16];
        dds[0..4].copy_from_slice(b"DDS ");
        dds[4..8].copy_from_slice(&124u32.to_le_bytes());
        dds[8..12].copy_from_slice(&0x21007u32.to_le_bytes()); // CAPS | HEIGHT | WIDTH | PIXELFORMAT | MIPMAPCOUNT
        dds[12..16].copy_from_slice(&8u32.to_le_bytes());
        dds[16..20].copy_from_slice(&8u32.to_le_bytes());
        dds[28..32].copy_from_slice(&2u32.to_le_bytes());
        dds[76..80].copy_from_slice(&32u32.to_le_bytes());
        dds[80..84].copy_from_slice(&4u32.to_le_bytes()); // DDPF_FOURCC
        dds[84..88].copy_from_slice(b"DX10");
        dds[128..132].copy_from_slice(&98u32.to_le_bytes()); // DXGI_FORMAT_BC7_UNORM
        dds[132..136].copy_from_slice(&3u32.to_le_bytes()); // TEXTURE2D

        let parsed = parse_dds(&dds).expect("valid DX10 BC7 DDS should parse");
        assert_eq!(parsed.width, 8);
        assert_eq!(parsed.height, 8);
        assert_eq!(parsed.spec.wgpu_format, wgpu::TextureFormat::Bc7RgbaUnorm);
        assert_eq!(parsed.mips.len(), 2);
        assert_eq!(parsed.mips[0].as_slice().len(), 64);
        assert_eq!(parsed.mips[1].as_slice().len(), 16);
    }

    #[test]
    fn ktx1_gl_format_mappings_cover_bc_and_etc2() {
        assert_eq!(
            gl_compressed_format_spec(0x83F0).map(|s| (s.wgpu_format, s.force_opaque)),
            Some((wgpu::TextureFormat::Bc1RgbaUnorm, true))
        );
        assert_eq!(
            gl_compressed_format_spec(0x8E8F).map(|s| (s.wgpu_format, s.is_hdr)),
            Some((wgpu::TextureFormat::Bc6hRgbUfloat, true))
        );
        assert_eq!(
            gl_compressed_format_spec(0x8E8C).map(|s| s.wgpu_format),
            Some(wgpu::TextureFormat::Bc7RgbaUnorm)
        );
        assert_eq!(
            gl_compressed_format_spec(0x9278).map(|s| s.wgpu_format),
            Some(wgpu::TextureFormat::Etc2Rgba8Unorm)
        );
        assert_eq!(
            gl_compressed_format_spec(0x93B0).map(|s| s.wgpu_format),
            Some(wgpu::TextureFormat::Astc {
                block: wgpu::AstcBlock::B4x4,
                channel: wgpu::AstcChannel::Unorm,
            })
        );
    }

    #[test]
    fn ktx1_parser_extracts_compressed_mips_and_orientation() {
        // 8x8 BC1_RGBA KTX1 with KTXorientation S=l,T=u and 2 mip levels (32B + 8B).
        let kv = b"KTXorientation\0S=l,T=u\0";
        let kv_entry_len = 4 + kv.len().next_multiple_of(4);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&KTX1_MAGIC);
        bytes.extend_from_slice(&[1, 2, 3, 4]); // little-endian
        bytes.extend_from_slice(&0u32.to_le_bytes()); // glType = 0 (compressed)
        bytes.extend_from_slice(&1u32.to_le_bytes()); // glTypeSize
        bytes.extend_from_slice(&0u32.to_le_bytes()); // glFormat
        bytes.extend_from_slice(&0x83F1u32.to_le_bytes()); // GL_COMPRESSED_RGBA_S3TC_DXT1_EXT
        bytes.extend_from_slice(&0x1908u32.to_le_bytes()); // glBaseInternalFormat
        bytes.extend_from_slice(&8u32.to_le_bytes()); // pixelWidth
        bytes.extend_from_slice(&8u32.to_le_bytes()); // pixelHeight
        bytes.extend_from_slice(&0u32.to_le_bytes()); // pixelDepth
        bytes.extend_from_slice(&0u32.to_le_bytes()); // numberOfArrayElements
        bytes.extend_from_slice(&1u32.to_le_bytes()); // numberOfFaces
        bytes.extend_from_slice(&2u32.to_le_bytes()); // numberOfMipmapLevels
        bytes.extend_from_slice(&(kv_entry_len as u32).to_le_bytes()); // bytesOfKeyValueData

        // Key-value pair
        bytes.extend_from_slice(&(kv.len() as u32).to_le_bytes());
        bytes.extend_from_slice(kv);
        bytes.resize(64 + kv_entry_len, 0);

        // Mip 0: 8x8 BC1 = 2*2*8 = 32 bytes
        bytes.extend_from_slice(&32u32.to_le_bytes());
        bytes.extend_from_slice(&[0xAA; 32]);
        // Mip 1: 4x4 BC1 = 1*1*8 = 8 bytes
        bytes.extend_from_slice(&8u32.to_le_bytes());
        bytes.extend_from_slice(&[0xBB; 8]);

        let parsed = parse_ktx1(&bytes).expect("valid KTX1 BC1 should parse");
        assert_eq!(parsed.width, 8);
        assert_eq!(parsed.height, 8);
        assert!(parsed.flip_x);
        assert!(parsed.flip_y);
        assert_eq!(parsed.mips.len(), 2);
        assert_eq!(parsed.mips[0].as_slice().len(), 32);
        assert_eq!(parsed.mips[1].as_slice().len(), 8);
    }

    #[test]
    fn ktx2_vk_format_mappings_cover_bc_etc2_and_astc() {
        use ktx2::Format as Vk;
        assert_eq!(
            vk_compressed_format_spec(Vk::BC1_RGB_UNORM_BLOCK)
                .map(|s| (s.wgpu_format, s.force_opaque)),
            Some((wgpu::TextureFormat::Bc1RgbaUnorm, true))
        );
        assert_eq!(
            vk_compressed_format_spec(Vk::BC5_SNORM_BLOCK).map(|s| (s.wgpu_format, s.is_snorm)),
            Some((wgpu::TextureFormat::Bc5RgSnorm, true))
        );
        assert_eq!(
            vk_compressed_format_spec(Vk::BC6H_UFLOAT_BLOCK).map(|s| (s.wgpu_format, s.is_hdr)),
            Some((wgpu::TextureFormat::Bc6hRgbUfloat, true))
        );
        assert_eq!(
            vk_compressed_format_spec(Vk::BC7_SRGB_BLOCK).map(|s| s.wgpu_format),
            Some(wgpu::TextureFormat::Bc7RgbaUnormSrgb)
        );
        assert_eq!(
            vk_compressed_format_spec(Vk::ETC2_R8G8B8A8_UNORM_BLOCK).map(|s| s.wgpu_format),
            Some(wgpu::TextureFormat::Etc2Rgba8Unorm)
        );
        assert_eq!(
            vk_compressed_format_spec(Vk::ASTC_6x6_SRGB_BLOCK).map(|s| s.wgpu_format),
            Some(wgpu::TextureFormat::Astc {
                block: wgpu::AstcBlock::B6x6,
                channel: wgpu::AstcChannel::UnormSrgb,
            })
        );
        assert_eq!(
            vk_compressed_format_spec(Vk::ASTC_4x4_SFLOAT_BLOCK).map(|s| (s.wgpu_format, s.is_hdr)),
            Some((
                wgpu::TextureFormat::Astc {
                    block: wgpu::AstcBlock::B4x4,
                    channel: wgpu::AstcChannel::Hdr,
                },
                true,
            ))
        );
        assert!(vk_compressed_format_spec(Vk::R8G8B8A8_UNORM).is_none());
    }

    #[test]
    fn basis_target_selection_respects_gpu_features() {
        use wgpu::Features as F;

        let bc = select_basis_gpu_target(SourceFormat::UastcLdr, F::TEXTURE_COMPRESSION_BC)
            .expect("BC feature should pick BC7");
        assert_eq!(bc.0, TargetFormat::Bc7Rgba);
        assert_eq!(bc.1.wgpu_format, wgpu::TextureFormat::Bc7RgbaUnorm);

        let astc = select_basis_gpu_target(SourceFormat::Etc1s, F::TEXTURE_COMPRESSION_ASTC)
            .expect("ASTC feature should pick ASTC 4x4");
        assert_eq!(astc.0, TargetFormat::Astc4x4Rgba);

        let etc2 = select_basis_gpu_target(SourceFormat::Etc1s, F::TEXTURE_COMPRESSION_ETC2)
            .expect("ETC2 feature should pick ETC2 RGBA");
        assert_eq!(etc2.0, TargetFormat::Etc2Rgba);

        let hdr_bc = select_basis_gpu_target(SourceFormat::UastcHdr4x4, F::TEXTURE_COMPRESSION_BC)
            .expect("HDR + BC feature should pick BC6H");
        assert_eq!(hdr_bc.0, TargetFormat::Bc6h);
        assert!(hdr_bc.1.is_hdr);

        assert!(select_basis_gpu_target(SourceFormat::UastcLdr, F::empty()).is_none());
        assert!(
            select_basis_gpu_target(SourceFormat::UastcHdr4x4, F::TEXTURE_COMPRESSION_ETC2)
                .is_none()
        );
    }
}
