//! Cross-band multi-window overlay (P6).
//!
//! One transparent window shares one HWND stacking band, so "part of the effect
//! above the windows, part below" cannot be done inside a single window. This
//! module builds the alternative: one small layered window per region, each in
//! the band that region asked for.
//!
//! Every window draws the *whole* frame and presents only its own rectangle
//! (see [`sheen_gpu::RendererSetup::present_crop`]). That is what keeps the pieces
//! aligned: the effect is computed at full-frame size once per window, so the
//! pixel under a region window's (0,0) is the same pixel the single-window
//! overlay would have drawn there.
//!
//! What this costs, and what the report says:
//!
//! * one surface + swapchain + full-frame effect pass **per window** (K ≤ 4);
//! * windows meet at seams, measured in physical pixels;
//! * a region past the cap is not built, and `region_limit_exceeded` says so.
//!
//! Resizing: [`MultiOverlay::resize`] rebuilds every region window, its surface
//! and its renderer at a new frame size, so the report says
//! `resize_supported: true` and a settled resize is applied once per drag.

use std::time::{Duration, Instant};

use sheen_core::platform::{InputEvent, InputSource};
use sheen_core::{
    CaptureSource, DEFAULT_WINDOW_LIMIT, Effect, InputSnapshot, InputState, ParamSet, Placement,
    PlacementReport, RegionConfig, RegionRect, RegionSemantics, RegionWindowPlan, SeamReport,
    ZOrder,
};
use sheen_gpu::image::Rgba;
use sheen_gpu::{RenderError, Renderer, RendererSetup};

use crate::OverlayError;
use crate::capture::DesktopCapture;
use crate::input::WinInput;
use crate::overlay::{IconLayerFacts, OverlayReport, StopReason, Visible};
use crate::probe;
use crate::window::{IconLayerEvent, Overlay, work_area};

/// What one region can honestly claim after the windows were built.
#[derive(Debug, Clone)]
pub struct RegionOutcome {
    pub index: usize,
    pub semantics: RegionSemantics,
    /// The band the region asked for (`None` = the overlay's default band).
    pub requested: Option<ZOrder>,
    /// The band the platform could apply.
    pub effective: Option<ZOrder>,
    pub exact: bool,
    pub degrade_reason: Option<String>,
    /// Whether this region got its own window.
    pub window: bool,
}

/// The multi-window part of a run report.
#[derive(Debug, Clone)]
pub struct MultiOutcome {
    /// Windows actually built.
    pub windows: usize,
    /// The cap the caller set.
    pub limit: usize,
    /// Whether any region was dropped because of the cap.
    pub limit_exceeded: bool,
    /// One entry per region, including the dropped ones.
    pub regions: Vec<RegionOutcome>,
    /// Seams between windows, in physical pixels.
    pub seams: Vec<SeamReport>,
    /// Frames per second actually measured for this run.
    pub fps: f64,
    /// The rate a smooth overlay needs; below it the report says so.
    pub fps_target: f64,
    /// Whether this run met [`Self::fps_target`].
    pub meets_fps_target: bool,
    /// Whether region windows can be rebuilt at a new geometry (they can).
    pub resize_supported: bool,
}

/// The frame rate below which the multi-window cost is visible as stutter.
pub const FPS_TARGET: f64 = 30.0;

/// Frames per second, stated as a number even when the run was too short.
#[must_use]
pub fn fps(frames: u64, seconds: f64) -> f64 {
    if seconds > 0.0 {
        frames as f64 / seconds
    } else {
        0.0
    }
}

/// One region window, its surface and its renderer.
///
/// Field order is drop order: the renderer goes first, then the surface built
/// on the overlay's `IDCompositionVisual`, then the overlay itself.
struct RegionWindow {
    index: usize,
    rect: RegionRect,
    clamped: bool,
    requested: ZOrder,
    placement: PlacementReport,
    renderer: Renderer,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    overlay: Overlay,
}

/// A set of layered windows that together draw one effect across several bands.
pub struct MultiOverlay {
    windows: Vec<RegionWindow>,
    plan: RegionWindowPlan,
    config: RegionConfig,
    size: (u32, u32),
    origin: (i32, i32),
    limit: usize,
}

