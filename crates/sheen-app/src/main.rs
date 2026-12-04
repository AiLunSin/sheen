//! The `sheen` command-line interface.
//!
//! Commands print aligned text by default and JSON with `--json`. Both outputs
//! are rendered from the same values, so they cannot drift apart.
//!
//! Exit codes: 0 success, 1 usage, 2 invalid pack, 3 reserved, 4 render failure.

mod template;

use serde_json::{Value, json};
use sheen_core::graph::Pass;
use sheen_core::input::{INPUT_SIZE, WGSL_STRUCT as INPUT_WGSL};
use sheen_core::{
    Effect, EffectRegistry, GraphKind, InputState, PackError, ParamKind, ParamSchema, ParamValue,
    RenderGraph, UniformLayout,
};
use sheen_gpu::bench::{BenchReport, BenchRequest, Scenario};
use sheen_gpu::image::{Rgba, synthetic_desktop};
use sheen_gpu::{PreviewRequest, RenderError};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

const EXIT_OK: u8 = 0;
const EXIT_USAGE: u8 = 1;
const EXIT_INVALID: u8 = 2;
/// Still part of the published contract (`sheen schema` lists it and callers
/// may branch on it), but nothing returns it any more. Kept so existing
/// matches keep compiling.
#[allow(dead_code)]
const EXIT_UNIMPLEMENTED: u8 = 3;
const EXIT_RENDER: u8 = 4;

const HELP: &str = "\
sheen — render WGSL effects on a transparent desktop overlay

USAGE:
    sheen <command> [argument] [--json]

COMMANDS:
    schema              Print the machine-readable interface description
    new <id>            Create a working effect pack in ./packs/<id>
    install <dir|file>  Install a validated pack into ./packs
    check <id|path>     Validate a pack: manifest, WGSL types, bindings
    preview <id|path>   Render frames to a PNG, composited over a desktop
    list                List available effects
    plan <id|path>      Print the render graph, parameters and uniform layout
    run <id|path>       Start the transparent, click-through overlay
    help                Show this message

PREVIEW OPTIONS:
    -o, --out <file>    Where to write the PNG (default: preview-<id>.png)
    --size <WxH>        Frame size (default: 1280x720)
    --time <seconds>    Which moment of the animation to draw (default: 1.0)
    --frames <n>        Frames to simulate before reading back.
                        Default 1, or 60 for a `feedback` pack, which needs
                        frames before it looks like anything.
    --desktop <file>    PNG used as the desktop behind the effect, or `live`
                        to grab the screen
    --cursor <x,y>      Pointer position, normalised 0..1, for packs that read
                        the input block
    --click             Press the button on the first simulated frame
    --param <key=value> Override a parameter; repeatable
    --every <n>         Write a numbered frame sequence
    --compare           Write a montage of the first and last frame
    --compare-with <a,b> Write a montage of frames a and b
    --region <x,y,w,h>  Keep the effect only inside this rectangle; repeatable

RUN OPTIONS:
    --size <WxH>        Overlay size (default: the primary monitor's work area)
    --desktop <file>    Still PNG sampled by binding 0 (default: synthetic)
    --seconds <n>       Stop after n seconds instead of waiting for Escape
    --dump <prefix>     With --seconds, write <prefix>-before.png,
                        <prefix>-after.png and <prefix>-desktop.png
    --param <key=value> Override a parameter; repeatable
    --placement <band>  above_windows (default), below_windows, icon_above or
                        icon_below
    --watch             Reload the pack when its files change
    --follow-foreground Move and resize the overlay with the foreground window
    --region <x,y,w,h[@band]>
                        Draw the effect only in this rectangle, in its own
                        window. Repeatable; needs --multi-window.
    --multi-window      Use one layered window per region (K≤4, measured seams).
                        This is the only way to put part of one effect in a
                        different stacking band.

FLAGS:
    --json              Emit JSON instead of text. Same data, stable shape.
    --version, -V       Print the version and exit.

EXIT CODES:
    0  success
    1  usage error
    2  invalid or missing pack
    3  reserved (no command returns it)
    4  rendering failed (no GPU, surface error or PNG write failure)

EXAMPLES:
    sheen new ripple
    sheen check ripple --json
    sheen preview rain -o rain.png
    sheen preview mist --desktop screenshot.png --time 4.5
    sheen run rain --seconds 3 --dump out/rain
";

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let json_mode = argv.iter().any(|a| a == "--json");

    if argv.iter().any(|a| a == "--version" || a == "-V") {
        if json_mode {
            emit(&json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") }));
        } else {
            println!("sheen {}", env!("CARGO_PKG_VERSION"));
        }
        return ExitCode::from(EXIT_OK);
    }

    let positional: Vec<&str> = argv
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(String::as_str)
        .collect();

    let command = positional.first().copied();
    let argument = positional.get(1).copied();

    match command {
        None | Some("help" | "-h" | "--help") => {
            print!("{HELP}");
            ExitCode::from(EXIT_OK)
        }
        Some("schema") => schema(),
        Some("list") => list(json_mode),
        Some("new") => match argument {
            Some(id) => new(id, json_mode),
            None => usage_error("new", "an effect id", json_mode),
        },
        Some("check") => match argument {
            Some(id) => check(id, json_mode),
            None => usage_error("check", "an effect id or pack path", json_mode),
        },
        Some("plan") => match argument {
            Some(id) => plan(id, json_mode),
            None => usage_error("plan", "an effect id", json_mode),
        },
        Some("preview") => preview(&argv, json_mode),
        Some("run") => run(&argv, json_mode),
        Some("bench") => bench_command(&argv, json_mode),
        Some("pack") => pack(&argv, json_mode),
        Some("install") => match argument {
            Some(src) => install(src, json_mode),
            None => usage_error("install", "a pack directory", json_mode),
        },
        Some(other) => {
            if json_mode {
                emit(&json!({
                    "ok": false,
                    "error": {
                        "code": "unknown_command",
                        "message": format!("no command called `{other}`"),
                        "hint": "run `sheen schema` to list valid commands"
                    }
                }));
            } else {
                eprintln!("error: unknown command `{other}`\n\n{HELP}");
            }
            ExitCode::from(EXIT_USAGE)
        }
    }
}

// ---------------------------------------------------------------- schema

/// Print the machine-readable interface description.
fn schema() -> ExitCode {
    let mut errors: Vec<Value> = PackError::catalog()
        .into_iter()
        .map(|(code, hint)| json!({ "code": code, "hint": hint }))
        .collect();
    // Shader failures are reported by the same binary and branch the same way,
    // so they belong in the same catalog.
    for (code, hint) in sheen_gpu::shader::ShaderError::catalog() {
        if !errors.iter().any(|e| e["code"] == code) {
            errors.push(json!({ "code": code, "hint": hint }));
        }
    }
    for (code, hint) in [
        (
            "no_gpu_adapter",
            "install a graphics driver, or run on a machine with one",
        ),
        (
            "render_error",
            "the pipeline was rejected; the message names the offending stage",
        ),
        ("invalid_size", "use --size 1280x720"),
        ("desktop_decode_error", "--desktop takes a PNG"),
        (
            "overlay_window",
            "run `cargo run -p sheen-win --bin overlay-probe` to isolate the window from the effect",
        ),
        (
            "overlay_surface",
            "the swapchain could not present; run `overlay-probe` to identify the surface stage",
        ),
        (
            "overlay_hotkey",
            "Escape could not be registered; close the conflicting global hotkey and retry",
        ),
        (
            "unknown_param",
            "run `sheen plan <id>` to list declared parameter keys",
        ),
        (
            "invalid_param_value",
            "use the type and range printed by `sheen plan <id>`",
        ),
        (
            "capture_unavailable",
            "live capture needs an interactive desktop; pass --desktop shot.png or omit --desktop",
        ),
        ("usage_error", "run `sheen help` for usage"),
        (
            "missing_argument",
            "the command needs an argument; run `sheen help`",
        ),
        ("unknown_command", "run `sheen help` to list commands"),
        (
            "unknown_effect",
            "run `sheen list` to see available effects",
        ),
        (
            "pack_exists",
            "remove packs/<id> first, or change the manifest id",
        ),
        (
            "sheen_invalid",
            "the source must be a pack directory or a .sheen zip with manifest.json + effect.wgsl",
        ),
        (
            "per_region_z",
            "add --multi-window to accept up to four region windows, or drop --region",
        ),
    ] {
        errors.push(json!({ "code": code, "hint": hint }));
    }

    emit(&json!({
        "tool": "sheen",
        "version": env!("CARGO_PKG_VERSION"),
        "purpose": "Create, validate, preview and run WGSL desktop overlay effects.",
        "exit_codes": {
            "0": "success",
            "1": "usage_error",
            "2": "invalid_or_missing_pack",
            "3": "reserved: not implemented (no current command returns it)",
            "4": "render_or_overlay_failed"
        },
        "commands": [
            { "name": "schema", "args": [], "summary": "This document." },
            { "name": "list", "args": [], "summary": "List available effects." },
            { "name": "new", "args": ["id"], "summary": "Scaffold a working pack at ./packs/<id>." },
            { "name": "install", "args": ["dir|file"], "summary": "Install a validated pack directory or .sheen zip into ./packs/<id> (atomic)." },
            { "name": "check", "args": ["id|path"], "summary": "Validate a pack: manifest, WGSL types, binding contract." },
            { "name": "plan", "args": ["id|path"], "summary": "Render graph (declared vs implemented), parameters and uniform byte layout." },
            {
                "name": "preview",
                "args": ["id|path"],
                "flags": {
                    "--out|-o": "path for the PNG (default preview-<id>.png)",
                    "--size": "WxH, default 1280x720",
                    "--time": "seconds into the animation, default 1.0",
                    "--frames": "frames simulated before readback; default 1, or 60 for a feedback pack",
                    "--desktop": "PNG screenshot used as the background, or `live` for a real grab",
                    "--cursor": "x,y normalised 0..1, bound as the Input uniform",
                    "--click": "press the button on the first simulated frame",
                    "--param": "key=value, repeatable",
                    "--every": "write a numbered frame sequence",
                    "--compare": "write a montage of the first and last frame",
                    "--compare-with": "write a montage of frames a,b",
                    "--region": "x,y,w,h; keep the effect only inside this rectangle, repeatable"
                },
                "summary": "Render headlessly and write a PNG."
            },
            {
                "name": "run",
                "args": ["id|path"],
                "flags": {
                    "--size": "WxH; default is the primary monitor's work area",
                    "--desktop": "still PNG sampled by binding 0; default synthetic",
                    "--seconds": "stop after this many seconds; otherwise Escape quits",
                    "--dump": "with --seconds, write <prefix>-before.png, <prefix>-after.png and <prefix>-desktop.png",
                    "--param": "key=value, repeatable",
                    "--placement": "above_windows|below_windows|icon_above|icon_below",
                    "--watch": "reload the pack when its files change",
                    "--follow-foreground": "move and resize the overlay with the foreground window",
                    "--region": "x,y,w,h[@band], repeatable; each region gets its own window and needs --multi-window",
                    "--multi-window": "use one layered window per region (K<=4, measured seams); without it --region is refused with per_region_z"
                },
                "summary": "Run the transparent, click-through overlay through the same renderer as preview. `multi_window` reports per-region windows, seams, fps and the K cap; `gaps` reports what this run did not achieve."
            },
            {
                "name": "bench",
                "args": [],
                "flags": {
                    "--scenario": "preview|run|blur|all; default all",
                    "--repeat": "timing samples per scenario; default 20"
                },
                "summary": "Run repeatable performance benchmarks (preview with/without the binding-3 blur, frame throughput) and report p50/p95; skips cleanly with `no_gpu_adapter` when there is no GPU."
            },
            {
                "name": "pack",
                "args": ["dir"],
                "flags": {
                    "-o|--out": "output .sheen path (default <dir>.sheen)",
                    "--force": "overwrite an existing output"
                },
                "summary": "Archive a validated pack directory into a single .sheen (zip with manifest.json + effect.wgsl only). Round-trips through `install`."
            }
        ],
        "pack": {
            "layout": ["packs/<id>/manifest.json", "packs/<id>/effect.wgsl"],
            "manifest_fields": {
                "id":       { "required": true,  "type": "string" },
                "name":     { "required": true,  "type": "string" },
                "graph":    { "required": false, "type": "enum", "values": ["refractive", "additive", "emissive", "feedback"], "default": "additive" },
                "description": { "required": false, "type": "string" },
                "params":   { "required": false, "type": "array<param>" },
                "passes":   { "required": false, "type": "array<pass>", "note": "author-declared pass list; authoritative over `graph` when present. Each entry is {\"kind\": <pass>, \"reads\": [<binding>...]}." }
            },
            "param": {
                "key": { "required": true, "type": "string", "note": "must appear in effect.wgsl" },
                "label": { "required": false, "type": "string" },
                "kind": { "required": true, "type": "tagged", "tag": "type", "values": ["float", "bool", "color", "enum"] },
                "default": { "required": true, "type": "any", "note": "must match kind" }
            }
        },
        "shader_contract": {
            "entry_point": "fs_main",
            "signature": "@fragment fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32>",
            "uv_origin": "top-left, y down; matches PNG row order",
            "bindings": {
                "0": "texture_2d<f32> desktop — always bound",
                "1": "sampler — always bound, linear + clamp",
                "2": "uniform Params — resolution, time, then params in manifest order",
                "3": "texture_2d<f32> aux — a blurred copy of the desktop; only built when declared",
                "4": "texture_2d<f32> previous frame — transparent black on frame 0; requires \"graph\": \"feedback\"",
                "5": "uniform Input — cursor + press; see `uniform.input`"
            },
            "bindings_note": "positional: declare the ones you read, skip the rest",
            "alpha": "premultiplied: return vec4(rgb * a, a)"
        },
        "uniform": {
            "note": "computed by the host; run `sheen plan <id> --json` for the offsets of a specific pack",
            "header": ["resolution: vec2<f32>", "time: f32"],
            "types": {
                "float": "f32",
                "bool": "u32 (0 or 1)",
                "color": "vec4<f32>",
                "enum": "u32 (index into options)"
            },
            "alignment": "f32/u32 = 4, vec2 = 8, vec4 = 16, struct padded to a multiple of 16",
            "input": {
                "binding": 5,
                "size": INPUT_SIZE,
                "wgsl": INPUT_WGSL,
                "fields": {
                    "cursor.xy": "normalised pointer, top-left origin; (-1,-1) when the host has no pointer",
                    "press.x": "1.0 while the button is held",
                    "press.y": "seconds since the press began; negative when there has never been one"
                },
                "note": "a separate block, not a field on Params: appending to the Params header would shift every existing pack's offsets"
            }
        },
        "graph_kinds": [
            { "name": "refractive", "declares_capture": true,  "captures_desktop": true,  "cost": "high",   "use": "glass, fog, water" },
            { "name": "additive",   "declares_capture": false, "captures_desktop": false, "cost": "low",    "use": "particles, dust" },
            { "name": "emissive",   "declares_capture": false, "captures_desktop": false, "cost": "medium", "use": "anything that glows" },
            { "name": "feedback",   "declares_capture": false, "captures_desktop": false, "cost": "low",    "use": "trails, accumulation, wiping — reads binding 4; --frames defaults to 60" }
        ],
        "render_graph": {
            "note": "a graph declares what the effect needs; `implemented` says whether the renderer runs that pass today. `plan` prints both, side by side.",
            "passes": pass_catalog(),
            "summary": "The effect is one fragment shader. Capture, feedback (ping-pong) and composite are host-side and implemented: preview blends on the CPU into a PNG, run presents to a premultiplied DirectComposition swapchain. The remaining stages happen inside the shader or not at all."
        },
        "error_codes": errors
    }));

    ExitCode::from(EXIT_OK)
}

// ---------------------------------------------------------------- bench

/// `sheen bench [--scenario preview|run|blur|all] [--repeat N] [--json]`.
fn bench_command(argv: &[String], json_mode: bool) -> ExitCode {
    let mut scenario = "all".to_owned();
    let mut repeat = sheen_gpu::bench::DEFAULT_REPEAT;
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--scenario" => match argv.get(i + 1) {
                Some(value) => {
                    scenario = value.clone();
                    i += 2;
                }
                None => {
                    return usage_error("bench", "--scenario preview|run|blur|all", json_mode);
                }
            },
            "--repeat" => match argv
                .get(i + 1)
                .and_then(|value| value.parse::<u32>().ok())
                .filter(|n| *n >= 1)
            {
                Some(value) => {
                    repeat = value;
                    i += 2;
                }
                None => return usage_error("bench", "--repeat <n> with n >= 1", json_mode),
            },
            _ => i += 1,
        }
    }

    let scenarios = match scenario.as_str() {
        "all" => vec![
            Scenario::PreviewNoBlur,
            Scenario::PreviewBlur,
            Scenario::FrameThroughput,
        ],
        "preview" => vec![Scenario::PreviewNoBlur, Scenario::PreviewBlur],
        "run" => vec![Scenario::FrameThroughput],
        "blur" => vec![Scenario::PreviewBlur],
        other => {
            if json_mode {
                emit(&json!({
                    "ok": false,
                    "error": {
                        "code": "usage_error",
                        "message": format!("unknown --scenario `{other}`"),
                        "hint": "use preview, run, blur or all"
                    }
                }));
            } else {
                eprintln!("error: unknown --scenario `{other}` (use preview, run, blur or all)");
            }
            return ExitCode::from(EXIT_USAGE);
        }
    };

    let report = sheen_gpu::bench::run_bench(&BenchRequest { scenarios, repeat });
    if json_mode {
        emit(&bench_json(&report));
    } else {
        bench_text(&report);
    }
    // Exceeding the red line is a warning, not a failure: benchmarks are not a
    // blocking release gate yet (spec §4.1).
    ExitCode::from(EXIT_OK)
}

