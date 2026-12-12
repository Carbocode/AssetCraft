//! GPU-accelerated 2D CAD (DXF / DWG) linework renderer via `wgpu`.
//!
//! Flattens `craft::dxf::paths::Imported` Bézier paths into an instanced line-segment vertex
//! buffer uploaded once to VRAM, then renders smoothstep anti-aliased screen-space quads into an
//! `egui`-registered `Rgba8Unorm` texture for instant pan and zoom without re-uploading geometry.

#![deny(unsafe_code)]

use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};

use craft::behavior::kurbo::{self, PathEl, Point};
use craft::dxf::paths::Imported;
use craft::egui;
use eframe::egui_wgpu::{RenderState, wgpu};

use crate::desktop_gpu_common::{
    GpuOutputTarget, TARGET_FORMAT, checked, create_buffer_init, create_uniform_buffer,
    is_hardware_adapter, pack_f32_array, shared_device_lost_flag,
};
const MAX_VIEWPORT_EDGE: u32 = 4096;
/// Maximum number of line segments uploaded to VRAM for a single CAD drawing.
pub(crate) const MAX_SEGMENTS: usize = 500_000;
/// Stride in bytes of one instanced segment: `p0 (2xf32) + p1 (2xf32)`.
const SEGMENT_STRIDE: usize = 4 * 4;
/// Size in bytes of `CadUniforms` (`3 * vec4<f32>`).
const UNIFORM_SIZE: u64 = 3 * 16;
/// Anti-aliasing feather width in screen pixels.
const AA_FEATHER_PX: f32 = 1.0;

const SEGMENT_ATTRIBUTES: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![
    0 => Float32x2,
    1 => Float32x2,
];

const DARK_BG_COLOR: wgpu::Color = wgpu::Color {
    r: 0.071,
    g: 0.086,
    b: 0.118,
    a: 1.0,
};
const LIGHT_BG_COLOR: wgpu::Color = wgpu::Color::WHITE;
const DARK_BG_LINE_TINT: [f32; 4] = [0.902, 0.941, 0.980, 1.0];
const LIGHT_BG_LINE_TINT: [f32; 4] = [37.0 / 255.0, 66.0 / 255.0, 92.0 / 255.0, 1.0];

/// Camera and styling parameters for rendering the uploaded CAD drawing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CadViewParams {
    pub center: [f32; 2],
    pub zoom: f32,
    pub line_width_px: f32,
    pub dark_background: bool,
}

/// Summary statistics for a flattened CAD drawing uploaded to the GPU.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CadDrawingStats {
    pub segment_count: usize,
    pub bounds_min: [f32; 2],
    pub bounds_max: [f32; 2],
}

/// Flattened and GPU-packed CAD linework ready for VRAM upload.
pub(crate) struct PreparedCadDrawing {
    raw_bytes: Vec<u8>,
    segment_count: u32,
    origin: [f64; 2],
    stats: CadDrawingStats,
}

struct CadPipeline {
    pipeline: wgpu::RenderPipeline,
    uniform_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

impl CadPipeline {
    fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("cad-linework-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("desktop_cad_gpu.wgsl").into()),
        });

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("cad-linework-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(UNIFORM_SIZE),
                },
                count: None,
            }],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("cad-linework-layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("cad-linework-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: SEGMENT_STRIDE as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &SEGMENT_ATTRIBUTES,
                })],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: TARGET_FORMAT,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let uniform_buf = create_uniform_buffer(device, "cad-linework-uniforms", UNIFORM_SIZE);

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cad-linework-bg"),
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buf.as_entire_binding(),
            }],
        });

        Self {
            pipeline,
            uniform_buf,
            bind_group,
        }
    }
}

struct UploadedGeometry {
    segment_buf: wgpu::Buffer,
    segment_count: u32,
    origin: [f64; 2],
}

pub(crate) struct CadGpu {
    state: RenderState,
    lost: Arc<AtomicBool>,
    pipeline: OnceLock<Option<CadPipeline>>,
    geometry: Option<UploadedGeometry>,
    output: Option<GpuOutputTarget>,
    last_render: Option<(CadViewParams, [u32; 2])>,
}

impl CadGpu {
    pub(crate) fn new(state: &RenderState, ctx: &egui::Context) -> Option<Self> {
        if !is_hardware_adapter(state) {
            return None;
        }
        Some(Self {
            state: state.clone(),
            lost: shared_device_lost_flag(state, ctx),
            pipeline: OnceLock::new(),
            geometry: None,
            output: None,
            last_render: None,
        })
    }