impl MultiOverlay {
    /// Build one window per region, up to `k_limit`.
    ///
    /// `size`/`origin` describe the full frame the effect is computed at; a
    /// region rect is in that frame's coordinates.
    ///
    /// # Errors
    /// [`OverlayError`] at the stage that failed — `regions`, `region_rect`,
    /// `create_window`, `create_surface`, `alpha_mode`, or `render`.
    pub fn build(
        instance: &wgpu::Instance,
        effect: &Effect,
        size: (u32, u32),
        origin: (i32, i32),
        desktop: &Rgba,
        regions: &RegionConfig,
        k_limit: usize,
    ) -> Result<Self, OverlayError> {
        regions
            .validate()
            .map_err(|message| OverlayError::new("regions", message))?;
        let limit = k_limit.max(1);
        let plan = regions.plan_windows(limit);

        let mut windows = Vec::with_capacity(plan.windows.len());
        for spec in &plan.windows {
            let clamped = clamp_rect(spec.rect, size);
            if clamped.w == 0 || clamped.h == 0 {
                return Err(OverlayError::new(
                    "region_rect",
                    format!(
                        "region {} lies outside the {}x{} frame",
                        spec.index, size.0, size.1
                    ),
                ));
            }
            let screen_x = origin.0 + clamped.x as i32;
            let screen_y = origin.1 + clamped.y as i32;
            let overlay =
                Overlay::create_at(screen_x, screen_y, clamped.w as i32, clamped.h as i32)?;
            let placement = overlay.set_z_order(&Placement::global(spec.placement))?;
            let surface = overlay.create_surface(instance)?;
            let renderer = Renderer::new(&RendererSetup {
                instance,
                effect,
                size,
                desktop,
                surface: Some(&surface),
                present_crop: Some(clamped),
            })
            .map_err(|error| OverlayError::new("render", error))?;

            let format = renderer.present_format().ok_or_else(|| {
                OverlayError::new("present_format", "no swapchain format for a region window")
            })?;
            let capabilities = surface.get_capabilities(renderer.adapter());
            if !capabilities
                .alpha_modes
                .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
            {
                return Err(OverlayError::new(
                    "alpha_mode",
                    format!(
                        "this adapter offers {:?} but not PreMultiplied; region {} would be opaque",
                        capabilities.alpha_modes, spec.index
                    ),
                ));
            }
            let mut config = surface
                .get_default_config(renderer.adapter(), clamped.w, clamped.h)
                .ok_or_else(|| {
                    OverlayError::new("surface_config", "no default config for a region surface")
                })?;
            config.format = format;
            config.alpha_mode = wgpu::CompositeAlphaMode::PreMultiplied;
            config.present_mode = wgpu::PresentMode::Fifo;
            surface.configure(renderer.device(), &config);
            // wgpu attached the swapchain to this visual; publish it.
            overlay.commit()?;

            windows.push(RegionWindow {
                index: spec.index,
                rect: clamped,
                clamped: clamped != spec.rect,
                requested: spec.placement,
                placement,
                renderer,
                surface,
                config,
                overlay,
            });
        }

        // Escape for the whole group; F8 stays a single-window toggle because
        // toggling one region's click-through out of several would be a lie.
        if let Some(first) = windows.first() {
            first.overlay.register_escape_hotkey()?;
        }

        Ok(Self {
            windows,
            plan,
            config: regions.clone(),
            size,
            origin,
            limit,
        })
    }

    /// Rebuild every region window, its surface and its renderer at a new frame
    /// size and origin. This drops the old windows and recreates them, so it is a
    /// coarse but correct resize (a brief flicker is possible). Call it when a
    /// settled resize/DPI change arrives, not on every drag event.
    ///
    /// # Errors
    /// Same stages as [`Self::build`]; on error the old windows are left as they
    /// were, so the caller can keep rendering at the previous geometry.
    #[allow(clippy::too_many_arguments)]
    pub fn resize(
        &mut self,
        instance: &wgpu::Instance,
        effect: &Effect,
        size: (u32, u32),
        origin: (i32, i32),
        desktop: &Rgba,
        regions: &RegionConfig,
        k_limit: usize,
    ) -> Result<(), OverlayError> {
        let rebuilt = Self::build(instance, effect, size, origin, desktop, regions, k_limit)?;
        *self = rebuilt;
        Ok(())
    }

