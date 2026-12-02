//! Standalone overlay diagnostic.
//!
//! Draws a semi-transparent red block in a click-through window and checks that
//! it blends with the desktop and lets mouse input through. Use it to isolate
//! window or swapchain failures from effect code.
//!
//! ```text
//! cargo run -p sheen-win --bin overlay-probe -- --seconds 5
//! ```
//!
//! Exit codes: `0` all checks passed, `1` usage, `2` a stage failed, `3` the
//! window came up but a property is wrong (the report names it).

use std::process::ExitCode;
use std::time::{Duration, Instant};

use sheen_win::OverlayError;
use sheen_win::probe::{self, Shot, Verdict};
use sheen_win::window::Overlay;

fn main() -> ExitCode {
    let args = match Args::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("error: {message}");
            eprintln!(
                "usage: overlay-probe [--seconds 5] [--size 480x320] [--alpha 0.55] [--json]"
            );
            return ExitCode::from(1);
        }
    };

    match run(&args) {
        Ok(report) => {
            if args.json {
                println!("{}", serde_json::to_string_pretty(&report).expect("json"));
            } else {
                print_human(&report);
            }
            if report["ok"] == true {
                ExitCode::from(0)
            } else {
                ExitCode::from(3)
            }
        }
        Err(err) => {
            if args.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": false,
                        "error": { "stage": err.stage, "message": err.message }
                    }))
                    .expect("json")
                );
            } else {
                eprintln!("error: {err}");
                eprintln!();
                eprintln!(
                    "stage `{}` failed — that is the answer to the probe so far.",
                    err.stage
                );
            }
            ExitCode::from(2)
        }
    }
}