/// Render a [`BenchReport`] as the stable `--json` shape.
fn bench_json(report: &BenchReport) -> Value {
    let scenarios: Vec<Value> = report
        .results
        .iter()
        .map(|result| {
            json!({
                "name": result.name,
                "p50_ms": result.p50_ms,
                "p95_ms": result.p95_ms,
                "samples": result.samples,
                "threshold_ms": result.threshold_ms,
                "over": result.over,
                "note": result.note
            })
        })
        .collect();
    json!({
        "ok": true,
        "skipped": report.skipped,
        "skip_code": report.skip_code,
        "detail": report.detail,
        "gpu": {
            "adapter": report.adapter,
            "backend": report.backend,
            "software": report.software
        },
        "over": report.any_over(),
        "scenarios": scenarios
    })
}

/// Print a [`BenchReport`] as aligned text.
fn bench_text(report: &BenchReport) {
    if report.skipped {
        println!(
            "bench skipped: {}",
            report.skip_code.as_deref().unwrap_or("unknown")
        );
        if let Some(detail) = &report.detail {
            println!("  {detail}");
        }
        return;
    }
    println!(
        "gpu {} · {} · {}",
        report.adapter,
        report.backend,
        if report.software {
            "software"
        } else {
            "hardware"
        }
    );
    for result in &report.results {
        let mark = if result.over { "  OVER" } else { "" };
        let note = result
            .note
            .as_deref()
            .map(|note| format!("  ({note})"))
            .unwrap_or_default();
        println!(
            "  {:<18} p50 {:>8.1} ms  p95 {:>8.1} ms  n={}{}{}",
            result.name, result.p50_ms, result.p95_ms, result.samples, note, mark
        );
        if result.over
            && let Some(threshold) = result.threshold_ms
        {
            println!("      exceeded {threshold} ms red line (non-blocking)");
        }
    }
    if report.any_over() {
        println!("warning: a scenario exceeded its red line; this is non-blocking");
    }
}

// ---------------------------------------------------------------- new

fn new(id: &str, json_mode: bool) -> ExitCode {
    let dir = packs_root().join(id);

    if dir.exists() {
        if json_mode {
            emit(&json!({
                "ok": false,
                "error": {
                    "code": "pack_exists",
                    "message": format!("{} already exists", dir.display()),
                    "hint": "pick another id, or delete that folder first"
                }
            }));
        } else {
            eprintln!("error: {} already exists", dir.display());
            eprintln!("       pick another id, or delete that folder first");
        }
        return ExitCode::from(EXIT_USAGE);
    }

    if let Err(err) = std::fs::create_dir_all(&dir) {
        return io_fail(&dir, err, json_mode);
    }

    let name = title_case(id);
    let files = [
        ("manifest.json", template::manifest(id, &name)),
        ("effect.wgsl", template::shader().to_string()),
    ];

    let mut created = Vec::new();
    for (filename, contents) in files {
        let path = dir.join(filename);
        if let Err(err) = std::fs::write(&path, contents) {
            return io_fail(&path, err, json_mode);
        }
        created.push(rel(&path));
    }

    if json_mode {
        emit(&json!({
            "ok": true,
            "path": rel(&dir),
            "created": created,
            "next": ["sheen check ".to_owned() + id, "sheen plan ".to_owned() + id],
            "note": "effect.wgsl has three lines marked STEP 1..3; edit those first"
        }));
    } else {
        for path in &created {
            println!("  created {path}");
        }
        println!();
        println!("next:");
        println!("  sheen check {id}     validate it");
        println!("  sheen plan {id}      see the passes it will run");
        println!();
        println!("open effect.wgsl and edit the steps marked STEP 1..3.");
    }

    ExitCode::from(EXIT_OK)
}

// ---------------------------------------------------------------- check

