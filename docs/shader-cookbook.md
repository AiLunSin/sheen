# Sheen Shader Cookbook

A pack is a folder with `manifest.json` + `effect.wgsl`. The shader is one
fragment entry point `fs_main`. This cookbook covers the five things almost every
author gets wrong, each with a runnable example from `packs/`.

Run any example with:

```
sheen check <id>
sheen preview <id> -o frame.png
sheen plan <id>          # shows parameters, uniform layout, declared vs implemented passes
```

## 1. Binding layout (0–5)

Bindings are positional; declare only the ones you read, skip the rest.

| binding | type | meaning | example |
|---|---|---|---|
| 0 | `texture_2d<f32>` | the desktop behind the effect | `rain` (refracts it) |
| 1 | `sampler` | linear + clamp | every pack |
| 2 | `uniform Params` | resolution, time, then your params in manifest order | `rain` |
| 3 | `texture_2d<f32>` | a blurred copy of the desktop (GPU blur) | `mist` |
| 4 | `texture_2d<f32>` | previous frame (feedback ping-pong) | `wipe` |
| 5 | `uniform Input` | cursor + press | see `uniform.input` in `sheen schema` |

Minimal shader reading only binding 0 and params:

```wgsl
@group(0) @binding(0) var desktop: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var<uniform> params: Params;

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    return textureSample(desktop, samp, uv);
}
```

## 2. Uniform alignment

`Params` starts with `resolution: vec2<f32>, time: f32`, then your fields in
manifest order. Alignment is the WGSL rule: `f32/u32 = 4`, `vec2 = 8`,
`vec4 = 16`, and the struct is padded to a multiple of 16. Let `sheen plan <id>`
print the exact offsets rather than guessing. See `rain` for scalars and `spectrum`
for `color`/`enum` fields.

## 3. Feedback (binding 4)

Only a `"graph": "feedback"` pack may read binding 4. Frame 0 reads transparent
black; each frame reads the target it did not write. Feedback packs default to 60
simulated frames in `preview`. See `wipe`:

```wgsl
@group(0) @binding(4) var previous: texture_2d<f32>;
// mix the previous frame with a decay to build trails / accumulation
```

## 4. Blur (binding 3) and bloom (emissive)

- **Blur**: read binding 3 for a blurred copy of the desktop. Only packs that
  declare it pay for it (the host builds a GPU separable blur on demand). See
  `mist`.
- **Bloom**: an `emissive` graph (or an explicit `bloom` pass) gets an additive
  halo of bright areas added back onto the frame by the host. You do **not**
  implement the halo yourself — just make the bright parts bright. See `magma`.
  `sheen plan <id>` marks these passes `[runs]`.

## 5. Premultiplied alpha

Return **premultiplied** colour: `vec4(rgb * a, a)`. The host composites with DWM
(for a window) or on the CPU (for a PNG), and never second-guesses your alpha.

```wgsl
let a = 0.5;
return vec4<f32>(color * a, a);   // correct
// return vec4<f32>(color, a);    // wrong: colour is not premultiplied
```

A shader that returns straight (non-premultiplied) colour composites too bright;
`preview` exists to catch exactly that before it reaches the screen.

---

Every example under `packs/` is machine-checked: `cargo test -p sheen-app` runs
`tests/packs.rs`, which loads each pack and compiles its shader, so a cookbook
snippet that drifts from the contract fails CI.