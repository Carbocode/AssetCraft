struct CadUniforms {
    // xy = view center relative to drawing origin (drawing units),
    // z  = zoom (pixels per drawing unit),
    // w  = stroke line width in pixels.
    view: vec4<f32>,
    // xy = viewport size in pixels,
    // z  = anti-aliasing feather width in pixels,
    // w  = reserved.
    viewport: vec4<f32>,
    // RGBA multiplier applied to per-segment instance color (adapts to dark/light canvas).
    line_tint: vec4<f32>,
}

@group(0) @binding(0) var<uniform> uniforms: CadUniforms;

struct SegmentInput {
    @location(0) p0: vec2<f32>,
    @location(1) p1: vec2<f32>,
    @location(2) color: vec4<f32>,
}

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) local_pos: vec2<f32>,
    // x = segment length in screen pixels, y = half line width in px, z = AA feather in px.
    @location(1) seg_info: vec3<f32>,
    @location(2) color: vec4<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) vertex_idx: u32, seg: SegmentInput) -> VsOut {
    // Two triangles forming a screen-space quad around the segment.
    // x: 0.0 = start cap, 1.0 = end cap; y: -1.0 / +1.0 perpendicular side.
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, -1.0),
        vec2<f32>(1.0, -1.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, -1.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0),
    );
    let corner = corners[vertex_idx];

    let center = uniforms.view.xy;
    let zoom = uniforms.view.z;
    let s0 = (seg.p0 - center) * zoom;
    let s1 = (seg.p1 - center) * zoom;

    let delta = s1 - s0;
    let seg_len = length(delta);
    var dir = vec2<f32>(1.0, 0.0);
    if seg_len > 1e-4 {
        dir = delta / seg_len;
    }
    let normal = vec2<f32>(-dir.y, dir.x);

    let half_width = max(uniforms.view.w, 0.25) * 0.5;
    let feather = max(uniforms.viewport.z, 0.5);
    let extent = half_width + feather;

    let u = mix(-extent, seg_len + extent, corner.x);
    let v = corner.y * extent;
    let pos_px = s0 + dir * u + normal * v;

    let half_viewport = max(uniforms.viewport.xy, vec2<f32>(1.0)) * 0.5;
    let ndc = pos_px / half_viewport;

    var out: VsOut;
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.local_pos = vec2<f32>(u, v);
    out.seg_info = vec3<f32>(seg_len, half_width, feather);
    out.color = seg.color * uniforms.line_tint;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let seg_len = in.seg_info.x;
    let half_width = in.seg_info.y;
    let feather = in.seg_info.z;

    let clamped_u = clamp(in.local_pos.x, 0.0, seg_len);
    let d_along = in.local_pos.x - clamped_u;
    let d_perp = in.local_pos.y;
    let dist = length(vec2<f32>(d_along, d_perp));

    let edge_inner = half_width - feather * 0.5;
    let edge_outer = half_width + feather * 0.5;
    let coverage = 1.0 - smoothstep(edge_inner, edge_outer, dist);
    if coverage <= 0.001 {
        discard;
    }

    return vec4<f32>(in.color.rgb, in.color.a * coverage);
}
