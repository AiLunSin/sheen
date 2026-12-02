# Sheen

[![CI](https://github.com/AiLunSin/sheen/actions/workflows/ci.yml/badge.svg)](https://github.com/AiLunSin/sheen/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Sheen renders WGSL fragment shaders in a transparent, click-through window over
the Windows desktop. An effect is a small pack — a JSON manifest and a shader
file — that can be previewed to a PNG and then run live without recompiling.

Sheen is pre-alpha. The pack format and CLI flags may change between releases.

## Download (no build required)

Grab `sheen-studio-lite-*.zip` from the
**[latest release](https://github.com/AiLunSin/sheen/releases/latest)**. Unzip
it and double-click `sheen-studio.exe` to open the Studio — no Rust, Node.js or
command line needed.

- Windows 10/11 (Microsoft Edge WebView2 Runtime usually ships with it).
- Keep `sheen.exe` next to `sheen-studio.exe`; the zip already does this.

Want the source and the prebuilt binaries? Use `sheen-studio-full-*.zip`.

![Four effects over a synthetic desktop: rain, wipe, magma and mist](docs/assets/hero.png)

## Contents

- [Download](#download-no-build-required)
- [How it works](#how-it-works)
- [Demo](#demo)
- [Features](#features)
- [Requirements](#requirements)
- [Installation](#installation)
- [Quick start](#quick-start)
- [Commands](#commands)
- [Effect packs](#effect-packs)
- [Overlay placement](#overlay-placement)
- [Configuration](#configuration)
- [Architecture](#architecture)
- [Performance](#performance)
- [Troubleshooting](#troubleshooting)
- [Development](#development)
- [Documentation](#documentation)
- [Roadmap](#roadmap)
- [Contributing](#contributing)
- [License](#license)

## How it works

A pack declares the inputs it needs. The host prepares them, runs the pack's
`fs_main` once per pixel and composites the result with premultiplied alpha.

| Binding | Resource | Available when |
|---|---|---|
| 0 | Desktop image | always |
| 1 | Linear sampler | always |
| 2 | `Params` uniform | always |
| 3 | Blurred desktop | shader declares it |
| 4 | Previous frame | `"graph": "feedback"` |
| 5 | `Input` uniform | shader declares it |

`preview` renders the same frames headlessly into a texture and writes a PNG, so
an effect can be checked without a display or a visible window. `run` presents
frames through a layered DirectComposition surface that ignores hit-testing, so
clicks reach the window underneath.

The manifest parser, render graph, uniform layout and renderer contain no
Windows types. Only `sheen-win` talks to the operating system.

## Demo

![Wipe: the cursor clears fog and a click sends a ring through it](docs/assets/wipe-demo.gif)

`wipe` is a feedback pack: it keeps the previous frame, clears a disc around the
cursor and lets the fog grow back. The clip is rendered headlessly, not recorded
from a screen:

```console
sheen preview wipe --every 2 --frames 90 --size 640x360 --cursor 0.5,0.5 --click
```

## Features

- Fragment-shader effects with live desktop capture and refractive sampling
- Headless preview to PNG, including frame sequences and side-by-side montages
- Ping-pong feedback buffer for trails, accumulation and wiping
- Global cursor and click input
- Click-through, always-on-top overlay with four placement modes
- Up to four independently placed regions in separate animated windows
- Pack validation without a GPU: manifest, WGSL parse, WGSL types, binding
  contract and unused parameters
- Stable JSON output and exit codes on every command
- MCP server and a local web UI built on the same CLI contract
- Hot reload with `run --watch`
- `sheen-studio`: a Tauri 2 desktop app (React + Vite) over the same CLI
  contract, opened by double-click with no browser and no token to copy

## Requirements

| | |
|---|---|
| OS | Windows 10 or 11, x64 |
| GPU | Direct3D 12 driver. This is the only wgpu backend compiled in |
| Rust | 1.85 or newer (the workspace uses edition 2024) |

macOS and Linux are not supported. The core and GPU crates are
platform-independent, but the CLI depends on `sheen-win` for `run`.

## Installation

From source:

```console
git clone https://github.com/AiLunSin/sheen.git
cd sheen
cargo build --release
```

The binary is `target/release/sheen.exe`. To put it on `PATH`:

```console
cargo install --path crates/sheen-app
```

### Native window

`sheen-studio` is a Tauri 2 desktop app. The UI is React + Vite, and every
action is a Tauri IPC command that shells out to `sheen --json`. Double-click
the executable and the Studio is there: no browser, no address bar, no token to
copy.

Build the UI once, then the app (the `ui/dist` bundle is embedded at compile
time):

```console
cd crates/sheen-studio/ui
npm install
npm run build
cd -
cargo build --release -p sheen-app -p sheen-studio
```

To put both binaries on `PATH`:

```console
cargo install --path crates/sheen-app
cargo install --path crates/sheen-studio
```

`sheen-studio.exe` locates `sheen.exe` next to itself, then on `PATH`, so
install both. The window requires the Microsoft Edge WebView2 Runtime, which
ships with Windows 10 and 11.

LLM generation is configured in the app's **设置** page. Base URL and Model are
written to `%APPDATA%\Sheen Studio\config.json`; the API key goes to the
Windows Credential Manager (`sheen-studio/llm-api-key`) and is never written to
the config file. The page also offers a connection test.

The optional MCP server and the browser-served web UI are separate binaries:

```console
cargo build --release -p sheen-mcp -p sheen-service
cargo install --path crates/sheen-mcp
cargo install --path crates/sheen-service
```

No installer, service or registry entry is created.

## Quick start

```console
$ sheen new ripple
  created packs/ripple/manifest.json
  created packs/ripple/effect.wgsl

$ sheen check ripple
ok  packs/ripple
  id            ripple
  name          Ripple
  shader        1246 bytes · fs_main · 3 bindings
  params        2
  uniform       32 bytes · resolution, time, speed, strength

$ sheen preview ripple -o frame.png
rendered ripple → frame.png
  frame     1280x720 · t = 1.00s · 1 frame
  desktop   synthetic

$ sheen run ripple
```

Edit `packs/ripple/effect.wgsl` and run the command again. There is no build
step and no daemon. With `run --watch` the overlay reloads when the pack files
change.

Packs and effects are resolved relative to the current directory:

1. `./packs/<id>/`
2. the packs embedded in the binary at build time

A pack on disk shadows the built-in with the same id.

## Commands

| Command | Description |
|---|---|
| `sheen list` | List packs found in `./packs` plus built-ins |
| `sheen new <id>` | Create a working pack at `./packs/<id>` |
| `sheen install <dir\|file>` | Validate and install a pack directory or `.sheen` zip into `./packs`, atomically |
| `sheen check <id\|path>` | Validate the manifest, shader and binding contract |
| `sheen plan <id\|path>` | Print the render graph, parameters and exact uniform offsets |
| `sheen preview <id\|path>` | Render frames and write a PNG |
| `sheen run <id\|path>` | Run the overlay; Escape quits unless `--seconds` is set |
| `sheen schema` | Print the machine-readable interface description |

Every command that produces data accepts `--json` and returns stable error codes
with a hint. The complete flag reference is in [docs/cli.md](docs/cli.md).

Common flags:

```console
# preview: choose the frame, size and backdrop
sheen preview rain -o frame.png --time 4.5 --frames 60 --size 1600x900
sheen preview rain --desktop live                 # grab the primary screen
sheen preview rain --desktop shot.png             # use a screenshot
sheen preview wipe --cursor 0.4,0.5 --click --frames 60
sheen preview rain --every 10 --frames 60         # numbered sequence
sheen preview rain --compare --frames 60          # first/last montage

# run: placement, input and lifetime
sheen run rain --seconds 30 --placement above_windows
sheen run rain --watch                            # reload on file changes
sheen run rain --multi-window --region 0,0,960,1080 --region 960,0,960,1080
```

## Effect packs

A pack is a directory with exactly two files:

```
packs/rain/
├── manifest.json
└── effect.wgsl
```

`manifest.json` declares metadata, parameters and the render graph. The shader
must export `fs_main`:

```json
{
  "id": "ripple",
  "name": "Ripple",
  "description": "Concentric waves that bend the desktop.",
  "graph": "refractive",
  "params": [
    { "key": "speed", "label": "Speed",
      "kind": { "type": "float", "min": 0.0, "max": 4.0 }, "default": 1.0 }
  ]
}
```

```wgsl
@group(0) @binding(0) var desktop_tex: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;

struct Params {
    resolution: vec2<f32>,
    time: f32,
    speed: f32,
};
@group(0) @binding(2) var<uniform> params: Params;

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let d = distance(uv, vec2<f32>(0.5));
    let w = sin(d * 40.0 - params.time * params.speed) * 0.5 + 0.5;
    let bent = uv + normalize(uv - vec2<f32>(0.5)) * w * 0.01;
    let bg = textureSample(desktop_tex, linear_sampler, bent);
    return vec4<f32>(bg.rgb, 1.0);
}
```

The `graph` field selects what the host prepares:

| `graph` | Host work | Use for |
|---|---|---|
| `additive` (default) | none | effects that sit on top and never read the screen |
| `emissive` | none today | glowing effects |
| `refractive` | desktop capture | glass, water, fog |
| `feedback` | ping-pong buffer | trails, accumulation, wiping |

`passes` can be declared as an ordered array when an effect combines stages.
`sheen plan` marks each stage `[runs]` or `[declared]`.

The full authoring reference is
[docs/writing-an-effect.md](docs/writing-an-effect.md).

## Overlay placement

`run --placement` selects the window band (default `above_windows`):

| Value | Result |
|---|---|
| `above_windows` | Exact. Over all normal windows. |
| `below_windows` | Approximate. Pinned near the DWM desktop band. |
| `icon_above` | Approximate. No public per-icon band exists. |
| `icon_below` | Re-parents into Explorer's icon host. Works, but depends on shell internals and may need re-attaching after an Explorer restart. |

Only `above_windows` is exact. Each run reports `placement.requested`,
`placement.effective`, `placement.exact` and `placement.degrade_reason`.

One window has one band. To split an effect across bands, pass `--multi-window`
with up to four `--region` rectangles. Sheen creates one layered window per
region and reports the measured seams and frame rate.

## Configuration

Sheen itself needs no configuration. The optional binaries read these variables:

| Variable | Used by | Default | Purpose |
|---|---|---|---|
| `SHEEN_BIN` | `sheen-mcp`, `sheen-service` | sibling executable, then `PATH` | Path to the `sheen` binary |
| `SHEEN_UI_BIND` | `sheen-service` | `127.0.0.1:0` | Listen address for the web UI |
| `SHEEN_UI_TOKEN` | `sheen-service` | generated | Access token for `/api/*` |
| `LLM_API_KEY` | `sheen-service` | unset | Enables pack generation; the feature is off without it |
| `LLM_BASE_URL` | `sheen-service` | `https://api.openai.com/v1` | OpenAI-compatible API base URL |
| `LLM_MODEL` | `sheen-service` | `gpt-4o-mini` | Model used for generation |
| `SHEEN_LLM_MAX_ATTEMPTS` | `sheen-service` | `3` | Validation retry budget |
| `SHEEN_LLM_TIMEOUT` | `sheen-service` | `60` | Request timeout in seconds |

## Architecture

```
sheen-app (bin: sheen)
   ├── sheen-core   manifests, parameters, render graph, uniform layout
   ├── sheen-gpu    wgpu renderer, naga validation, PNG readback
   └── sheen-win    layered window, DirectComposition, capture, input

sheen-mcp      JSON-RPC over stdio, shells out to `sheen --json`
sheen-service  local HTTP server, shells out to `sheen --json`
sheen-gui      static HTML/CSS/JS served by sheen-service (browser UI)
sheen-studio   Tauri 2 app: React UI, IPC calls to `sheen --json`
```

| Crate | Responsibility |
|---|---|
| `sheen-core` | Platform-independent data model, pack loading, graph and uniform layout. No Windows types. |
| `sheen-gpu` | Headless renderer, shader inspection, ping-pong textures, PNG output. |
| `sheen-win` | Transparent layered window, DirectComposition surface, GDI screen capture, global mouse input, multi-window regions. |
| `sheen-app` | The `sheen` CLI. Text and JSON are rendered from the same values. |
| `sheen-mcp` | MCP server wrapping the CLI. |
| `sheen-service` | HTTP API for the web UI. |
| `sheen-gui` | Static assets embedded into `sheen-service`. |
| `sheen-studio` | Tauri 2 desktop app: React/Vite UI over Tauri IPC commands that shell out to the CLI. |

Dependencies: [wgpu](https://wgpu.rs) and [naga](https://github.com/gfx-rs/wgpu/tree/trunk/naga),
the [`windows`](https://github.com/microsoft/windows-rs) crate, `png`, `tiny_http` and `serde_json`.
The desktop app adds [Tauri 2](https://tauri.app), React and Vite.

A deeper description of the pipeline, window setup and threading is in
[docs/architecture.md](docs/architecture.md).

## Performance

- Rendering is one full-screen fragment pass. Cost scales with shader work and
  with the overlay area, not with the number of packs on disk.
- The optional auxiliary texture (binding 3) is a CPU blur of the desktop. It
  costs about 650 ms at 1600x900 and is only built when a shader reads it.
- `preview` pays one GPU readback and one CPU composite per image. A montage or
  frame sequence pays for each frame it writes.
- Desktop capture is a GDI grab of the primary screen, taken once per rendered
  frame while the overlay is running.
- Multi-window runs animate each region in its own window. Each window has a
  swapchain and is presented independently.

Numbers depend on the GPU, the resolution and the shader. There is no benchmark
suite in the repository.

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| `no_gpu_adapter` | No Direct3D 12 adapter. Install or update the GPU driver. |
| `capture_unavailable` | `--desktop live` needs an interactive desktop. Pass a PNG or omit `--desktop`. |
| `overlay_window` / `overlay_surface` | Isolate the window from the effect with `cargo run -p sheen-win --bin overlay-probe -- --seconds 5`. |
| `overlay_hotkey` | Another process owns Escape globally. Close it, or let `--seconds` end the run. |
| Black preview | `fs_main` missing, or the shader returns alpha 0. |
| Bright fringes | Straight alpha. Return premultiplied colour: `vec4(rgb * a, a)`. |
| Parameter has no effect | `check` reports `unused_param`. Read the parameter in the shader or remove it. |
| Stateful effect looks empty | Use `--frames 60`; one frame is not enough for a feedback pack. |
| Effect is invisible in a screenshot | The overlay is excluded from capture (`WDA_EXCLUDEFROMCAPTURE`). Use `run --dump` for texture-level images. |
| `pack_exists` on install | `packs/<id>` already exists. Remove it or change the manifest id. |

## Development

```console
cargo build --workspace
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
```

Run the CLI from the workspace:

```console
cargo run -p sheen-app --bin sheen -- list
```

Run the window diagnostic without an effect:

```console
cargo run -p sheen-win --bin overlay-probe -- --seconds 5
```

Run the web UI:

```console
cargo run -p sheen-service
```

The service prints a local URL containing the access token.

## Documentation

- [Command reference](docs/cli.md) — every command and flag
- [Writing an effect](docs/writing-an-effect.md) — manifest, bindings, uniforms, alpha
- [Automation](docs/automation.md) — JSON, exit codes, MCP and the HTTP API
- [Architecture](docs/architecture.md) — renderer, window, capture and threading
- [Changelog](CHANGELOG.md)
- [Security policy](SECURITY.md)
- [Code of conduct](CODE_OF_CONDUCT.md)

## Roadmap

Planned work, in no particular order:

- Additional host passes (bloom, blur) for `passes` that are declared today but
  not implemented
- Resizable multi-window regions
- A pack archive command that produces `.sheen` files from a directory
- More sample packs and a shader cookbook

## Contributing

Issues and pull requests are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md)
first; the pack format and JSON interface are treated as contracts.

## License

MIT. See [LICENSE](LICENSE).
