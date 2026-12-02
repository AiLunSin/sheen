//! Live desktop capture into binding 0.
//!
//! This is the first real [`CaptureSource`]: it photographs the primary monitor
//! through the same GDI path `probe` uses and hands the result to the renderer as
//! a downscaled RGBA frame. Before this, `run` and `preview` sampled a still
//! image; now a refractive shader bends whatever is actually on screen.
//!
//! Why GDI and not DXGI Desktop Duplication: the GDI path already exists, is
//! exercised by the probe's self-check, and works on every Windows session with
//! an interactive desktop. Duplication is faster and gives change detection for
//! free, but it is several hundred lines of unsafe COM plumbing that cannot be
//! verified headlessly. The honest first version is the one that runs. Swapping
//! the inner `source` closure for a duplication session later changes nothing
//! downstream — that is the seam.
//!
//! The session only exists when the graph asks for it ([`RenderGraph::
//! needs_capture`](sheen_core::RenderGraph::needs_capture)); additive and
//! emissive packs never pay for a screen grab.

use std::cell::Cell;
use std::rc::Rc;

use sheen_core::platform::{CaptureSource, CapturedFrame};
use sheen_gpu::image::Rgba;
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

use crate::OverlayError;
use crate::probe;

/// The strategy that produces one frame, injectable so the generation semantics
/// can be tested without a real screen.
type FrameSource = Box<dyn FnMut() -> Option<Rgba>>;

/// Screen-space rectangle `(x, y, w, h)` to capture.
type CaptureRegion = (i32, i32, u32, u32);

/// A capture session over the primary monitor.
pub struct DesktopCapture {
    /// Size of the frame that will be produced (also the render target size).
    size: (u32, u32),
    enabled: bool,
    generation: u64,
    latest: Rgba,
    available: bool,
    source: FrameSource,
    /// Screen-space rect (x, y, w, h) to grab; `None` = the whole primary monitor.
    region: Rc<Cell<Option<CaptureRegion>>>,
}

impl DesktopCapture {
    /// A session that grabs the primary monitor, downscaled to `target`.
    #[must_use]
    pub fn new(target: (u32, u32)) -> Self {
        let region: Rc<Cell<Option<CaptureRegion>>> = Rc::new(Cell::new(None));
        let source_region = Rc::clone(&region);
        Self {
            size: target,
            enabled: true,
            generation: 0,
            latest: Rgba::new(target.0, target.1),
            available: false,
            source: Box::new(move || grab_primary_monitor(source_region.get(), target)),
            region,
        }
    }

    /// Grab only this screen-space rectangle (the overlay's current rect), so the
    /// backdrop matches what is visually under the window instead of the whole
    /// monitor scaled down (which showed a thumbnail).
    pub fn set_region(&mut self, region: CaptureRegion) {
        self.region.set(Some(region));
    }

    /// A session over an injected source. Used by tests, and by any future
    /// backend (e.g. DXGI) that wants to reuse the generation bookkeeping.
    #[must_use]
    pub fn with_source(target: (u32, u32), source: FrameSource) -> Self {
        Self {
            size: target,
            enabled: true,
            generation: 0,
            latest: Rgba::new(target.0, target.1),
            available: false,
            source,
            region: Rc::new(Cell::new(None)),
        }
    }

    /// The most recent captured frame. Valid after the first successful
    /// [`CaptureSource::acquire`].
    #[must_use]
    pub fn frame(&self) -> &Rgba {
        &self.latest
    }

    /// Whether the last attempt produced a frame (i.e. there is an interactive
    /// desktop to grab). `false` means the caller must keep the `live_capture`
    /// gap and say so, never claim live.
    #[must_use]
    pub fn available(&self) -> bool {
        self.available
    }
}

impl CaptureSource for DesktopCapture {
    fn target_size(&self) -> (u32, u32) {
        self.size
    }

