# Command reference

```
sheen <command> [argument] [options] [--json]
```

`--json` may appear anywhere on the command line. Text output is the default.

## Pack resolution

Commands that take an effect accept either an id or a path:

```console
sheen check rain
sheen check packs/rain
sheen check ./some-other-pack
```

An id is resolved in this order:

1. `./packs/<id>/`
2. the packs embedded in the binary at build time

A pack on disk shadows the built-in with the same id. A path is used directly
and must contain `manifest.json` and `effect.wgsl`.

## `sheen schema`

Print a machine-readable description of the CLI: commands, flags, manifest
fields, shader contract, graph kinds, render passes and error codes.

```console
sheen schema --json
```

The output is stable enough to generate completion scripts or client bindings.

## `sheen list`

List every pack that resolves from the current directory.

```console
sheen list
sheen list --json
```

JSON output:

| Field | Type | Meaning |
|---|---|---|
| `count` | number | Number of packs that loaded |
| `effects` | array | `id`, `name`, `description`, `graph`, `params`, `source` |
| `skipped` | array | Packs that failed to load, with `path`, `code`, `message` |

A broken pack does not hide the working ones. `skipped` is empty when everything
loaded.

## `sheen new <id>`

Create `./packs/<id>` with a manifest and a shader that already renders.

```console
sheen new ripple
```

The id becomes the directory name and the manifest id. It must be usable as a
directory name on Windows. The scaffold fails if the directory exists.

JSON output: `path`, `created` (file list), `next` (suggested commands), `note`.

## `sheen install <dir|file>`

Validate a pack and copy it into `./packs/<id>`, where `id` comes from the
manifest.

```console
sheen install .\downloads\aurora
sheen install aurora.sheen
```

- A directory is validated in place and then copied.
- A `.sheen` file is a zip containing `manifest.json` and `effect.wgsl` either
  at its root or inside a single top-level folder. It is extracted to a unique
  temporary directory first.
- Validation compiles the shader before the destination is touched.
- The destination is staged and renamed into place, so a failed install never
  leaves a partial pack.
- An existing `packs/<id>` is not overwritten: the command fails with
  `pack_exists`.

JSON output: `id`, `path`, `files`. Errors use `sheen_invalid`, `pack_exists` or
`io_error`.

## `sheen check <id|path>`

Validate the manifest, parse and type-check the WGSL, inspect the entry point and
verify the binding contract. No GPU is required.

```console
sheen check rain
sheen check rain --json
```

It checks:

- `manifest.json` parses and has `id`, `name` and valid `params`
- `effect.wgsl` parses and passes WGSL type validation
- `fs_main` exists with the expected signature
- binding slots match their resource types
- `passes` form a consistent graph when declared
- declared parameters are read by the shader

JSON output:

| Field | Meaning |
|---|---|
| `effect` | Parsed manifest |
| `shader` | `bytes`, `entry_point`, `bindings` |
| `graph` | Declared passes and which ones the host implements |
| `uniform` | Fields and byte offsets |
| `warnings` | Non-fatal findings; see [automation](automation.md) |

A pack that loads but has warnings still exits `0`.

## `sheen plan <id|path>`

Print the render graph, parameter defaults and the exact uniform layout.

```console
sheen plan rain
```

The text output marks each pass `[runs]` or `[declared]` and prints the WGSL
struct to paste into the shader. The uniform offsets are authoritative.

JSON output adds `uniform_wgsl` (the struct as text) and `input` (the binding-5
block, its size and WGSL).

## `sheen preview <id|path>`

Render frames headlessly and write a PNG.

```console
sheen preview rain
sheen preview rain -o frame.png
sheen preview rain --desktop live --size 1600x900 --time 4.5
```

| Option | Default | Meaning |
|---|---|---|
| `-o`, `--out <path>` | `preview-<id>.png` | Output file |
| `--size <WxH>` | `1280x720` | Output size; each side must be 16–7680 |
| `--time <seconds>` | `1.0` | Animation time of the last simulated frame |
| `--frames <n>` | `1`, or `60` for a feedback pack | Frames simulated before readback; 1–3600 |
| `--desktop <file\|live>` | synthetic | Backdrop: PNG, or `live` to grab the primary screen |
| `--cursor <x,y>` | none | Normalised pointer position, `0..1` |
| `--click` | off | Press the button on the first simulated frame |
| `--param <key=value>` | manifest default | Override a parameter; repeatable |
| `--every <n>` | off | Write every Nth frame as `<stem>_<index>.png` |
| `--compare` | off | Write a montage of the first and last frame at `--out` |
| `--compare-with <a,b>` | off | Write a montage of frames `a` and `b` |
| `--region <x,y,w,h>` | off | Keep the effect only inside the rectangle; repeatable |

The synthetic backdrop is a fixed gradient with a grid. `live` needs an
interactive desktop; without a display it fails with `capture_unavailable`.

A feedback pack defaults to 60 frames because a stateful effect at one frame is
usually indistinguishable from an empty one.

JSON output:

| Field | Meaning |
|---|---|
| `path` | Written file, or the first file for a sequence |
| `width`, `height`, `time`, `frames` | What was rendered |
| `frames_defaulted` | `true` when `--frames` was not given and the graph chose the count |
| `desktop` | `source`, dimensions, `live` |
| `input` | `cursor`, `clicked` |
| `render` | `adapter`, `backend`, `software`, `ms` |
| `bytes` | Size of the single output file |
| `frames_written` | Present for `--every` and `--compare`; `index`, `time`, `path` |

## `sheen run <id|path>`

Run the effect in a transparent, click-through overlay.

```console
sheen run rain
sheen run rain --seconds 30 --placement above_windows
sheen run rain --watch
```

| Option | Default | Meaning |
|---|---|---|
| `--size <WxH>` | primary monitor work area | Overlay size |
| `--desktop <file>` | synthetic | Still PNG sampled by binding 0 |
| `--seconds <n>` | wait for Escape | Stop after `n` seconds; 0 < n ≤ 3600 |
| `--dump <prefix>` | off | With `--seconds`, write before/after/desktop images |
| `--param <key=value>` | manifest default | Override a parameter; repeatable |
| `--placement <band>` | `above_windows` | `above_windows`, `below_windows`, `icon_above`, `icon_below` |
| `--watch` | off | Reload the pack when its files change |
| `--follow-foreground` | off | Move and resize the overlay with the foreground window |
| `--region <x,y,w,h[@band]>` | off | One window per rectangle; repeatable, needs `--multi-window` |
| `--multi-window` | off | Accept one layered window per region (maximum 4) |

`--dump` requires `--seconds`. It writes `<prefix>-before.png`,
`<prefix>-after.png`, `<prefix>-desktop.png` and, for a multi-window run,
`<prefix>-composite.png`.

The overlay is excluded from screen capture, so those images are texture-level
snapshots taken by the renderer, not screenshots.

Keyboard behaviour during a run: Escape quits; F8 toggles click-through.

JSON output includes the frame count, duration, adapter, placement, capture
status, multi-window measurements and a `gaps` array. The meaning of each gap is
documented in [automation](automation.md#run-reports).

## `sheen help`

Print the same command summary as `sheen` with no arguments.

## Exit codes and errors

| Code | Meaning |
|---|---|
| `0` | Success |
| `1` | Usage error |
| `2` | Invalid or missing pack |
| `3` | Reserved; no command returns it |
| `4` | Render or overlay failure |

Every failure in JSON mode has the shape
`{"ok": false, "error": {"code", "message", "hint"}}`. The full code catalogue is
in [automation](automation.md#error-catalogue).
