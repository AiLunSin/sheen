# Architecture

Sheen is a small workspace with a strict dependency direction: the data model
and the renderer never call into the platform layer, and the platform layer
never parses a pack.

```mermaid
flowchart TD
    app["sheen-app<br/>bin: sheen"] --> core["sheen-core"]
    app --> gpu["sheen-gpu"]
    app --> win["sheen-win"]
    gpu --> core
    win --> core
    win --> gpu
    mcp["sheen-mcp"] -. spawns .-> app
    service["sheen-service"] -. spawns .-> app
    service --> gui["sheen-gui<br/>static assets"]
```

| Crate | Depends on | Contains |
|---|---|---|
| `sheen-core` | — | Manifests, parameters, render graph, uniform layout, platform traits |
| `sheen-gpu` | `sheen-core` | wgpu renderer, naga shader inspection, ping-pong textures, PNG read/write |
| `sheen-win` | `sheen-core`, `sheen-gpu` | Overlay window, DirectComposition, capture, input, multi-window |
| `sheen-app` | all three | CLI and process entry point |
| `sheen-mcp` | none (shells out) | MCP server |
| `sheen-service` | `sheen-gui` (assets) | HTTP server |
| `sheen-gui` | none | HTML, CSS and JavaScript strings |

`sheen-core` and `sheen-gpu` contain no Windows types. `cargo check -p sheen-core
-p sheen-gpu` works on any host, even though the binary does not.

## From pack to frame

```
manifest.json ──> Effect ──> RenderGraph ──> host passes
                      │                        │
effect.wgsl ──> naga validation ──> wgpu pipeline
                                               │
                                   render to Rgba8Unorm
                                               │
                     ┌─────────────────────────┴──────────────────────┐
                     │ preview                                        │ run
                     ▼                                                ▼
              readback + CPU composite                        present to swapchain
                     │                                                │
                  PNG file                                   DirectComposition → DWM
```

### Loading

`Effect::from_dir` reads both files, parses the manifest with `serde_json`,
validates parameter keys and builds the uniform layout. `shader::inspect` parses
the WGSL with naga and records the entry point and bindings. Neither step needs
a GPU, which is why `check` works on a build machine without one.

### Render graph

`RenderGraph` is an ordered list of `Pass` values. It comes from either the
manifest's `graph` kind or an explicit `passes` array, in that order of
precedence. The host uses it for two decisions:

- whether to start capture (only graphs that read the desktop)
- whether to allocate a second render target for feedback

`pass_status` reports whether each stage has a host implementation. `plan` and
`run` print that status next to the declared graph.

### Renderer

`Renderer` owns the wgpu instance, adapter, device, queue, pipeline and textures.

- One fullscreen triangle covers the target. Its vertex shader emits `uv` with a
  top-left origin, matching PNG row order.
- The fragment entry point is the pack's `fs_main`. Its output is
  `Rgba8Unorm`, premultiplied.
- `Params` is a single uniform buffer. The layout is computed by
  `UniformLayout`, not by a convention, and `plan` prints it.
- Binding 3 is a CPU box blur of the desktop, built lazily and only when the
  shader declares that binding.
- Binding 4 is a ping-pong pair. Each frame reads the target it did not write.
- Packs with an explicit `passes` array that includes `refract` run one extra
  host pass: the shader output is treated as a perturbation field and the
  desktop is sampled through it.
- A separate present shader copies the effect output to the swapchain. It takes a
  crop rectangle, which is how one rendered frame can be displayed by several
  region windows.

`preview` reads the frame back and composites it on the CPU. `run` hands the
frame to `sheen-win`, which presents it unchanged to a swapchain configured with
`PreMultiplied` alpha. DWM performs the final composite.

### PNG output

`Rgba` is a plain CPU image. `preview` uses it for three things: reading
`--desktop` screenshots, writing the output, and composing montages. The
compositing formula is `out = src.rgb + dst.rgb * (1 - src.a)`, matching
premultiplied alpha.

## Window and composition

`sheen-win::window::Overlay` owns one HWND and one composition tree.

- Window style: `WS_POPUP`, with `WS_EX_LAYERED`, `WS_EX_TRANSPARENT`,
  `WS_EX_NOACTIVATE`, `WS_EX_TOOLWINDOW` and `WS_EX_NOREDIRECTIONBITMAP`.
  `WS_EX_TOPMOST` is added or removed per placement.
