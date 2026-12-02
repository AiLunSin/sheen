# Writing an effect

An effect is a directory with two files:

```
packs/<id>/
├── manifest.json    parameters, graph kind, metadata
└── effect.wgsl      one fragment shader
```

`effect.wgsl` must export `fs_main` and return premultiplied colour. The host
derives the uniform block, the render graph and the available controls from
`manifest.json`.

## The edit loop

```console
sheen new ripple                    # create a working pack at packs/ripple
sheen check ripple                  # validate manifest, shader and bindings
sheen preview ripple -o frame.png   # render one frame, then open it
sheen run ripple --seconds 5        # optional: see it on the overlay
```

Edit `effect.wgsl` and repeat. There is no build step and no daemon; each command
reads the files from disk. `run --watch` reloads an open overlay when either
file changes.

`preview` accepts flags that shorten the loop:

| Flag | Effect |
|---|---|
| `--time 4.5` | Render a different moment of the animation |
| `--frames 60` | Simulate frames before readback. Default 1, or 60 for `feedback` |
| `--size 1600x900` | Change the output size |
| `--desktop shot.png` | Use a screenshot instead of the synthetic backdrop |
| `--desktop live` | Grab the primary screen (requires an interactive desktop) |
| `--cursor 0.4,0.5` | Set the pointer position for effects that read binding 5 |
| `--click` | Press the button on the first simulated frame |
| `--param speed=2` | Override a parameter without editing the manifest |
| `--every 10` | Write a numbered frame sequence |
| `--compare` | Write a montage of the first and last frame |
| `--compare-with 0,2` | Write a montage of two specific times |
| `--region x,y,w,h` | Keep the effect only inside the rectangle |

## Manifest reference

```json
{
  "id": "ripple",
  "name": "Ripple",
  "description": "Concentric waves that bend the desktop.",
  "graph": "refractive",
  "params": [
    {
      "key": "speed",
      "label": "Speed",
      "kind": { "type": "float", "min": 0.0, "max": 4.0 },
      "default": 1.0
    }
  ]
}
```

| Field | Required | Type | Notes |
|---|---|---|---|
| `id` | yes | string | Unique. Also the folder name and the argument to `check`, `preview` and `run`. |
| `name` | yes | string | Display name. |
| `description` | no | string | One or two sentences. |
| `graph` | no | enum | `additive` (default), `emissive`, `refractive` or `feedback`. |
| `passes` | no | array | Ordered pass list, for effects that combine stages. Takes precedence over `graph`. |
| `params` | no | array | Parameter declarations. `resolution` and `time` are reserved keys. |

Unknown fields are ignored so a pack can carry extra metadata. Invalid types are
reported by `check` with the offending field path.

### Graph kinds

`graph` tells the host what to prepare and how many frames `preview` simulates.

| `graph` | Host work | `--frames` default | Use for |
|---|---|---|---|
| `additive` | none | 1 | effects that sit on top and never read the screen |
| `emissive` | none today | 1 | glowing effects |
| `refractive` | desktop capture | 1 | glass, water, fog |
| `feedback` | ping-pong buffer | 60 | trails, accumulation, wiping |

`additive` is the default deliberately: a pack that forgot to declare a graph
must never start recording the screen.

### Passes

Use `passes` when one effect needs more than one stage, for example a feedback
effect that also refracts the desktop:

```json
{
  "graph": "feedback",
  "passes": [
    { "kind": "feedback",  "reads": [4] },
    { "kind": "capture",   "reads": [0] },
    { "kind": "refract",   "reads": [0] },
    { "kind": "composite", "reads": [] }
  ]
}
```

`passes` takes precedence over `graph`. Unknown kinds and inconsistent
declarations are reported by `check`. `sheen plan` marks each pass `[runs]` or
`[declared]`.

