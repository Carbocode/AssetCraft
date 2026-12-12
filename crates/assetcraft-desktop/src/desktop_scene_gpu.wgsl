struct Scene {
    right: vec4f,
    up: vec4f,
    forward: vec4f,
    projection: vec4f,
    light: vec4f,
    style: vec4f,
    environment: vec4f,
    diffuse: array<vec4f, 6>,
}

struct UvTransform {
    u: vec4f,
    v: vec4f,
}

struct Material {
    base: vec4f,
    emissive: vec4f,
    surface: vec4f,
    mode: vec4f,
    uv: array<UvTransform, 8>,
}

@group(0) @binding(0) var<uniform> scene: Scene;
@group(0) @binding(1) var environment_sampler: sampler;
@group(0) @binding(2) var environment_sharp: texture_2d<f32>;
@group(0) @binding(3) var environment_rough: texture_2d<f32>;

@group(1) @binding(0) var<uniform> material: Material;
@group(1) @binding(1) var base_texture: texture_2d<f32>;
@group(1) @binding(2) var base_sampler: sampler;
@group(1) @binding(3) var metallic_roughness_texture: texture_2d<f32>;
@group(1) @binding(4) var metallic_roughness_sampler: sampler;
@group(1) @binding(5) var roughness_texture: texture_2d<f32>;
@group(1) @binding(6) var roughness_sampler: sampler;
@group(1) @binding(7) var metallic_texture: texture_2d<f32>;
@group(1) @binding(8) var metallic_sampler: sampler;
@group(1) @binding(9) var specular_texture: texture_2d<f32>;
@group(1) @binding(10) var specular_sampler: sampler;
@group(1) @binding(11) var normal_texture: texture_2d<f32>;
@group(1) @binding(12) var normal_sampler: sampler;
@group(1) @binding(13) var occlusion_texture: texture_2d<f32>;
@group(1) @binding(14) var occlusion_sampler: sampler;
@group(1) @binding(15) var emissive_texture: texture_2d<f32>;
@group(1) @binding(16) var emissive_sampler: sampler;

const PI: f32 = 3.141592653589793;

fn unit(vector: vec3f) -> vec3f {
    let length_squared = dot(vector, vector);
    if length_squared > 1e-24 && length_squared <= 3.402823e38 {
        return vector * inverseSqrt(length_squared);
    }
    return vec3f(0.0, 0.0, 1.0);
}

fn srgb(linear: vec3f) -> vec3f {
    let c = clamp(linear, vec3f(0.0), vec3f(1.0));
    return select(1.055 * pow(c, vec3f(1.0 / 2.4)) - 0.055, 12.92 * c, c <= vec3f(0.0031308));
}

fn tone(radiance: vec3f) -> vec3f {
    let peak = max(radiance.x, max(radiance.y, radiance.z));
    return srgb(radiance / (1.0 + peak));
}

fn project(position: vec3f) -> vec4f {
    let depth = dot(position, scene.forward.xyz);
    let plane = vec2f(dot(position, scene.right.xyz) * scene.right.w,
                      dot(position, scene.up.xyz) * scene.up.w);
    if scene.projection.z > 0.5 {
        let w = scene.forward.w - depth;
        // The scene and its floor are normalized and fit on the visible side of this near plane.
        return vec4f(plane * scene.forward.w + scene.projection.xy * w, w - 0.1, w);
    }
    return vec4f(plane + scene.projection.xy, 0.5 - depth / (2.0 * scene.forward.w), 1.0);
}

struct MeshInput {
    @builtin(vertex_index) index: u32,
    @location(0) position: vec3f,
    @location(1) normal: vec3f,
    @location(2) uv: vec2f,
    @location(3) tangent: vec4f,
    @location(4) color: vec4f,
    @location(5) has_uv: f32,
}