fn check(arg: &str, json_mode: bool) -> ExitCode {
    // Accept an id or a path, so `sheen check .` works from inside a pack.
    let path = if Path::new(arg).join("manifest.json").exists() {
        PathBuf::from(arg)
    } else {
        packs_root().join(arg)
    };

    match Effect::from_dir(&path) {
        Ok(effect) => {
            // The manifest is fine; now the part that used to be unchecked.
            // A shader that does not compile used to sail through `check` and
            // fail on the first frame, which is exactly the wrong order.
            let shader = match sheen_gpu::shader::inspect(&effect.shader) {
                Ok(info) => info,
                Err(err) => return shader_failure(&effect, &err, json_mode),
            };

            let graph = effect.render_graph();
            let layout = UniformLayout::for_params(&effect.params);
            let unused = effect.unused_params();
            let mut warnings = Vec::new();

            // Author-declared `passes` (the combination protocol): validate the
            // dependency graph up front. A pass reading binding 4 with no
            // `feedback` pass is a hard error — catch it here, not on the first
            // frame — and `graph`/`passes` disagreement is a warning.
            if let Some(passes) = &effect.passes {
                let spec = sheen_core::GraphSpec {
                    passes: passes.clone(),
                };
                match RenderGraph::validate_spec(&spec, effect.graph) {
                    Ok(spec_warnings) => {
                        for warning in spec_warnings {
                            warnings.push(json!({
                                "code": warning.code(),
                                "message": warning.message(),
                                "hint": warning.hint()
                            }));
                        }
                    }
                    Err(error) => {
                        if json_mode {
                            emit(&json!({
                                "ok": false,
                                "error": {
                                    "code": error.code(),
                                    "message": error.message(),
                                    "hint": error.hint()
                                }
                            }));
                        } else {
                            eprintln!("error: {}", error.message());
                            eprintln!("hint:  {}", error.hint());
                        }
                        return ExitCode::from(EXIT_INVALID);
                    }
                }
            }

            for key in &unused {
                warnings.push(json!({
                    "code": "unused_param",
                    "message": format!("`{key}` is declared in manifest.json but never read in effect.wgsl"),
                    "hint": format!("reference `params.{key}` in effect.wgsl, or remove it from the manifest")
                }));
            }

            // State and the cursor are declared in two places that can disagree:
            // the manifest's `graph` and the shader's bindings. Neither mismatch
            // is a compile error — both produce a frame that simply never
            // remembers anything — so they are reported here instead.
            let reads = |binding: u32| {
                shader
                    .bindings
                    .iter()
                    .any(|b| b.group == 0 && b.binding == binding)
            };
            // With an explicit `passes` array the dependency graph is the source
            // of truth, so the legacy single-kind checks below do not apply.
            if effect.passes.is_none() {
                if reads(4) && effect.graph != GraphKind::Feedback {
                    warnings.push(json!({
                        "code": "feedback_binding_without_graph",
                        "message": format!("effect.wgsl reads the previous frame on binding 4, but `graph` is `{}`", graph_name(effect.graph)),
                        "hint": "set \"graph\": \"feedback\" in manifest.json, or the texture on binding 4 stays transparent forever"
                    }));
                }
                if effect.graph == GraphKind::Feedback && !reads(4) {
                    warnings.push(json!({
                        "code": "feedback_graph_without_binding",
                        "message": "`graph` is `feedback`, but effect.wgsl never declares @binding(4) — nothing is remembered",
                        "hint": "read `textureSample(previous_tex, linear_sampler, uv)` on @binding(4), or drop the feedback graph"
                    }));
                }
            }

            if json_mode {
                emit(&json!({
                    "ok": true,
                    "path": rel(&path),
                    "effect": effect_json(&effect),
                    "shader": shader_json(&shader),
                    "uniform": uniform_json(&layout),
                    "graph": graph_json(&graph, effect.graph),
                    "warnings": warnings
                }));
            } else {
                println!("ok  {}", rel(&path));
                println!();
                println!("  id            {}", effect.id);
                println!("  name          {}", effect.name);
                println!(
                    "  shader        {} bytes · fs_main · {} bindings",
                    effect.shader.len(),
                    shader.bindings.len()
                );
                println!("  params        {}", effect.params.len());
                println!(
                    "  uniform       {} bytes · {}",
                    layout.size(),
                    layout
                        .fields()
                        .iter()
                        .map(|f| f.key.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                if !warnings.is_empty() {
                    println!();
                    for w in &warnings {
                        println!("warning: {}", w["message"].as_str().unwrap_or_default());
                        if let Some(hint) = w["hint"].as_str() {
                            println!("         fix: {hint}");
                        }
                    }
                }
                println!(
                    "\n  graph         {} · {} passes · {}",
                    graph_name(effect.graph),
                    graph.passes().len(),
                    capture_line(&graph)
                );
                println!(
                    "                {} of {} passes actually run today",
                    sheen_gpu::status::implemented_count(graph.passes()),
                    graph.passes().len()
                );
                println!("\n  next: sheen preview {} -o frame.png", effect.id);
            }

            ExitCode::from(EXIT_OK)
        }
        Err(err) => {
            if json_mode {
                emit(&json!({
                    "ok": false,
                    "path": rel(&path),
                    "error": {
                        "code": err.code(),
                        "message": err.to_string(),
                        "hint": err.hint()
                    }
                }));
            } else {
                eprintln!("error: {}", rel(&path));
                eprintln!("       {err}");
                eprintln!();
                eprintln!("hint:  {}", err.hint());
                if matches!(err, PackError::Io { .. }) {
                    eprintln!();
                    eprintln!("expected this layout:");
                    eprintln!("       {arg}/manifest.json");
                    eprintln!("       {arg}/effect.wgsl");
                }
            }
            ExitCode::from(EXIT_INVALID)
        }
    }
}

// ---------------------------------------------------------------- list

fn list(json_mode: bool) -> ExitCode {
    let (registry, failures) = registry();

    if json_mode {
        let effects: Vec<Value> = registry.iter().map(effect_summary).collect();
        let skipped: Vec<Value> = failures
            .iter()
            .map(|(path, err)| {
                json!({
                    "path": rel(path),
                    "code": err.code(),
                    "message": err.to_string()
                })
            })
            .collect();

        emit(&json!({
            "ok": true,
            "count": registry.len(),
            "effects": effects,
            "skipped": skipped
        }));
        return ExitCode::from(EXIT_OK);
    }

    for (path, err) in &failures {
        eprintln!("warning: skipping {} — {err}", rel(path));
    }
    if !failures.is_empty() {
        eprintln!();
    }

    println!("{} effects available\n", registry.len());
    for effect in registry.iter() {
        let graph = effect.render_graph();
        println!("  {:<10} {}", effect.id, effect.name);
        println!(
            "             {}",
            wrap(&effect.description, 60, "             ")
        );
        println!(
            "             {} params · {} · {}",
            effect.params.len(),
            graph_name(effect.graph),
            capture_short(&graph)
        );
        println!();
    }

    ExitCode::from(EXIT_OK)
}

// ---------------------------------------------------------------- plan

fn plan(arg: &str, json_mode: bool) -> ExitCode {
    let (registry, _) = registry();

    let effect = match lookup(&registry, arg) {
        Lookup::Found(effect) => effect,
        Lookup::Invalid(err) => return pack_failure(&err, json_mode),
        Lookup::Missing => return not_found(&registry, arg, json_mode),
    };

    // The graph the pack will actually run: its author `passes` if declared,
    // else the kind. Using `for_kind` here ignored `passes`, so a combination
    // pack printed a different pass list than `check` and than the renderer ran.
    let graph = effect.render_graph();
    let layout = UniformLayout::for_params(&effect.params);

    if json_mode {
        emit(&json!({
            "ok": true,
            "effect": effect_json(&effect),
            "graph": graph_json(&graph, effect.graph),
            "passes": passes_json(&graph),
            "uniform": uniform_json(&layout),
            "uniform_wgsl": layout.wgsl_struct(),
            "input": {
                "binding": 5,
                "size": INPUT_SIZE,
                "wgsl": INPUT_WGSL,
                "note": "separate from Params on purpose; declare @binding(5) to read it"
            }
        }));
        return ExitCode::from(EXIT_OK);
    }

    println!("effect:  {}", effect.name);
    println!("id:      {}", effect.id);
    println!("graph:   {}", graph_name(effect.graph));
    println!("capture: {}", capture_line(&graph));
    println!(
        "passes:  {} declared · {} run today",
        graph.passes().len(),
        sheen_gpu::status::implemented_count(graph.passes())
    );
    println!();
    println!("render graph:");
    for (i, pass) in graph.passes().iter().enumerate() {
        let status = sheen_gpu::pass_status(*pass);
        let marker = if status.implemented {
            "[runs]"
        } else {
            "[declared]"
        };
        println!("  {:>2}. {marker:<12} {}", i + 1, describe(*pass));
        println!("      {:<12} {}", "", status.note);
    }
    println!();
    println!("parameters:");
    let defaults = effect.default_params();
    for p in &effect.params {
        let value = defaults
            .get(&p.key)
            .map(format_value)
            .unwrap_or_else(|| "?".into());
        println!("  {:<12} {:<16} default {}", p.key, p.label(), value);
    }

    println!();
    println!(
        "uniform block · @group(0) @binding(2) · {} bytes",
        layout.size()
    );
    for field in layout.fields() {
        println!(
            "  offset {:>3}  {:<12} {}",
            field.offset,
            field.key,
            field.encoding.wgsl()
        );
    }
    println!();
    println!("  paste this into effect.wgsl to match the manifest:");
    for line in layout.wgsl_struct().lines() {
        println!("  {line}");
    }

    println!();
    println!(
        "input block · @group(0) @binding(5) · {INPUT_SIZE} bytes · declare it only if you read it"
    );
    for line in INPUT_WGSL.lines() {
        println!("  {line}");
    }
    println!("  cursor.xy  normalised position, top-left origin, (-1,-1) = no pointer");
    println!("  press.x    1.0 while the button is held");
    println!("  press.y    seconds since the press began, negative if there never was one");
    if effect.graph == GraphKind::Feedback {
        println!();
        println!(
            "state:    reads @binding(4), so --frames matters — try `sheen preview {} --frames 60`",
            effect.id
        );
    }

    ExitCode::from(EXIT_OK)
}

// ---------------------------------------------------------------- run

/// Parsed `sheen run` arguments.
struct RunArgs {
    id: String,
    size: Option<(u32, u32)>,
    desktop: Option<PathBuf>,
    seconds: Option<f64>,
    dump: Option<String>,
    overrides: Vec<(String, String)>,
    watch: bool,
    placement: Option<sheen_core::ZOrder>,
    follow_foreground: bool,
    /// Visibility regions; each one gets its own window (P6).
    regions: Vec<sheen_core::RegionLayer>,
    /// The user accepted one window per region.
    multi_window: bool,
}

/// Put the effect on the desktop.
///
/// This is the command the whole project points at: `new` → `check` → `preview`
/// exists to get here. It shares the renderer with `preview`, so what an author
/// approved in a PNG is what the overlay draws — the only difference is that DWM
/// composites instead of a CPU loop.
fn run(argv: &[String], json_mode: bool) -> ExitCode {
    let args = match parse_run(argv) {
        Ok(args) => args,
        Err(message) => {
            if json_mode {
                emit(&json!({
                    "ok": false,
                    "error": {
                        "code": "usage_error",
                        "message": message,
                        "hint": "sheen run <id|path> [--size WxH] [--desktop in.png] [--seconds n] [--dump prefix] [--param key=value]"
                    }
                }));
            } else {
                eprintln!("error: {message}\n");
                eprintln!("usage: sheen run <id|path> [--size WxH] [--desktop in.png]");
                eprintln!(
                    "                        [--seconds n] [--dump prefix] [--param key=value]"
                );
            }
            return ExitCode::from(EXIT_USAGE);
        }
    };

    // A region is drawn by its own layered window. That is a real capability,
    // but a costly one: K surfaces, K effect passes, seams. The user has to say
    // yes to it; without that yes the honest answer is "one window cannot do
    // this", not a single-window illusion of two bands.
    if !args.regions.is_empty() && !args.multi_window {
        let message = "regions need one layered window each, and --multi-window was not given";
        if json_mode {
            emit(&json!({
                "ok": false,
                "error": {
                    "code": "per_region_z",
                    "message": message,
                    "hint": "add --multi-window to accept K≤4 windows and their seams, or drop --region and keep one band"
                }
            }));
        } else {
            eprintln!("error: {message}");
            eprintln!(
                "hint:  add --multi-window to accept K≤4 windows and their seams, or drop --region"
            );
        }
        return ExitCode::from(EXIT_USAGE);
    }
    if args.multi_window && args.regions.is_empty() {
        let message = "--multi-window needs at least one --region x,y,w,h[@band]";
        if json_mode {
            emit(&json!({
                "ok": false,
                "error": {
                    "code": "usage_error",
                    "message": message,
                    "hint": "sheen run rain --multi-window --region 0,0,640,720@above_windows --region 640,0,640,720@below_windows"
                }
            }));
        } else {
            eprintln!("error: {message}");
        }
        return ExitCode::from(EXIT_USAGE);
    }
    if args.multi_window && (args.watch || args.placement.is_some() || args.follow_foreground) {
        let message =
            "--multi-window is incompatible with --watch, --placement and --follow-foreground";
        if json_mode {
            emit(&json!({
                "ok": false,
                "error": {
                    "code": "usage_error",
                    "message": message,
                    "hint": "per-region windows take their band from --region x,y,w,h@band; hot reload and following are single-window features"
                }
            }));
        } else {
            eprintln!("error: {message}");
        }
        return ExitCode::from(EXIT_USAGE);
    }

    let (registry, _) = registry();
    let effect = match lookup(&registry, &args.id) {
        Lookup::Found(effect) => effect,
        Lookup::Invalid(err) => return pack_failure(&err, json_mode),
        Lookup::Missing => return not_found(&registry, &args.id, json_mode),
    };

    if let Err(code) = check_effect_passes(&effect, json_mode) {
        return code;
    }

    // Validate before standing a window up: a broken shader is a broken pack
    // (exit 2), not a rendering failure, and it should say which line.
    if let Err(err) = sheen_gpu::shader::inspect(&effect.shader) {
        return shader_failure(&effect, &err, json_mode);
    }

    let mut params = effect.default_params();
    for (key, raw) in &args.overrides {
        let Some(schema) = effect.params.iter().find(|p| &p.key == key) else {
            let message = format!("`{key}` is not a parameter of `{}`", effect.id);
            let hint = format!(
                "declared parameters: {}",
                effect
                    .params
                    .iter()
                    .map(|p| p.key.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            if json_mode {
                emit(&json!({
                    "ok": false,
                    "error": { "code": "unknown_param", "message": message, "hint": hint }
                }));
            } else {
                eprintln!("error: {message}");
                eprintln!("hint:  {hint}");
            }
            return ExitCode::from(EXIT_USAGE);
        };
        match parse_param_value(schema, raw) {
            Ok(value) => {
                params.set(key, value, &effect.params);
            }
            Err(detail) => {
                if json_mode {
                    emit(&json!({
                        "ok": false,
                        "error": { "code": "invalid_param_value", "message": detail, "hint": "see `sheen plan` for the declared range" }
                    }));
                } else {
                    eprintln!("error: {detail}");
                }
                return ExitCode::from(EXIT_USAGE);
            }
        }
    }

    // The backdrop. Until capture lands this is a still image, and the report
    // says so rather than letting the effect look mysteriously wrong.
    let desktop_source = match &args.desktop {
        Some(path) => match Rgba::read_png(path) {
            Ok(image) => (image, rel(path)),
            Err(err) => return image_failure(&err, json_mode),
        },
        None => {
            let (width, height) = args.size.unwrap_or((1280, 720));
            (synthetic_desktop(width, height), String::from("synthetic"))
        }
    };

    // Report gaps for the graph that actually runs (author `passes` win over the
    // single `graph` kind), so `run` cannot describe a different pipeline than
    // the renderer executes.
    let graph = effect.render_graph();
    let mut gaps = limitations(&graph);

    if !json_mode {
        println!("overlay · {} · {}", effect.name, graph_name(effect.graph));
        println!(
            "  esc to quit{}",
            if args.seconds.is_some() {
                ", or wait for the timer"
            } else {
                ""
            }
        );
        println!(
            "  backdrop: {} · {}x{} still image",
            desktop_source.1, desktop_source.0.width, desktop_source.0.height
        );
        for gap in &gaps {
            println!(
                "  {}: {}",
                gap["summary"].as_str().unwrap_or_default(),
                gap["detail"].as_str().unwrap_or_default()
            );
        }
        println!();
    }

    let region_config = (!args.regions.is_empty()).then_some(sheen_core::RegionConfig {
        regions: args.regions,
        overlap_rule: sheen_core::OverlapRule::LaterWins,
    });
    let report = if let Some(regions) = &region_config {
        // One window per region, each in its own band (P6).
        match sheen_win::multi::run(&sheen_win::multi::MultiRun {
            effect: &effect,
            params: &params,
            desktop: &desktop_source.0,
            seconds: args.seconds,
            size: args.size,
            dump: args.dump,
            regions,
            limit: sheen_core::DEFAULT_WINDOW_LIMIT,
        }) {
            Ok(report) => report,
            Err(err) => return overlay_failure(&err, json_mode),
        }
    } else {
        match sheen_win::overlay::run(&sheen_win::overlay::OverlayRun {
            effect: &effect,
            params: &params,
            desktop: &desktop_source.0,
            seconds: args.seconds,
            size: args.size,
            dump: args.dump,
            watch: args.watch,
            placement: args.placement.map(sheen_core::Placement::global),
            follow: if args.follow_foreground {
                sheen_win::window::foreground_window()
            } else {
                None
            },
            source_dir: Some(if Path::new(&args.id).is_dir() {
                PathBuf::from(&args.id)
            } else {
                packs_root().join(&args.id)
            }),
        }) {
            Ok(report) => report,
            Err(err) => return overlay_failure(&err, json_mode),
        }
    };

    let (adapter, backend, software) = report.gpu;

    // Report what actually fed binding 0. When the session caught the real
    // screen, `live_capture` is no longer a gap; when it could not, the gap and
    // `live: false` stay, so the report never claims a capture it did not make.
    let desktop_live = report.desktop_live;
    if desktop_live {
        gaps.retain(|gap| gap["id"] != "live_capture");
    } else if graph.needs_capture() {
        // The capability exists (it is no longer a static host gap), but this
        // particular run could not start a session — e.g. a locked session or a
        // headless box. Say so at runtime rather than borrowing the word "live".
        gaps.push(json!({
            "source": "runtime",
            "id": "live_capture",
            "summary": "no live desktop capture",
            "detail": "the effect samples binding 0 but the live session could not start; binding 0 stays on the supplied still image"
        }));
    }

    // Same treatment for input: the global read is a real capability now, so a
    // run that could not read the pointer says so at runtime instead of claiming
    // live input. `source` names where binding 5 came from.
    if report.input_live {
        gaps.retain(|gap| gap["id"] != "live_input");
    } else {
        gaps.push(json!({
            "source": "runtime",
            "id": "live_input",
            "summary": "no live mouse input",
            "detail": "binding 5 receives the idle pointer because the global read failed; use `sheen preview --cursor x,y` to exercise input-driven packs"
        }));
    }
    let input_report = json!({
        "live": report.input_live,
        "source": if report.input_live { "global-hook" } else { "idle" },
        "cursor": report.input_cursor.map(|(x, y)| json!([x, y])),
        "pressed": report.input_pressed
    });

    // A resize that failed mid-run keeps the old size; say so rather than
    // pretending the new one took effect.
    if let Some(err) = &report.resize_error {
        gaps.push(json!({
            "source": "runtime",
            "id": "resize_failed",
            "summary": "resize rebuild failed",
            "detail": err
        }));
    }

    // The multi-window cap is a real limit: say which regions it cost.
    if let Some(multi) = &report.multi {
        // This run used the very capability the static gap describes, so the
        // gap would now be false. Drop it; the per-region facts below replace it.
        gaps.retain(|gap| gap["id"] != "per_region_z");
        if !multi.resize_supported {
            gaps.push(json!({
                "source": "runtime",
                "id": "region_resize",
                "summary": "region windows keep their size",
                "detail": "a per-region window is created for the session's geometry; resizing the overlay does not rebuild the regions"
            }));
        }
        if !multi.meets_fps_target {
            gaps.push(json!({
                "source": "runtime",
                "id": "fps_below_target",
                "summary": "multi-window frame rate is below target",
                "detail": format!(
                    "{:.0} fps measured against a {:.0} fps target: each region window runs its own full-frame effect pass",
                    multi.fps, multi.fps_target
                )
            }));
        }
        if multi.limit_exceeded {
            let dropped: Vec<usize> = multi
                .regions
                .iter()
                .filter(|region| !region.window)
                .map(|region| region.index)
                .collect();
            gaps.push(json!({
                "source": "runtime",
                "id": "region_limit_exceeded",
                "summary": "more regions than windows",
                "detail": format!(
                    "{} regions asked for their own window and the cap is {}; regions not drawn: {:?}",
                    multi.regions.len(),
                    multi.limit,
                    dropped
                )
            }));
        }
    }
    let desktop_report = if desktop_live {
        json!({ "source": "live", "live": true, "width": report.size.0, "height": report.size.1 })
    } else {
        json!({
            "source": desktop_source.1,
            "live": false,
            "width": desktop_source.0.width,
            "height": desktop_source.0.height
        })
    };

    if json_mode {
        emit(&json!({
            "ok": true,
            "effect": effect.id,
            "graph": effect.graph,
            "size": [report.size.0, report.size.1],
            "frames": report.frames,
            "seconds": report.seconds,
            "stopped": format!("{:?}", report.stopped).to_lowercase(),
            "hit_test": { "result": report.hit_test, "transparent": report.click_through },
            "visible": if report.capture_excluded {
                serde_json::Value::Null
            } else {
                report
                    .visible
                    .map(|v| json!({ "changed": v.changed }))
                    .unwrap_or(serde_json::Value::Null)
            },
            "capture_excluded": report.capture_excluded,
            "self_check_note": if report.capture_excluded {
                "overlay is excluded from screen capture (WDA_EXCLUDEFROMCAPTURE): visible.changed and --dump after images cannot show it by design — verify pixels at the texture level, not via screenshots"
            } else {
                "screen-capture visible.changed is available"
            },
            "desktop": desktop_report,
            "input": input_report,
            "interaction": {
                "mode": "soft",
                "click_through": report.click_through,
                "hit_test": report.hit_test
            },
            "placement": report.placement.as_ref().map(|p| json!({
                "requested": p.requested.name(),
                "effective": p.effective.map(|e| e.name()),
                "exact": p.exact,
                "degrade_reason": p.degrade_reason
            })),
            "icon_layer": {
                "attached": report.icon_layer.attached,
                "host": report.icon_layer.host,
                "below_icons_ordered": report.icon_layer.below_icons_ordered,
                "reattaches": report.icon_layer.reattaches,
                "degraded": report.icon_layer.degraded
            },
            "state_reset_on_resize": report.state_reset_on_resize,
            "resize_error": report.resize_error,
            "hot_reloads": report.hot_reloads,
            "hot_reload_error": report.hot_reload_error,
            "multi_window": report.multi.as_ref().map(|multi| json!({
                "windows": multi.windows,
                "limit": multi.limit,
                "limit_exceeded": multi.limit_exceeded,
                "fps": multi.fps,
                "fps_target": multi.fps_target,
                "meets_fps_target": multi.meets_fps_target,
                "resize_supported": multi.resize_supported,
                "regions": multi.regions.iter().map(|region| json!({
                    "index": region.index,
                    "semantics": match region.semantics {
                        sheen_core::RegionSemantics::SameBand => "same_band",
                        sheen_core::RegionSemantics::CrossBand => "cross_band",
                    },
                    "requested": region.requested.map(sheen_core::ZOrder::name),
                    "effective": region.effective.map(sheen_core::ZOrder::name),
                    "exact": region.exact,
                    "degrade_reason": region.degrade_reason,
                    "window": region.window
                })).collect::<Vec<_>>(),
                "seams": multi.seams.iter().map(|seam| json!({
                    "a": seam.a,
                    "b": seam.b,
                    "gap_x": seam.gap_x,
                    "gap_y": seam.gap_y,
                    "aligned": seam.aligned
                })).collect::<Vec<_>>()
            })),
            "gaps": gaps,
            "render": { "adapter": adapter, "backend": backend, "software": software }
        }));
        return ExitCode::from(EXIT_OK);
    }

    println!(
        "ran {} frames in {:.1}s · {}x{} · {} ({})",
        report.frames, report.seconds, report.size.0, report.size.1, adapter, backend
    );
    println!(
        "  clicks    {}",
        if report.click_through {
            "pass through to the window below"
        } else {
            "ARE CAPTURED BY THE OVERLAY — that is a bug"
        }
    );
    if report.capture_excluded {
        // The overlay is hidden from screen capture by design, so a screenshot
        // comparison can only ever report "0% changed". Say why instead of
        // printing a number that reads like the effect never drew.
        println!(
            "  screen    overlay is excluded from capture (WDA_EXCLUDEFROMCAPTURE); use --dump for texture-level evidence"
        );
    } else if let Some(visible) = report.visible {
        println!(
            "  screen    {:.0}% of the sampled pixels changed while it ran",
            visible.changed * 100.0
        );
    }
    if let Some(multi) = &report.multi {
        println!(
            "  windows   {} of at most {} · {:.0} fps (target {:.0})",
            multi.windows, multi.limit, multi.fps, multi.fps_target
        );
        if multi.limit_exceeded {
            let dropped: Vec<usize> = multi
                .regions
                .iter()
                .filter(|region| !region.window)
                .map(|region| region.index)
                .collect();
            println!("  regions   cap hit: region(s) {:?} are NOT drawn", dropped);
        }
        for seam in &multi.seams {
            println!(
                "  seam      region {} / {}: gap {:+}px x, {:+}px y{}",
                seam.a,
                seam.b,
                seam.gap_x,
                seam.gap_y,
                if seam.aligned {
                    ""
                } else {
                    " — visible seam"
                }
            );
        }
        if !multi.resize_supported {
            println!("  resize    region windows keep their size for the session");
        }
    }
    if software {
        println!("  note      software adapter — correct but slow");
    }

    ExitCode::from(EXIT_OK)
}

/// Parse `sheen run` arguments.
fn parse_run(argv: &[String]) -> Result<RunArgs, String> {
    let start = argv
        .iter()
        .position(|a| !a.starts_with('-'))
        .map_or(0, |i| i + 1);

    let mut id: Option<String> = None;
    let mut size: Option<String> = None;
    let mut desktop: Option<String> = None;
    let mut seconds: Option<String> = None;
    let mut dump: Option<String> = None;
    let mut overrides: Vec<(String, String)> = Vec::new();
    let mut watch = false;
    let mut placement: Option<String> = None;
    let mut follow_foreground = false;
    let mut regions: Vec<sheen_core::RegionLayer> = Vec::new();
    let mut multi_window = false;

    let mut i = start;
    while i < argv.len() {
        let token = argv[i].clone();
        let (flag, inline) = match token.split_once('=') {
            Some((name, value)) => (name.to_owned(), Some(value.to_owned())),
            None => (token.clone(), None),
        };

        let takes_value = matches!(
            flag.as_str(),
            "--size"
                | "--desktop"
                | "--seconds"
                | "--dump"
                | "--param"
                | "--placement"
                | "--region"
        );
        let value = if takes_value {
            match inline {
                Some(value) => Some(value),
                None => {
                    let next = argv.get(i + 1).filter(|a| !a.starts_with('-')).cloned();
                    if next.is_some() {
                        i += 1;
                    }
                    next
                }
            }
        } else {
            None
        };

        match flag.as_str() {
            "--json" => {}
            "--watch" => watch = true,
            "--follow-foreground" => follow_foreground = true,
            "--multi-window" => multi_window = true,
            "--region" => {
                regions.push(parse_region(
                    &value.ok_or("--region needs x,y,w,h[@band]")?,
                )?);
            }
            "--placement" => {
                placement = Some(value.ok_or("--placement needs a value like below_windows")?)
            }
            "--size" => size = Some(value.ok_or("--size needs WxH, e.g. 1280x720")?),
            "--desktop" => desktop = Some(value.ok_or("--desktop needs a PNG path")?),
            "--seconds" => seconds = Some(value.ok_or("--seconds needs a number")?),
            "--dump" => dump = Some(value.ok_or("--dump needs a path prefix")?),
            "--param" => overrides.push(split_param(&value.ok_or("--param needs key=value")?)?),
            other if other.starts_with('-') => return Err(format!("unknown flag `{other}`")),
            other => {
                if id.is_some() {
                    return Err(format!("unexpected argument `{other}`"));
                }
                id = Some(other.to_owned());
            }
        }
        i += 1;
    }

    let seconds = match seconds {
        Some(raw) => {
            let value = raw
                .trim()
                .parse::<f64>()
                .map_err(|_| format!("--seconds wants a number, got `{raw}`"))?;
            if !value.is_finite() || value <= 0.0 || value > 3600.0 {
                return Err("--seconds must be a finite number between 0 and 3600".into());
            }
            Some(value)
        }
        None => None,
    };
    if dump.is_some() && seconds.is_none() {
        return Err("--dump needs --seconds: an open-ended run has no after photograph".into());
    }

    let placement = match placement {
        Some(raw) => Some(sheen_core::ZOrder::parse_name(&raw).ok_or_else(|| {
            format!(
                "--placement must be one of above_windows|below_windows|icon_above|icon_below, got `{raw}`"
            )
        })?),
        None => None,
    };

    let size = match size {
        Some(raw) => {
            let (width, height) = parse_size(&raw)?;
            if !(sheen_gpu::preview::MIN_DIM..=sheen_gpu::preview::MAX_DIM).contains(&width)
                || !(sheen_gpu::preview::MIN_DIM..=sheen_gpu::preview::MAX_DIM).contains(&height)
            {
                return Err(format!(
                    "--size must be between {0} and {1} pixels on each side",
                    sheen_gpu::preview::MIN_DIM,
                    sheen_gpu::preview::MAX_DIM
                ));
            }
            Some((width, height))
        }
        None => None,
    };

    Ok(RunArgs {
        id: id.ok_or("run needs an effect id or path")?,
        size,
        desktop: desktop.map(PathBuf::from),
        seconds,
        dump,
        overrides,
        watch,
        placement,
        follow_foreground,
        regions,
        multi_window,
    })
}

/// What this run is not doing, assembled from the two tables that know.
///
/// `plan` and `run` read the same sources, so neither can drift into claiming a
/// capability the host does not have. The two hand-written lines that used to
/// live here were exactly that kind of drift waiting to happen.
/// Validate an author `passes` array exactly the way `check` does.
///
/// `Effect::render_graph` falls back to `for_kind` on an invalid array, so
/// without this `preview`/`run` would draw a different pipeline than `check`
/// validated. Rejecting it here keeps all three commands in agreement.
fn check_effect_passes(effect: &Effect, json_mode: bool) -> Result<(), ExitCode> {
    let Some(passes) = effect.passes.as_ref().filter(|passes| !passes.is_empty()) else {
        return Ok(());
    };
    let spec = sheen_core::GraphSpec {
        passes: passes.clone(),
    };
    match RenderGraph::validate_spec(&spec, effect.graph) {
        Ok(_) => Ok(()),
        Err(error) => {
            if json_mode {
                emit(&json!({
                    "ok": false,
                    "error": {
                        "code": error.code(),
                        "message": error.message(),
                        "hint": error.hint()
                    }
                }));
            } else {
                eprintln!("error: {}", error.message());
                eprintln!("hint:  {}", error.hint());
            }
            Err(ExitCode::from(EXIT_INVALID))
        }
    }
}

fn limitations(graph: &RenderGraph) -> Vec<Value> {
    let mut gaps: Vec<Value> = graph
        .passes()
        .iter()
        .filter(|pass| !sheen_gpu::pass_status(**pass).implemented)
        .map(|pass| {
            let status = sheen_gpu::pass_status(*pass);
            json!({
                "source": "graph",
                "id": sheen_gpu::status::pass_name(*pass),
                "summary": format!("no {} pass", sheen_gpu::status::pass_name(*pass)),
                "detail": status.note
            })
        })
        .collect();
    for gap in sheen_gpu::status::host_gaps() {
        gaps.push(json!({
            "source": "host",
            "id": gap.id,
            "summary": gap.summary,
            "detail": gap.detail
        }));
    }
    for gap in sheen_gpu::status::placement_gaps() {
        gaps.push(json!({
            "source": "placement",
            "id": gap.id,
            "summary": gap.summary,
            "detail": gap.detail,
            "category": gap.category.name()
        }));
    }
    gaps
}

/// The overlay failed to come up: window, composition, surface or GPU.
fn overlay_failure(err: &sheen_win::OverlayError, json_mode: bool) -> ExitCode {
    let code = match err.stage {
        "render" => "render_error",
        "create_surface" | "surface_config" | "alpha_mode" | "acquire_frame" | "present_format" => {
            "overlay_surface"
        }
        "register_hotkey" => "overlay_hotkey",
        _ => "overlay_window",
    };

    if json_mode {
        emit(&json!({
            "ok": false,
            "error": {
                "code": code,
                "message": err.message,
                "stage": err.stage,
                "hint": match code {
                    "overlay_surface" => "the window came up but the swapchain did not; run `cargo run -p sheen-win --bin overlay-probe` to see which step fails",
                    "render_error" => "the shader compiled but the GPU rejected the frame; `sheen preview` shows the same code path headlessly",
                    _ => "run `cargo run -p sheen-win --bin overlay-probe` to isolate the window from the effect",
                }
            }
        }));
    } else {
        eprintln!("error: {} failed: {}", err.stage, err.message);
        eprintln!();
        eprintln!(
            "hint:  `cargo run -p sheen-win --bin overlay-probe` isolates the window from the effect"
        );
    }
    ExitCode::from(EXIT_RENDER)
}

// ---------------------------------------------------------------- preview

/// Parsed `sheen preview` arguments.
struct PreviewArgs {
    id: String,
    out: PathBuf,
    width: u32,
    height: u32,
    time: f32,
    /// `None` means "the caller did not say" — the graph decides, see
    /// [`frames_for`].
    frames: Option<u32>,
    desktop: Option<PathBuf>,
    overrides: Vec<(String, String)>,
    cursor: Option<(f32, f32)>,
    click: bool,
    /// Write every Nth frame (1-based) as a separate PNG.
    every: Option<u32>,
    /// Also write a before/after montage.
    compare: Option<sheen_gpu::preview::CompareSpec>,
    /// Same-band visibility regions (x,y,w,h). Outside them the desktop shows.
    regions: Option<sheen_core::RegionConfig>,
}

/// How many frames to simulate, and whether that number was a default.
///
/// A stateless effect is one frame; a `feedback` pack is 60, because at one
/// frame it has barely run and the picture says "this effect does nothing" —
/// which is the most expensive lie this tool can tell, since the reader is
/// usually about to "fix" a shader that was never broken.
fn frames_for(requested: Option<u32>, graph: GraphKind) -> (u32, bool) {
    match requested {
        Some(frames) => (frames, false),
        None if graph == GraphKind::Feedback => (sheen_gpu::preview::DEFAULT_FEEDBACK_FRAMES, true),
        None => (sheen_gpu::preview::DEFAULT_FRAMES, false),
    }
}

/// Render one frame to a PNG.
///
/// Render frames headlessly and write a PNG. This is the feedback loop: write a
/// shader, render it, look at the result, fix it.
fn preview(argv: &[String], json_mode: bool) -> ExitCode {
    let args = match parse_preview(argv) {
        Ok(args) => args,
        Err(message) => {
            if json_mode {
                emit(&json!({
                    "ok": false,
                    "error": {
                        "code": "usage_error",
                        "message": message,
                        "hint": "sheen preview <id> [-o out.png] [--size WxH] [--time s] [--frames n] [--desktop in.png] [--cursor x,y] [--click] [--param key=value]"
                    }
                }));
            } else {
                eprintln!("error: {message}\n");
                eprintln!(
                    "usage: sheen preview <id> [-o out.png] [--size WxH] [--time s] [--frames n]"
                );
                eprintln!("                      [--desktop in.png] [--cursor x,y] [--click]");
                eprintln!("                      [--param key=value]");
            }
            return ExitCode::from(EXIT_USAGE);
        }
    };

    let (registry, _) = registry();
    let effect = match lookup(&registry, &args.id) {
        Lookup::Found(effect) => effect,
        Lookup::Invalid(err) => return pack_failure(&err, json_mode),
        Lookup::Missing => return not_found(&registry, &args.id, json_mode),
    };

    // Refuse an invalid `passes` array here, the same way `check` does, instead
    // of silently falling back to the `graph` kind.
    if let Err(code) = check_effect_passes(&effect, json_mode) {
        return code;
    }

    // Parameters: defaults, then whatever --param overrode.
    let mut params = effect.default_params();
    for (key, raw) in &args.overrides {
        let Some(schema) = effect.params.iter().find(|p| &p.key == key) else {
            let declared: Vec<&str> = effect.params.iter().map(|p| p.key.as_str()).collect();
            let message = format!("`{key}` is not a parameter of `{}`", effect.id);
            let hint = if declared.is_empty() {
                "this effect declares no parameters".to_owned()
            } else {
                format!("declared parameters: {}", declared.join(", "))
            };
            if json_mode {
                emit(&json!({
                    "ok": false,
                    "error": { "code": "unknown_param", "message": message, "hint": hint }
                }));
            } else {
                eprintln!("error: {message}");
                eprintln!("hint:  {hint}");
            }
            return ExitCode::from(EXIT_USAGE);
        };

        match parse_param_value(schema, raw) {
            Ok(value) => {
                params.set(key, value, &effect.params);
            }
            Err(detail) => {
                if json_mode {
                    emit(&json!({
                        "ok": false,
                        "error": {
                            "code": "invalid_param_value",
                            "message": detail,
                            "hint": format!("sheen plan {} shows the declared range and defaults", effect.id)
                        }
                    }));
                } else {
                    eprintln!("error: {detail}");
                }
                return ExitCode::from(EXIT_USAGE);
            }
        }
    }

    // What sits behind the effect: the synthetic desktop, a PNG, or — with
    // `--desktop live` — a real grab of the screen. `live` is a reserved value;
    // a real file named `live` is reached as `./live`.
    let desktop_source = match &args.desktop {
        Some(path) if path.to_str() == Some("live") => {
            match sheen_win::capture::grab_primary_rgba((args.width, args.height)) {
                Ok(image) => (image, String::from("live")),
                Err(err) => {
                    if json_mode {
                        emit(&json!({
                            "ok": false,
                            "error": {
                                "code": "capture_unavailable",
                                "message": err.message,
                                "hint": "live capture needs an interactive desktop; pass a screenshot with --desktop shot.png, or omit --desktop for the synthetic desktop"
                            }
                        }));
                    } else {
                        eprintln!("error: live capture unavailable: {}", err.message);
                        eprintln!(
                            "hint:  pass a screenshot with --desktop shot.png, or omit --desktop for the synthetic desktop"
                        );
                    }
                    return ExitCode::from(EXIT_RENDER);
                }
            }
        }
        Some(path) => match Rgba::read_png(path) {
            Ok(image) => (image.resize(args.width, args.height), rel(path)),
            Err(err) => return image_failure(&err, json_mode),
        },
        None => (
            synthetic_desktop(args.width, args.height),
            String::from("synthetic"),
        ),
    };

    // How many frames to simulate. A stateful pack needs frames before it looks
    // like itself: at one frame `wipe` renders an almost clean desktop, which
    // is not a shader bug but reads exactly like one. So the feedback graph
    // gets its own default; an explicit --frames always wins.
    let (frames, frames_defaulted) = frames_for(args.frames, effect.graph);

    // The click, if any, happens on the first simulated frame, so the run shows
    // the ring travelling outward rather than starting already expanded. That
    // is what makes `--click --frames 60` mean "a click and a second of it".
    let first_frame = (args.time - (frames - 1) as f32 * sheen_gpu::preview::FRAME_DT).max(0.0);
    let input = InputState {
        cursor: args.cursor,
        pressed_at: args.click.then_some(first_frame),
        hold: sheen_gpu::preview::FRAME_DT,
    };

    let started = Instant::now();
    let request = PreviewRequest {
        effect: &effect,
        params: &params,
        width: args.width,
        height: args.height,
        time: args.time,
        frames,
        desktop: &desktop_source.0,
        input: &input,
    };

    let multi = args.every.is_some() || args.compare.is_some();
    let sweep = sheen_gpu::preview::SweepSpec {
        every: args.every,
        compare: args.compare,
    };
    let mut output = match sheen_gpu::preview::render_with(&request, &sweep) {
        Ok(output) => output,
        Err(RenderError::Shader(err)) => return shader_failure(&effect, &err, json_mode),
        Err(err) => return render_failure(&err, json_mode),
    };

    // Same-band visibility mask: keep the effect only inside the given regions.
    // Apply it to every captured frame as well, not just the final image, so a
    // `--every` sequence and the `--compare` montage show the same masked pixels
    // as the single output. The montage is rebuilt from the masked frames.
    if let Some(regions) = &args.regions {
        output.image =
            sheen_gpu::image::Rgba::apply_region_mask(&output.image, &desktop_source.0, regions);
        for record in &mut output.captured {
            record.image = sheen_gpu::image::Rgba::apply_region_mask(
                &record.image,
                &desktop_source.0,
                regions,
            );
        }
        if let Some(spec) = args.compare {
            let first = spec.first.unwrap_or(1);
            let last = spec.last.unwrap_or(output.frames);
            output.compare_image = match (
                output.captured.iter().find(|record| record.index == first),
                output.captured.iter().find(|record| record.index == last),
            ) {
                (Some(a), Some(b)) => Some(sheen_gpu::image::Rgba::montage(
                    &[(&a.image, "first"), (&b.image, "last")],
                    8,
                    [16, 16, 24, 255],
                )),
                _ => None,
            };
        }
    }

    // A `--compare-with` naming a frame that was never simulated used to return
    // `ok:true` while writing no PNG at all. Report it instead.
    if let Some(spec) = args.compare
        && output.compare_image.is_none()
    {
        let first = spec.first.unwrap_or(1);
        let last = spec.last.unwrap_or(output.frames);
        let message = format!(
            "--compare-with {first},{last} names a frame outside the {}-frame run",
            output.frames
        );
        if json_mode {
            emit(&json!({
                "ok": false,
                "error": {
                    "code": "invalid_frame",
                    "message": message,
                    "hint": format!("frames are 1..={}; raise --frames or fix the numbers", output.frames)
                }
            }));
        } else {
            eprintln!("error: {message}");
        }
        return ExitCode::from(EXIT_USAGE);
    }

    // Default: one composited PNG at `--out`. `--compare` writes the montage at
    // `--out`; `--every` writes a numbered sequence next to it.
    let mut written: Vec<Value> = Vec::new();
    if args.compare.is_some()
        && let Some(montage) = &output.compare_image
        && let Err(err) = montage.write_png(&args.out)
    {
        return image_failure(&err, json_mode);
    }
    if args.every.is_some() {
        let stem = args
            .out
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("frame")
            .to_owned();
        let dir = args.out.parent().map(Path::to_path_buf).unwrap_or_default();
        for record in &output.captured {
            let path = dir.join(format!("{stem}_{}.png", record.index));
            if let Err(err) = record.image.write_png(&path) {
                return image_failure(&err, json_mode);
            }
            written.push(json!({
                "index": record.index,
                "time": record.time,
                "path": rel(&path)
            }));
        }
    }
    if !multi && let Err(err) = output.image.write_png(&args.out) {
        return image_failure(&err, json_mode);
    }

    // In the sequence-only case there is no single `--out`; point `path` at the
    // first written frame so the field is never a lie.
    let path_display = if args.every.is_some() && args.compare.is_none() {
        written
            .first()
            .and_then(|value| value["path"].as_str().map(str::to_owned))
            .unwrap_or_else(|| rel(&args.out))
    } else {
        rel(&args.out)
    };
    let bytes = if args.every.is_some() && args.compare.is_none() {
        0
    } else {
        std::fs::metadata(&args.out).map(|m| m.len()).unwrap_or(0)
    };
    let elapsed = started.elapsed().as_millis();

    if json_mode {
        let mut payload = json!({
            "ok": true,
            "path": path_display,
            "width": args.width,
            "height": args.height,
            "time": args.time,
            "frames": output.frames,
            "frames_defaulted": frames_defaulted,
            "desktop": { "source": desktop_source.1, "width": desktop_source.0.width, "height": desktop_source.0.height, "live": desktop_source.1 == "live" },
            "input": {
                "cursor": args.cursor.map(|(x, y)| json!([x, y])),
                "clicked": args.click
            },
            "render": {
                "adapter": output.adapter,
                "backend": output.backend,
                "software": output.software,
                "ms": elapsed
            },
            "bytes": bytes,
            "next": "inspect the PNG to verify the frame"
        });
        if multi {
            payload["frames_written"] = json!(written);
        }
        emit(&payload);
        return ExitCode::from(EXIT_OK);
    }

    println!("rendered {} → {}", effect.id, path_display);
    println!();
    println!(
        "  frame     {}x{} · t = {:.2}s · {} · {} ms",
        args.width,
        args.height,
        args.time,
        frame_count(output.frames, frames_defaulted),
        elapsed
    );
    println!("  desktop   {}", desktop_source.1);
    if !written.is_empty() {
        println!("  wrote     {} frame(s)", written.len());
    }
    if let Some((x, y)) = args.cursor {
        println!(
            "  cursor    ({x:.2}, {y:.2}){}",
            if args.click { " · clicked" } else { "" }
        );
    }
    println!("  gpu       {} ({})", output.adapter, output.backend);
    if output.frames < 2 && effect.graph == GraphKind::Feedback {
        println!(
            "  note      a feedback pack at 1 frame has barely started — drop --frames, or raise it"
        );
    }
    if output.software {
        println!("  note      software adapter — correct but slow");
    }

    ExitCode::from(EXIT_OK)
}

/// How the frame count is spelled in the summary line.
fn frame_count(frames: u32, defaulted: bool) -> String {
    let mut text = if frames == 1 {
        String::from("1 frame")
    } else {
        format!("{frames} frames")
    };
    if defaulted {
        text.push_str(" (feedback default)");
    }
    text
}

fn parse_preview(argv: &[String]) -> Result<PreviewArgs, String> {
    // The command word is the first token that is not a flag; everything after
    // it is ours to interpret.
    let start = argv
        .iter()
        .position(|a| !a.starts_with('-'))
        .map_or(0, |i| i + 1);

    let mut id: Option<String> = None;
    let mut out: Option<String> = None;
    let mut size: Option<String> = None;
    let mut time: Option<String> = None;
    let mut frames: Option<String> = None;
    let mut desktop: Option<String> = None;
    let mut overrides: Vec<(String, String)> = Vec::new();
    let mut cursor: Option<(f32, f32)> = None;
    let mut click = false;
    let mut every: Option<String> = None;
    let mut compare = false;
    let mut compare_with: Option<String> = None;
    let mut region_layers: Vec<sheen_core::RegionLayer> = Vec::new();

    let mut i = start;
    while i < argv.len() {
        let token = argv[i].clone();
        let (flag, inline) = match token.split_once('=') {
            Some((name, value)) => (name.to_owned(), Some(value.to_owned())),
            None => (token.clone(), None),
        };

        let takes_value = matches!(
            flag.as_str(),
            "--out"
                | "-o"
                | "--size"
                | "--time"
                | "--frames"
                | "--desktop"
                | "--cursor"
                | "--param"
                | "--every"
                | "--compare-with"
                | "--region"
        );
        let value = if takes_value {
            match inline {
                Some(value) => Some(value),
                None => {
                    let next = argv.get(i + 1).filter(|a| !a.starts_with('-')).cloned();
                    if next.is_some() {
                        i += 1;
                    }
                    next
                }
            }
        } else {
            None
        };

        match flag.as_str() {
            "--json" => {}
            "--click" => click = true,
            "--compare" => compare = true,
            "--every" => every = Some(value.ok_or("--every needs a count, e.g. 10")?),
            "--compare-with" => compare_with = Some(value.ok_or("--compare-with needs a,b")?),
            "--region" => {
                region_layers.push(parse_region(&value.ok_or("--region needs x,y,w,h")?)?)
            }
            "--out" | "-o" => out = Some(value.ok_or("--out needs a file path")?),
            "--size" => size = Some(value.ok_or("--size needs WxH, e.g. 1280x720")?),
            "--time" => time = Some(value.ok_or("--time needs seconds, e.g. 2.5")?),
            "--frames" => frames = Some(value.ok_or("--frames needs a count, e.g. 60")?),
            "--desktop" => desktop = Some(value.ok_or("--desktop needs a PNG path")?),
            "--cursor" => cursor = Some(parse_cursor(&value.ok_or("--cursor needs x,y")?)?),
            "--param" => overrides.push(split_param(&value.ok_or("--param needs key=value")?)?),
            other if other.starts_with('-') => return Err(format!("unknown flag `{other}`")),
            other => {
                if id.is_some() {
                    return Err(format!("unexpected argument `{other}`"));
                }
                id = Some(other.to_owned());
            }
        }

        i += 1;
    }

    let id = id.ok_or("preview needs an effect id")?;
    let (width, height) = match size {
        Some(raw) => parse_size(&raw)?,
        None => (
            sheen_gpu::preview::DEFAULT_WIDTH,
            sheen_gpu::preview::DEFAULT_HEIGHT,
        ),
    };
    let time = match time {
        Some(raw) => raw
            .trim()
            .parse::<f32>()
            .map_err(|_| format!("--time wants seconds, got `{raw}`"))?,
        None => 1.0,
    };
    let frames = match frames {
        Some(raw) => {
            let count = raw
                .trim()
                .parse::<u32>()
                .map_err(|_| format!("--frames wants a whole number, got `{raw}`"))?;
            if count == 0 {
                return Err("--frames must be at least 1".into());
            }
            // A typo should not turn into an hour of rendering. 3600 frames is
            // a minute of animation at 60 Hz, far past anything a still frame
            // needs.
            if count > 3600 {
                return Err(format!(
                    "--frames {count} is more than 3600; that is a minute of animation"
                ));
            }
            Some(count)
        }
        None => None,
    };
    let out = out.map_or_else(|| PathBuf::from(format!("preview-{id}.png")), PathBuf::from);

    let every = match every {
        Some(raw) => {
            let count = raw
                .trim()
                .parse::<u32>()
                .map_err(|_| format!("--every wants a whole number, got `{raw}`"))?;
            if count == 0 {
                return Err("--every must be at least 1".into());
            }
            Some(count)
        }
        None => None,
    };
    // `--compare-with a,b` names the frames; plain `--compare` means first/last.
    let compare = if let Some(raw) = compare_with {
        let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
        if parts.len() != 2 {
            return Err(format!("--compare-with wants a,b, got `{raw}`"));
        }
        let first = parts[0]
            .parse::<u32>()
            .map_err(|_| format!("--compare-with: `{}` is not a frame number", parts[0]))?;
        let last = parts[1]
            .parse::<u32>()
            .map_err(|_| format!("--compare-with: `{}` is not a frame number", parts[1]))?;
        Some(sheen_gpu::preview::CompareSpec {
            first: Some(first),
            last: Some(last),
        })
    } else if compare {
        Some(sheen_gpu::preview::CompareSpec {
            first: None,
            last: None,
        })
    } else {
        None
    };

    if region_layers.iter().any(|layer| layer.placement.is_some()) {
        return Err(
            "preview writes one window's image; a per-region band needs `sheen run --multi-window`"
                .into(),
        );
    }
    let regions = if region_layers.is_empty() {
        None
    } else {
        Some(sheen_core::RegionConfig {
            regions: region_layers,
            overlap_rule: sheen_core::OverlapRule::LaterWins,
        })
    };

    Ok(PreviewArgs {
        id,
        out,
        width,
        height,
        time: time.max(0.0),
        frames,
        desktop: desktop.map(PathBuf::from),
        overrides,
        cursor,
        click,
        every,
        compare,
        regions,
    })
}

/// `--cursor 0.5,0.3`. Normalised, so it means the same thing at any `--size`.
fn parse_cursor(raw: &str) -> Result<(f32, f32), String> {
    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    if parts.len() != 2 {
        return Err(format!("--cursor wants x,y, got `{raw}`"));
    }
    let parse = |part: &str| {
        part.parse::<f32>()
            .map_err(|_| format!("--cursor: `{part}` is not a number"))
    };
    let (x, y) = (parse(parts[0])?, parse(parts[1])?);
    if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
        return Err(format!(
            "--cursor is normalised: both numbers go from 0 to 1, got `{raw}`"
        ));
    }
    Ok((x, y))
}

fn split_param(raw: &str) -> Result<(String, String), String> {
    match raw.split_once('=') {
        Some((key, value)) if !key.trim().is_empty() => {
            Ok((key.trim().to_owned(), value.trim().to_owned()))
        }
        _ => Err(format!("--param wants key=value, got `{raw}`")),
    }
}

fn parse_region(raw: &str) -> Result<sheen_core::RegionLayer, String> {
    // `x,y,w,h` (same band) or `x,y,w,h@below_windows` (its own band).
    let (coordinates, band) = match raw.split_once('@') {
        Some((coordinates, band)) => (coordinates, Some(band.trim())),
        None => (raw, None),
    };
    let parts: Vec<&str> = coordinates.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        return Err(format!("--region wants x,y,w,h[@band], got `{raw}`"));
    }
    let num = |s: &str| {
        s.parse::<u32>()
            .map_err(|_| format!("--region: `{s}` is not a whole number"))
    };
    let placement = match band {
        Some(name) => Some(sheen_core::ZOrder::parse_name(name).ok_or_else(|| {
            format!(
                "--region band must be above_windows|below_windows|icon_above|icon_below, got `{name}`"
            )
        })?),
        None => None,
    };
    Ok(sheen_core::RegionLayer {
        rect: sheen_core::RegionRect {
            x: num(parts[0])?,
            y: num(parts[1])?,
            w: num(parts[2])?,
            h: num(parts[3])?,
        },
        placement,
        consumes_click: false,
        visible: true,
    })
}

fn parse_size(raw: &str) -> Result<(u32, u32), String> {
    let normalised = raw.to_lowercase().replace(['x', ','], " ");
    let parts: Vec<&str> = normalised.split_whitespace().collect();
    if parts.len() != 2 {
        return Err(format!("--size wants WxH, got `{raw}`"));
    }
    let width = parts[0]
        .parse::<u32>()
        .map_err(|_| format!("--size: `{}` is not a number", parts[0]))?;
    let height = parts[1]
        .parse::<u32>()
        .map_err(|_| format!("--size: `{}` is not a number", parts[1]))?;
    Ok((width, height))
}

fn parse_param_value(schema: &ParamSchema, raw: &str) -> Result<ParamValue, String> {
    match &schema.kind {
        ParamKind::Float { min, max } => {
            let value = raw
                .trim()
                .parse::<f32>()
                .map_err(|_| format!("`{}` wants a number, got `{raw}`", schema.key))?;
            if value < *min || value > *max {
                return Err(format!(
                    "`{}` must be between {min} and {max}, got {value}",
                    schema.key
                ));
            }
            Ok(ParamValue::Float(value))
        }
        ParamKind::Bool => match raw.trim() {
            "true" | "1" | "on" | "yes" => Ok(ParamValue::Bool(true)),
            "false" | "0" | "off" | "no" => Ok(ParamValue::Bool(false)),
            other => Err(format!(
                "`{}` wants true or false, got `{other}`",
                schema.key
            )),
        },
        ParamKind::Color => parse_color(raw).map(ParamValue::Color),
        ParamKind::Enum { options } => {
            let value = raw.trim();
            if options.iter().any(|option| option == value) {
                Ok(ParamValue::Enum(value.to_owned()))
            } else {
                Err(format!(
                    "`{}` wants one of: {}",
                    schema.key,
                    options.join(", ")
                ))
            }
        }
    }
}

fn parse_color(raw: &str) -> Result<[f32; 4], String> {
    let value = raw.trim();

    if let Some(hex) = value.strip_prefix('#') {
        let channel = |s: &str| {
            u8::from_str_radix(s, 16)
                .map(|v| f32::from(v) / 255.0)
                .map_err(|_| format!("`{value}` is not a hex colour"))
        };
        return match hex.len() {
            6 | 8 => {
                let mut rgba = [1.0f32; 4];
                for (i, pair) in hex.as_bytes().chunks(2).enumerate() {
                    rgba[i] = channel(std::str::from_utf8(pair).unwrap_or("00"))?;
                }
                Ok(rgba)
            }
            3 => {
                let mut rgba = [1.0f32; 4];
                for (i, c) in hex.chars().enumerate() {
                    let doubled = format!("{c}{c}");
                    rgba[i] = channel(&doubled)?;
                }
                Ok(rgba)
            }
            _ => Err(format!("`{value}` is not a hex colour")),
        };
    }

    let parts: Vec<&str> = value.split(',').map(str::trim).collect();
    if parts.len() < 3 {
        return Err(format!("`{value}` wants r,g,b,a or #rrggbb"));
    }
    let mut rgba = [1.0f32; 4];
    for (i, part) in parts.iter().take(4).enumerate() {
        rgba[i] = part
            .parse::<f32>()
            .map_err(|_| format!("`{part}` is not a number"))?
            .clamp(0.0, 1.0);
    }
    Ok(rgba)
}

/// A pack given as a path did not load: same verdict `check` would give.
fn pack_failure(err: &PackError, json_mode: bool) -> ExitCode {
    if json_mode {
        emit(&json!({
            "ok": false,
            "error": {
                "code": err.code(),
                "message": err.to_string(),
                "hint": err.hint()
            }
        }));
    } else {
        eprintln!("error: {err}");
        eprintln!();
        eprintln!("hint:  {}", err.hint());
    }
    ExitCode::from(EXIT_INVALID)
}

/// A shader that does not compile is a broken pack: exit 2, not 4.
fn shader_failure(
    effect: &Effect,
    err: &sheen_gpu::shader::ShaderError,
    json_mode: bool,
) -> ExitCode {
    if json_mode {
        emit(&json!({
            "ok": false,
            "effect": effect.id,
            "error": {
                "code": err.code(),
                "message": err.to_string(),
                "hint": err.hint(),
                "line": err.line(),
                "column": err.column(),
                "diagnostic": err.rendered()
            }
        }));
    } else {
        eprintln!("error: `{}` does not compile\n", effect.id);
        match err.rendered() {
            Some(rendered) => {
                for line in rendered.lines() {
                    eprintln!("  {line}");
                }
            }
            None => eprintln!("  {err}"),
        }
        eprintln!();
        eprintln!("hint:  {}", err.hint());
    }
    ExitCode::from(EXIT_INVALID)
}

fn render_failure(err: &RenderError, json_mode: bool) -> ExitCode {
    let exit = match err {
        RenderError::InvalidSize { .. } => EXIT_USAGE,
        RenderError::Shader(_) => EXIT_INVALID,
        _ => EXIT_RENDER,
    };

    if json_mode {
        emit(&json!({
            "ok": false,
            "error": {
                "code": err.code(),
                "message": err.to_string(),
                "hint": err.hint()
            }
        }));
    } else {
        eprintln!("error: {err}");
        eprintln!("hint:  {}", err.hint());
    }
    ExitCode::from(exit)
}

fn image_failure(err: &sheen_gpu::image::ImageError, json_mode: bool) -> ExitCode {
    if json_mode {
        emit(&json!({
            "ok": false,
            "error": {
                "code": err.code(),
                "message": err.to_string(),
                "hint": err.hint()
            }
        }));
    } else {
        eprintln!("error: {err}");
        eprintln!("hint:  {}", err.hint());
    }
    ExitCode::from(EXIT_RENDER)
}

// ---------------------------------------------------------------- shared

/// Packs live next to the working directory, not the binary — that is what
/// lets an author point `sheen` at their own folder.
fn packs_root() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("packs")
}

/// Disk wins over embedded built-ins, so editing a pack takes effect
/// immediately. Built-ins are the fallback for installs without `packs/`.
fn registry() -> (EffectRegistry, Vec<(PathBuf, PackError)>) {
    let mut reg = EffectRegistry::default();
    let failures = reg.load_dir(&packs_root());
    for effect in EffectRegistry::builtin().iter() {
        reg.add(effect.clone());
    }
    (reg, failures)
}

/// Install a pack directory into `packs/<id>/`.
///
/// Validates the source fully (loads it, compiles the shader) **before** touching
/// the destination, then stages the two files in a temp dir and atomically
/// renames it into place. A bad pack never leaves a half-installed folder.
fn install(src: &str, json_mode: bool) -> ExitCode {
    let root = packs_root();
    match install_package(&root, Path::new(src)) {
        Ok(id) => {
            let path = root.join(&id);
            if json_mode {
                emit(&json!({
                    "ok": true,
                    "id": id,
                    "path": rel(&path),
                    "files": ["manifest.json", "effect.wgsl"]
                }));
            } else {
                println!("installed {id} → {}", rel(&path));
                println!("  next: sheen check {id} && sheen preview {id} -o frame.png");
            }
            ExitCode::from(EXIT_OK)
        }
        Err(err) => {
            if json_mode {
                emit(&json!({
                    "ok": false,
                    "error": { "code": err.code, "message": err.message, "hint": err.hint }
                }));
            } else {
                eprintln!("error: {}", err.message);
                eprintln!("hint:  {}", err.hint);
            }
            ExitCode::from(EXIT_INVALID)
        }
    }
}

/// Write `src` (a pack directory) to a `.sheen` (zip) at `out`.
///
/// The two files are validated first (loads the pack, compiles the shader), then
/// written to a `.sheen.tmp` and renamed into place; a bad pack never produces a
/// half-written archive.
fn archive_pack(src: &Path, out: &Path, force: bool) -> Result<ArchiveMeta, InstallError> {
    use std::io::Write;

    let invalid = |message: String| {
        InstallError {
        code: "sheen_invalid",
        message,
        hint: "the source must be a pack directory with manifest.json + effect.wgsl, a valid id, and a compiling fs_main".into(),
    }
    };
    let io = |context: String| InstallError {
        code: "io_error",
        message: context,
        hint: "check read access on the pack and write access on the output path".into(),
    };

    // Validate before writing anything.
    let effect =
        Effect::from_dir(src).map_err(|err| invalid(format!("not a valid pack: {err}")))?;
    if let Err(err) = sheen_gpu::shader::inspect(&effect.shader) {
        return Err(invalid(format!("effect.wgsl does not compile: {err}")));
    }
    let id = effect.id.clone();

    if out.exists() && !force {
        return Err(InstallError {
            code: "pack_exists",
            message: format!("{} already exists", out.display()),
            hint: "pass --force to overwrite it".into(),
        });
    }
    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|err| io(format!("cannot create {}: {err}", parent.display())))?;
    }

    let mut tmp = out.to_path_buf();
    tmp.set_extension("sheen.tmp");
    let _ = std::fs::remove_file(&tmp);

    let mut entries: Vec<String> = Vec::new();
    let mut writer = zip::ZipWriter::new(
        std::fs::File::create(&tmp)
            .map_err(|err| io(format!("cannot create {}: {err}", tmp.display())))?,
    );
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let written = (|| -> Result<(), InstallError> {
        for name in ["manifest.json", "effect.wgsl"] {
            let bytes = std::fs::read(src.join(name))
                .map_err(|err| io(format!("cannot read {name}: {err}")))?;
            writer
                .start_file(name, options)
                .map_err(|err| io(format!("cannot add {name} to archive: {err}")))?;
            writer
                .write_all(&bytes)
                .map_err(|err| io(format!("cannot write {name} to archive: {err}")))?;
            entries.push(name.to_string());
        }
        writer
            .finish()
            .map_err(|err| io(format!("cannot finish archive: {err}")))?;
        Ok(())
    })();
    if let Err(err) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }

    if out.exists() {
        std::fs::remove_file(out)
            .map_err(|err| io(format!("cannot replace {}: {err}", out.display())))?;
    }
    std::fs::rename(&tmp, out).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        io(format!("cannot finalise archive: {err}"))
    })?;

    let bytes = std::fs::metadata(out).map(|meta| meta.len()).unwrap_or(0);
    Ok(ArchiveMeta {
        path: out.to_path_buf(),
        id,
        bytes,
        entries,
    })
}

