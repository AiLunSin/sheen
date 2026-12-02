# Automation: JSON, exit codes and MCP

Every command that produces data can be driven without a terminal. Text and JSON
are rendered from the same values, so the two outputs cannot diverge.

`--json` may appear anywhere on the command line:

```console
sheen check rain --json
sheen --json check rain
```

## JSON conventions

- A successful object starts with `"ok": true`; a failed one with
  `"ok": false`.
- Failures always contain `error.code`, `error.message` and `error.hint`.
  `code` is stable. `message` is for people and may change. `hint` names the
  fix.
- Arrays that report problems (`warnings`, `gaps`, `skipped`, `diagnostics`) are
  present even when empty.
- Field order follows the CLI's output order but should not be relied on; parse
  by key.
- Output is UTF-8, one JSON object, followed by a newline.

Failure example:

```json
{
  "ok": false,
  "path": "packs/aurora",
  "error": {
    "code": "missing_entry_point",
    "message": "effect `aurora` has no `fn fs_main` — nothing to draw",
    "hint": "effect.wgsl must define: @fragment fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32>"
  }
}
```

## Exit codes

| Code | Meaning |
|---|---|
| `0` | Success |
| `1` | Usage error |
| `2` | Invalid or missing pack |
| `3` | Reserved; no current command returns it |
| `4` | Render or overlay failure |

Branch on the exit code first, then read `error.code`.

## Error catalogue

### Pack and manifest

| Code | Meaning |
|---|---|
| `io_error` | A required file is missing or unreadable |
| `manifest_parse_error` | `manifest.json` is not valid JSON or has a wrong type |
| `missing_entry_point` | `fs_main` is missing |
| `duplicate_param_key` | Two parameters share a `key` |
| `reserved_param_key` | A parameter uses `resolution` or `time` |
| `empty_effect_id` | `id` is missing or empty |
| `invalid_param` | A parameter default is outside its range, has the wrong type, or is not an enum option |
| `pack_exists` | The destination pack already exists |
| `sheen_invalid` | An install source is not a valid pack or `.sheen` archive |

### Shader

| Code | Meaning |
|---|---|
| `shader_parse_error` | WGSL text is syntactically invalid |
| `shader_validation_error` | WGSL parses but fails type validation |
| `entry_point_signature` | `fs_main` exists with the wrong signature |
| `binding_contract` | A binding slot holds the wrong resource |

### Render and overlay

| Code | Meaning |
|---|---|
| `no_gpu_adapter` | No Direct3D 12 adapter is available |
| `render_error` | The pipeline or a frame was rejected by the GPU |
| `invalid_size` | `--size` is malformed or outside 16–7680 |
| `desktop_decode_error` | `--desktop` is not a readable PNG |
| `capture_unavailable` | Live capture needs an interactive desktop |
| `overlay_window` | Window or composition setup failed |
| `overlay_surface` | The swapchain could not be created or presented |
| `overlay_hotkey` | The Escape hotkey could not be registered |

### Command line

| Code | Meaning |
|---|---|
| `usage_error` | Malformed command line |
| `missing_argument` | A required argument was omitted |
| `unknown_command` | The first token is not a command |
| `unknown_effect` | The id or path does not resolve to a pack |
| `unknown_param` | `--param` names a parameter the pack does not declare |
| `invalid_param_value` | A value does not match the declared type or range |
| `per_region_z` | `--region` was passed without `--multi-window` |
| `invalid_frame` | `--compare-with` names a frame outside the simulated range |

### HTTP service

| Code | Meaning |
|---|---|
| `unauthorized` | Missing or wrong access token |
| `bad_request` | Missing or malformed request body |
| `not_found` | Unknown route |
| `pack_missing` | `/api/save` could not read the manifest |
| `bad_manifest` | `/api/save` could not parse the manifest |
| `no_frame` | `/api/frame` was requested before any preview |
| `llm_unconfigured` | Generation was requested without `LLM_API_KEY` |
| `sheen_launch_failed` | The `sheen` binary could not be started |

## Warnings

`check` returns warnings with the same `code`/`message`/`hint` shape. Warnings do
not affect the exit code.

| Code | Meaning |
|---|---|
| `unused_param` | A declared parameter is never read by the shader |
| `feedback_binding_without_graph` | Binding 4 is read without `"graph": "feedback"` |
| `feedback_graph_without_binding` | `feedback` is declared but binding 4 is not read |
| `graph_passes_conflict` | `graph` and `passes` describe different capture or feedback work |