    pub(crate) fn segment_cap(&self) -> Option<usize> {
        if self.lost.load(Ordering::Relaxed) {
            return None;
        }
        let max_buf_segments =
            (self.state.device.limits().max_buffer_size / SEGMENT_STRIDE as u64) as usize;
        let cap = MAX_SEGMENTS.min(max_buf_segments);
        (cap > 0).then_some(cap)
    }

    fn pipeline(&self) -> Option<&CadPipeline> {
        self.pipeline
            .get_or_init(|| checked(&self.state.device, || CadPipeline::new(&self.state.device)))
            .as_ref()
    }

    pub(crate) fn clear(&mut self) {
        GpuOutputTarget::clear(&mut self.output, &self.state);
        self.geometry = None;
        self.last_render = None;
    }

    /// Uploads a pre-flattened [`PreparedCadDrawing`] once to a GPU instance buffer.
    pub(crate) fn upload_prepared(
        &mut self,
        prepared: PreparedCadDrawing,
    ) -> Option<CadDrawingStats> {
        if self.lost.load(Ordering::Relaxed) || prepared.segment_count == 0 {
            return None;
        }
        let segment_buf = checked(&self.state.device, || {
            create_buffer_init(
                &self.state.device,
                "cad-linework-segments",
                &prepared.raw_bytes,
                wgpu::BufferUsages::VERTEX,
            )
        })?;

        self.geometry = Some(UploadedGeometry {
            segment_buf,
            segment_count: prepared.segment_count,
            origin: prepared.origin,
        });
        self.last_render = None;
        Some(prepared.stats)
    }

    /// Renders the currently uploaded CAD drawing into an `egui`-registered `Rgba8Unorm` texture.
    ///
    /// Panning, zooming, line width, and background polarity update only the small uniform buffer
    /// without re-uploading segment geometry.
    pub(crate) fn render(
        &mut self,
        params: CadViewParams,
        viewport_px: [u32; 2],
    ) -> Option<(egui::TextureId, [u32; 2])> {
        if self.lost.load(Ordering::Relaxed) {
            return None;
        }
        if viewport_px[0] == 0
            || viewport_px[1] == 0
            || !params.zoom.is_finite()
            || params.zoom <= 0.0
            || !params.center[0].is_finite()
            || !params.center[1].is_finite()
            || !params.line_width_px.is_finite()
        {
            return None;
        }

        let geometry = self.geometry.as_ref()?;
        if geometry.segment_count == 0 {
            return None;
        }

        let max_dim = self
            .state
            .device
            .limits()
            .max_texture_dimension_2d
            .min(MAX_VIEWPORT_EDGE);
        let out_size = [
            viewport_px[0].clamp(1, max_dim),
            viewport_px[1].clamp(1, max_dim),
        ];
        let line_width_px = params.line_width_px.clamp(0.25, 64.0);
        let normalized = CadViewParams {
            center: params.center,
            zoom: params.zoom,
            line_width_px,
            dark_background: params.dark_background,
        };
        if self.last_render == Some((normalized, out_size))
            && let Some(output) = self.output.as_ref()
        {
            return Some((output.texture_id(), out_size));
        }

        let _ = self.pipeline()?;
        let _ =
            GpuOutputTarget::ensure(&mut self.output, &self.state, "cad-linework-out", out_size)?;
        let pipe = self.pipeline.get()?.as_ref()?;
        let geometry = self.geometry.as_ref()?;
        let output = self.output.as_ref()?;

        let rel_center = [
            (f64::from(params.center[0]) - geometry.origin[0]) as f32,
            (f64::from(params.center[1]) - geometry.origin[1]) as f32,
        ];
        let line_tint = if params.dark_background {
            DARK_BG_LINE_TINT
        } else {
            LIGHT_BG_LINE_TINT
        };
        let uniforms: [f32; 12] = [
            rel_center[0],
            rel_center[1],
            params.zoom,
            line_width_px,
            out_size[0] as f32,
            out_size[1] as f32,
            AA_FEATHER_PX,
            0.0,
            line_tint[0],
            line_tint[1],
            line_tint[2],
            line_tint[3],
        ];
        let uniform_bytes = pack_f32_array::<{ UNIFORM_SIZE as usize }>(&uniforms);

        let clear_color = if params.dark_background {
            DARK_BG_COLOR
        } else {
            LIGHT_BG_COLOR
        };
        let device = &self.state.device;
        let queue = &self.state.queue;
        checked(device, || {
            queue.write_buffer(&pipe.uniform_buf, 0, &uniform_bytes);
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("cad-linework-encoder"),
            });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("cad-linework-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: output.view(),
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(clear_color),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&pipe.pipeline);
                pass.set_bind_group(0, &pipe.bind_group, &[]);
                pass.set_vertex_buffer(0, geometry.segment_buf.slice(..));
                pass.draw(0..6, 0..geometry.segment_count);
            }
            queue.submit(Some(encoder.finish()));
        })?;

        let texture_id = output.texture_id();
        self.last_render = Some((normalized, out_size));
        Some((texture_id, out_size))
    }
}