/// What [`archive_pack`] produced.
#[derive(Debug)]
struct ArchiveMeta {
    path: PathBuf,
    id: String,
    bytes: u64,
    entries: Vec<String>,
}

/// `sheen pack <dir> [-o <out.sheen>] [--force] [--json]`.
fn pack(argv: &[String], json_mode: bool) -> ExitCode {
    let mut dir: Option<String> = None;
    let mut out: Option<String> = None;
    let mut force = false;
    let mut saw_command = false;
    let mut i = 0;
    while i < argv.len() {
        let token = argv[i].as_str();
        if !saw_command && token == "pack" {
            saw_command = true;
            i += 1;
            continue;
        }
        match token {
            "-o" | "--out" => match argv.get(i + 1) {
                Some(value) => {
                    out = Some(value.clone());
                    i += 2;
                }
                None => return usage_error("pack", "-o <out.sheen>", json_mode),
            },
            "--force" => {
                force = true;
                i += 1;
            }
            other if other.starts_with('-') => i += 1,
            other => {
                if dir.is_none() {
                    dir = Some(other.to_string());
                }
                i += 1;
            }
        }
    }
    let Some(dir) = dir else {
        return usage_error("pack", "a pack directory", json_mode);
    };
    let src = Path::new(&dir);
    let out_path = match out {
        Some(out) => PathBuf::from(out),
        None => {
            let name = src
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("pack");
            PathBuf::from(format!("{name}.sheen"))
        }
    };
    match archive_pack(src, &out_path, force) {
        Ok(meta) => {
            if json_mode {
                emit(&json!({
                    "ok": true,
                    "path": rel(&meta.path),
                    "id": meta.id,
                    "bytes": meta.bytes,
                    "entries": meta.entries
                }));
            } else {
                println!(
                    "packed {} → {} ({} bytes, {} files)",
                    meta.id,
                    rel(&meta.path),
                    meta.bytes,
                    meta.entries.len()
                );
                println!("  next: sheen install {}", rel(&meta.path));
            }
            ExitCode::from(EXIT_OK)
        }
        Err(err) => {
            if json_mode {
                emit(&json!({
                    "ok": false,
                    "error": { "code": err.code, "message": err.message, "hint": err.hint }
                }));
            } else {
                eprintln!("error: {}", err.message);
                eprintln!("hint:  {}", err.hint);
            }
            ExitCode::from(EXIT_INVALID)
        }
    }
}