| Pass kind | Host-side today | What it means |
|---|---|---|
| `feedback` | yes | Previous frame is available on binding 4 |
| `capture` | yes | Desktop image is available on binding 0 |
| `composite` | yes | Premultiplied output is blended with the desktop |
| `refract` | combination packs | A host pass treats the shader output as a perturbation field and samples the desktop through it |
| `normal_height` | no | The shader computes its own field |
| `lighting` | no | Lighting happens inside the shader |
| `bloom` | no | Emissive packs do their own glow |
| `blur` | approximated | A CPU blur feeds binding 3 when the shader declares it |

Validation rules:

- A pass reading binding 4 requires a `feedback` pass.
- A `feedback` pass requires something to read binding 4.
- A pass kind that does not exist is an error, not a warning.

Stages without a host implementation still compile and render; the shader is
responsible for them. `plan` prints the general status of each stage; a
`passes` array containing `refract` runs the host perturbation pass in addition
to the shader.

### Parameters

```json
{
  "key": "density",
  "label": "Density",
  "kind": { "type": "float", "min": 0.0, "max": 1.0 },
  "default": 0.62
}
```

| `kind.type` | Extra fields | Uniform type | `default` | Use for |
|---|---|---|---|---|
| `float` | `min`, `max` | `f32` | number | sliders |
| `bool` | — | `u32` (0 or 1) | `true` / `false` | toggles |
| `color` | — | `vec4<f32>` | `[r, g, b, a]` | tints |
| `enum` | `options` (array of strings) | `u32` (index) | one of `options` | modes |

`key` must be unique, must not be `resolution` or `time`, and should be
referenced as `params.<key>` in the shader. `label` is optional; the key is used
when it is missing.

Float values are clamped to `min`/`max` before they reach the shader. A parameter
declared in the manifest but never read in the shader is reported as
`unused_param` by `check`.

## Shader contract

```wgsl
@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32>
```

- `uv` runs from `(0, 0)` at the top-left to `(1, 1)` at the bottom-right. The
  origin matches PNG row order, not the usual GPU convention.
- The return value is premultiplied RGBA. The host composites it over the
  desktop.
- The entry point name and signature are fixed. `check` reports
  `missing_entry_point` or `entry_point_signature` when they differ.

Helpers such as `hash`, `noise`, `fbm` and `gaussian` are available; see the
packs in `packs/` for usage. WGSL is validated with naga, so a shader that
compiles here compiles on the GPU.

## Bindings

Bindings are positional. Declare only the slots you read.

| Binding | Type | Contents |
|---|---|---|
| `0` | `texture_2d<f32>` | Desktop image |
| `1` | `sampler` | Linear filtering, clamped edges |
| `2` | `uniform Params` | `resolution`, `time`, then the manifest parameters in order |
| `3` | `texture_2d<f32>` | Blurred copy of the desktop |
| `4` | `texture_2d<f32>` | Previous frame. Requires `"graph": "feedback"` |
| `5` | `uniform Input` | Cursor position and press state |

Putting the wrong resource in a slot is caught by `check` and reported as
`binding_contract`. `binding 2` must be declared by every effect.

`binding 3` is expensive: it is a CPU blur of the whole desktop, about 650 ms at
1600x900. Only declare it when the effect needs a blurred background.

### Previous frame

```wgsl
@group(0) @binding(4) var previous_tex: texture_2d<f32>;

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let trail = textureSample(previous_tex, linear_sampler, uv) * 0.96;
    let spark = 1.0 - smoothstep(0.0, 0.02, distance(uv, vec2<f32>(0.5)));
    return trail + vec4<f32>(spark, spark, spark, spark);
}
```

Both buffers are cleared before the first frame, so the first read is
transparent black. The output of one frame is the input of the next; there is no
hidden blur or clamp in between. Premultiplied alpha compounds, so an alpha
mistake gets worse every frame.

A `feedback` pack renders 60 frames by default. `--time 1.0 --frames 60` means
one second of accumulation ending at `t = 1.0`. Simulated frames are spaced at
`1/60 s`.

### Input

```wgsl
struct Input {
    cursor: vec2<f32>,   // normalised, top-left origin; (-1,-1) = no pointer
    press:  vec2<f32>,   // x = held (0/1), y = seconds since press (-1 = never)
};
@group(0) @binding(5) var<uniform> input: Input;
```