fn run(args: &Args) -> Result<serde_json::Value, OverlayError> {
    // 1. The window and its (still empty) composition tree.
    //
    // Nothing is captured yet: the baseline has to be taken moments before each
    // observation, not minutes before it, or a redrawing desktop gets blamed on
    // the overlay. See step 5.
    let overlay = Overlay::create(args.width, args.height)?;
    // `sheen run` excludes its window from screen capture so live capture does
    // not photograph the effect itself. This probe's judge *is* a screenshot, so
    // opt out for the duration — otherwise before and after are identical by
    // design and the probe reports a failure it cannot see.
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowDisplayAffinity(
            overlay.hwnd,
            windows::Win32::UI::WindowsAndMessaging::WDA_NONE,
        );
    }
    let rect = overlay.rect()?;

    // 2. wgpu on top of it.
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    // One implementation of the bridge, shared with `sheen run`.
    let surface = overlay.create_surface(&instance)?;

    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: Some(&surface),
        apply_limit_buckets: false,
    }))
    .map_err(|e| OverlayError::new("request_adapter", e))?;

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("sheen.overlay.probe"),
        ..Default::default()
    }))
    .map_err(|e| OverlayError::new("request_device", e))?;

    let capabilities = surface.get_capabilities(&adapter);
    let format = capabilities
        .formats
        .iter()
        .copied()
        .find(|f| *f == wgpu::TextureFormat::Bgra8Unorm)
        .or_else(|| capabilities.formats.first().copied())
        .ok_or_else(|| OverlayError::new("surface_format", "no formats reported"))?;

    // This is the whole transparency story: a composition swapchain with
    // premultiplied alpha is what makes the window blend instead of cover.
    let alpha_mode = if capabilities
        .alpha_modes
        .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
    {
        wgpu::CompositeAlphaMode::PreMultiplied
    } else {
        capabilities
            .alpha_modes
            .first()
            .copied()
            .unwrap_or_default()
    };

    let mut config = surface
        .get_default_config(&adapter, args.width as u32, args.height as u32)
        .ok_or_else(|| OverlayError::new("surface_config", "no default config"))?;
    config.format = format;
    config.alpha_mode = alpha_mode;
    config.present_mode = wgpu::PresentMode::Fifo;
    surface.configure(&device, &config);

    // wgpu attached the swapchain to the visual but never commits it; without
    // this the window stays empty and every call still returns Ok.
    overlay.commit()?;

    // 4. One pipeline: a soft red block, premultiplied.
    let pipeline = build_pipeline(&device, format);
    let uniform = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("sheen.probe.params"),
        size: 16,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("sheen.probe.bindings"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: uniform.as_entire_binding(),
        }],
    });

    // 5. Look at it, more than once.
    //
    // The first version captured a baseline, showed the window for 250 ms and
    // compared — which fails on a live desktop for the wrong reason: the
    // terminal underneath redraws, the corner changes, and the probe reports a
    // broken overlay that is in fact fine. So each attempt hides the window,
    // photographs the rectangle, shows it, and photographs again 80 ms later.
    // Both shots are then a fraction of a second apart and describe the same
    // desktop; the attempt with the quietest corner wins.
    let started = Instant::now();
    let viewer = Viewer {
        surface: &surface,
        device: &device,
        queue: &queue,
        pipeline: &pipeline,
        bind_group: &bind_group,
        uniform: &uniform,
        config: &config,
        args,
        started,
    };

    let mut frames = 0u32;
    let mut attempts = 0u32;
    // Keep the quietest attempt, not the last one: if every attempt is noisy,
    // the report should show the most favourable evidence it managed to get,
    // and a FAIL on that is a strong statement rather than a shrug.
    let mut best: Option<(u8, Verdict, Shot, Shot)> = None;
    while attempts < 6 {
        attempts += 1;
        overlay.hide();
        let hidden = probe::capture(rect)?;
        overlay.show();
        viewer.draw()?;
        frames += 1;
        std::thread::sleep(Duration::from_millis(80));
        let shown = probe::capture(rect)?;

        let judged = Verdict::judge(&hidden, &shown, args.alpha);
        let quietest = best
            .as_ref()
            .is_none_or(|(score, _, _, _)| judged.corner_delta() <= *score);
        if quietest {
            let score = judged.corner_delta();
            best = Some((score, judged, hidden, shown));
        }
        if best
            .as_ref()
            .is_some_and(|(_, judged, _, _)| judged.all_good())
        {
            break;
        }
    }
    let (_, verdict, before, after) = best.expect("at least one attempt ran");
    if let Some(prefix) = &args.dump {
        before.write_png(&std::path::PathBuf::from(format!("{prefix}-before.png")))?;
        after.write_png(&std::path::PathBuf::from(format!("{prefix}-after.png")))?;
    }

    // 6. Keep it on screen so a human can see it too, then report.
    let deadline = started + Duration::from_secs_f64(args.seconds);
    while Instant::now() < deadline {
        if !overlay.pump() {
            break;
        }
        viewer.draw()?;
        frames += 1;
    }

    let hit_test = overlay.hit_test();
    let click_through = hit_test == windows::Win32::UI::WindowsAndMessaging::HTTRANSPARENT;

    Ok(report(
        args,
        &overlay,
        &capabilities,
        format,
        alpha_mode,
        &adapter,
        &verdict,
        &before,
        &after,
        hit_test,
        click_through,
        frames,
        attempts,
    ))
}

#[allow(clippy::too_many_arguments)]
fn report(
    args: &Args,
    overlay: &Overlay,
    capabilities: &wgpu::SurfaceCapabilities,
    format: wgpu::TextureFormat,
    alpha_mode: wgpu::CompositeAlphaMode,
    adapter: &wgpu::Adapter,
    verdict: &Verdict,
    before: &Shot,
    after: &Shot,
    hit_test: i32,
    click_through: bool,
    frames: u32,
    attempts: u32,
) -> serde_json::Value {
    let info = adapter.get_info();
    serde_json::json!({
        "ok": verdict.all_good() && click_through && overlay.is_visible(),
        "window": {
            "width": args.width,
            "height": args.height,
            "dpi": overlay.dpi(),
            "rect": overlay.rect().map(|r| [r.left, r.top, r.right, r.bottom]).unwrap_or_default(),
            "visible": overlay.is_visible(),
            "ex_style": format!("0x{:08x}", overlay.ex_style()),
            "click_through_bit": overlay.click_through_style(),
        },
        "hit_test": {
            "result": hit_test,
            "transparent": click_through,
            "note": -1,
        },
        "surface": {
            "format": format!("{format:?}"),
            "alpha_mode": format!("{alpha_mode:?}"),
            "alpha_modes_offered": capabilities.alpha_modes.iter().map(|m| format!("{m:?}")).collect::<Vec<_>>(),
            "present_modes_offered": capabilities.present_modes.iter().map(|m| format!("{m:?}")).collect::<Vec<_>>(),
        },
        "probe": {
            "centre_before_bgra": verdict.centre.0,
            "centre_after_bgra": verdict.centre.1,
            "corner_before_bgra": verdict.corner.0,
            "corner_after_bgra": verdict.corner.1,
            "delta": verdict.delta,
            "background_share": verdict.background_share,
            "alpha_requested": args.alpha,
            "corner_unchanged": verdict.corner_unchanged,
            "blended": verdict.blended,
            "see_through": verdict.see_through,
            "capture_uniform": before.is_uniform() && after.is_uniform(),
        },
        "frames_presented": frames,
        "attempts": attempts,
        "gpu": { "adapter": info.name, "backend": format!("{:?}", info.backend) },
    })
}

