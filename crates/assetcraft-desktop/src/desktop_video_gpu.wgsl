struct Params {
    // x = y_offset, y = y_scale, z = c_offset, w = c_scale
    range: vec4<f32>,
    // x = kr (red luma coeff), y = kb (blue luma coeff), z = rotation (0..3), w = unused
    matrix: vec4<f32>,
}

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var y_tex: texture_2d<f32>;
@group(0) @binding(3) var u_tex: texture_2d<f32>;
@group(0) @binding(4) var v_tex: texture_2d<f32>;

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

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let rot = i32(params.matrix.z + 0.5);
    var uv = in.uv;
    if rot == 1 {
        uv = vec2<f32>(in.uv.y, 1.0 - in.uv.x);
    } else if rot == 2 {
        uv = vec2<f32>(1.0 - in.uv.x, 1.0 - in.uv.y);
    } else if rot == 3 {
        uv = vec2<f32>(1.0 - in.uv.y, in.uv.x);
    }

    let y_raw = textureSample(y_tex, samp, uv).r;
    let cb_raw = textureSample(u_tex, samp, uv).r;
    let cr_raw = textureSample(v_tex, samp, uv).r;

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