    /// Windows actually built.
    #[must_use]
    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    /// The plan this overlay was built from.
    #[must_use]
    pub fn plan(&self) -> &RegionWindowPlan {
        &self.plan
    }

    /// The seam measurements, in physical pixels.
    #[must_use]
    pub fn seams(&self) -> &[SeamReport] {
        &self.plan.seams
    }

    /// Feed every renderer the same live desktop frame.
    ///
    /// # Errors
    /// [`RenderError`] from the first renderer that rejects the upload.
    pub fn update_desktop(&mut self, frame: &Rgba) -> Result<(), OverlayError> {
        for window in &mut self.windows {
            window
                .renderer
                .update_desktop(frame)
                .map_err(|error| OverlayError::new("render", error))?;
        }
        Ok(())
    }

    /// Draw and present one frame in every window.
    ///
    /// All windows get the same `time`, params and input, so their pieces are
    /// frames of the same animation rather than four independent effects.
    ///
    /// # Errors
    /// [`OverlayError`] with stage `render` or `acquire_frame`.
    pub fn frame(
        &mut self,
        params: &ParamSet,
        time: f32,
        input: &InputState,
    ) -> Result<(), OverlayError> {
        for window in &mut self.windows {
            // Explorer restart handling applies to every region window: a lost
            // icon host is re-resolved per window and its own report updated.
            match window.overlay.refresh_icon_layer() {
                IconLayerEvent::Reattached => {
                    window.placement = PlacementReport::approximate(
                        ZOrder::IconBelow,
                        ZOrder::IconBelow,
                        "re-attached to Explorer's icon host after the shell handle went away",
                    );
                }
                IconLayerEvent::Degraded(reason) => {
                    window.placement = PlacementReport::approximate(
                        ZOrder::IconBelow,
                        ZOrder::BelowWindows,
                        reason,
                    );
                }
                IconLayerEvent::Inactive | IconLayerEvent::Stable => {}
            }
            window
                .renderer
                .frame(params, time, input)
                .map_err(|error| OverlayError::new("render", error))?;
            let swap = match window.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(texture)
                | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => texture,
                wgpu::CurrentSurfaceTexture::Outdated => {
                    window
                        .surface
                        .configure(window.renderer.device(), &window.config);
                    continue;
                }
                wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                    continue;
                }
                other => {
                    return Err(OverlayError::new(
                        "acquire_frame",
                        format!("region {} swapchain gave up: {other:?}", window.index),
                    ));
                }
            };
            let view = swap
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());
            window
                .renderer
                .present(&view)
                .map_err(|error| OverlayError::new("render", error))?;
            window.renderer.queue().present(swap);
        }
        Ok(())
    }

    /// Show every window without activating it.
    pub fn show(&self) {
        for window in &self.windows {
            window.overlay.show();
        }
    }

    /// Hide every window.
    pub fn hide(&self) {
        for window in &self.windows {
            window.overlay.hide();
        }
    }

    /// Pump messages for every window. `false` once Escape (or a destroyed
    /// window) asked to stop.
    pub fn pump(&self) -> bool {
        for window in &self.windows {
            if !window.overlay.pump() {
                return false;
            }
        }
        true
    }

    /// The first window's handle, for probes and hit-testing.
    #[must_use]
    pub fn first_overlay(&self) -> Option<&Overlay> {
        self.windows.first().map(|window| &window.overlay)
    }

    /// Whether every window is excluded from screen capture.
    #[must_use]
    pub fn is_capture_excluded(&self) -> bool {
        !self.windows.is_empty()
            && self
                .windows
                .iter()
                .all(|window| window.overlay.is_capture_excluded())
    }

    /// Aggregate `icon_below` attachment facts across the region windows.
    #[must_use]
    pub fn icon_layer_facts(&self) -> IconLayerFacts {
        let host = self
            .windows
            .iter()
            .find_map(|window| window.overlay.icon_layer_host());
        IconLayerFacts {
            attached: host.is_some(),
            host,
            below_icons_ordered: host.is_some()
                && self
                    .windows
                    .iter()
                    .filter(|window| window.overlay.icon_layer_host().is_some())
                    .all(|window| window.overlay.icon_layer_below_icons()),
            reattaches: self
                .windows
                .iter()
                .map(|window| window.overlay.icon_reattaches())
                .sum(),
            degraded: self
                .windows
                .iter()
                .find_map(|window| window.overlay.icon_degraded()),
        }
    }

    /// Adapter name, backend and software flag, from the first renderer.
    #[must_use]
    pub fn describe_gpu(&self) -> (String, String, bool) {
        self.windows.first().map_or_else(
            || (String::from("none"), String::from("none"), false),
            |window| window.renderer.describe_gpu(),
        )
    }

    /// Stitch each window's own pixels into one full-frame premultiplied image,
    /// then composite it over `desktop`.
    ///
    /// This is the evidence image for `--dump`: it comes from the region
    /// renderers, not from a screenshot of the compositor.
    ///
    /// # Errors
    /// [`RenderError`] from a region readback.
    pub fn composite(&self, desktop: &Rgba) -> Result<Rgba, RenderError> {
        let mut canvas = Rgba::new(self.size.0, self.size.1);
        for window in &self.windows {
            let pixels = window.renderer.read_region(window.rect)?;
            blit(&mut canvas, &pixels, window.rect.x, window.rect.y);
        }
        Ok(canvas.composite_premultiplied_over(desktop))
    }

    /// One report entry per region, including the ones the cap dropped.
    #[must_use]
    pub fn region_outcomes(&self) -> Vec<RegionOutcome> {
        let mut outcomes = Vec::with_capacity(self.config.regions.len());
        for (index, layer) in self.config.regions.iter().enumerate() {
            let semantics = if layer.placement.is_some() {
                RegionSemantics::CrossBand
            } else {
                RegionSemantics::SameBand
            };
            if let Some(window) = self.windows.iter().find(|window| window.index == index) {
                let mut degrade_reason = window.placement.degrade_reason.clone();
                if window.clamped {
                    degrade_reason = Some(match degrade_reason {
                        Some(reason) => format!("{reason}; region clamped to the frame"),
                        None => "region clamped to the frame".to_owned(),
                    });
                }
                outcomes.push(RegionOutcome {
                    index,
                    semantics,
                    requested: Some(window.requested),
                    effective: window.placement.effective,
                    exact: window.placement.is_exact() && !window.clamped,
                    degrade_reason,
                    window: true,
                });
            } else {
                outcomes.push(RegionOutcome {
                    index,
                    semantics,
                    requested: layer.placement,
                    effective: None,
                    exact: false,
                    degrade_reason: Some(format!(
                        "region_limit_exceeded: at most {} windows are built, so this region is not drawn",
                        self.limit
                    )),
                    window: false,
                });
            }
        }
        outcomes
    }

    /// The report for a finished run.
    #[must_use]
    pub fn outcome(&self, frames: u64, seconds: f64) -> MultiOutcome {
        let measured = fps(frames, seconds);
        MultiOutcome {
            windows: self.windows.len(),
            limit: self.limit,
            limit_exceeded: self.plan.limit_exceeded,
            regions: self.region_outcomes(),
            seams: self.plan.seams.clone(),
            fps: measured,
            fps_target: FPS_TARGET,
            meets_fps_target: measured >= FPS_TARGET,
            resize_supported: true,
        }
    }

    /// The frame origin the windows were placed at.
    #[must_use]
    pub fn origin(&self) -> (i32, i32) {
        self.origin
    }
}