    fn acquire(&mut self) -> Option<CapturedFrame> {
        if !self.enabled {
            return None;
        }
        match (self.source)() {
            Some(frame) => {
                let (width, height) = (frame.width, frame.height);
                // Advance the generation only when the pixels actually changed,
                // so a caller can skip the re-upload. A resize always counts.
                if (width, height) != self.size || frame.pixels != self.latest.pixels {
                    self.latest = frame;
                    self.size = (width, height);
                    self.generation = self.generation.wrapping_add(1);
                }
                self.available = true;
                Some(CapturedFrame {
                    width,
                    height,
                    generation: self.generation,
                })
            }
            None => {
                self.available = false;
                None
            }
        }
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    fn is_enabled(&self) -> bool {
        self.enabled
    }
}

/// Grab one frame of the primary monitor at `target` size, for `preview
/// --desktop live`. Fails when there is no interactive desktop (locked session,
/// no display) rather than returning a black image and calling it live.
pub fn grab_primary_rgba(target: (u32, u32)) -> Result<Rgba, OverlayError> {
    grab_primary_monitor(None, target).ok_or_else(|| {
        OverlayError::new(
            "capture",
            "no interactive desktop: GDI screen capture returned nothing (locked session or no display)",
        )
    })
}

/// Photograph the area given by `region` (or the whole primary monitor) and
/// normalise it to RGBA at `target` size.
fn grab_primary_monitor(region: Option<CaptureRegion>, target: (u32, u32)) -> Option<Rgba> {
    let rect = match region {
        Some((x, y, w, h)) => RECT {
            left: x,
            top: y,
            right: x + w.max(1) as i32,
            bottom: y + h.max(1) as i32,
        },
        None => {
            // SAFETY: GetSystemMetrics reads two screen constants; no handles taken.
            let width = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1);
            let height = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(1);
            RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            }
        }
    };

    let shot = probe::capture(rect).ok()?;

    // GDI hands back BGRA; the renderer wants straight RGBA. A screen grab has
    // no meaningful alpha, so it is forced opaque.
    let mut pixels = Vec::with_capacity(shot.pixels.len());
    for i in (0..shot.pixels.len()).step_by(4) {
        pixels.extend_from_slice(&[shot.pixels[i + 2], shot.pixels[i + 1], shot.pixels[i], 255]);
    }
    let image = Rgba {
        width: shot.width,
        height: shot.height,
        pixels,
    };

    // With an explicit region (the overlay's own rect), return the grab 1:1: the
    // window/renderer size equals the region size, so scaling would both distort
    // the backdrop and waste CPU every frame. Only the whole-monitor path (preview
    // `--desktop live`) is scaled to the requested target.
    Some(
        if region.is_none() && (image.width, image.height) != target {
            image.resize(target.0, target.1)
        } else {
            image
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn solid(width: u32, height: u32, value: u8) -> Rgba {
        Rgba {
            width,
            height,
            pixels: vec![value; (width * height * 4) as usize],
        }
    }

    #[test]
    fn capture_generation_advances_only_on_change() {
        // A clock-free screen: two identical frames must not advance the
        // generation, a changed one must. This is what lets `run` skip a
        // re-upload on a still desktop without ever missing a real change.
        let current = Rc::new(RefCell::new(solid(2, 2, 1)));
        let source = current.clone();
        let mut capture =
            DesktopCapture::with_source((2, 2), Box::new(move || Some(source.borrow().clone())));

        // First grab differs from the zero-initialised `latest`.
        let first = capture.acquire().expect("a frame");
        assert_eq!(first.generation, 1);

        // Same pixels: generation holds.
        let second = capture.acquire().expect("a frame");
        assert_eq!(second.generation, 1);

        // A different frame: generation advances.
        current.borrow_mut().pixels = solid(2, 2, 9).pixels;
        let third = capture.acquire().expect("a frame");
        assert_eq!(third.generation, 2);

        assert!(capture.available());
        assert!(capture.is_enabled());
    }

    #[test]
    fn a_failed_grab_is_reported_as_unavailable() {
        // No panic, no black frame passed off as live: just `None` and a flag
        // the caller turns into a `live_capture` gap.
        let mut capture = DesktopCapture::with_source((2, 2), Box::new(|| None));
        assert!(capture.acquire().is_none());
        assert!(!capture.available());
    }

    #[test]
    fn disabling_the_session_stops_grabs() {
        let mut capture = DesktopCapture::with_source((2, 2), Box::new(|| Some(solid(2, 2, 4))));
        capture.set_enabled(false);
        assert!(capture.acquire().is_none());
    }
}
