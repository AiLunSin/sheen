// Wipe — fog you can drag a hole through.
//
// This pack is the fixture for the two host branches that no other sample
// touches, and it needs both of them to exist at all:
//
//   binding 4   the previous frame  (declare "graph": "feedback")
//   binding 5   cursor + click      (the Input uniform)
//
// Without 4 the hole refogs instantly; without 5 the fog is only ever
// procedural. Everything else here is ordinary: one fullscreen fragment pass,
// premultiplied output, the same Params header every pack has.

struct Params {
    resolution: vec2<f32>,
    time: f32,
    fog: f32,
    radius: f32,
    regrow: f32,
};

// Fifteen bytes of meaning in sixteen bytes of buffer:
//   cursor.xy  normalised, top-left origin, (-1,-1) when there is no pointer
//   press.x    1.0 while the button is held
//   press.y    seconds since the press began, negative if there never was one
struct Input {
    cursor: vec2<f32>,
    press: vec2<f32>,
};

@group(0) @binding(0) var desktop_tex: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;
@group(0) @binding(2) var<uniform> params: Params;
@group(0) @binding(4) var previous_tex: texture_2d<f32>;
@group(0) @binding(5) var<uniform> input: Input;

// Low-frequency field: where the glass would be steamed up if nobody touched
// it. Three octaves of sines, same trick as mist, cheaper than noise.
fn fog_field(p: vec2<f32>) -> f32 {
    var total = 0.0;
    var amplitude = 0.5;
    var q = p;
    for (var i = 0; i < 3; i = i + 1) {
        total += amplitude * sin(q.x * 1.9 + 0.6) * cos(q.y * 1.4 - 0.3);
        q = q * 2.07 + vec2<f32>(2.1, 7.3);
        amplitude = amplitude * 0.5;
    }
    return total;
}

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let drift = vec2<f32>(params.time * 0.006, -params.time * 0.003);

    // Two scales, because one is not enough: `coverage` says where the glass is
    // steamed at all, `drops` says how thick it is there. Without the second
    // one the fog is a flat wash that reads as a colour filter, not as water.
    let coverage = smoothstep(0.08, 0.70, fog_field(uv * 1.7 + drift) * 0.62 + 0.5);
    let drops = fog_field(uv * 6.5 - drift * 2.0 + vec2<f32>(3.7, 1.1)) * 0.5 + 0.5;
    let ceiling = clamp(coverage * (0.45 + 0.85 * drops), 0.0, 1.0) * params.fog;

    // Last frame's thickness lives in alpha, because the shader wrote it there
    // premultiplied. Relaxing *toward* the field rather than copying it is the
    // whole of "refog": the host does not know how fast fog returns, so it does
    // not get a parameter for it — the shader decides with `regrow`.
    var thickness = mix(textureSample(previous_tex, linear_sampler, uv).a, ceiling, params.regrow);

    // The cursor wipes. No press required: on a still frame "the pointer is
    // here" is all we know, and requiring a drag would make `sheen preview`
    // unable to show the one thing this pack is for. Guarded, because (-1,-1)
    // is the host saying nobody is pointing at us.
    if (input.cursor.x >= 0.0) {
        let d = distance(uv, input.cursor);

        let brush = 1.0 - smoothstep(params.radius * 0.35, params.radius, d);
        thickness = thickness * (1.0 - brush * 0.97);

        // A click sends a ring outward. `press.y` keeps counting after the
        // button is released, so the ring travels instead of freezing — this
        // is why the age is a number rather than a bool.
        if (input.press.y >= 0.0) {
            let ring_radius = input.press.y * 0.62;
            let ring = 1.0 - smoothstep(0.0, 0.06, abs(d - ring_radius));
            let fade = clamp(1.0 - input.press.y * 0.55, 0.0, 1.0);
            thickness = thickness * (1.0 - ring * 0.9 * fade);
        }
    }

    thickness = clamp(thickness, 0.0, 1.0);
    // Below this the fog is a rounding error; dropping it keeps the wiped area
    // genuinely clear instead of a 2/255 haze.
    if (thickness < 0.004) {
        discard;
    }

    // What the fog gives back: mostly its own scatter, plus a little of the
    // desktop seen through it, plus a sheen where the water is thickest.
    let sharp = textureSample(desktop_tex, linear_sampler, uv + drops * 0.0016).rgb;
    let scatter = vec3<f32>(0.70, 0.75, 0.87);
    let sheen = smoothstep(0.30, 0.95, thickness);
    let colour = mix(scatter, sharp * 1.30, 0.32) * (0.86 + 0.42 * sheen);

    // Premultiplied: colour scaled by coverage, not merely tagged with it.
    return vec4<f32>(colour * thickness, thickness);
}