/// One run of the multi-window overlay.
pub struct MultiRun<'a> {
    pub effect: &'a Effect,
    pub params: &'a ParamSet,
    pub desktop: &'a Rgba,
    pub seconds: Option<f64>,
    /// Cover only the work area (default), or a fixed size in the middle.
    pub size: Option<(u32, u32)>,
    pub dump: Option<String>,
    pub regions: &'a RegionConfig,
    pub limit: usize,
}

/// Run `sheen run --multi-window`: one region window per requested band.
///
/// # Errors
/// Fails at the stage that failed, exactly like [`crate::overlay::run`].
pub fn run(request: &MultiRun<'_>) -> Result<OverlayReport, OverlayError> {
    crate::overlay::reset_stop();

    let (mut size, origin) = match request.size {
        Some((width, height)) => {
            let area = work_area()?;
            let x = area.0 + (area.2.saturating_sub(width) / 2) as i32;
            let y = area.1 + (area.3.saturating_sub(height) / 2) as i32;
            ((width, height), (x, y))
        }
        None => {
            let area = work_area()?;
            ((area.2, area.3), (area.0, area.1))
        }
    };

    let resized;
    let desktop = if request.desktop.width == size.0 && request.desktop.height == size.1 {
        request.desktop
    } else {
        resized = request.desktop.resize(size.0, size.1);
        &resized
    };

    let instance = sheen_gpu::renderer::create_instance();
    let mut multi = MultiOverlay::build(
        &instance,
        request.effect,
        size,
        origin,
        desktop,
        request.regions,
        request.limit,
    )?;

    // The same capture session the single-window path uses. It photographs the
    // whole frame, not one region: every window samples the same desktop so the
    // pieces line up.
    // Author `passes` win over the single `graph` kind; match the graph that
    // actually runs so a declared `capture` pass opens the session.
    let needs_capture = request.effect.render_graph().needs_capture();
    let mut capture = needs_capture.then(|| DesktopCapture::new(size));

    let started = Instant::now();
    let frame_rect = windows_rect(origin, size);
    let before = if request.seconds.is_some() {
        Some(probe::capture(frame_rect)?)
    } else {
        None
    };

    multi.show();

    let deadline = request
        .seconds
        .map(|seconds| started + Duration::from_secs_f64(seconds));
    let mut frames = 0u64;
    let mut stopped = StopReason::Quit;
    let mut input_source = WinInput::new();
    let mut input_snapshot = InputSnapshot::new();
    let mut input_live = false;
    let mut resize_error: Option<String> = None;

    while !crate::overlay::stop_requested() {
        if !multi.pump() {
            break;
        }
        if deadline.is_some_and(|at| Instant::now() >= at) {
            stopped = StopReason::Timeout;
            break;
        }

        // Apply a settled resize/DPI change before drawing this frame. The
        // resize signal already collapses a burst of drag events to the newest
        // size, so the whole group is rebuilt at most once per settled drag.
        if let Some((new_size, _dpi)) = crate::window::take_resize()
            && new_size != size
        {
            let resized;
            let desktop_for_resize =
                if request.desktop.width == new_size.0 && request.desktop.height == new_size.1 {
                    request.desktop
                } else {
                    resized = request.desktop.resize(new_size.0, new_size.1);
                    &resized
                };
            match multi.resize(
                &instance,
                request.effect,
                new_size,
                origin,
                desktop_for_resize,
                request.regions,
                request.limit,
            ) {
                Ok(()) => {
                    size = new_size;
                    capture = needs_capture.then(|| DesktopCapture::new(size));
                    resize_error = None;
                }
                Err(error) => resize_error = Some(error.to_string()),
            }
        }

        let time = started.elapsed().as_secs_f32();
        if let Some(capture) = &mut capture {
            // One grab of the whole frame, shared by every region window.
            capture.set_region((origin.0, origin.1, size.0, size.1));
            if capture.acquire().is_some() {
                multi.update_desktop(capture.frame())?;
            }
        }

        let mut input_events: Vec<InputEvent> = Vec::new();
        while let Some(event) = input_source.poll() {
            input_events.push(event);
        }
        if let Some(cursor) = input_source.cursor() {
            input_live = true;
            input_events.push(InputEvent::Moved(cursor));
        }
        input_snapshot.apply(&input_events, origin, size, time, input_source.is_pressed());
        let input_state = input_snapshot.to_state(time);
        multi.frame(request.params, time, &input_state)?;
        frames += 1;
    }

    let elapsed = started.elapsed().as_secs_f64();

    let visible = match (&before, request.seconds) {
        (Some(before), Some(_)) => {
            let after = probe::capture(frame_rect)?;
            if let Some(prefix) = &request.dump {
                before.write_png(&std::path::PathBuf::from(format!("{prefix}-before.png")))?;
                after.write_png(&std::path::PathBuf::from(format!("{prefix}-after.png")))?;
                // The region renderers' own pixels, stitched — not a screenshot.
                multi
                    .composite(desktop)
                    .map_err(|error| OverlayError::new("composite", error))?
                    .write_png(&std::path::PathBuf::from(format!("{prefix}-composite.png")))
                    .map_err(|error| OverlayError::new("dump_composite", error))?;
            }
            Some(Visible {
                changed: probe::difference_ratio(before, &after),
                size,
            })
        }
        _ => None,
    };

    let hit_test = multi.first_overlay().map_or(-1, Overlay::hit_test);
    let click_through = hit_test == windows::Win32::UI::WindowsAndMessaging::HTTRANSPARENT;
    let desktop_live = capture.as_ref().is_some_and(DesktopCapture::available);
    let input_cursor = input_snapshot.cursor();
    let input_pressed = input_source.is_pressed();
    let gpu = multi.describe_gpu();
    let capture_excluded = multi.is_capture_excluded();
    let icon_layer = multi.icon_layer_facts();
    let outcome = multi.outcome(frames, elapsed);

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
        state_reset_on_resize: false,
        resize_error,
        hot_reloads: 0,
        hot_reload_error: None,
        placement: None,
        icon_layer,
        capture_excluded,
        gpu,
        multi: Some(outcome),
    })
}