struct MeshVertex {
    @builtin(position) clip: vec4f,
    @location(0) world: vec3f,
    @location(1) normal: vec3f,
    @location(2) uv: vec2f,
    @location(3) tangent: vec4f,
    @location(4) color: vec4f,
    @location(5) @interpolate(flat) has_uv: f32,
    @location(6) barycentric: vec3f,
}

@vertex
fn vs_mesh(vertex: MeshInput) -> MeshVertex {
    let corners = array(vec3f(1.0, 0.0, 0.0), vec3f(0.0, 1.0, 0.0), vec3f(0.0, 0.0, 1.0));
    let clip = project(vertex.position);
    return MeshVertex(clip, vertex.position, vertex.normal, vertex.uv, vertex.tangent,
                      vertex.color, vertex.has_uv, corners[vertex.index % 3u] * clip.w);
}

fn has_texture(slot: u32, has_uv: f32) -> bool {
    return has_uv > 0.5 && material.uv[slot].u.w > 0.5;
}

fn sample_map(image: texture_2d<f32>, map_sampler: sampler, uv: vec2f, slot: u32) -> vec4f {
    let transform = material.uv[slot];
    let point = vec3f(uv, 1.0);
    let coords = vec2f(dot(transform.u.xyz, point), dot(transform.v.xyz, point));
    return textureSampleLevel(image, map_sampler, coords, 0.0);
}

fn rotate_environment(direction: vec3f) -> vec3f {
    let s = sin(scene.style.z);
    let c = cos(scene.style.z);
    return vec3f(c * direction.x + s * direction.z,
                 direction.y,
                 -s * direction.x + c * direction.z);
}

fn environment_coords(direction: vec3f) -> vec2f {
    let n = unit(direction);
    var u = 0.5;
    if abs(n.x) + abs(n.z) > 0.0 {
        u += atan2(n.x, n.z) / (2.0 * PI);
    }
    let v = acos(clamp(n.y, -1.0, 1.0)) / PI;
    return vec2f(u, v);
}

fn diffuse_irradiance(direction: vec3f) -> vec3f {
    let weights = direction * direction;
    let x = select(0u, 1u, direction.x < 0.0);
    let y = select(2u, 3u, direction.y < 0.0);
    let z = select(4u, 5u, direction.z < 0.0);
    return scene.diffuse[x].xyz * weights.x
         + scene.diffuse[y].xyz * weights.y
         + scene.diffuse[z].xyz * weights.z;
}

fn environment_reflection(direction: vec3f, roughness: f32) -> vec3f {
    let coords = environment_coords(direction);
    let rough = textureSampleLevel(environment_rough, environment_sampler, coords, 0.0).rgb;
    if roughness <= 0.5 {
        let sharp = textureSampleLevel(environment_sharp, environment_sampler, coords, 0.0).rgb;
        return mix(sharp, rough, 2.0 * roughness);
    }
    return mix(rough, diffuse_irradiance(direction), 2.0 * roughness - 1.0);
}

