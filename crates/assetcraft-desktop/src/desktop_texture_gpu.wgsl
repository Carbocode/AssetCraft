struct Params {
    mip_level: f32,
    channel_mode: u32,
    exposure_ev: f32,
    // bit 0 = flip_x
    // bit 1 = flip_y
    // bit 2 = is_hdr_bc6h
    // bit 3 = is_srgb (hardware linearized on sample; re-encode to sRGB for Rgba8Unorm target)
    // bit 4 = force_opaque (force alpha = 1.0)
    // bit 5 = is_snorm (signed normalized [-1, 1] source)
    flags: u32,
}

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var tex: texture_2d<f32>;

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

fn aces_filmic(x: vec3<f32>) -> vec3<f32> {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    return clamp((x * (a * x + vec3<f32>(b))) / (x * (c * x + vec3<f32>(d)) + vec3<f32>(e)), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn linear_to_srgb_channel(v: f32) -> f32 {
    let c = clamp(v, 0.0, 1.0);
    if c <= 0.0031308 {
        return c * 12.92;
    }
    return 1.055 * pow(c, 1.0 / 2.4) - 0.055;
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
    let flip_x = (params.flags & 1u) != 0u;
    let flip_y = (params.flags & 2u) != 0u;
    let is_hdr = (params.flags & 4u) != 0u;
    let is_srgb = (params.flags & 8u) != 0u;
    let force_opaque = (params.flags & 16u) != 0u;
    let is_snorm = (params.flags & 32u) != 0u;

    let uv = vec2<f32>(
        select(in.uv.x, 1.0 - in.uv.x, flip_x),
        select(in.uv.y, 1.0 - in.uv.y, flip_y),
    );

    let raw = textureSampleLevel(tex, samp, uv, params.mip_level);

    // Channel mode 6: Tangent-space normal map preview (reconstructs Z for 2-channel BC5 normals).
    if params.channel_mode == 6u {
        let xy = select(
            raw.rg * 2.0 - vec2<f32>(1.0),
            clamp(raw.rg, vec2<f32>(-1.0), vec2<f32>(1.0)),
            is_snorm,
        );
        let z = sqrt(max(1.0 - dot(xy, xy), 0.0));
        let candidate = vec3<f32>(xy, z);
        let len_sq = dot(candidate, candidate);
        let normal = select(vec3<f32>(0.0, 0.0, 1.0), candidate * inverseSqrt(len_sq), len_sq > 1e-8);
        return vec4<f32>(normal * 0.5 + vec3<f32>(0.5), 1.0);
    }

    var rgb = raw.rgb;
    var alpha = select(clamp(raw.a, 0.0, 1.0), 1.0, force_opaque);

    if is_hdr {
        let exposed = max(rgb, vec3<f32>(0.0)) * exp2(params.exposure_ev);
        rgb = linear_to_srgb(aces_filmic(exposed));
    } else if is_snorm {
        rgb = clamp(rgb * 0.5 + vec3<f32>(0.5), vec3<f32>(0.0), vec3<f32>(1.0));
    } else if is_srgb {
        rgb = linear_to_srgb(rgb);
    } else {
        rgb = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    }

    // Channel mode 0: RGBA composited over subtle checkerboard.
    if params.channel_mode == 0u {
        let cell = vec2<u32>(floor(in.pos.xy / 8.0));
        let checker = ((cell.x + cell.y) & 1u) == 0u;
        let bg = select(vec3<f32>(0.16), vec3<f32>(0.22), checker);
        return vec4<f32>(mix(bg, rgb, alpha), 1.0);
    }

    // Channel mode 1: RGB opaque.
    if params.channel_mode == 1u {
        return vec4<f32>(rgb, 1.0);
    }

    // Channel modes 2/3/4/5: R / G / B / A grayscale visualization.
    if params.channel_mode == 2u {
        return vec4<f32>(vec3<f32>(rgb.r), 1.0);
    }
    if params.channel_mode == 3u {
        return vec4<f32>(vec3<f32>(rgb.g), 1.0);
    }
    if params.channel_mode == 4u {
        return vec4<f32>(vec3<f32>(rgb.b), 1.0);
    }
    if params.channel_mode == 5u {
        return vec4<f32>(vec3<f32>(alpha), 1.0);
    }

    return vec4<f32>(rgb, 1.0);
}