/// Stitch region renders into one image without real windows.
///
/// Each planned region gets its own renderer at full-frame size with a present
/// crop, exactly like a window does, and its own pixels are copied into the
/// full-frame canvas. This is what makes cross-band composition machine-testable
/// on a machine where creating K windows is not an option.
///
/// # Errors
/// [`RenderError`] from the renderer; `Ok(None)` when there is no adapter.
#[allow(clippy::too_many_arguments)]
pub fn compose_regions(
    effect: &Effect,
    params: &ParamSet,
    time: f32,
    input: &InputState,
    size: (u32, u32),
    desktop: &Rgba,
    regions: &RegionConfig,
    k_limit: usize,
) -> Result<Option<Rgba>, RenderError> {
    let plan = regions.plan_windows(k_limit.max(1));
    if plan.windows.is_empty() {
        return Ok(Some(desktop.clone()));
    }
    let instance = sheen_gpu::renderer::create_instance();
    let mut canvas = Rgba::new(size.0, size.1);
    for spec in &plan.windows {
        let rect = clamp_rect(spec.rect, size);
        if rect.w == 0 || rect.h == 0 {
            continue;
        }
        let mut renderer = match Renderer::new(&RendererSetup {
            instance: &instance,
            effect,
            size,
            desktop,
            surface: None,
            present_crop: Some(rect),
        }) {
            Ok(renderer) => renderer,
            Err(RenderError::NoAdapter { .. }) => return Ok(None),
            Err(error) => return Err(error),
        };
        renderer.frame(params, time, input)?;
        let pixels = renderer.read_region(rect)?;
        blit(&mut canvas, &pixels, rect.x, rect.y);
    }
    Ok(Some(canvas.composite_premultiplied_over(desktop)))
}

