# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project adheres
to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.3] - 2026-12-02

### Added

- `sheen-studio`: a Tauri 2 desktop app with a React + Vite UI. Every action is
  a Tauri IPC command that shells out to `sheen --json`; double-clicking the
  executable opens the Studio with no browser, no address bar and no token to
  copy. It finds `sheen.exe` next to itself or on `PATH`.
- Studio settings page for LLM generation: Base URL and Model live in
  `%APPDATA%\Sheen Studio\config.json`, the API key lives in the Windows
  Credential Manager, and a connection test is included. `generate_effect` uses
  the saved settings instead of requiring `LLM_*` environment variables.

### Changed

- `sheen-service` is now a library (`sheen_service`) plus a thin binary. The
  accept loop runs on a detached thread, so a native window can own the event
  loop while the same routes serve the web UI.

## [0.1.2] - 2026-12-02

### Fixed

- `sheen --version` and `-V` print the version instead of the help text

## [0.1.1] - 2026-12-02

### Fixed

- `plan`, `run` and effect summaries use an author `passes` array instead of the
  `graph` kind, so the reported passes match what `check` validates and the
  renderer executes
- `preview` and `run` reject an invalid `passes` array rather than silently
  falling back to a single-pass graph
- `preview --region` masks captured sequence frames and the `--compare-with`
  montage, not only the final image
- `preview --compare-with` returns `invalid_frame` when a frame is outside the
  simulated range, instead of reporting success without writing a montage
- `run` reports that the overlay is excluded from screen capture instead of
  printing a misleading "0% changed"
- `check` rejects fragment entry points whose uv or result location or type
  cannot form the pipeline
- Manifest validation rejects parameter defaults outside their range, of the
  wrong type, or not among the enum options (`invalid_param`)
- `install` accepts `.sheen` archives with the two files in a single top-level
  folder and uses a unique temporary directory per extraction
- The web service converts colour parameters to `r,g,b,a`; `/api/run` accepts
  `params` like `/api/preview`
- MCP `sheen_run_effect` requires `seconds`, so a tool call cannot block the host
- The web service handles each request on its own thread, so `/api/run` no longer
  blocks `/api/frame`
- `GetDIBits` is called after the bitmap is deselected from the device context
- Removed the unused per-region z-order setter; `Interaction` now lives in
  `sheen-core` and is re-exported by `sheen-win`

## [0.1.0] - 2026-12-02

### Added

- WGSL effect packs with manifest-declared parameters and uniform layout
- `sheen` CLI: `list`, `new`, `install`, `check`, `plan`, `preview`, `run`,
  `schema`
- Headless preview to PNG, frame sequences and before/after montages
- Transparent, click-through overlay window on DirectComposition
- Live GDI desktop capture, global pointer input and ping-pong feedback
- Placement modes: `above_windows`, `below_windows`, `icon_above`, `icon_below`
- Multi-window regions (up to four) with measured seams and frame rate
- Stable JSON output and exit codes on every command
- MCP server (`sheen-mcp`) and local web UI (`sheen-service`)
- Sample packs: `rain`, `mist`, `magma`, `wipe`, `spectrum`