fn shade_pbr(
    base: vec3f,
    normal: vec3f,
    view: vec3f,
    metallic: f32,
    roughness: f32,
    occlusion: f32,
    emissive: vec3f,
) -> vec3f {
    let nv = max(dot(normal, view), 1e-4);
    let nl = max(dot(normal, scene.light.xyz), 0.0);
    let f0 = mix(vec3f(0.04), base, metallic);
    var direct = vec3f(0.0);
    if nl > 0.0 && scene.light.w > 0.0 {
        let half_vector = unit(view + scene.light.xyz);
        let nh = max(dot(normal, half_vector), 0.0);
        let vh = max(dot(view, half_vector), 0.0);
        let roughness_squared = roughness * roughness;
        let a2 = roughness_squared * roughness_squared;
        let denominator = nh * nh * (a2 - 1.0) + 1.0;
        let distribution = a2 / max(PI * denominator * denominator, 1e-7);
        let k = (roughness + 1.0) * (roughness + 1.0) * 0.125;
        let geometry = nv / max(nv * (1.0 - k) + k, 1e-5) * nl / max(nl * (1.0 - k) + k, 1e-5);
        let fresnel = mix(f0, vec3f(1.0), pow(clamp(1.0 - vh, 0.0, 1.0), 5.0));
        let specular = distribution * geometry / max(4.0 * nv * nl, 1e-5) * fresnel;
        let diffuse = (1.0 - fresnel) * (1.0 - metallic) * base / PI;
        direct = (diffuse + specular) * scene.light.w * PI * nl;
    }

    let reflection = unit(2.0 * nv * normal - view);
    let smoothness = 1.0 - roughness;
    let fresnel = mix(f0, max(f0, vec3f(smoothness)), pow(clamp(1.0 - nv, 0.0, 1.0), 5.0));
    var diffuse: vec3f;
    var specular: vec3f;
    if scene.environment.x > 0.5 {
        let rotated_normal = rotate_environment(normal);
        let rotated_reflection = rotate_environment(reflection);
        diffuse = min(diffuse_irradiance(rotated_normal) * scene.style.w, vec3f(8.0)) + 0.08;
        specular = min(environment_reflection(rotated_reflection, roughness) * scene.style.w, vec3f(12.0));
    } else {
        let sky = vec3f(0.48, 0.52, 0.58);
        let ground = vec3f(0.20, 0.19, 0.18);
        diffuse = mix(ground, sky, clamp(normal.y * 0.5 + 0.5, 0.0, 1.0));
        let softbox = 0.65 * pow(max(dot(reflection, scene.light.xyz), 0.0), 2.0 + 18.0 * smoothness);
        specular = mix(ground * 0.7, sky * 1.1, clamp(reflection.y * 0.5 + 0.5, 0.0, 1.0)) + softbox;
    }

    let ambient = (1.0 - fresnel) * (1.0 - metallic) * base * diffuse
                + fresnel * specular * (1.0 - 0.5 * roughness);
    return max(direct + ambient * occlusion + emissive, vec3f(0.0));
}

