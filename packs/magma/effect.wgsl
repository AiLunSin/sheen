// Magma — cracks propagating through a Voronoi field.
//
// Emissive only: this effect never samples the desktop, so the capture
// session stays off and the whole effect is two full-screen passes.
// That is why it can afford bloom while the refractive effects cannot.
//
// Only binding 2 is declared, and that is the point of positional bindings:
// an effect that does not read the desktop simply does not take the slot.

struct Params {
    resolution: vec2<f32>,
    time: f32,
    heat: f32,
    spread: f32,
    seed: f32,
};
@group(0) @binding(2) var<uniform> params: Params;

fn hash22(p: vec2<f32>) -> vec2<f32> {
    let k = vec2<f32>(0.3183099, 0.3678794);
    let q = p * k + k.yx;
    return fract(16.0 * k * fract(q.x * q.y * (q.x + q.y)));
}

// Returns (distance to nearest feature, distance to second nearest).
// The gap between them is where cell boundaries — cracks — live.
fn voronoi(p: vec2<f32>) -> vec2<f32> {
    let n = floor(p);
    let f = fract(p);

    var f1 = 8.0;
    var f2 = 8.0;

    for (var y = -1; y <= 1; y = y + 1) {
        for (var x = -1; x <= 1; x = x + 1) {
            let g = vec2<f32>(f32(x), f32(y));
            let o = hash22(n + g + params.seed);
            let r = g + o - f;
            let d = dot(r, r);
            if (d < f1) {
                f2 = f1;
                f1 = d;
            } else if (d < f2) {
                f2 = d;
            }
        }
    }
    return vec2<f32>(sqrt(f1), sqrt(f2));
}

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    // Cells drift very slowly, so the crack pattern breathes instead of
    // flickering.
    let drift = vec2<f32>(params.time * 0.003, params.time * 0.001);
    let cells = 7.0 * params.spread;

    let f = voronoi(uv * cells + drift);
    let edge = f.y - f.x;

    // Thin bright core, wider falloff around it.
    let core = 1.0 - smoothstep(0.0, 0.035, edge);
    let halo = 1.0 - smoothstep(0.0, 0.18, edge);

    // Lava pulses inside the crack, using the same field as a phase source.
    let pulse = 0.72 + 0.28 * sin(params.time * 2.3 + f.x * 18.0);
    let heat = params.heat * pulse;

    let core_colour = vec3<f32>(1.0, 0.78, 0.42);
    let halo_colour = vec3<f32>(0.92, 0.18, 0.03);

    var colour = halo_colour * halo * halo * heat * 0.55;
    colour += core_colour * core * heat;

    let alpha = clamp(core + halo * 0.45, 0.0, 1.0) * params.heat;

    // Premultiplied: the composition layer expects it.
    return vec4<f32>(colour * alpha, alpha);
}