impl Drop for CadGpu {
    fn drop(&mut self) {
        self.clear();
    }
}

fn push_packed_segment(bytes: &mut Vec<u8>, a: Point, b: Point, origin: [f64; 2]) {
    for value in [
        (a.x - origin[0]) as f32,
        (a.y - origin[1]) as f32,
        (b.x - origin[0]) as f32,
        (b.y - origin[1]) as f32,
    ] {
        bytes.extend_from_slice(&value.to_ne_bytes());
    }
}

/// Flattens `drawing.paths` and packs segments directly into `[p0: [f32; 2], p1: [f32; 2]]`
/// (16 bytes/segment) off the UI thread.
pub(crate) fn prepare_drawing(
    drawing: &Imported,
    max_segments: usize,
) -> Option<PreparedCadDrawing> {
    if drawing.paths.is_empty() || max_segments == 0 {
        return None;
    }

    let (known_origin, tolerance) = match drawing.bounds {
        Some(rect)
            if rect.x0.is_finite()
                && rect.y0.is_finite()
                && rect.x1.is_finite()
                && rect.y1.is_finite() =>
        {
            let span = rect.width().max(rect.height());
            let tol = if span.is_finite() && span > 0.0 {
                (span * 1e-4).max(1e-6)
            } else {
                1e-3
            };
            (
                Some([(rect.x0 + rect.x1) * 0.5, (rect.y0 + rect.y1) * 0.5]),
                tol,
            )
        }
        _ => (None, 1e-3),
    };

    enum Storage {
        Packed { origin: [f64; 2], bytes: Vec<u8> },
        Deferred(Vec<(Point, Point)>),
    }

    struct SegmentAccumulator {
        storage: Storage,
        count: usize,
        max_segments: usize,
        min_x: f64,
        min_y: f64,
        max_x: f64,
        max_y: f64,
    }

    impl SegmentAccumulator {
        fn push(&mut self, a: Point, b: Point) {
            if self.count >= self.max_segments {
                return;
            }
            if !a.x.is_finite() || !a.y.is_finite() || !b.x.is_finite() || !b.y.is_finite() {
                return;
            }
            self.min_x = self.min_x.min(a.x).min(b.x);
            self.min_y = self.min_y.min(a.y).min(b.y);
            self.max_x = self.max_x.max(a.x).max(b.x);
            self.max_y = self.max_y.max(a.y).max(b.y);
            self.count += 1;
            match &mut self.storage {
                Storage::Packed { origin, bytes } => push_packed_segment(bytes, a, b, *origin),
                Storage::Deferred(list) => list.push((a, b)),
            }
        }
    }

    let mut acc = SegmentAccumulator {
        storage: match known_origin {
            Some(origin) => Storage::Packed {
                origin,
                bytes: Vec::new(),
            },
            None => Storage::Deferred(Vec::new()),
        },
        count: 0,
        max_segments,
        min_x: f64::INFINITY,
        min_y: f64::INFINITY,
        max_x: f64::NEG_INFINITY,
        max_y: f64::NEG_INFINITY,
    };

    for path in &drawing.paths {
        if acc.count >= max_segments {
            break;
        }
        let mut current: Option<Point> = None;
        let mut subpath_start: Option<Point> = None;
        kurbo::flatten(path.elements().iter().copied(), tolerance, |el| match el {
            PathEl::MoveTo(p) => {
                current = Some(p);
                subpath_start = Some(p);
            }
            PathEl::LineTo(p) => {
                if let Some(prev) = current {
                    acc.push(prev, p);
                }
                current = Some(p);
            }
            PathEl::ClosePath => {
                if let (Some(prev), Some(start)) = (current, subpath_start)
                    && (prev.x != start.x || prev.y != start.y)
                {
                    acc.push(prev, start);
                }
                current = subpath_start;
            }
            PathEl::QuadTo(..) | PathEl::CurveTo(..) => {}
        });
    }

    if acc.count == 0
        || !acc.min_x.is_finite()
        || !acc.min_y.is_finite()
        || !acc.max_x.is_finite()
        || !acc.max_y.is_finite()
    {
        return None;
    }

    let segment_count = u32::try_from(acc.count).ok()?;
    let (origin, raw_bytes) = match acc.storage {
        Storage::Packed { origin, bytes } => (origin, bytes),
        Storage::Deferred(segments) => {
            let origin = [(acc.min_x + acc.max_x) * 0.5, (acc.min_y + acc.max_y) * 0.5];
            let mut bytes = Vec::with_capacity(segments.len() * SEGMENT_STRIDE);
            for (a, b) in segments {
                push_packed_segment(&mut bytes, a, b, origin);
            }
            (origin, bytes)
        }
    };

    let stats = CadDrawingStats {
        segment_count: acc.count,
        bounds_min: [acc.min_x as f32, acc.min_y as f32],
        bounds_max: [acc.max_x as f32, acc.max_y as f32],
    };

    Some(PreparedCadDrawing {
        raw_bytes,
        segment_count,
        origin,
        stats,
    })
}

