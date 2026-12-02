// A contract fixture: reads a color (vec4) and an enum (u32) so the uniform
// layout tests a 16-byte-aligned member and a non-f32 member, not just f32.
// `sheen plan spectrum` prints this struct; keep the two in step.

struct Params {
    resolution: vec2<f32>,   // offset 0
    time: f32,               // offset 8
    // 4 bytes padding to the vec4's 16-byte lane
    tint: vec4<f32>,         // offset 16
    mode: u32,               // offset 32  (enum index: 0 = bars, 1 = rings)
};

@group(0) @binding(2) var<uniform> params: Params;

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let bars = step(0.5, fract(uv.x * 9.0));
    let radius = distance(uv, vec2<f32>(0.5));
    let rings = smoothstep(0.25, 0.30, fract(radius * 6.0 - params.time * 0.5));

    var field = bars;
    if (params.mode == 1u) {
        field = rings;
    }

    // premultiplied: rgb already scaled by alpha
    let alpha = field * params.tint.a;
    return vec4<f32>(params.tint.rgb * alpha, alpha);
}