/// The screen-space rectangle an origin/size pair covers.
fn windows_rect(origin: (i32, i32), size: (u32, u32)) -> windows::Win32::Foundation::RECT {
    windows::Win32::Foundation::RECT {
        left: origin.0,
        top: origin.1,
        right: origin.0 + size.0 as i32,
        bottom: origin.1 + size.1 as i32,
    }
}

/// Clamp a region rect to the frame; a region outside it has no area.
fn clamp_rect(rect: RegionRect, size: (u32, u32)) -> RegionRect {
    let x = rect.x.min(size.0);
    let y = rect.y.min(size.1);
    RegionRect {
        x,
        y,
        w: rect.w.min(size.0.saturating_sub(x)),
        h: rect.h.min(size.1.saturating_sub(y)),
    }
}

/// Copy a region's pixels into a full-frame canvas at `(x, y)`.
fn blit(canvas: &mut Rgba, pixels: &Rgba, x: u32, y: u32) {
    for row in 0..pixels.height {
        let destination_y = y + row;
        if destination_y >= canvas.height {
            break;
        }
        for column in 0..pixels.width {
            let destination_x = x + column;
            if destination_x >= canvas.width {
                break;
            }
            let pixel = pixels.pixel(column, row);
            canvas.set_pixel(destination_x, destination_y, pixel);
        }
    }
}

