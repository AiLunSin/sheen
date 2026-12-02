//! The overlay: an effect, a window, and a loop.
//!
//! This is `sheen run`. It does three things the headless renderer cannot:
//!
//! 1. Stands up a window and a composition surface (see [`crate::window`]).
//! 2. Drives [`sheen_gpu::Renderer`] once per frame — the same renderer, same
//!    shader, same uniforms, same ping-pong as `sheen preview`.
//! 3. Composites by *asking DWM to*, instead of blending on the CPU. The
//!    swapchain is configured `PreMultiplied` and the renderer's output is
//!    already premultiplied, so the two halves meet with no conversion.
//!
//! What it now does, having grown past the first cut:
//!
//! * captures the desktop into binding 0 when the graph asks for it
//!   ([`crate::capture::DesktopCapture`], a GDI grab each frame);
//! * reads the global pointer into binding 5 ([`crate::input::WinInput`]);
//! * rebuilds targets on a resize/DPI change and can follow a target window.
//!
//! Run stays honest about what it fed the shader: the report says whether the
//! backdrop was live, whether the pointer was real, and which graph passes are
//! still declared-but-not-running.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use sheen_core::platform::{InputEvent, InputSource};
use sheen_core::{
    CaptureSource, Effect, InputSnapshot, ParamSet, Placement, PlacementReport, ZOrder,
};
use sheen_gpu::image::Rgba;
use sheen_gpu::{RenderError, Renderer, RendererSetup};

use crate::OverlayError;
use crate::capture::DesktopCapture;
use crate::input::WinInput;
use crate::probe::{self, Shot};
use crate::window::{IconLayerEvent, Overlay, work_area};

/// Set when the loop notices Escape. Same job as the flag in `window`, but this
/// one is only read by the loop, which needs to distinguish "user quit" from
/// "window destroyed".
static STOPPED: AtomicBool = AtomicBool::new(false);

/// What to run.
pub struct OverlayRun<'a> {
    /// The pack to draw.
    pub effect: &'a Effect,
    /// Its parameter values.
    pub params: &'a ParamSet,
    /// What sits behind the effect, for packs that sample the desktop.
    pub desktop: &'a Rgba,
    /// Stop after this many seconds. `None` runs until Escape.
    pub seconds: Option<f64>,
    /// Cover only the work area (default), or a fixed size in the middle.
    pub size: Option<(u32, u32)>,
    /// Write the before/after photographs here, for a human to look at. Only
    /// meaningful with `seconds`, since an open-ended run is never photographed.
    pub dump: Option<String>,
    /// Watch `source_dir` and hot-reload the pack when its files change.
    pub watch: bool,
    /// The pack directory to watch (only used when `watch` is true).
    pub source_dir: Option<PathBuf>,
    /// Requested placement; `None` keeps the default (above windows).
    pub placement: Option<Placement>,
    /// Follow this window's geometry, if set.
    pub follow: Option<sheen_core::TargetWindow>,
}

/// Why the loop stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// Escape was pressed, or the window asked to close.
    Quit,
    /// The `seconds` budget ran out.
    Timeout,
}