/// A failed install, with the same `code`/`message`/`hint` shape as every other
/// error so callers can branch on it.
#[derive(Debug)]
struct InstallError {
    code: &'static str,
    message: String,
    hint: String,
}

fn install_package(root: &Path, src: &Path) -> Result<String, InstallError> {
    let invalid = |message: String| {
        InstallError {
        code: "sheen_invalid",
        message,
        hint: "the source must be a pack directory or a .sheen (zip) with manifest.json + effect.wgsl, a valid id, and a compiling fs_main".into(),
    }
    };

    // A `.sheen` single-file package is a zip; a directory is used directly. A zip
    // is extracted into a scratch directory first so the rest of the path is uniform.
    let extracted = if src.is_dir() {
        None
    } else {
        // A single central entry point picks a writable scratch directory and
        // removes it on drop. If the system temp directory is locked down, it
        // falls back through other candidates instead of failing the install.
        let scratch = sheen_core::scratch_dir("extract").map_err(|err| InstallError {
            code: "io_error",
            message: format!("cannot stage extraction: {err}"),
            hint: "set SHEEN_SCRATCH_DIR to a writable directory".into(),
        })?;
        extract_sheen(src, scratch.path()).map_err(&invalid)?;
        Some(scratch)
    };
    let source = match &extracted {
        Some(scratch) => scratch.path().to_path_buf(),
        None => src.to_path_buf(),
    };

    // Validate the resolved pack fully (loads it, compiles the shader) before
    // touching the destination.
    let effect =
        Effect::from_dir(&source).map_err(|err| invalid(format!("not a valid pack: {err}")))?;
    let result = (|| {
        if let Err(err) = sheen_gpu::shader::inspect(&effect.shader) {
            return Err(invalid(format!("effect.wgsl does not compile: {err}")));
        }
        let id = effect.id.clone();
        let target = root.join(&id);
        if target.exists() {
            return Err(InstallError {
                code: "pack_exists",
                message: format!("packs/{id} already exists"),
                hint: "remove it first, or change the manifest id".into(),
            });
        }
        let io = |context: String| InstallError {
            code: "io_error",
            message: context,
            hint: "check write permissions on the packs directory".into(),
        };
        std::fs::create_dir_all(root)
            .map_err(|err| io(format!("cannot create {}: {err}", root.display())))?;
        let tmp = root.join(format!(".install-{id}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).map_err(|err| io(format!("cannot stage install: {err}")))?;
        let staged = (|| -> Result<(), InstallError> {
            for name in ["manifest.json", "effect.wgsl"] {
                std::fs::copy(source.join(name), tmp.join(name))
                    .map_err(|err| io(format!("cannot copy {name}: {err}")))?;
            }
            std::fs::rename(&tmp, &target)
                .map_err(|err| io(format!("cannot finalise install: {err}")))
        })();
        if staged.is_err() {
            let _ = std::fs::remove_dir_all(&tmp);
        }
        staged?;
        Ok(id)
    })();

    // `extracted` (if any) drops here, removing its scratch directory.
    result
}

/// Read `manifest.json` + `effect.wgsl` out of a `.sheen` (zip) package into
/// `out_dir`. Only those two entries are ever written, so an archive cannot
/// scatter files elsewhere.
fn extract_sheen(path: &Path, out_dir: &Path) -> Result<(), String> {
    use std::io::Read;
    let file = std::fs::File::open(path)
        .map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|err| format!("not a .sheen (zip) package: {err}"))?;
    // Accept the two files at the archive root or under a single top-level
    // folder (`pack/manifest.json`), which is what most zip tools produce.
    let names: Vec<String> = archive
        .file_names()
        .filter_map(|name| name.ok())
        .map(|name| name.into_owned())
        .collect();
    for wanted in ["manifest.json", "effect.wgsl"] {
        let full = names
            .iter()
            .find(|name| *name == wanted || name.ends_with(&format!("/{wanted}")))
            .cloned()
            .ok_or_else(|| format!("package is missing `{wanted}`"))?;
        let mut entry = archive
            .by_name(&full)
            .map_err(|err| format!("cannot read `{full}`: {err}"))?;
        let mut buffer = Vec::new();
        entry
            .read_to_end(&mut buffer)
            .map_err(|err| format!("cannot read `{full}`: {err}"))?;
        std::fs::write(out_dir.join(wanted), buffer)
            .map_err(|err| format!("cannot write `{wanted}`: {err}"))?;
    }
    Ok(())
}

/// Result of resolving a `<id|path>` argument.
enum Lookup {
    Found(Effect),
    /// The path looked like a pack but did not load.
    Invalid(PackError),
    /// Nothing on disk and nothing in the registry with that id.
    Missing,
}

/// Resolve `<id|path>`, the same way `check` does.
///
/// `check` has always accepted a pack directory; `preview` used to accept only
/// an id, which broke the loop at its last step — an author working in a
/// scratch folder could validate their pack but not look at it. Every command
/// that takes an effect now takes either.
fn lookup(registry: &EffectRegistry, arg: &str) -> Lookup {
    let path = Path::new(arg);
    if path.join("manifest.json").exists() {
        return match Effect::from_dir(path) {
            Ok(effect) => Lookup::Found(effect),
            Err(err) => Lookup::Invalid(err),
        };
    }
    match registry.get(arg) {
        Some(effect) => Lookup::Found(effect.clone()),
        None => Lookup::Missing,
    }
}

fn effect_summary(effect: &Effect) -> Value {
    let graph = effect.render_graph();
    json!({
        "id": effect.id,
        "name": effect.name,
        "description": effect.description,
        "graph": effect.graph,
        "declares_capture": graph.needs_capture(),
        "captures_desktop": graph.needs_capture(),
        "param_count": effect.params.len()
    })
}

/// The graph block every command publishes.
///
/// `declares_capture` is what the manifest asks for; `captures_desktop` is what
/// the host can do today. Live capture now exists (`sheen run` and `sheen preview
/// --desktop live` feed binding 0 from the real screen), so a refractive graph
/// reports `captures_desktop: true`; the note spells out that the default
/// `preview` still composites over a still image.
fn graph_json(graph: &RenderGraph, kind: GraphKind) -> Value {
    json!({
        "kind": kind,
        "passes": graph.passes().len(),
        "implemented_passes": sheen_gpu::status::implemented_count(graph.passes()),
        "declares_capture": graph.needs_capture(),
        "captures_desktop": graph.needs_capture(),
        "captures_desktop_note": "live capture is available: `sheen run` and `sheen preview --desktop live` feed binding 0 from the real screen; the default `preview` composites over a still image"
    })
}

fn passes_json(graph: &RenderGraph) -> Value {
    let passes: Vec<Value> = graph
        .passes()
        .iter()
        .enumerate()
        .map(|(index, pass)| {
            let status = sheen_gpu::pass_status(*pass);
            json!({
                "index": index + 1,
                "pass": pass,
                "name": sheen_gpu::status::pass_name(*pass),
                "detail": describe(*pass),
                "implemented": status.implemented,
                "note": status.note
            })
        })
        .collect();
    Value::Array(passes)
}

/// Every pass variant and what the renderer really does with it.
///
/// Built from the same table `plan` reads, so `schema` cannot drift from the
/// renderer — the failure this whole module exists to prevent.
fn pass_catalog() -> Value {
    let passes: Vec<Value> = sheen_gpu::status::catalog()
        .into_iter()
        .map(|pass| {
            let status = sheen_gpu::pass_status(pass);
            json!({
                "name": sheen_gpu::status::pass_name(pass),
                "does": describe(pass),
                "implemented": status.implemented,
                "note": status.note
            })
        })
        .collect();
    Value::Array(passes)
}

/// `capture: declared (and run)` — one line, no room for doubt.
fn capture_line(graph: &RenderGraph) -> &'static str {
    if graph.needs_capture() {
        "declared by the graph · run as a host pass in `run` and `preview --desktop live`"
    } else {
        "not needed"
    }
}

