struct Params {
    exposure_ev: f32,
    tonemap_mode: u32,
    rotation: u32,
    // bit 0 = apply_srgb_oetf, bit 1 = show_checkerboard
    flags: u32,
}

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var hdr_tex: texture_2d<f32>;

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

fn rotate_uv(uv_in: vec2<f32>, rot: u32) -> vec2<f32> {
    if rot == 1u {
        return vec2<f32>(uv_in.y, 1.0 - uv_in.x);
    } else if rot == 2u {
        return vec2<f32>(1.0 - uv_in.x, 1.0 - uv_in.y);
    } else if rot == 3u {
        return vec2<f32>(1.0 - uv_in.y, uv_in.x);
    }
    return uv_in;
}

// ACES Filmic curve (Krzysztof Narkowicz fit).
fn tonemap_aces(x: vec3<f32>) -> vec3<f32> {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    return clamp((x * (a * x + b)) / (x * (c * x + d) + e), vec3<f32>(0.0), vec3<f32>(1.0));
}

// AgX-inspired smooth highlight roll-off (returns linear display-referred RGB in [0, 1]).
fn tonemap_agx(x: vec3<f32>) -> vec3<f32> {
    let agx_mat = mat3x3<f32>(
        vec3<f32>(0.842479062253094, 0.0423282422610123, 0.0423756549057051),
        vec3<f32>(0.0784335999999992, 0.878468636469772, 0.0784336),
        vec3<f32>(0.0792237451477643, 0.0791661274605434, 0.879142973793104),
    );
    let agx_mat_inv = mat3x3<f32>(
        vec3<f32>(1.19687900512017, -0.0528968517574562, -0.0529716355144438),
        vec3<f32>(-0.0980208811401368, 1.15190312990417, -0.0980434501171241),
        vec3<f32>(-0.0990297440797205, -0.0989611768448433, 1.15107367264116),
    );
    let min_ev = -12.47393;
    let max_ev = 4.026069;

    var val = agx_mat * max(x, vec3<f32>(0.0));
    val = clamp(log2(max(val, vec3<f32>(1e-10))), vec3<f32>(min_ev), vec3<f32>(max_ev));
    val = (val - min_ev) / (max_ev - min_ev);

    let x2 = val * val;
    let x4 = x2 * x2;
    val = 15.5 * x4 * x2
        - 40.14 * x4 * val
        + 31.96 * x4
        - 6.868 * x2 * val
        + 0.4298 * x2
        + 0.1191 * val
        - 0.00232;

    val = clamp(agx_mat_inv * val, vec3<f32>(0.0), vec3<f32>(1.0));
    return pow(val, vec3<f32>(2.2));
}

// Luminance-preserving Reinhard tonemapper (Rec. 709 luma weights).
fn tonemap_reinhard(x: vec3<f32>) -> vec3<f32> {
    let luma = dot(x, vec3<f32>(0.2126, 0.7152, 0.0722));
    if luma <= 1e-6 {
        return vec3<f32>(0.0);
    }
    let mapped = luma / (1.0 + luma);
    return clamp(x * (mapped / luma), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn linear_to_srgb_channel(c: f32) -> f32 {
    let clamped = clamp(c, 0.0, 1.0);
    if clamped <= 0.0031308 {
        return clamped * 12.92;
    }
    return 1.055 * pow(clamped, 1.0 / 2.4) - 0.055;
}

fn linear_to_srgb(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        linear_to_srgb_channel(rgb.r),
        linear_to_srgb_channel(rgb.g),
        linear_to_srgb_channel(rgb.b),
    );
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let uv = rotate_uv(in.uv, params.rotation & 3u);
    let sampled = textureSample(hdr_tex, samp, uv);

    let exposed = max(sampled.rgb, vec3<f32>(0.0)) * exp2(params.exposure_ev);

    var mapped: vec3<f32>;
    if params.tonemap_mode == 0u {
        mapped = tonemap_aces(exposed);
    } else if params.tonemap_mode == 1u {
        mapped = tonemap_agx(exposed);
    } else if params.tonemap_mode == 2u {
        mapped = tonemap_reinhard(exposed);
    } else {
        mapped = clamp(exposed, vec3<f32>(0.0), vec3<f32>(1.0));
    }

    var rgb = mapped;
    if (params.flags & 1u) != 0u {
        rgb = linear_to_srgb(rgb);
    }

    let alpha = clamp(sampled.a, 0.0, 1.0);
    if (params.flags & 2u) != 0u {
        let cell = vec2<u32>(floor(in.pos.xy / 8.0));
        let parity = (cell.x + cell.y) & 1u;
        let bg = select(vec3<f32>(0.18), vec3<f32>(0.24), parity == 0u);
        rgb = mix(bg, rgb, alpha);
        return vec4<f32>(rgb, 1.0);
    }

    return vec4<f32>(rgb, alpha);
}