/// What actually happened, for the CLI to report.
#[derive(Debug)]
pub struct OverlayReport {
    /// Frames drawn and presented.
    pub frames: u64,
    /// Wall-clock seconds the overlay was up.
    pub seconds: f64,
    /// Window size in physical pixels.
    pub size: (u32, u32),
    /// Why it stopped.
    pub stopped: StopReason,
    /// Result of `WM_NCHITTEST` at the centre; `-1` is `HTTRANSPARENT`.
    pub hit_test: i32,
    /// Whether clicks pass through.
    pub click_through: bool,
    /// How much of the screen the effect changed, when the run was bounded and
    /// could be photographed. `None` for an open-ended run.
    pub visible: Option<Visible>,
    /// Whether binding 0 was fed by live desktop capture. `false` means a still
    /// image was used and the `live_capture` gap still applies.
    pub desktop_live: bool,
    /// Whether the pointer was real (the global read succeeded) rather than idle.
    pub input_live: bool,
    /// Last normalised pointer position inside the frame, if the pointer was in it.
    pub input_cursor: Option<(f32, f32)>,
    /// Whether the left button was down on the last frame.
    pub input_pressed: bool,
    /// Whether a runtime resize/DPI change rebuilt the targets this run. When
    /// true the feedback buffer was cleared at that moment.
    pub state_reset_on_resize: bool,
    /// If a resize rebuild failed, the stage and message; the old size kept
    /// rendering. `None` when no resize happened or it succeeded.
    pub resize_error: Option<String>,
    /// How many hot reloads were applied this run.
    pub hot_reloads: u64,
    /// Last hot-reload error, if a reload or rebuild failed. The old pack keeps
    /// rendering.
    pub hot_reload_error: Option<String>,
    /// The z-order actually applied, if it could be determined.
    pub placement: Option<PlacementReport>,
    /// Explorer icon-layer attachment facts (`icon_below`).
    pub icon_layer: IconLayerFacts,
    /// Whether the overlay is excluded from screen capture; when true, screenshot
    /// self-checks (`visible.changed`, `--dump` after image) cannot see it.
    pub capture_excluded: bool,
    /// Adapter name, backend, and whether it was the software fallback.
    pub gpu: (String, String, bool),
    /// Cross-band multi-window facts, when this run used per-region windows.
    pub multi: Option<crate::multi::MultiOutcome>,
}

/// Evidence that something reached the screen.
#[derive(Debug, Clone, Copy)]
pub struct Visible {
    /// Fraction of sampled pixels that changed when the window appeared.
    pub changed: f32,
    /// Frame size.
    pub size: (u32, u32),
}

/// What the `icon_below` reparent actually achieved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconLayerFacts {
    /// Whether the overlay is currently parented into Explorer's icon host.
    pub attached: bool,
    /// The host handle, when attached.
    pub host: Option<i64>,
    /// Whether the overlay is ordered below the icon view inside that host.
    pub below_icons_ordered: bool,
    /// How many times the layer was re-attached after a shell restart.
    pub reattaches: u64,
    /// The last downgrade reason, when re-attaching failed.
    pub degraded: Option<String>,
}

impl IconLayerFacts {
    fn from_overlay(overlay: &Overlay) -> Self {
        let host = overlay.icon_layer_host();
        Self {
            attached: host.is_some(),
            host,
            below_icons_ordered: overlay.icon_layer_below_icons(),
            reattaches: overlay.icon_reattaches(),
            degraded: overlay.icon_degraded(),
        }
    }
}

/// Newest mtime among a pack's watched files, if any exist. Used by the polling
/// hot-reload, which replaces `notify` with a per-frame `stat` (two files).
fn pack_mtime(dir: &Path) -> Option<SystemTime> {
    let mut newest: Option<SystemTime> = None;
    for name in ["manifest.json", "effect.wgsl"] {
        if let Ok(meta) = std::fs::metadata(dir.join(name))
            && let Ok(modified) = meta.modified()
        {
            newest = Some(newest.map_or(modified, |current| current.max(modified)));
        }
    }
    newest
}