- The surface is a `wgpu` swapchain created from an `IDCompositionVisual`
  surface. The swapchain format is `Bgra8Unorm` (or the adapter's preferred
  format) and the alpha mode must be `PreMultiplied`; if the adapter does not
  offer it, the run fails instead of showing an opaque window.
- `WS_EX_TRANSPARENT` plus `HTTRANSPARENT` from `WM_NCHITTEST` make the overlay
  click-through. F8 clears the bit for a session where the overlay should capture
  clicks; Escape always restores pass-through and exits.
- `WDA_EXCLUDEFROMCAPTURE` keeps the overlay out of screen captures.
- A resize or DPI change (`WM_SIZE`, `WM_DPICHANGED`) rebuilds the swapchain and
  the renderer targets. Feedback state is reset and reported through
  `state_reset_on_resize`.

### Placement

Placement sets the band and, for `icon_below`, re-parents the window.

| Band | Mechanism | Exactness |
|---|---|---|
| `above_windows` | Topmost window | Exact |
| `below_windows` | `SetWindowPos(HWND_BOTTOM)` | Approximate; DWM/Explorer decide the final relationship |
| `icon_above` | Window band adjacent to the icon host | Approximate; no public API |
| `icon_below` | Re-parent into Explorer's `SHELLDLL_DefView` host | Works, but depends on shell internals |

The run report contains the requested and effective band, an `exact` flag and a
degrade reason. It never reports a band as exact when it was approximated.

### Multi-window

With `--multi-window`, each `--region` gets its own HWND, composition target,
swapchain and `Renderer`. The maximum is four windows. Every region window runs
its own effect pass over the whole frame and presents its crop, so the cost grows
with the number of regions.

- Regions can span different bands; a region's band overrides `--placement`.
- Seams between adjacent regions are measured and reported in pixels.
- Region geometry is fixed for the session. A later resize does not rebuild the
  region windows, which is reported as `region_resize`.
- The frame-rate target is 30 fps; falling below it is reported as
  `fps_below_target`.

## Capture and input

Both are optional and both are read once per frame while the overlay runs.

- `DesktopCapture` performs a GDI `BitBlt` of the primary monitor and downscales
  it to the render size. It starts only when the graph needs the desktop.
- `WinInput` polls `GetCursorPos` and `GetAsyncKeyState(VK_LBUTTON)` and converts
  the result into the 16-byte `Input` block. A click-through window receives no
  mouse messages, so this global read is the only source.

If either session cannot start, the effect still renders with a still image or
idle input, and the run reports `live_capture` or `live_input` in `gaps`.

## Threading

- The CLI, renderer and overlay run on the process's main thread. There are no
  worker threads in the rendering path.
- `sheen-service` runs one `tiny_http` server loop and spawns the `sheen` binary
  for each API request.
- `sheen-mcp` handles one JSON-RPC line at a time on stdin and spawns the CLI per
  tool call.

This is deliberate: fewer threads means fewer synchronization points around
DirectComposition and the swapchain.

## Platform seam

`sheen-core::platform` defines three traits:

| Trait | Purpose |
|---|---|
| `CaptureSource` | Produce a desktop frame |
| `WindowTarget` | Provide a presentation surface |
| `InputSource` | Produce pointer events |

`sheen-win` implements all three. A future Linux or macOS backend can implement
the same traits without touching the parser, the graph or the renderer.

## Errors and gaps

- Hard failures return an `OverlayError` with a `stage` field, which the CLI maps
  to `overlay_window`, `overlay_surface`, `overlay_hotkey` or `render_error`.
- Non-fatal limitations are reported as `gaps`. Graph gaps come from
  `pass_status`; placement gaps are static facts about the platform; runtime gaps
  describe what this particular run could not start.

Both are data, not prose: callers can branch on `error.code` and `gaps[].id`.

## Why Direct3D 12 only

`wgpu` is built with the `dx12` backend only. The default feature set includes a
GLES backend whose build script requires a real WGL context, which fails in
headless CI. Vulkan and Metal provide no benefit for a Windows-only overlay, and
the surface is a DirectComposition visual regardless.

## Limits

The architecture is one fragment shader over a captured desktop. It is not a
compositor for arbitrary scene graphs:

- no compute, geometry or tessellation stages
- no host-side bloom, lighting or blur chain (binding 3 is the only blur)
- one swapchain per window; four windows maximum
- no audio, timers or network I/O inside an effect