fn print_human(report: &serde_json::Value) {
    let get = |path: &str| report[path].clone();
    println!("overlay probe");
    println!();
    println!(
        "  window    {}x{} visible={} dpi={} rect={}",
        get("window")["width"],
        get("window")["height"],
        get("window")["visible"],
        get("window")["dpi"],
        get("window")["rect"]
    );
    println!(
        "  surface   {} · alpha {}",
        get("surface")["format"].as_str().unwrap_or("?"),
        get("surface")["alpha_mode"].as_str().unwrap_or("?")
    );
    println!(
        "  hit test  WM_NCHITTEST → {} ({})",
        get("hit_test")["result"],
        if get("hit_test")["transparent"] == true {
            "HTTRANSPARENT, clicks fall through"
        } else {
            "the window would take the click"
        }
    );
    println!();
    println!(
        "  centre    before {} → after {}   (BGRA, middle of the block)",
        pixels(&report["probe"]["centre_before_bgra"]),
        pixels(&report["probe"]["centre_after_bgra"])
    );
    println!(
        "  corner    before {} → after {}   (top-left, outside the block)",
        pixels(&report["probe"]["corner_before_bgra"]),
        pixels(&report["probe"]["corner_after_bgra"])
    );
    let share = report["probe"]["background_share"].as_f64();
    println!(
        "  blend     background still visible: {}   (100% = nothing drawn, 0% = opaque box)",
        match share {
            Some(value) => format!("{:.0}%", value * 100.0),
            None => String::from("unmeasurable (dark background)"),
        }
    );
    println!(
        "  see-thru  {:.0}% of the corner untouched — {}",
        report["probe"]["corner_unchanged"].as_f64().unwrap_or(0.0) * 100.0,
        if report["probe"]["see_through"] == true {
            "the window paints no background"
        } else {
            "NO, something covered it"
        }
    );
    println!();
    println!(
        "  frames    {} · {}",
        report["frames_presented"],
        report["gpu"]["adapter"].as_str().unwrap_or("?")
    );
    println!();
    if report["ok"] == true {
        println!("PASS — the overlay renders, blends and lets the mouse through.");
    } else {
        println!("FAIL — see the numbers above.");
    }
}

/// Everything a frame needs, borrowed in one place so `draw` does not take
/// nine arguments.
struct Viewer<'a> {
    surface: &'a wgpu::Surface<'static>,
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    pipeline: &'a wgpu::RenderPipeline,
    bind_group: &'a wgpu::BindGroup,
    uniform: &'a wgpu::Buffer,
    config: &'a wgpu::SurfaceConfiguration,
    args: &'a Args,
    started: Instant,
}