/// Run the overlay until Escape or `seconds` elapses.
///
/// # Errors
/// Fails at the stage it failed in — window, composition, surface, or shader —
/// rather than returning a generic "could not start".
pub fn run(request: &OverlayRun<'_>) -> Result<OverlayReport, OverlayError> {
    STOPPED.store(false, Ordering::Relaxed);

    let (mut size, position) = match request.size {
        Some((width, height)) => {
            let area = work_area()?;
            let x = area.0 + (area.2.saturating_sub(width) / 2) as i32;
            let y = area.1 + (area.3.saturating_sub(height) / 2) as i32;
            ((width, height), (x, y))
        }
        // Whole work area: an overlay covers what you are looking at, and never
        // the taskbar.
        None => {
            let area = work_area()?;
            ((area.2, area.3), (area.0, area.1))
        }
    };

    let overlay = Overlay::create_at(position.0, position.1, size.0 as i32, size.1 as i32)?;
    overlay.register_exit_hotkey()?;

    // Apply the requested z-order before drawing. No request keeps the default
    // (above windows), reported honestly via `current_placement`.
    let mut placement_report = match &request.placement {
        Some(placement) => Some(overlay.set_z_order(placement)?),
        None => Some(overlay.current_placement()),
    };

    // Follow a target window's geometry, if one was chosen.
    if let Some(target) = &request.follow {
        overlay.follow_target(target.clone());
    }

    let instance = sheen_gpu::renderer::create_instance();
    let surface = overlay.create_surface(&instance)?;

    // The renderer is built with the surface so that the adapter it picks can
    // actually present to it, and so the presenter pipeline is compiled for the
    // format the swapchain will really use.
    // Match preview's `--desktop` behaviour: the image is resized to the
    // actual frame before upload, so id/path, size and backdrop have the same
    // meaning whether the exit is a PNG or this swapchain.
    let resized;
    let desktop = if request.desktop.width == size.0 && request.desktop.height == size.1 {
        request.desktop
    } else {
        resized = request.desktop.resize(size.0, size.1);
        &resized
    };

    let mut renderer = Renderer::new(&RendererSetup {
        instance: &instance,
        effect: request.effect,
        size,
        desktop,
        surface: Some(&surface),
        present_crop: None,
    })
    .map_err(overlay_error)?;

    // Live desktop capture, only when the graph actually samples the desktop.
    // Additive/emissive packs never open a session, so they pay nothing.
    // Use the graph the pack actually runs: an author `passes` array can declare
    // a `capture` pass even when `graph` alone would not imply one. Using
    // `for_kind` here silently skipped live capture for such packs.
    let needs_capture = request.effect.render_graph().needs_capture();
    let mut capture = needs_capture.then(|| DesktopCapture::new(size));

    let format = renderer
        .present_format()
        .ok_or_else(|| OverlayError::new("present_format", "no swapchain format"))?;
    let capabilities = surface.get_capabilities(renderer.adapter());
    let alpha_mode = if capabilities
        .alpha_modes
        .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
    {
        wgpu::CompositeAlphaMode::PreMultiplied
    } else {
        // Without premultiplied alpha the window would be an opaque rectangle.
        // Say so instead of shipping a black screen.
        return Err(OverlayError::new(
            "alpha_mode",
            format!(
                "this adapter offers {:?} but not PreMultiplied; the overlay would be opaque",
                capabilities.alpha_modes
            ),
        ));
    };

    let mut config = surface
        .get_default_config(renderer.adapter(), size.0, size.1)
        .ok_or_else(|| OverlayError::new("surface_config", "no default config for this surface"))?;
    config.format = format;
    config.alpha_mode = alpha_mode;
    config.present_mode = wgpu::PresentMode::Fifo;
    surface.configure(renderer.device(), &config);

    // The swapchain is attached to the visual now; publish it, or nothing shows.
    overlay.commit()?;

    // Photograph the rectangle with the window still hidden, so a bounded run
    // can prove afterwards that pixels actually changed.
    let rect = overlay.rect()?;
    let mut rect = rect;
    let before = if request.seconds.is_some() {
        Some(probe::capture(rect)?)
    } else {
        None
    };

    overlay.show();

    let started = Instant::now();
    let deadline = request
        .seconds
        .map(|s| started + Duration::from_secs_f64(s));
    let mut frames = 0u64;
    let mut stopped = StopReason::Quit;
    let mut input_source = WinInput::new();
    let mut input_snapshot = InputSnapshot::new();
    let mut input_live = false;
    let mut state_reset_on_resize = false;
    let mut resize_error: Option<String> = None;
    // Hot reload state: the newest mtime we have already loaded, plus counters.
    let mut last_mtime = if request.watch {
        request.source_dir.as_deref().and_then(pack_mtime)
    } else {
        None
    };
    let mut hot_reloads: u64 = 0;
    let mut hot_reload_error: Option<String> = None;

    while !STOPPED.load(Ordering::Relaxed) {
        if !overlay.pump() {
            STOPPED.store(true, Ordering::Relaxed);
            break;
        }
        if deadline.is_some_and(|at| Instant::now() >= at) {
            stopped = StopReason::Timeout;
            break;
        }

        // Apply a pending resize/DPI change before drawing this frame. A burst of
        // drag events has already collapsed to the newest size in the signal.
        if let Some((new_size, _dpi)) = crate::window::take_resize()
            && new_size != size
        {
            match renderer.resize(new_size) {
                Ok(_outcome) => {
                    size = new_size;
                    config.width = size.0;
                    config.height = size.1;
                    surface.configure(renderer.device(), &config);
                    match overlay.commit() {
                        Ok(()) => state_reset_on_resize = true,
                        Err(err) => resize_error = Some(format!("dcomp_commit: {err}")),
                    }
                    rect = overlay.rect()?;
                }
                // Keep rendering at the old size; record why the rebuild failed.
                Err(err) => resize_error = Some(format!("render: {err}")),
            }
        }

        // Hot reload: poll the pack files' mtimes (no `notify` dependency). On a
        // change, reload and rebuild the renderer; a failure keeps the old pack
        // on screen and records why.
        if request.watch
            && let Some(dir) = request.source_dir.as_deref()
            && let Some(mtime) = pack_mtime(dir)
            && last_mtime.is_none_or(|last| mtime > last)
        {
            last_mtime = Some(mtime);
            match Effect::from_dir(dir) {
                Ok(new_effect) => {
                    match Renderer::new(&RendererSetup {
                        instance: &instance,
                        effect: &new_effect,
                        size,
                        desktop,
                        surface: Some(&surface),
                        present_crop: None,
                    }) {
                        Ok(new_renderer) => {
                            renderer = new_renderer;
                            surface.configure(renderer.device(), &config);
                            let _ = overlay.commit();
                            hot_reloads += 1;
                            hot_reload_error = None;
                        }
                        Err(err) => hot_reload_error = Some(format!("rebuild: {err}")),
                    }
                }
                Err(err) => hot_reload_error = Some(format!("reload: {err}")),
            }
        }

        // Follow a target window if one was set (documented GetWindowRect/SetWindowPos).
        let _ = overlay.apply_follow();

        // Explorer restart destroys the icon host. Re-resolve and re-attach in
        // place; if that fails, downgrade the placement report rather than keep
        // claiming the window is still below the icons.
        match overlay.refresh_icon_layer() {
            IconLayerEvent::Reattached => {
                placement_report = Some(PlacementReport::approximate(
                    ZOrder::IconBelow,
                    ZOrder::IconBelow,
                    "re-attached to Explorer's icon host after the shell handle went away",
                ));
            }
            IconLayerEvent::Degraded(reason) => {
                placement_report = Some(PlacementReport::approximate(
                    ZOrder::IconBelow,
                    ZOrder::BelowWindows,
                    reason,
                ));
            }
            IconLayerEvent::Inactive | IconLayerEvent::Stable => {}
        }

        let time = started.elapsed().as_secs_f32();
        // Refresh binding 0 from the live screen before drawing. A still desktop
        // makes the session's `acquire` a no-op after the first frame, so this
        // costs nothing when nothing moved.
        if let Some(capture) = &mut capture {
            // Crop the grab to the overlay's current screen rect so the backdrop
            // matches what is visually under the window (not a full-screen
            // thumbnail). Follows the window when it moves/resizes.
            if let Ok(current) = overlay.rect() {
                capture.set_region((
                    current.left,
                    current.top,
                    (current.right - current.left).max(1) as u32,
                    (current.bottom - current.top).max(1) as u32,
                ));
            }
            if capture.acquire().is_some() {
                renderer
                    .update_desktop(capture.frame())
                    .map_err(overlay_error)?;
            }
        }
        // Feed binding 5 from the real pointer. Drain edge events, then append
        // the current position so a still pointer still counts as a pointer
        // (not the `(-1,-1)` sentinel). `is_pressed` is authoritative, so a hold
        // with no event this frame still reads as held.
        let mut input_events: Vec<InputEvent> = Vec::new();
        while let Some(event) = input_source.poll() {
            input_events.push(event);
        }
        if let Some(cursor) = input_source.cursor() {
            input_live = true;
            input_events.push(InputEvent::Moved(cursor));
        }
        input_snapshot.apply(
            &input_events,
            (rect.left, rect.top),
            size,
            time,
            input_source.is_pressed(),
        );
        let input_state = input_snapshot.to_state(time);
        renderer
            .frame(request.params, time, &input_state)
            .map_err(overlay_error)?;

        let swap = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
            wgpu::CurrentSurfaceTexture::Outdated => {
                surface.configure(renderer.device(), &config);
                continue;
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                continue;
            }
            other => {
                return Err(OverlayError::new(
                    "acquire_frame",
                    format!("swapchain gave up: {other:?}"),
                ));
            }
        };
        let view = swap
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        renderer.present(&view).map_err(overlay_error)?;
        renderer.queue().present(swap);
        frames += 1;
    }

    let elapsed = started.elapsed().as_secs_f64();

    // Only a bounded run can be photographed afterwards: an open-ended one is
    // still on screen when we stop looking.
    let visible = match (&before, request.seconds) {
        (Some(before), Some(_)) => {
            let after: Shot = probe::capture(rect)?;
            if let Some(prefix) = &request.dump {
                before.write_png(&std::path::PathBuf::from(format!("{prefix}-before.png")))?;
                after.write_png(&std::path::PathBuf::from(format!("{prefix}-after.png")))?;
                // Texture-level evidence: the exact desktop frame fed to binding 0.
                // This bypasses the compositor and the WDA capture exclusion, so it
                // shows what the effect actually samples even though the overlay
                // itself is not capturable.
                if let Some(capture) = &capture {
                    capture
                        .frame()
                        .write_png(&std::path::PathBuf::from(format!("{prefix}-desktop.png")))
                        .map_err(|err| OverlayError::new("dump_desktop", err))?;
                }
            }
            Some(Visible {
                changed: probe::difference_ratio(before, &after),
                size,
            })
        }
        _ => None,
    };

    let hit_test = overlay.hit_test();
    let click_through = hit_test == windows::Win32::UI::WindowsAndMessaging::HTTRANSPARENT;
    let desktop_live = capture.as_ref().is_some_and(DesktopCapture::available);
    let input_cursor = input_snapshot.cursor();
    let input_pressed = input_source.is_pressed();
    let gpu = renderer.describe_gpu();

    Ok(OverlayReport {
        frames,
        seconds: elapsed,
        size,
        stopped,
        hit_test,
        click_through,
        visible,
        desktop_live,
        input_live,
        input_cursor,
        input_pressed,
        state_reset_on_resize,
        resize_error,
        hot_reloads,
        hot_reload_error,
        placement: placement_report,
        icon_layer: IconLayerFacts::from_overlay(&overlay),
        capture_excluded: overlay.is_capture_excluded(),
        gpu,
        multi: None,
    })
}