/// The default cap, re-exported so callers do not re-invent it.
pub const DEFAULT_LIMIT: usize = DEFAULT_WINDOW_LIMIT;

#[cfg(test)]
mod tests {
    use super::*;
    use sheen_core::{EffectRegistry, OverlapRule, RegionLayer};

    fn layer(x: u32, y: u32, w: u32, h: u32, placement: Option<ZOrder>) -> RegionLayer {
        RegionLayer {
            rect: RegionRect { x, y, w, h },
            placement,
            consumes_click: false,
            visible: true,
        }
    }

    fn config(regions: Vec<RegionLayer>) -> RegionConfig {
        RegionConfig {
            regions,
            overlap_rule: OverlapRule::LaterWins,
        }
    }

    #[test]
    fn multi_overlay_builds_k_windows() {
        // The cap is a promise: at most K windows, one per region, in order.
        let two = config(vec![
            layer(0, 0, 32, 48, Some(ZOrder::AboveWindows)),
            layer(33, 0, 32, 48, Some(ZOrder::BelowWindows)),
        ]);
        let plan = two.plan_windows(DEFAULT_LIMIT);
        assert_eq!(plan.windows.len(), 2);
        assert_eq!(plan.windows[0].index, 0);
        assert_eq!(plan.windows[1].placement, ZOrder::BelowWindows);
        assert!(!plan.limit_exceeded);

        // Build the real windows too (hidden): on a machine without an
        // interactive desktop this cannot run, so it reports a skip instead of a
        // false pass or a hard failure.
        let registry = EffectRegistry::builtin();
        let magma = registry.get("magma").expect("builtin");
        let desktop = Rgba::new(64, 48);
        let instance = sheen_gpu::renderer::create_instance();
        match MultiOverlay::build(&instance, magma, (64, 48), (0, 0), &desktop, &two, 4) {
            Ok(multi) => {
                assert_eq!(multi.window_count(), 2);
                assert_eq!(multi.region_outcomes().len(), 2);
                assert!(multi.region_outcomes().iter().all(|region| region.window));
            }
            Err(error) => {
                eprintln!("skipping the real-window half: {error}");
            }
        }

        // Every region past the cap is named, never silently dropped.
        let over = config(
            (0..6)
                .map(|index| layer(index * 8, 0, 7, 24, Some(ZOrder::AboveWindows)))
                .collect(),
        )
        .plan_windows(DEFAULT_LIMIT);
        assert_eq!(over.windows.len(), DEFAULT_LIMIT);
        assert_eq!(over.excess, vec![4, 5]);
        assert!(over.limit_exceeded);
    }

    #[test]
    fn region_over_limit_warns() {
        // The warning is data, not prose: callers branch on the id.
        let over = config(
            (0..5)
                .map(|index| layer(index * 8, 0, 7, 24, None))
                .collect(),
        )
        .plan_windows(4);
        assert!(over.limit_exceeded);
        assert_eq!(over.excess.len(), 1);
        assert!(
            over.windows.len() <= 4,
            "the cap must hold even when regions exceed it"
        );
    }

