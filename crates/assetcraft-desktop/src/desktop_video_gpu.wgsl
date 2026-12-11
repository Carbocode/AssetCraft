struct Params {
    // x = y_offset, y = y_scale, z = c_offset, w = c_scale
    range: vec4<f32>,
    // x = kr (red luma coeff), y = kb (blue luma coeff), z = rotation (0..3), w = max_sample (for u16)
    matrix: vec4<f32>,
}

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var y_tex: texture_2d<f32>;
@group(0) @binding(3) var u_tex: texture_2d<f32>;
@group(0) @binding(4) var v_tex: texture_2d<f32>;

@group(0) @binding(5) var y_tex_u16: texture_2d<u32>;
@group(0) @binding(6) var u_tex_u16: texture_2d<u32>;
@group(0) @binding(7) var v_tex_u16: texture_2d<u32>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    // Fullscreen triangle covering clip space [-1, 1] x [-1, 1].
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(3.0, 1.0),
        vec2<f32>(-1.0, 1.0),
    );
    let p = positions[idx];
    var out: VsOut;
    out.pos = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>((p.x + 1.0) * 0.5, (1.0 - p.y) * 0.5);
    return out;
}

fn rotate_uv(uv_in: vec2<f32>, rot: i32) -> vec2<f32> {
    if rot == 1 {
        return vec2<f32>(uv_in.y, 1.0 - uv_in.x);
    } else if rot == 2 {
        return vec2<f32>(1.0 - uv_in.x, 1.0 - uv_in.y);
    } else if rot == 3 {
        return vec2<f32>(1.0 - uv_in.y, uv_in.x);
    }
    return uv_in;
}

fn ycbcr_to_rgba(y_raw: f32, cb_raw: f32, cr_raw: f32) -> vec4<f32> {
    let y = (y_raw - params.range.x) * params.range.y;
    let cb = (cb_raw - params.range.z) * params.range.w;
    let cr = (cr_raw - params.range.z) * params.range.w;

    let kr = params.matrix.x;
    let kb = params.matrix.y;
    let kg = max(1.0 - kr - kb, 0.0001);

    let r = y + 2.0 * (1.0 - kr) * cr;
    let b = y + 2.0 * (1.0 - kb) * cb;
    let g = y - (2.0 * kb * (1.0 - kb) / kg) * cb - (2.0 * kr * (1.0 - kr) / kg) * cr;

    return vec4<f32>(clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let rot = i32(params.matrix.z + 0.5);
    let uv = rotate_uv(in.uv, rot);

    let y_raw = textureSample(y_tex, samp, uv).r;
    let cb_raw = textureSample(u_tex, samp, uv).r;
    let cr_raw = textureSample(v_tex, samp, uv).r;
    return ycbcr_to_rgba(y_raw, cb_raw, cr_raw);
}

fn sample_u16_bilinear(tex: texture_2d<u32>, uv: vec2<f32>, inv_max: f32) -> f32 {
    let dims = vec2<f32>(textureDimensions(tex, 0));
    let coord = clamp(uv * dims - vec2<f32>(0.5), vec2<f32>(0.0), dims - vec2<f32>(1.0));
    let p0 = vec2<i32>(floor(coord));
    let max_p = vec2<i32>(dims) - vec2<i32>(1);
    let p1 = min(p0 + vec2<i32>(1), max_p);
    let f = fract(coord);

    let s00 = f32(textureLoad(tex, p0, 0).r);
    let s10 = f32(textureLoad(tex, vec2<i32>(p1.x, p0.y), 0).r);
    let s01 = f32(textureLoad(tex, vec2<i32>(p0.x, p1.y), 0).r);
    let s11 = f32(textureLoad(tex, p1, 0).r);

    let top = mix(s00, s10, f.x);
    let bot = mix(s01, s11, f.x);
    return mix(top, bot, f.y) * inv_max;
}

@fragment
fn fs_main_u16(in: VsOut) -> @location(0) vec4<f32> {
    let rot = i32(params.matrix.z + 0.5);
    let uv = rotate_uv(in.uv, rot);
    let inv_max = 1.0 / max(params.matrix.w, 1.0);

    let y_raw = sample_u16_bilinear(y_tex_u16, uv, inv_max);
    let cb_raw = sample_u16_bilinear(u_tex_u16, uv, inv_max);
    let cr_raw = sample_u16_bilinear(v_tex_u16, uv, inv_max);
    return ycbcr_to_rgba(y_raw, cb_raw, cr_raw);
}

@fragment
fn fs_main_nv12(in: VsOut) -> @location(0) vec4<f32> {
    let rot = i32(params.matrix.z + 0.5);
    let uv = rotate_uv(in.uv, rot);

    let y_raw = textureSample(y_tex, samp, uv).r;
    let cbcr = textureSample(u_tex, samp, uv).rg;
    return ycbcr_to_rgba(y_raw, cbcr.x, cbcr.y);
}

fn sample_u16_rg_bilinear(tex: texture_2d<u32>, uv: vec2<f32>, inv_max: f32) -> vec2<f32> {
    let dims = vec2<f32>(textureDimensions(tex, 0));
    let coord = clamp(uv * dims - vec2<f32>(0.5), vec2<f32>(0.0), dims - vec2<f32>(1.0));
    let p0 = vec2<i32>(floor(coord));
    let max_p = vec2<i32>(dims) - vec2<i32>(1);
    let p1 = min(p0 + vec2<i32>(1), max_p);
    let f = fract(coord);

    let s00 = vec2<f32>(textureLoad(tex, p0, 0).rg);
    let s10 = vec2<f32>(textureLoad(tex, vec2<i32>(p1.x, p0.y), 0).rg);
    let s01 = vec2<f32>(textureLoad(tex, vec2<i32>(p0.x, p1.y), 0).rg);
    let s11 = vec2<f32>(textureLoad(tex, p1, 0).rg);

    let top = mix(s00, s10, f.x);
    let bot = mix(s01, s11, f.x);
    return mix(top, bot, f.y) * inv_max;
}

@fragment
fn fs_main_p010(in: VsOut) -> @location(0) vec4<f32> {
    let rot = i32(params.matrix.z + 0.5);
    let uv = rotate_uv(in.uv, rot);
    let inv_max = 1.0 / max(params.matrix.w, 1.0);

    let y_raw = sample_u16_bilinear(y_tex_u16, uv, inv_max);
    let cbcr = sample_u16_rg_bilinear(u_tex_u16, uv, inv_max);
    return ycbcr_to_rgba(y_raw, cbcr.x, cbcr.y);
}