/// The short version, for `list`.
fn capture_short(graph: &RenderGraph) -> &'static str {
    if graph.needs_capture() {
        "capture declared"
    } else {
        "no capture"
    }
}

fn effect_json(effect: &Effect) -> Value {
    let params: Vec<Value> = effect
        .params
        .iter()
        .map(|p| {
            json!({
                "key": p.key,
                "label": p.label(),
                "kind": p.kind,
                "default": p.default
            })
        })
        .collect();

    json!({
        "id": effect.id,
        "name": effect.name,
        "description": effect.description,
        "graph": effect.graph,
        "params": params
    })
}

fn shader_json(info: &sheen_gpu::ShaderInfo) -> Value {
    let bindings: Vec<Value> = info
        .bindings
        .iter()
        .map(|b| {
            json!({
                "group": b.group,
                "binding": b.binding,
                "name": b.name,
                "kind": b.kind.as_str()
            })
        })
        .collect();

    json!({
        "ok": true,
        "entry_points": info.entry_points,
        "bindings": bindings
    })
}

fn uniform_json(layout: &UniformLayout) -> Value {
    let fields: Vec<Value> = layout
        .fields()
        .iter()
        .map(|f| {
            json!({
                "key": f.key,
                "type": f.encoding.wgsl(),
                "offset": f.offset,
                "size": f.encoding.width()
            })
        })
        .collect();

    json!({ "size": layout.size(), "fields": fields })
}