/// Ask the loop to stop at the next iteration. The CLI's panic path uses this.
pub fn stop() {
    STOPPED.store(true, Ordering::Relaxed);
}

/// Whether something asked the overlay to stop (the same flag `stop` sets).
pub(crate) fn stop_requested() -> bool {
    STOPPED.load(Ordering::Relaxed)
}

/// Clear the stop flag before a new run starts.
pub(crate) fn reset_stop() {
    STOPPED.store(false, Ordering::Relaxed);
}

/// Render failures are the renderer's vocabulary, not the platform's.
fn overlay_error(error: RenderError) -> OverlayError {
    OverlayError::new("render", error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_render_failure_names_the_render_stage() {
        // The CLI branches on `stage` to decide between "your pack is broken"
        // and "this machine cannot draw", so it must not be swallowed.
        let error = overlay_error(RenderError::Backend {
            stage: "pipeline",
            message: "boom".into(),
        });
        assert_eq!(error.stage, "render");
        assert!(error.message.contains("pipeline"), "{}", error.message);
    }
}

#[cfg(test)]
mod hot_reload_tests {
    use super::*;

    #[test]
    fn pack_mtime_sees_watched_files() {
        // The polling hot-reload needs a stable signal: no files -> None, a
        // present manifest/effect -> Some(mtime).
        let dir = std::env::temp_dir().join(format!("sheen-mtime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(pack_mtime(&dir).is_none());
        std::fs::write(dir.join("effect.wgsl"), "// x").unwrap();
        assert!(pack_mtime(&dir).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
