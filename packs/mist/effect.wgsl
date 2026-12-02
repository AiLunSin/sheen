// Mist — condensation on glass.
//
// Unlike rain, mist scatters more than it bends: the desktop is blurred first
// (binding 3 is a host-provided blurred copy of it) and then only slightly
// displaced. Reading two textures is also the cheapest way to prove the aux
// channel of the binding contract actually works.
//
// Binding contract, positional and the same in every pack:
//   0 desktop texture · 1 sampler · 2 Params · 3 aux texture
//
// The fog coverage comes from this shader's own low-frequency field, so the
// effect is complete on its own. Wiping a clear patch is a runtime interaction
// (see docs/writing-an-effect.md), not something the shader can know about.

@group(0) @binding(0) var desktop_tex: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;
@group(0) @binding(3) var aux_tex: texture_2d<f32>;

struct Params {
    resolution: vec2<f32>,
    time: f32,
    density: f32,
    warmth: f32,
};
@group(0) @binding(2) var<uniform> params: Params;

// Four octaves of a sine field. Not real noise, but it has the two properties
// that matter here: it never repeats at screen scale, and it costs nothing.
fn fbm(p: vec2<f32>) -> f32 {
    var total = 0.0;
    var amplitude = 0.5;
    var q = p;
    for (var i = 0; i < 4; i = i + 1) {
        total += amplitude * sin(q.x * 1.7) * cos(q.y * 1.3);
        q = q * 2.03 + vec2<f32>(1.7, 9.2);
        amplitude = amplitude * 0.5;
    }
    return total;
}

// Where the glass is steamed up. Low frequency, drifting slowly.
fn fog_field(p: vec2<f32>) -> f32 {
    return clamp(fbm(p) * 0.62 + 0.5, 0.0, 1.0);
}

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let drift = vec2<f32>(params.time * 0.010, params.time * 0.004);
    let coverage = smoothstep(0.28, 0.74, fog_field(uv * 2.4 + drift));

    // Condensation thickens where the field is high, and the fine grain is
    // what stops it reading as a flat gradient.
    let grain = fbm(uv * 7.0 + vec2<f32>(params.time * 0.02, 0.0));
    let thickness = clamp(coverage * (0.72 + grain * 0.40) * params.density, 0.0, 1.0);

    if (thickness < 0.01) {
        discard;
    }

    // What gets through the glass: mostly the heavy blur, so the edges of the
    // fog smear instead of stopping dead.
    let through = textureSample(aux_tex, linear_sampler, uv + grain * 0.004).rgb;
    let sharp = textureSample(desktop_tex, linear_sampler, uv).rgb;
    let transmitted = mix(sharp, through, smoothstep(0.05, 0.55, thickness));

    // Scattered light: cold, slightly blue, and brighter than the glass behind
    // it. Fog *replaces* the background in proportion to thickness — the
    // remaining transmission comes from premultiplied compositing, not from
    // mixing toward the background here. Mixing toward it would make fog
    // invisible, because `bg * thickness + bg * (1 - thickness) == bg`.
    let scatter = mix(vec3<f32>(0.72, 0.78, 0.90), vec3<f32>(0.86, 0.84, 0.80), params.warmth);
    let colour = mix(scatter, transmitted, 0.28 + 0.18 * params.warmth);

    // Premultiplied: the colour is scaled by coverage, not merely tagged with
    // it. Writing `vec4(colour, thickness)` here is the classic trap — it
    // looks almost right until the fog sits over something bright.
    return vec4<f32>(colour * thickness, thickness);
}