fn not_found(registry: &EffectRegistry, id: &str, json_mode: bool) -> ExitCode {
    let available: Vec<&str> = registry.iter().map(|e| e.id.as_str()).collect();
    // A path-shaped argument that is neither a pack directory nor an id is
    // almost always a typo in the path, not a missing effect — say so, because
    // "available: magma, mist, rain, wipe" is useless advice for `./aurora`.
    let hint = if id.contains(['/', '\\']) {
        format!(
            "no manifest.json under `{id}` — a pack is a directory holding manifest.json and effect.wgsl"
        )
    } else {
        format!("available: {}", available.join(", "))
    };

    if json_mode {
        emit(&json!({
            "ok": false,
            "error": {
                "code": "unknown_effect",
                "message": format!("no effect called `{id}`"),
                "hint": hint
            },
            "available": available
        }));
    } else {
        eprintln!("error: no effect called `{id}`");
        eprintln!("       {hint}");
    }
    ExitCode::from(EXIT_INVALID)
}

fn usage_error(command: &str, expected: &str, json_mode: bool) -> ExitCode {
    if json_mode {
        emit(&json!({
            "ok": false,
            "error": {
                "code": "missing_argument",
                "message": format!("`{command}` needs {expected}"),
                "hint": format!("sheen {command} <{}>", expected.split(' ').next().unwrap_or("id"))
            }
        }));
    } else {
        eprintln!("error: `{command}` needs {expected}\n\n{HELP}");
    }
    ExitCode::from(EXIT_USAGE)
}