Hard graph errors (`feedback_binding_without_pass`, `unknown_pass_kind`) fail
`check` with exit `2` instead.

## Command output

### `list`

```json
{
  "ok": true,
  "count": 5,
  "effects": [
    { "id": "rain", "name": "Rain", "description": "...", "graph": "refractive", "params": 3, "source": "..." }
  ],
  "skipped": [
    { "path": "packs/broken", "code": "manifest_parse_error", "message": "..." }
  ]
}
```

### `new`

`path`, `created` (array of files), `next` (array of suggested commands), `note`.

### `install`

`id`, `path`, `files`. Failures use `sheen_invalid`, `pack_exists` or `io_error`.

### `check`

| Field | Meaning |
|---|---|
| `path` | Resolved pack directory |
| `effect` | Parsed manifest: `id`, `name`, `description`, `graph`, `params`, `passes` |
| `shader` | `bytes`, `entry_point`, `bindings` |
| `graph` | Declared passes and which ones the host implements |
| `uniform` | Fields, offsets and total size |
| `warnings` | See above |

### `plan`

Returns `effect`, `graph`, `passes`, `uniform`, `uniform_wgsl` (the struct as
text) and `input` (binding-5 block, size and WGSL).

The graph object separates declared from implemented work:

| Field | Meaning |
|---|---|
| `declares_capture` | The manifest asks for desktop capture |
| `captures_desktop` | The host can capture; `run` and `preview --desktop live` do |
| `passes` | Every declared stage, in order |
| `passes[].implemented` | Whether the renderer executes that stage |
| `passes[].note` | What happens instead when it is not implemented |

### `preview`

| Field | Meaning |
|---|---|
| `path` | Written file, or the first file of a sequence |
| `width`, `height` | Output size |
| `time` | Time of the last simulated frame |
| `frames` | Frames simulated |
| `frames_defaulted` | `true` when the graph chose the count |
| `desktop` | `source`, `width`, `height`, `live` |
| `input` | `cursor` (array or `null`), `clicked` |
| `render` | `adapter`, `backend`, `software`, `ms` |
| `bytes` | Size of the single output file |
| `frames_written` | Present for `--every` / `--compare`: `index`, `time`, `path` |
| `next` | A short reminder |

### `run`

| Field | Meaning |
|---|---|
| `effect`, `graph` | What ran |
| `size` | `[width, height]` |
| `frames`, `seconds` | Measured run |
| `stopped` | `quit` (Escape or close) or `timeout` (`--seconds`) |
| `hit_test` | `result` and `transparent` |
| `visible` | `null` when capture is excluded, otherwise `{changed}` |
| `capture_excluded` | Whether `WDA_EXCLUDEFROMCAPTURE` is set |
| `desktop` | `source`, `live`, dimensions |
| `input` | `live`, `source`, `cursor`, `pressed` |
| `interaction` | `mode`, `click_through`, `hit_test` |
| `placement` | `requested`, `effective`, `exact`, `degrade_reason` |
| `icon_layer` | `attached`, `host`, `below_icons_ordered`, `reattaches`, `degraded` |
| `state_reset_on_resize`, `resize_error` | Target rebuild results |
| `hot_reloads`, `hot_reload_error` | `--watch` results |
| `multi_window` | Per-region windows, seams, fps, limit |
| `gaps` | Capabilities this run did not deliver |
| `render` | `adapter`, `backend`, `software` |

The overlay is excluded from screen capture, so `visible` is `null` on current
Windows builds. `--dump` writes texture-level images rather than photographs.

## Run reports

`gaps` entries have `source`, `id`, `summary` and `detail`. Parse `id`.

### Graph gaps

One entry per declared pass the host does not execute: `normal_height`,
`refract`, `blur`, `bloom`, `lighting`. `detail` explains what the shader does
instead.

### Placement gaps

| Id | Meaning |
|---|---|
| `below_windows` | Stacking below normal windows is approximate |
| `icon_below` | Icon-layer placement depends on Explorer internals |
| `per_region_z` | One window cannot split stacking bands; removed when `--multi-window` is used |
| `llm` | Pack generation is not configured |

Placement gaps carry `category`: `platform_approx` or `optional`.

### Runtime gaps

Present only when that particular run could not start a feature:

| Id | Meaning |
|---|---|
| `live_capture` | Capture failed; binding 0 kept the still image |
| `live_input` | The global pointer read failed; idle input was used |
| `resize_failed` | A resize rebuild failed; the old size stayed |
| `region_resize` | Region windows keep the geometry they started with |
| `fps_below_target` | Multi-window frame rate is below the target |
| `region_limit_exceeded` | More than four regions asked for their own window |

`multi_window.seams` reports `gap_x`, `gap_y` and `aligned` for each pair of
adjacent regions.

## MCP server

`sheen-mcp` exposes the CLI over the Model Context Protocol (JSON-RPC 2.0 on
stdio, one JSON object per line). Protocol version: `2024-11-05`.

```json
{ "command": "sheen-mcp" }
```

It locates the CLI in this order: `SHEEN_BIN`, a sibling executable, `PATH`.

| Tool | Arguments | CLI equivalent |
|---|---|---|
| `sheen_list_effects` | none | `sheen list --json` |
| `sheen_create_effect` | `id` | `sheen new <id> --json` |
| `sheen_check_effect` | `id` | `sheen check <id> --json` |
| `sheen_plan_effect` | `id` | `sheen plan <id> --json` |
| `sheen_preview_effect` | `id`, `out`, `size`, `time`, `frames`, `desktop`, `cursor`, `click`, `every`, `compare`, `compare_with` | `sheen preview ... --json` |
| `sheen_run_effect` | `id` (required), `seconds` (required), `size`, `desktop`, `dump` | `sheen run ... --json` |

`seconds` is required so an MCP call cannot leave the host waiting on an
open-ended overlay.

A failing command returns `result.isError: true` and the CLI's error object as
the text content. A successful tool call returns the CLI JSON unchanged.

## HTTP service

`sheen-service` serves the web UI and proxies commands to the CLI. It binds
`127.0.0.1` and prints a URL containing an access token. The browser sends the
token as `X-Sheen-Token` or `?token=`.

Static routes `/`, `/app.js` and `/style.css` need no token. Every `/api/*`
route does.

| Method | Route | Body | Result |
|---|---|---|---|
| `GET` | `/api/effects` | — | `list --json` |
| `GET` | `/api/effects/<id>` | — | `plan <id> --json` |
| `GET` | `/api/schema` | — | `schema --json` |
| `POST` | `/api/check` | `{id}` | `check <id> --json` |
| `POST` | `/api/preview` | `{id, size?, time?, frames?, desktop?, cursor?, params?, click?, every?, compare?, compare_with?}` | `preview --json`; the PNG is also available at `/api/frame` |
| `POST` | `/api/run` | `{id, seconds?, placement?, size?, desktop?, multi_window?, regions?}` | `run --json` |
| `POST` | `/api/save` | `{id, params:{key: newDefault}}` | Writes manifest defaults, then runs `check`; rolls back on failure |
| `POST` | `/api/generate` | `{prompt, context_pack?}` | See below |
| `GET` | `/api/frame` | — | The last preview PNG |

`regions` accepts strings (`"x,y,w,h@band"`) or objects
(`{"x":0,"y":0,"w":960,"h":1080,"z":"below_windows"}`).

Unknown routes return `404` with `error.code = "not_found"`. A wrong token
returns `401` with `"unauthorized"`.

### Generation

`POST /api/generate` asks an OpenAI-compatible chat-completions endpoint for a
manifest and shader, then validates them with `check` and `preview`.

| Field | Meaning |
|---|---|
| `ok`, `validated` | `true` only when both checks passed |
| `status` | `validated` or `failed` |
| `generated` | Whether the model returned both files |
| `attempts` | Number of validation attempts |
| `diagnostics` | Validator output per attempt |
| `manifest`, `shader` | The generated text, or `null` |

It does not install the pack. Responses use `200` for a validated pack and `422`
otherwise.

| Variable | Default | Purpose |
|---|---|---|
| `LLM_API_KEY` | unset | Enables the endpoint |
| `LLM_BASE_URL` | `https://api.openai.com/v1` | API base URL |
| `LLM_MODEL` | `gpt-4o-mini` | Model name |
| `SHEEN_LLM_MAX_ATTEMPTS` | `3` | Validation retry budget |
| `SHEEN_LLM_TIMEOUT` | `60` | Request timeout in seconds |

Without `LLM_API_KEY` the endpoint returns `llm_unconfigured` and the manual
editor still works.
