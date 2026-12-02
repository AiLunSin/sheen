//! Starter files for `sheen new`.
//!
//! The template is a working effect rather than an empty skeleton, so the
//! first preview shows something and the first edit has a visible result.

/// Manifest for a new pack. `{id}` and `{name}` are substituted.
pub fn manifest(id: &str, name: &str) -> String {
    format!(
        r#"{{
  "id": "{id}",
  "name": "{name}",
  "description": "Concentric ripples that bend the desktop.",
  "graph": "refractive",
  "params": [
    {{
      "key": "speed",
      "label": "Speed",
      "kind": {{ "type": "float", "min": 0.0, "max": 4.0 }},
      "default": 1.0
    }},
    {{
      "key": "strength",
      "label": "Strength",
      "kind": {{ "type": "float", "min": 0.0, "max": 1.0 }},
      "default": 0.35
    }}
  ]
}}
"#
    )
}

/// Shader for a new pack.
///
/// Everything between the numbered steps is meant to be edited. The structure
/// around it — bindings, `Params` layout, premultiplied alpha — is what the
/// host expects, so it should be left alone until the author knows why.
pub fn shader() -> &'static str {
    r#"// A Sheen effect. Edit the parts marked STEP 1..3 and reload.
//
// Bindings, the Params layout and premultiplied alpha are host contract.
// Everything else is yours.

@group(0) @binding(0) var desktop_tex: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;

struct Params {
    resolution: vec2<f32>,   // always
    time: f32,               // always, seconds
    speed: f32,              // STEP 1: must match manifest `params`, in order
    strength: f32,
};
@group(0) @binding(2) var<uniform> params: Params;

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    // STEP 2: build a wave. Try changing 40.0 — smaller is wider.
    let centre = vec2<f32>(0.5, 0.5);
    let d = distance(uv, centre);
    let wave = sin(d * 40.0 - params.time * params.speed) * 0.5 + 0.5;

    // STEP 3: displace the sample position. This is what makes it look like
    // glass instead of a decal — the desktop itself is what moves.
    let dir = normalize(uv - centre + vec2<f32>(1e-5, 1e-5));
    let bent = uv + dir * wave * 0.01 * params.strength;

    let bg = textureSample(desktop_tex, linear_sampler, bent);

    // Premultiplied alpha: opaque effect, alpha = 1.
    return vec4<f32>(bg.rgb, 1.0);
}
"#
}