`cursor` is normalised, so `0.5,0.5` is the centre at any `--size`. Guard on
`input.cursor.x >= 0.0`; a headless render without `--cursor` supplies
`(-1,-1)`. `press.y` keeps counting after release, which lets a click ring keep
expanding.

`--click` presses the button on the first simulated frame. Combined with
`--frames 60`, that is a click and one second of its aftermath.

In `run`, `binding 5` is fed from the real global pointer. If the input session
cannot start, the effect receives idle input and the run reports a `live_input`
gap.

The input block is separate from `Params` so that adding it did not shift the
offset of every existing parameter.

## Uniform layout

The first two `Params` fields are fixed; the rest are the manifest parameters in
order.

```wgsl
struct Params {
    resolution: vec2<f32>,   // offset 0
    time: f32,               // offset 8
    density: f32,            // offset 12
    warmth: f32,             // offset 16
};
```

Do not compute offsets by hand. `sheen plan <id>` prints the layout the renderer
uses:

```console
$ sheen plan rain
uniform block · @group(0) @binding(2) · 32 bytes
  offset   0  resolution   vec2<f32>
  offset   8  time         f32
  offset  12  intensity    f32
  ...
```

The rules are WGSL's: `f32` and `u32` align to 4 bytes, `vec2<f32>` to 8,
`vec4<f32>` to 16, and the struct is padded to a multiple of 16.

`resolution` is the render size in pixels. `time` is the time of the current
frame in seconds. Both are written by the host every frame.

## Alpha

The host composites with premultiplied alpha. `preview` applies
`out = src.rgb + dst.rgb * (1 - src.a)` on the CPU; `run` writes the same
premultiplied output to a `PreMultiplied` swapchain and lets DWM composite it.

- Opaque effects return `vec4(colour, 1.0)`, with the desktop already sampled
  into `colour`.
- Transparent effects return `vec4(colour * alpha, alpha)`.

The common mistake is returning `vec4(colour, alpha)` with straight colour. It
looks almost right over dark backgrounds and produces bright fringes over light
ones. The other is mixing toward the background before multiplying by alpha: fog
written that way disappears, because `bg * a + bg * (1 - a)` is `bg`.

## Packaging

A pack can be distributed as a directory or as a single `.sheen` file. A
`.sheen` file is a zip with `manifest.json` and `effect.wgsl` at its root or
inside one top-level folder:

```console
Compress-Archive -Path packs\rain\* -DestinationPath rain.sheen
sheen install rain.sheen
```

`install` validates first, then stages the files and renames them into place. It
never overwrites an existing `packs/<id>`.

## Debugging

| Symptom | Likely cause |
|---|---|
| Black frame | `fs_main` missing, or output alpha is 0 |
| Bright edges | Straight alpha instead of premultiplied |
| Fog invisible | Background multiplied by alpha |
| Garbage colours, no error | `Params` order does not match the manifest |
| Slider does nothing | Parameter declared but never read (`unused_param`) |
| Stateful effect looks empty | `--frames 1` or another low frame count |
| Wipe never clears | Binding 4 read without `"graph": "feedback"` |
| Circle in the corner | `cursor` is `(-1,-1)` and used without a guard |
| Blurry preview is slow | Binding 3 is declared; the aux blur is CPU-bound |

`check` covers structure, `preview` covers appearance, and `plan` shows the
actual uniform bytes. If a frame is wrong, the cause is usually in the shader,
not in the host.

## Limits

- One fragment shader per effect. No compute, geometry or particle systems.
- Host-provided passes are capture, feedback, compositing and the combination
  refract pass. You cannot add, reorder or repeat shader passes.
- Desktop capture is live in `run` and `preview --desktop live`; the default
  `preview` uses a synthetic image or a screenshot you pass in.
- The pointer is live in `run`; headless previews use `--cursor` and `--click`.
- Single-window `run` rebuilds its targets on resize and DPI changes.
  Multi-window regions keep the geometry they were started with.
- Output sizes are limited to 16–7680 pixels per side.