impl Viewer<'_> {
    fn draw(&self) -> Result<(), OverlayError> {
        let bytes: [f32; 4] = [
            self.args.width as f32,
            self.args.height as f32,
            self.started.elapsed().as_secs_f32(),
            self.args.alpha,
        ];
        let mut packed = [0u8; 16];
        for (i, value) in bytes.iter().enumerate() {
            packed[i * 4..i * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        self.queue.write_buffer(self.uniform, 0, &packed);

        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(self.device, self.config);
                return Ok(());
            }
            other => return Err(OverlayError::new("acquire_frame", format!("{other:?}"))),
        };

        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("sheen.probe.encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("sheen.probe.pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        // Transparent: what the shader does not cover must let the
                        // desktop through, which is the point of the whole exercise.
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(self.pipeline);
            pass.set_bind_group(0, self.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit(Some(encoder.finish()));
        self.queue.present(frame);
        Ok(())
    }
}

fn build_pipeline(device: &wgpu::Device, format: wgpu::TextureFormat) -> wgpu::RenderPipeline {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("sheen.probe.shader"),
        source: wgpu::ShaderSource::Wgsl(SHADER.into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("sheen.probe.layout"),
        bind_group_layouts: &[Some(&device.create_bind_group_layout(
            &wgpu::BindGroupLayoutDescriptor {
                label: Some("sheen.probe.bgl"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            },
        ))],
        immediate_size: 0,
    });

    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("sheen.probe.pipeline"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                // Unlike the headless renderer, this one *does* blend: it draws
                // a shape onto a transparent surface, and the shader outputs
                // premultiplied colour, so src + dst*(1-a) is exact.
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// Fullscreen triangle plus a rounded, softly-edged block.
///
/// `Params` is resolution, time, alpha, padded to 16 bytes — the same header
/// shape the real effects use, so this probe exercises the layout too.
const SHADER: &str = r"
struct Params {
    resolution: vec2<f32>,
    time: f32,
    alpha: f32,
};

@group(0) @binding(0) var<uniform> params: Params;

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VsOut {
    var corners = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    let p = corners[index];
    var out: VsOut;
    out.position = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    return out;
}

@fragment
fn fs_main(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let p = uv * params.resolution;
    let centre = params.resolution * 0.5;
    let half = centre - vec2<f32>(28.0);
    // Rounded box: distance to the inset rectangle, minus the corner radius.
    let d = abs(p - centre) - half + vec2<f32>(18.0);
    let sd = length(max(d, vec2<f32>(0.0))) + min(max(d.x, d.y), 0.0) - 18.0;
    let cover = 1.0 - smoothstep(-1.2, 1.2, sd);
    if (cover <= 0.001) {
        discard;
    }

    // A slow sheen, so it is visibly alive rather than a screenshot of a block.
    let sheen = 0.5 + 0.5 * sin(uv.x * 7.0 + params.time * 1.6);
    let rgb = vec3<f32>(0.86, 0.16, 0.14) * (0.72 + 0.38 * sheen);
    let alpha = cover * params.alpha;
    // Premultiplied, because the target is a premultiplied composition surface.
    return vec4<f32>(rgb * alpha, alpha);
}
";

struct Args {
    width: i32,
    height: i32,
    seconds: f64,
    alpha: f32,
    json: bool,
    dump: Option<String>,
}

impl Args {
    fn parse(mut argv: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut args = Self {
            width: 480,
            height: 320,
            seconds: 4.0,
            alpha: 0.55,
            json: false,
            dump: None,
        };
        while let Some(token) = argv.next() {
            match token.as_str() {
                "--json" => args.json = true,
                "--dump" => args.dump = Some(argv.next().ok_or("--dump needs a path prefix")?),
                "--seconds" => {
                    let raw = argv.next().ok_or("--seconds needs a number")?;
                    args.seconds = raw
                        .parse()
                        .map_err(|_| format!("--seconds wants a number, got `{raw}`"))?;
                }
                "--alpha" => {
                    let raw = argv.next().ok_or("--alpha needs 0..1")?;
                    args.alpha = raw
                        .parse()
                        .map_err(|_| format!("--alpha wants 0..1, got `{raw}`"))?;
                    if !(0.0..=1.0).contains(&args.alpha) {
                        return Err(format!("--alpha must be 0..1, got {}", args.alpha));
                    }
                }
                "--size" => {
                    let raw = argv.next().ok_or("--size needs WxH")?;
                    let (w, h) = raw
                        .split_once(['x', 'X'])
                        .ok_or_else(|| format!("--size wants WxH, got `{raw}`"))?;
                    args.width = w.trim().parse().map_err(|_| "bad width")?;
                    args.height = h.trim().parse().map_err(|_| "bad height")?;
                    if args.width < 64 || args.height < 64 {
                        return Err("--size must be at least 64x64".into());
                    }
                }
                other => return Err(format!("unknown argument `{other}`")),
            }
        }
        Ok(args)
    }
}

/// `[b, g, r, a]` without the alphabet soup, for the human report.
fn pixels(value: &serde_json::Value) -> String {
    match value.as_array() {
        Some(channels) if channels.len() >= 3 => format!(
            "[{:>3},{:>3},{:>3}]",
            channels[0].as_u64().unwrap_or(0),
            channels[1].as_u64().unwrap_or(0),
            channels[2].as_u64().unwrap_or(0)
        ),
        _ => String::from("[?]"),
    }
}