#[cfg(test)]
mod tests {
    use craft::behavior::kurbo::{BezPath, Point, Rect};
    use craft::dxf::paths::Imported;
    use eframe::egui_wgpu::wgpu::naga;

    use super::{MAX_SEGMENTS, SEGMENT_STRIDE, prepare_drawing};

    #[test]
    fn cad_linework_shader_validates() {
        let module = naga::front::wgsl::parse_str(include_str!("desktop_cad_gpu.wgsl"))
            .expect("CAD WGSL shader should parse");
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("CAD WGSL shader should validate");
    }

    #[test]
    fn flatten_drawing_computes_segments_and_bounds() {
        let mut rect_path = BezPath::new();
        rect_path.move_to(Point::new(10.0, 20.0));
        rect_path.line_to(Point::new(110.0, 20.0));
        rect_path.line_to(Point::new(110.0, 70.0));
        rect_path.line_to(Point::new(10.0, 70.0));
        rect_path.close_path();

        let mut curve_path = BezPath::new();
        curve_path.move_to(Point::new(10.0, 20.0));
        curve_path.curve_to(
            Point::new(40.0, 120.0),
            Point::new(80.0, 120.0),
            Point::new(110.0, 20.0),
        );

        let drawing = Imported {
            paths: vec![rect_path, curve_path],
            bounds: Some(Rect::new(10.0, 20.0, 110.0, 95.0)),
            unit_to_mm: 1.0,
            warnings: Vec::new(),
        };

        let prepared = prepare_drawing(&drawing, MAX_SEGMENTS).expect("drawing should flatten");
        // 4 rectangle edges + multiple flattened cubic curve segments.
        assert!(prepared.stats.segment_count > 4);
        assert_eq!(
            prepared.stats.segment_count,
            prepared.segment_count as usize
        );
        assert_eq!(SEGMENT_STRIDE, 16);
        assert_eq!(
            prepared.raw_bytes.len(),
            prepared.stats.segment_count * SEGMENT_STRIDE
        );
        assert!((prepared.stats.bounds_min[0] - 10.0).abs() < 1e-4);
        assert!((prepared.stats.bounds_min[1] - 20.0).abs() < 1e-4);
        assert!((prepared.stats.bounds_max[0] - 110.0).abs() < 1e-4);
        assert!(prepared.stats.bounds_max[1] >= 94.0);
    }

    #[test]
    fn flatten_drawing_respects_segment_cap_and_empty_input() {
        let empty = Imported {
            paths: Vec::new(),
            bounds: None,
            unit_to_mm: 1.0,
            warnings: Vec::new(),
        };
        assert!(prepare_drawing(&empty, MAX_SEGMENTS).is_none());

        let mut poly = BezPath::new();
        poly.move_to(Point::new(0.0, 0.0));
        for i in 1..=20 {
            poly.line_to(Point::new(f64::from(i), f64::from(i * 2)));
        }
        let drawing = Imported {
            paths: vec![poly],
            bounds: None,
            unit_to_mm: 1.0,
            warnings: Vec::new(),
        };
        let capped = prepare_drawing(&drawing, 5).expect("capped drawing should flatten");
        assert_eq!(capped.stats.segment_count, 5);
        assert_eq!(capped.raw_bytes.len(), 5 * SEGMENT_STRIDE);
        assert_eq!(capped.stats.bounds_min, [0.0, 0.0]);
        assert_eq!(capped.stats.bounds_max, [5.0, 10.0]);
    }
}