    #[test]
    fn seams_and_fps_reported() {
        // A report that omits either number is not usable for judging the
        // multi-window path; both are computed from real inputs.
        let plan =
            config(vec![layer(0, 0, 32, 48, None), layer(32, 0, 32, 48, None)]).plan_windows(4);
        assert_eq!(plan.seams.len(), 1);
        assert!(plan.seams[0].aligned);
        assert!((fps(120, 2.0) - 60.0).abs() < f64::EPSILON);
        assert!(fps(120, 2.0) >= FPS_TARGET);
        assert!(fps(20, 1.0) < FPS_TARGET);
        assert_eq!(fps(0, 0.0), 0.0);
    }

    #[test]
    fn cross_band_produces_composite() {
        // Two halves, two different bands: the composite must carry effect
        // pixels in both halves. This runs the same per-region renderer path the
        // windows use, without touching the desktop.
        let registry = EffectRegistry::builtin();
        let magma = registry.get("magma").expect("builtin");
        let params = magma.default_params();
        let (w, h) = (64, 48);
        let desktop = Rgba {
            width: w,
            height: h,
            pixels: [12u8, 16, 24, 255].repeat((w * h) as usize),
        };
        let regions = config(vec![
            layer(0, 0, 32, 24, Some(ZOrder::AboveWindows)),
            layer(32, 24, 32, 24, Some(ZOrder::BelowWindows)),
        ]);
        let composite = match compose_regions(
            magma,
            &params,
            1.0,
            &InputState::idle(),
            (w, h),
            &desktop,
            &regions,
            4,
        ) {
            Ok(Some(image)) => image,
            // No GPU on this box: the honest outcome is to skip, not to fail.
            Ok(None) => return,
            Err(error) => panic!("compose_regions failed: {error}"),
        };
        let changed = |x0: u32, y0: u32, x1: u32, y1: u32| {
            let mut count = 0u32;
            for y in y0..y1 {
                for x in x0..x1 {
                    if composite.pixel(x, y) != desktop.pixel(x, y) {
                        count += 1;
                    }
                }
            }
            count
        };
        assert!(
            changed(0, 0, 32, 24) > 0,
            "the above-windows region has no effect pixels"
        );
        assert!(
            changed(32, 24, 64, 48) > 0,
            "the below-windows region has no effect pixels"
        );
        // Outside every region the desktop must show through: a composite that
        // leaked the whole frame would make cross-band look done when it is not.
        assert_eq!(changed(32, 0, 64, 24), 0, "effect leaked above the regions");
        assert_eq!(changed(0, 24, 32, 48), 0, "effect leaked below the regions");
    }

    #[test]
    fn composite_tracks_frame_size_across_resize() {
        // Rebuilding at a new size must make the region geometry follow the new
        // frame: the composite is exactly the new size and still carries effect
        // pixels inside the (rescaled) region. This is the headless stand-in for
        // `MultiOverlay::resize`, whose window rebuild needs a live desktop.
        let registry = EffectRegistry::builtin();
        let magma = registry.get("magma").expect("builtin");
        let params = magma.default_params();
        for (w, h) in [(48u32, 32u32), (96, 64)] {
            let desktop = Rgba {
                width: w,
                height: h,
                pixels: [10u8, 12, 16, 255].repeat((w * h) as usize),
            };
            let regions = config(vec![layer(
                w / 4,
                h / 4,
                w / 2,
                h / 2,
                Some(ZOrder::AboveWindows),
            )]);
            let composite = match compose_regions(
                magma,
                &params,
                1.0,
                &InputState::idle(),
                (w, h),
                &desktop,
                &regions,
                4,
            ) {
                Ok(Some(image)) => image,
                Ok(None) => return,
                Err(error) => panic!("compose_regions failed: {error}"),
            };
            assert_eq!((composite.width, composite.height), (w, h));
            let mut inside = 0u32;
            for y in (h / 4)..(3 * h / 4) {
                for x in (w / 4)..(3 * w / 4) {
                    if composite.pixel(x, y) != desktop.pixel(x, y) {
                        inside += 1;
                    }
                }
            }
            assert!(inside > 0, "region has no effect at {w}x{h}");
        }
    }
}