@fragment
fn fs_mesh(vertex: MeshVertex, @builtin(front_facing) front: bool) -> @location(0) vec4f {
    // Cancel perspective correction using reciprocal clip w to get screen-space edge distances.
    let barycentric = vertex.barycentric * vertex.clip.w;
    let dx = dpdx(barycentric);
    let dy = dpdy(barycentric);
    let one_pixel = sqrt(dx * dx + dy * dy);
    let wire = (scene.style.y > 0.5 || scene.style.x == 3.0) && any(barycentric <= one_pixel);

    var base = material.base * vertex.color;
    if has_texture(0u, vertex.has_uv) {
        base *= sample_map(base_texture, base_sampler, vertex.uv, 0u);
    }
    let alpha = clamp(base.a, 0.0, 1.0);
    if material.mode.y >= 0.0 && alpha < material.mode.y {
        discard;
    }
    let coverage = select(1.0, alpha, material.mode.z > 0.5);
    if wire {
        return vec4f(vec3f(32.0, 42.0, 55.0) / 255.0, coverage);
    }
    if scene.style.x == 1.0 {
        return vec4f(srgb(base.rgb), coverage);
    }

    let sign = select(-1.0, 1.0, front);
    var normal = unit(vertex.normal) * sign;
    if has_texture(5u, vertex.has_uv) {
        var sampled = sample_map(normal_texture, normal_sampler, vertex.uv, 5u).xyz * 2.0 - 1.0;
        sampled = unit(vec3f(sampled.xy * material.surface.z, sampled.z));
        let projected_tangent = vertex.tangent.xyz - normal * dot(vertex.tangent.xyz, normal);
        let length_squared = dot(projected_tangent, projected_tangent);
        if length_squared > 1e-16 && length_squared <= 3.402823e38 {
            let tangent = projected_tangent * inverseSqrt(length_squared);
            let bitangent = cross(normal, tangent) * vertex.tangent.w * sign;
            normal = unit(tangent * sampled.x + bitangent * sampled.y + normal * sampled.z);
        }
    }
    if scene.style.x == 2.0 {
        return vec4f(clamp(normal * 0.5 + 0.5, vec3f(0.0), vec3f(1.0)), coverage);
    }
    if scene.style.x == 3.0 {
        let light = max(dot(normal, scene.light.xyz), 0.0) * scene.light.w;
        let brightness = clamp(0.35 + 0.55 * light, 0.0, 1.0);
        return vec4f(srgb(vec3f(0.72, 0.78, 0.85) * brightness), coverage);
    }
    if material.mode.x > 0.5 {
        return vec4f(tone(base.rgb), coverage);
    }

    var metallic = material.surface.x;
    var roughness = material.surface.y;
    if has_texture(1u, vertex.has_uv) {
        let texel = sample_map(metallic_roughness_texture, metallic_roughness_sampler, vertex.uv, 1u);
        roughness *= texel.g;
        metallic *= texel.b;
    } else {
        if has_texture(2u, vertex.has_uv) {
            roughness *= sample_map(roughness_texture, roughness_sampler, vertex.uv, 2u).r;
        }
        if has_texture(3u, vertex.has_uv) {
            metallic *= sample_map(metallic_texture, metallic_sampler, vertex.uv, 3u).r;
        } else if has_texture(4u, vertex.has_uv) {
            let texel = sample_map(specular_texture, specular_sampler, vertex.uv, 4u).rgb;
            roughness *= 1.0 - 0.5 * dot(texel, vec3f(0.2126, 0.7152, 0.0722));
        }
    }
    metallic = clamp(metallic, 0.0, 1.0);
    roughness = clamp(roughness, 0.04, 1.0);

    var occlusion = 1.0;
    if has_texture(6u, vertex.has_uv) {
        let texel = sample_map(occlusion_texture, occlusion_sampler, vertex.uv, 6u).r;
        occlusion = clamp(mix(1.0, texel, material.surface.w), 0.0, 1.0);
    }
    var emissive = material.emissive.rgb;
    if has_texture(7u, vertex.has_uv) {
        emissive *= sample_map(emissive_texture, emissive_sampler, vertex.uv, 7u).rgb;
    }
    var view = scene.forward.xyz;
    if scene.projection.z > 0.5 {
        view = unit(scene.forward.xyz * scene.forward.w - vertex.world);
    }
    let radiance = shade_pbr(base.rgb, normal, view, metallic, roughness, occlusion, emissive);
    return vec4f(tone(radiance), coverage);
}

struct BackdropVertex {
    @builtin(position) clip: vec4f,
    @location(0) ndc: vec2f,
}

@vertex
fn vs_environment(@builtin(vertex_index) index: u32) -> BackdropVertex {
    let corners = array(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0));
    let ndc = corners[index];
    return BackdropVertex(vec4f(ndc, 1.0, 1.0), ndc);
}

@fragment
fn fs_environment(vertex: BackdropVertex) -> @location(0) vec4f {
    if scene.environment.x < 0.5 || scene.projection.w < 0.5 {
        discard;
    }
    let pan = select(vec2f(0.0), scene.projection.xy, scene.projection.z > 0.5);
    let delta = (vertex.ndc - pan) * scene.environment.yz;
    let direction = -scene.forward.xyz + scene.right.xyz * delta.x + scene.up.xyz * delta.y;
    let coords = environment_coords(rotate_environment(direction));
    let radiance = textureSampleLevel(environment_sharp, environment_sampler, coords, 0.0).rgb;
    return vec4f(tone(radiance * scene.style.w), 1.0);
}

struct LineVertex {
    @builtin(position) clip: vec4f,
    @location(0) color: vec4f,
}

@vertex
fn vs_lines(@location(0) position: vec3f, @location(1) color: vec4f) -> LineVertex {
    return LineVertex(project(position), color);
}

@fragment
fn fs_lines(vertex: LineVertex) -> @location(0) vec4f {
    return vertex.color;
}
