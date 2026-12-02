// Rain — glass droplets refracting the live desktop.
//
// `desktop_tex` is the captured screen in `run` and `preview --desktop live`,
// or a still image in a headless preview.

@group(0) @binding(0) var desktop_tex: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;

struct Params {
    resolution: vec2<f32>,
    time: f32,
    intensity: f32,
    speed: f32,
    refraction: f32,
};
@group(0) @binding(2) var<uniform> params: Params;

fn hash22(p: vec2<f32>) -> vec2<f32> {
    let k = vec2<f32>(0.3183099, 0.3678794);
    let q = p * k + k.yx;
    return fract(16.0 * k * fract(q.x * q.y * (q.x + q.y)));
}

// A jittered grid of droplets. Each cell contributes a UV offset that bends
// the desktop sample toward its own centre — that bend is the refraction —
// plus the coverage of the droplet in that cell, which is what makes it read
// as glass rather than as a smudge.
fn droplet_field(uv: vec2<f32>, cells: f32, seed: f32) -> vec3<f32> {
    let grid = uv * cells;
    let base_cell = floor(grid);
    let local = fract(grid) - 0.5;

    var offset = vec2<f32>(0.0);
    var cover = 0.0;

    for (var y = -1; y <= 1; y = y + 1) {
        for (var x = -1; x <= 1; x = x + 1) {
            let neighbour = base_cell + vec2<f32>(f32(x), f32(y));
            let rnd = hash22(neighbour + seed);

            let centre = (rnd - 0.5) * 0.7;
            let radius = 0.10 + 0.16 * rnd.x;
            let d = local - centre - vec2<f32>(f32(x), f32(y));
            let dist = length(d);

            if (dist < radius) {
                let falloff = 1.0 - smoothstep(0.0, radius, dist);
                offset += normalize(d + vec2<f32>(1e-5, 1e-5)) * falloff * falloff * radius;
                cover = max(cover, falloff);
            }
        }
    }
    return vec3<f32>(offset, cover);
}

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    // Two layers at different scales read as near and far droplets.
    let near = droplet_field(uv + vec2<f32>(0.0, params.time * params.speed), 14.0, 0.0);
    let far = droplet_field(uv * 1.9 + vec2<f32>(0.0, params.time * params.speed * 1.4), 22.0, 3.1);

    let offset = near.xy + far.xy * 0.6;
    let cover = clamp(near.z + far.z * 0.6, 0.0, 1.0);

    let refracted = uv + offset * params.refraction * 0.02;
    let bg = textureSample(desktop_tex, linear_sampler, refracted).rgb;

    // A droplet is a lens: the rim turns away from the viewer and darkens, and
    // one small specular highlight sits where the light comes from. Without
    // these two the droplet is invisible over a dark desktop — it refracts
    // dark pixels into dark pixels and nothing reads.
    let dir = normalize(offset + vec2<f32>(1e-5, 1e-5));
    let rim = smoothstep(0.30, 1.0, cover) * 0.30;
    let spec = pow(max(0.0, dot(dir, normalize(vec2<f32>(-0.55, 0.83)))), 24.0) * cover * 0.85;

    let colour = bg * (1.0 - rim) + vec3<f32>(spec * params.intensity);

    // Opaque: the desktop is already inside `bg`.
    return vec4<f32>(colour, 1.0);
}
