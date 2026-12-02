//! Screen capture, GDI only, for the probe's self-check.
//!
//! The probe has to answer "is a semi-transparent block actually on screen?"
//! without a human looking. So it photographs the same rectangle twice — once
//! with the window hidden, once with it shown — and compares:
//!
//! * the centre of the block must have moved toward red and must **not** be
//!   pure red (pure red would mean the swapchain ignored alpha, i.e. an opaque
//!   box, which is the failure this is looking for);
//! * a corner of the window, where the shader draws nothing, must be
//!   unchanged (which proves the window is not painting an opaque background).
//!
//! This is also the rough shape `CaptureSource` will take later — a still of
//! the desktop, which is all `preview --desktop` needs — but it exists here for
//! verification, not for the product.

use std::ffi::c_void;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, HDC, ReleaseDC, SRCCOPY,
    SelectObject,
};

use crate::OverlayError;

/// An 8-bit BGRA image, rows top to bottom.
#[derive(Clone)]
pub struct Shot {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width * height * 4` bytes, BGRA order (what GDI hands back).
    pub pixels: Vec<u8>,
}

impl Shot {
    /// One pixel as `[b, g, r, a]`.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let index = ((y * self.width + x) * 4) as usize;
        [
            self.pixels[index],
            self.pixels[index + 1],
            self.pixels[index + 2],
            self.pixels[index + 3],
        ]
    }

    /// Write the shot as a PNG, so a human can look at what the probe saw.
    ///
    /// GDI hands back BGRA; PNG wants RGBA.
    pub fn write_png(&self, path: &std::path::Path) -> Result<(), OverlayError> {
        let mut rgba = Vec::with_capacity(self.pixels.len());
        for i in (0..self.pixels.len()).step_by(4) {
            rgba.extend_from_slice(&[
                self.pixels[i + 2],
                self.pixels[i + 1],
                self.pixels[i],
                self.pixels[i + 3],
            ]);
        }
        let file = std::fs::File::create(path).map_err(|e| OverlayError::new("dump_png", e))?;
        let writer = std::io::BufWriter::new(file);
        let mut encoder = png::Encoder::new(writer, self.width, self.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| OverlayError::new("dump_png", e))?;
        writer
            .write_image_data(&rgba)
            .map_err(|e| OverlayError::new("dump_png", e))?;
        Ok(())
    }

    /// Whether every pixel is identical — the signature of a capture that
    /// silently failed (no interactive desktop, locked session, RDP without a
    /// shadow buffer).
    pub fn is_uniform(&self) -> bool {
        let Some(first) = self.pixels.get(..4) else {
            return true;
        };
        (4..self.pixels.len())
            .step_by(4)
            .all(|i| &self.pixels[i..i + 4] == first)
    }
}

/// Photograph a screen rectangle.
pub fn capture(rect: RECT) -> Result<Shot, OverlayError> {
    let width = (rect.right - rect.left).max(1);
    let height = (rect.bottom - rect.top).max(1);

    // SAFETY: every GDI object created here is released before returning; on an
    // error path the guards below still run.
    unsafe {
        let screen: HDC = GetDC(None);
        if screen.is_invalid() {
            return Err(OverlayError::new(
                "capture",
                std::io::Error::last_os_error(),
            ));
        }
        let screen_guard = DcGuard::screen(screen);

        let memory = CreateCompatibleDC(Some(screen));
        if memory.is_invalid() {
            return Err(OverlayError::new(
                "capture_dc",
                std::io::Error::last_os_error(),
            ));
        }
        let memory_guard = DcGuard::memory(memory);

        let bitmap = CreateCompatibleBitmap(screen, width, height);
        if bitmap.is_invalid() {
            return Err(OverlayError::new(
                "capture_bitmap",
                std::io::Error::last_os_error(),
            ));
        }

        let previous = SelectObject(memory, bitmap.into());
        if previous.is_invalid() {
            let _ = DeleteObject(bitmap.into());
            return Err(OverlayError::new("capture_select", "SelectObject failed"));
        }

        let blit = BitBlt(
            memory,
            0,
            0,
            width,
            height,
            Some(screen),
            rect.left,
            rect.top,
            SRCCOPY,
        );
        if let Err(err) = blit {
            let _ = SelectObject(memory, previous);
            let _ = DeleteObject(bitmap.into());
            return Err(OverlayError::new("capture_blit", err));
        }

        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // Negative height asks for top-down rows, matching PNG order.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        // GetDIBits requires that the bitmap is NOT selected into a device
        // context. Deselect it first (restoring the DC's previous object), or the
        // read is undefined behaviour per the Win32 contract.
        let _ = SelectObject(memory, previous);

        let mut pixels = vec![0u8; (width * height * 4) as usize];
        let copied = GetDIBits(
            memory,
            bitmap,
            0,
            height as u32,
            Some(pixels.as_mut_ptr().cast::<c_void>()),
            &raw mut info,
            DIB_RGB_COLORS,
        );

        let _ = DeleteObject(bitmap.into());
        drop(memory_guard);
        drop(screen_guard);

        if copied == 0 {
            return Err(OverlayError::new(
                "capture_read",
                std::io::Error::last_os_error(),
            ));
        }

        Ok(Shot {
            width: width as u32,
            height: height as u32,
            pixels,
        })
    }
}

/// Releases an `HDC` on drop: screen DCs go back to `user32`, memory DCs are
/// deleted.
struct DcGuard {
    dc: HDC,
    screen: bool,
}

impl DcGuard {
    fn screen(dc: HDC) -> Self {
        Self { dc, screen: true }
    }

    fn memory(dc: HDC) -> Self {
        Self { dc, screen: false }
    }
}

impl Drop for DcGuard {
    fn drop(&mut self) {
        unsafe {
            if self.screen {
                let _ = ReleaseDC(None, self.dc);
            } else {
                let _ = DeleteDC(self.dc);
            }
        }
    }
}

/// Fraction of the `patch`x`patch` square whose top-left corner is
/// (`origin`, `origin`) that is unchanged.
///
/// Tolerance is 3/255 per channel, which absorbs the dithering DWM does on
/// gradients without absorbing a window that painted something.
fn unchanged_fraction(before: &Shot, after: &Shot, origin: u32, patch: u32) -> f32 {
    if patch == 0 {
        return 1.0;
    }
    let mut same = 0u32;
    let mut total = 0u32;
    for y in origin..(origin + patch).min(before.height).min(after.height) {
        for x in origin..(origin + patch).min(before.width).min(after.width) {
            let (a, b) = (before.pixel(x, y), after.pixel(x, y));
            if (0..3).all(|c| a[c].abs_diff(b[c]) <= 3) {
                same += 1;
            }
            total += 1;
        }
    }
    if total == 0 {
        1.0
    } else {
        same as f32 / total as f32
    }
}

/// Fraction of sampled pixels that changed between two shots.
///
/// Sampling every 8th pixel keeps this cheap on a 1440p desktop and is still
/// plenty to answer "did anything reach the screen". Used by `sheen run`'s
/// bounded mode, where the question is not "is it translucent" (the effect
/// decides that) but "did my frames arrive at all".
pub fn difference_ratio(before: &Shot, after: &Shot) -> f32 {
    let (width, height) = (
        before.width.min(after.width),
        before.height.min(after.height),
    );
    let (mut changed, mut total) = (0u32, 0u32);
    for y in (0..height).step_by(8) {
        for x in (0..width).step_by(8) {
            let (a, b) = (before.pixel(x, y), after.pixel(x, y));
            if (0..3).any(|c| a[c].abs_diff(b[c]) > 8) {
                changed += 1;
            }
            total += 1;
        }
    }
    if total == 0 {
        0.0
    } else {
        changed as f32 / total as f32
    }
}

/// What the two photographs say about the window.
#[derive(Debug, Clone)]
pub struct Verdict {
    /// Pixel under the middle of the block, before and after.
    pub centre: ([u8; 4], [u8; 4]),
    /// Pixel in the window's top-left corner, outside the block.
    pub corner: ([u8; 4], [u8; 4]),
    /// Largest per-channel change at the centre. Zero means "nothing drawn".
    pub delta: u8,
    /// Fraction of the background still visible at the centre, when it was
    /// bright enough to divide by.
    ///
    /// Not the alpha: a 55%-alpha red block over white keeps
    /// `0.45 * white + 0.55 * red`, so the share reads *slightly* higher than
    /// `1 - alpha` because the block adds a little green and blue of its own.
    /// It is reported as what it is — 0% means an opaque box, 100% means
    /// nothing was drawn — rather than back-solved into a number that would
    /// disagree with the requested alpha and make the reader distrust both.
    pub background_share: Option<f32>,
    /// Whether the centre is a genuine partial blend: changed, not opaque, and
    /// consistent across the two channels the block hardly lights.
    pub blended: bool,
    /// Fraction of the corner patch that did not change, 0..1.
    ///
    /// A patch, not a pixel: a blinking text cursor in the terminal underneath
    /// is one or two pixels, and blaming that on the overlay produced false
    /// FAILs. An opaque window changes *all* of them.
    pub corner_unchanged: f32,
    /// Whether the corner is untouched, i.e. the window has no background.
    pub see_through: bool,
}

impl Verdict {
    /// Judge two photographs of the same rectangle.
    ///
    /// The interesting part is recovering alpha instead of asserting a colour.
    /// For a premultiplied blend `after = src + before * (1 - a)`, and the block
    /// is red, so in the two channels it barely lights (green, blue)
    /// `after ≈ before * (1 - a)`. Two independent estimates that agree is a
    /// much stronger statement than "red went up" — it also rules out both
    /// failure modes at once: an absent block (`a = 0`) and an opaque one
    /// (`a = 1`), whatever the wallpaper underneath happens to be.
    pub fn judge(before: &Shot, after: &Shot, requested_alpha: f32) -> Self {
        let (w, h) = (
            before.width.min(after.width),
            before.height.min(after.height),
        );
        let centre = (before.pixel(w / 2, h / 2), after.pixel(w / 2, h / 2));
        let margin = 4.min(w.saturating_sub(1));
        let corner = (before.pixel(margin, margin), after.pixel(margin, margin));

        let delta = (0..3)
            .map(|c| centre.0[c].abs_diff(centre.1[c]))
            .max()
            .unwrap_or(0);

        // BGRA order: [B, G, R, A].
        let mut estimates: Vec<f32> = Vec::new();
        for channel in [0, 1] {
            let (from, to) = (centre.0[channel], centre.1[channel]);
            // Below ~40 the division amplifies 8-bit noise into nonsense.
            if from >= 40 {
                estimates.push(1.0 - f32::from(to) / f32::from(from));
            }
        }

        let background_share = if estimates.is_empty() {
            None
        } else {
            Some(estimates.iter().sum::<f32>() / estimates.len() as f32)
        };

        let consistent = estimates
            .windows(2)
            .all(|pair| (pair[0] - pair[1]).abs() < 0.15);

        // With a translucent block, the recovered alpha must sit strictly
        // between "invisible" and "solid", and be close to what was asked for.
        // With `--alpha 1.0` the solid case is the expected one.
        let blended = delta >= 8
            && consistent
            && match background_share {
                // A share near 1 is "nothing drawn"; near 0 is "opaque box".
                None => true,
                Some(share) => share > 0.03 && (share < 0.95 || requested_alpha >= 0.9),
            };

        // A 16x16 patch at the top-left, where the shader draws nothing.
        let patch = 16.min(w.saturating_sub(margin).saturating_sub(1));
        let corner_unchanged = unchanged_fraction(before, after, margin, patch);
        let see_through = corner_unchanged >= 0.9;

        Self {
            centre,
            corner,
            delta,
            background_share,
            blended,
            corner_unchanged,
            see_through,
        }
    }

    /// How much the untouched corner moved (single pixel, for the score). A busy desktop inflates this, so it
    /// is the score the probe minimises when it retries.
    pub fn corner_delta(&self) -> u8 {
        (0..3)
            .map(|c| self.corner.0[c].abs_diff(self.corner.1[c]))
            .max()
            .unwrap_or(0)
    }

    /// Every property the probe promised.
    pub fn all_good(&self) -> bool {
        self.blended && self.see_through
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 32x32 so the sampled centre (16,16) and corner (4,4) are different
    /// pixels — the whole judgement depends on them not colliding.
    fn shot(bgra: [u8; 4]) -> Shot {
        Shot {
            width: 32,
            height: 32,
            pixels: bgra.repeat(32 * 32),
        }
    }

    fn with_pixel(mut shot: Shot, x: u32, y: u32, bgra: [u8; 4]) -> Shot {
        let index = ((y * shot.width + x) * 4) as usize;
        shot.pixels[index..index + 4].copy_from_slice(&bgra);
        shot
    }

    /// Paint a square, which is what an opaque window would do to the corner.
    fn with_block(mut shot: Shot, x0: u32, y0: u32, size: u32, bgra: [u8; 4]) -> Shot {
        for y in y0..y0 + size {
            for x in x0..x0 + size {
                let index = ((y * shot.width + x) * 4) as usize;
                shot.pixels[index..index + 4].copy_from_slice(&bgra);
            }
        }
        shot
    }

    #[test]
    fn a_translucent_block_reads_as_a_partial_blend() {
        // 55% red over white: [131, 134, 217] is what the real window produced.
        let before = shot([255, 255, 255, 255]);
        let after = with_pixel(before.clone(), 16, 16, [131, 134, 217, 255]);
        let verdict = Verdict::judge(&before, &after, 0.55);

        assert!(verdict.blended, "{verdict:?}");
        assert!(verdict.see_through);
        let share = verdict
            .background_share
            .expect("a white background is measurable");
        assert!((0.3..0.7).contains(&share), "share {share}");
        assert!(verdict.all_good());
    }

    #[test]
    fn an_opaque_block_is_rejected() {
        // A swapchain that ignored alpha paints pure red whatever is behind,
        // so the recovered background share is 100% — indistinguishable from
        // "nothing drawn" by share alone, and that is the point: both fail.
        let before = shot([255, 255, 255, 255]);
        let after = with_pixel(before.clone(), 16, 16, [0, 0, 255, 255]);
        let verdict = Verdict::judge(&before, &after, 0.55);

        assert_eq!(verdict.delta, 255);
        assert!(!verdict.blended, "opaque red must not pass: {verdict:?}");
    }

    #[test]
    fn nothing_drawn_is_rejected() {
        let before = shot([40, 60, 80, 255]);
        let verdict = Verdict::judge(&before, &before, 0.55);

        assert_eq!(verdict.delta, 0);
        assert!(!verdict.blended);
        // An untouched corner is not enough on its own to pass.
        assert!(verdict.see_through);
        assert!(!verdict.all_good());
    }

    #[test]
    fn a_painted_background_is_rejected() {
        // The block is right, but the window also painted its corner: that is
        // an opaque window with a red shape on it, not an overlay.
        let before = shot([255, 255, 255, 255]);
        let after = with_block(
            with_pixel(before.clone(), 16, 16, [131, 134, 217, 255]),
            0,
            0,
            20,
            [20, 20, 20, 255],
        );
        let verdict = Verdict::judge(&before, &after, 0.55);

        assert!(verdict.blended);
        assert_eq!(verdict.corner_unchanged, 0.0);
        assert!(!verdict.see_through, "{verdict:?}");
        assert!(!verdict.all_good());
    }

    #[test]
    fn a_dark_background_falls_back_to_the_weaker_test() {
        // Nothing to divide by, so alpha cannot be recovered; the report says
        // "unmeasurable" instead of inventing a number.
        let before = shot([8, 8, 8, 255]);
        let after = with_pixel(before.clone(), 16, 16, [30, 40, 120, 255]);
        let verdict = Verdict::judge(&before, &after, 0.55);

        assert!(verdict.background_share.is_none());
        assert!(verdict.blended);
    }
}