fn io_fail(path: &Path, err: std::io::Error, json_mode: bool) -> ExitCode {
    if json_mode {
        emit(&json!({
            "ok": false,
            "error": {
                "code": "io_error",
                "message": format!("{}: {err}", path.display()),
                "hint": "check the path is writable and the parent directory exists"
            }
        }));
    } else {
        eprintln!("error: {}: {err}", path.display());
    }
    ExitCode::from(EXIT_INVALID)
}

fn emit(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).expect("json is well-formed")
    );
}

fn format_value(v: &sheen_core::ParamValue) -> String {
    use sheen_core::ParamValue;
    match v {
        ParamValue::Float(f) => format!("{f:.2}"),
        ParamValue::Bool(b) => b.to_string(),
        ParamValue::Color(c) => format!("rgba({:.2}, {:.2}, {:.2}, {:.2})", c[0], c[1], c[2], c[3]),
        ParamValue::Enum(s) => s.clone(),
    }
}

fn describe(pass: Pass) -> String {
    match pass {
        Pass::Feedback => "feedback     previous frame → @binding(4)".into(),
        Pass::Capture => "capture      desktop → half-res refraction source".into(),
        Pass::NormalHeight => "normal       procedural field → normal + height".into(),
        Pass::Refract => "refract      sample desktop through perturbed UVs".into(),
        Pass::Blur { radius } => format!("blur         separable gaussian, radius {radius}"),
        Pass::Bloom { threshold } => {
            format!("bloom        threshold {threshold} → downsample → upsample")
        }
        Pass::Lighting => "lighting     specular + fresnel rim + ambient".into(),
        Pass::Composite => "composite     premultiplied alpha → desktop image".into(),
    }
}

/// The manifest spelling of a graph kind, for messages.
fn graph_name(kind: GraphKind) -> &'static str {
    match kind {
        GraphKind::Refractive => "refractive",
        GraphKind::Additive => "additive",
        GraphKind::Emissive => "emissive",
        GraphKind::Feedback => "feedback",
    }
}

fn title_case(id: &str) -> String {
    let mut chars = id.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::from("Untitled"),
    }
}

/// Paths relative to the working directory read better in CLI output.
fn rel(path: &Path) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    path.strip_prefix(&cwd)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// Naive word wrap, just to keep `list` readable in a narrow terminal.
fn wrap(text: &str, width: usize, indent: &str) -> String {
    let mut out = String::new();
    let mut line_len = 0;

    for word in text.split_whitespace() {
        if line_len > 0 && line_len + word.len() + 1 > width {
            out.push('\n');
            out.push_str(indent);
            line_len = 0;
        } else if line_len > 0 {
            out.push(' ');
            line_len += 1;
        }
        out.push_str(word);
        line_len += word.len();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_feedback_pack_gets_frames_without_being_asked() {
        // The defect this closes: `sheen preview wipe` used to render one frame
        // of a stateful effect, which looks like an empty desktop. An author
        // reading that concludes the shader is broken.
        assert_eq!(
            frames_for(None, GraphKind::Feedback),
            (sheen_gpu::preview::DEFAULT_FEEDBACK_FRAMES, true)
        );
    }

    #[test]
    fn a_stateless_pack_still_gets_one_frame() {
        // The default must not quietly make every render sixty times slower.
        for kind in [
            GraphKind::Additive,
            GraphKind::Refractive,
            GraphKind::Emissive,
        ] {
            assert_eq!(frames_for(None, kind), (1, false), "{kind:?}");
        }
    }

    #[test]
    fn an_explicit_frame_count_always_wins() {
        // Including "one frame of a feedback pack", which is a deliberate act.
        assert_eq!(frames_for(Some(1), GraphKind::Feedback), (1, false));
        assert_eq!(frames_for(Some(240), GraphKind::Feedback), (240, false));
        assert_eq!(frames_for(Some(12), GraphKind::Additive), (12, false));
    }

    #[test]
    fn run_rejects_an_unbounded_dump_and_invalid_numbers() {
        let parse = |args: &[&str]| {
            let argv: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
            parse_run(&argv).map(|_| ())
        };
        assert!(parse(&["run", "rain", "--dump", "out/rain"]).is_err());
        assert!(parse(&["run", "rain", "--seconds", "NaN"]).is_err());
        assert!(parse(&["run", "rain", "--size", "1x1", "--seconds", "1"]).is_err());
        assert!(parse(&["run", "rain", "--seconds", "1", "--dump", "out/rain"]).is_ok());
    }

    #[test]
    fn regions_parse_with_and_without_a_band() {
        // `--region` is either same-band coordinates or coordinates plus the band
        // that region belongs in; anything else is a usage error, not a guess.
        let parse = |args: &[&str]| {
            let argv: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
            parse_run(&argv)
        };
        let args = parse(&["run", "rain", "--multi-window", "--region", "0,0,640,720"]).unwrap();
        assert_eq!(args.regions.len(), 1);
        assert_eq!(args.regions[0].placement, None);
        assert!(args.multi_window);

        let args = parse(&[
            "run",
            "rain",
            "--multi-window",
            "--region",
            "0,0,640,720@below_windows",
            "--region",
            "640,0,640,720@above_windows",
        ])
        .unwrap();
        assert_eq!(args.regions.len(), 2);
        assert_eq!(
            args.regions[0].placement,
            Some(sheen_core::ZOrder::BelowWindows)
        );
        assert_eq!(
            args.regions[1].placement,
            Some(sheen_core::ZOrder::AboveWindows)
        );

        assert!(parse(&["run", "rain", "--region", "0,0,640"]).is_err());
        assert!(parse(&["run", "rain", "--region", "0,0,640,720@sideways"]).is_err());
    }

    #[test]
    fn run_gaps_are_derived_from_the_shared_status_tables() {
        let graph = RenderGraph::for_kind(GraphKind::Refractive);
        let gaps = limitations(&graph);
        let declared = graph
            .passes()
            .iter()
            .filter(|pass| !sheen_gpu::pass_status(**pass).implemented)
            .count();
        assert_eq!(
            gaps.len(),
            declared
                + sheen_gpu::status::host_gaps().len()
                + sheen_gpu::status::placement_gaps().len()
        );
        for pass in graph.passes() {
            let status = sheen_gpu::pass_status(*pass);
            let matching: Vec<&Value> = gaps
                .iter()
                .filter(|gap| gap["id"] == sheen_gpu::status::pass_name(*pass))
                .collect();
            if status.implemented {
                assert!(matching.is_empty());
            } else {
                assert_eq!(matching.len(), 1);
                assert_eq!(matching[0]["detail"], status.note);
            }
        }
        for host in sheen_gpu::status::host_gaps() {
            let gap = gaps.iter().find(|gap| gap["id"] == host.id).unwrap();
            assert_eq!(gap["summary"], host.summary);
            assert_eq!(gap["detail"], host.detail);
        }
    }

    fn temp_pack_root(tag: &str) -> std::path::PathBuf {
        // Goes through the shared scratch entry point so the test no longer
        // depends on the system temp directory being writable.
        sheen_core::scratch_dir(tag)
            .expect("a writable scratch directory for the test")
            .into_path()
    }

    #[test]
    fn install_rejects_corrupt_pack_without_partial_write() {
        let root = temp_pack_root("install-bad");
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("manifest.json"),
            r#"{"id":"badpack","name":"Bad","description":"","params":[]}"#,
        )
        .unwrap();
        std::fs::write(src.join("effect.wgsl"), "fn not_main() {}").unwrap();
        let packs = root.join("packs");
        let err = install_package(&packs, &src).unwrap_err();
        assert_eq!(err.code, "sheen_invalid");
        assert!(
            !packs.join("badpack").exists(),
            "a failed install must not leave a half-written pack"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn install_copies_a_valid_pack() {
        let root = temp_pack_root("install-good");
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("manifest.json"),
            r#"{"id":"goodpack","name":"Good","description":"","params":[]}"#,
        )
        .unwrap();
        std::fs::write(
            src.join("effect.wgsl"),
            "@fragment\nfn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> { return vec4<f32>(uv.x, uv.y, 0.0, 1.0); }\n",
        )
        .unwrap();
        let packs = root.join("packs");
        let id = install_package(&packs, &src).unwrap();
        assert_eq!(id, "goodpack");
        assert!(packs.join("goodpack").join("manifest.json").exists());
        assert!(packs.join("goodpack").join("effect.wgsl").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pack_then_install_roundtrip() {
        let root = temp_pack_root("pack-roundtrip");
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("manifest.json"),
            r#"{"id":"roundpak","name":"Round","description":"","params":[]}"#,
        )
        .unwrap();
        std::fs::write(
            src.join("effect.wgsl"),
            "@fragment\nfn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> { return vec4<f32>(uv.x, uv.y, 0.0, 1.0); }\n",
        )
        .unwrap();

        let out = root.join("round.sheen");
        let meta = archive_pack(&src, &out, false).unwrap();
        assert_eq!(meta.id, "roundpak");
        assert_eq!(meta.entries, ["manifest.json", "effect.wgsl"]);
        assert!(out.exists());

        // A second archive to the same path is refused without --force.
        let err = archive_pack(&src, &out, false).unwrap_err();
        assert_eq!(err.code, "pack_exists");

        // The archive round-trips through install.
        let packs = root.join("packs");
        let id = install_package(&packs, &out).unwrap();
        assert_eq!(id, "roundpak");
        assert!(packs.join("roundpak").join("manifest.json").exists());
        assert!(packs.join("roundpak").join("effect.wgsl").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn install_accepts_a_sheen_zip() {
        use std::io::Write as _;
        let root = temp_pack_root("install-sheen");
        let sheen = root.join("pkg.sheen");
        {
            let file = std::fs::File::create(&sheen).unwrap();
            let mut archive = zip::ZipWriter::new(file);
            archive
                .start_file("manifest.json", zip::write::SimpleFileOptions::default())
                .unwrap();
            archive
                .write_all(br#"{"id":"zippak","name":"Zip","description":"","params":[]}"#)
                .unwrap();
            archive
                .start_file("effect.wgsl", zip::write::SimpleFileOptions::default())
                .unwrap();
            archive
                .write_all(b"@fragment\nfn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> { return vec4<f32>(uv.x, uv.y, 0.0, 1.0); }\n")
                .unwrap();
            archive.finish().unwrap();
        }
        let packs = root.join("packs");
        let id = install_package(&packs, &sheen).unwrap();
        assert_eq!(id, "zippak");
        assert!(packs.join("zippak").join("manifest.json").exists());
        assert!(packs.join("zippak").join("effect.wgsl").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn install_rejects_corrupt_sheen_without_partial_write() {
        let root = temp_pack_root("install-sheen-bad");
        let sheen = root.join("bad.sheen");
        std::fs::write(&sheen, b"this is not a zip").unwrap();
        let packs = root.join("packs");
        let err = install_package(&packs, &sheen).unwrap_err();
        assert_eq!(err.code, "sheen_invalid");
        assert!(
            !packs.join("zippak").exists(),
            "no partial install on failure"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn install_accepts_a_sheen_zip_with_a_top_level_folder() {
        use std::io::Write as _;
        let root = temp_pack_root("install-sheen-nested");
        let sheen = root.join("pkg.sheen");
        {
            let file = std::fs::File::create(&sheen).unwrap();
            let mut archive = zip::ZipWriter::new(file);
            archive
                .start_file(
                    "myeffect/manifest.json",
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            archive
                .write_all(br#"{"id":"nestedpak","name":"Nested","description":"","params":[]}"#)
                .unwrap();
            archive
                .start_file(
                    "myeffect/effect.wgsl",
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            archive
                .write_all(b"@fragment\nfn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> { return vec4<f32>(uv.x, uv.y, 0.0, 1.0); }\n")
                .unwrap();
            archive.finish().unwrap();
        }
        let packs = root.join("packs");
        let id = install_package(&packs, &sheen).unwrap();
        assert_eq!(id, "nestedpak");
        assert!(packs.join("nestedpak").join("manifest.json").exists());
        assert!(packs.join("nestedpak").join("effect.wgsl").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
