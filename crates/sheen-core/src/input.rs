//! Cursor and click state, as a shader sees it.
//!
//! This is a **second** uniform block, not a field on [`crate::Params`].
//! Appending `cursor` to the Params header would shift the offset of every
//! declared parameter and silently break every pack that already exists — the
//! one thing a format must never do. A separate block means an effect opts in
//! by declaring `@binding(5)`, and a pack that does not care pays nothing.
//!
//! ```wgsl
//! struct Input {
//!     cursor: vec2<f32>,   // offset 0,  normalized, origin top-left
//!     press:  vec2<f32>,   // offset 8,  x = held (0/1), y = seconds since press
//! };
//! @group(0) @binding(5) var<uniform> input: Input;
//! ```
//!
//! Both members are fully occupied on purpose. The draft for this block
//! reserved a `vec4` for pointer state with two dead components; a uniform with
//! members nobody reads is a place where a wrong offset hides. Sixteen bytes,
//! four numbers, every one of them defined:
//!
//! * `cursor` — normalised position inside the frame, `(0,0)` top-left.
//!   `(-1,-1)` when the host has no pointer (headless run without `--cursor`).
//! * `press.x` — 1.0 while the button is held, 0.0 otherwise.
//! * `press.y` — seconds since the press began, negative when there has never
//!   been one. It keeps growing after release, which is what makes a ripple
//!   expand outward instead of freezing where the finger lifted.
//!
//! ```no_run
//! use sheen_core::input::InputState;
//!
//! let mut input = InputState::idle();
//! input.cursor = Some((0.5, 0.3));
//! let bytes = input.pack(1.0);
//! assert_eq!(bytes.len(), sheen_core::input::INPUT_SIZE as usize);
//! ```

// Layout arithmetic on small integers: a frame is at most 7680 wide and this
// struct has four members, so these casts are exact.
#![allow(clippy::cast_precision_loss)]

use crate::platform::{Cursor, InputEvent};

/// Size of the `Input` uniform block in bytes. Two `vec2<f32>`, 8-byte aligned,
/// and no padding is needed because the struct is already 16-byte sized.
pub const INPUT_SIZE: u32 = 16;

/// The `Input` struct an effect pastes into its shader.
///
/// Printed by `sheen plan`; kept next to the packing code so the two cannot
/// drift.
pub const WGSL_STRUCT: &str = "\
struct Input {
    cursor: vec2<f32>,   // normalised, top-left origin; (-1,-1) = no pointer
    press:  vec2<f32>,   // x = held (0/1), y = seconds since press (-1 = never)
};";

/// Host-side cursor and click state for one preview run.
#[derive(Debug, Clone, Copy)]
pub struct InputState {
    /// Normalised position, or `None` when no pointer is known.
    pub cursor: Option<(f32, f32)>,
    /// Effect time, in seconds, at which the button went down.
    pub pressed_at: Option<f32>,
    /// How long the button stays down. `0.0` means "one frame", which is what
    /// a headless `--click` models.
    pub hold: f32,
}

impl Default for InputState {
    fn default() -> Self {
        Self::idle()
    }
}

impl InputState {
    /// No pointer, no click. Every effect that reads the input block sees
    /// `cursor = (-1,-1)` and `press = (0,-1)`, i.e. "nothing is touching me".
    pub const fn idle() -> Self {
        Self {
            cursor: None,
            pressed_at: None,
            hold: 0.0,
        }
    }

    /// A pointer at `(x, y)`, not pressed.
    pub const fn hovering(x: f32, y: f32) -> Self {
        Self {
            cursor: Some((x, y)),
            pressed_at: None,
            hold: 0.0,
        }
    }

    /// Whether anything at all will reach the shader.
    pub const fn is_idle(&self) -> bool {
        self.cursor.is_none() && self.pressed_at.is_none()
    }

    /// The 16 bytes the GPU reads, for the frame at `time`.
    pub fn pack(&self, time: f32) -> [u8; INPUT_SIZE as usize] {
        let (cx, cy) = self.cursor.unwrap_or((-1.0, -1.0));

        let (down, since) = match self.pressed_at {
            Some(start) => {
                let elapsed = time - start;
                let held = elapsed >= 0.0 && elapsed < self.hold.max(f32::EPSILON);
                (if held { 1.0 } else { 0.0 }, elapsed.max(0.0))
            }
            None => (0.0, -1.0),
        };

        let mut bytes = [0u8; INPUT_SIZE as usize];
        for (index, value) in [cx, cy, down, since].into_iter().enumerate() {
            let offset = index * 4;
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }
}

/// A live pointer folded across frames into the state binding 5 sees.
///
/// Unlike a per-frame [`InputState`], this remembers `pressed_at`, so `press.y`
/// keeps growing after the button comes up, and a held button still reads as
/// held on frames where no new `Pressed` event arrived. Coordinates arrive as
/// global pixels; [`Self::apply`] normalises them into the overlay's frame and
/// maps anything outside it to the `(-1,-1)` sentinel rather than clamping a
/// stray pointer onto the edge.
#[derive(Debug, Clone, Copy)]
pub struct InputSnapshot {
    cursor: Option<(f32, f32)>,
    pressed_at: Option<f32>,
    held: bool,
}

impl Default for InputSnapshot {
    fn default() -> Self {
        Self::new()
    }
}

impl InputSnapshot {
    /// Nothing observed yet: no pointer, no press.
    pub const fn new() -> Self {
        Self {
            cursor: None,
            pressed_at: None,
            held: false,
        }
    }

    /// Fold this frame's events and the live button state in.
    ///
    /// `frame_origin_px` is the overlay's top-left in screen pixels and
    /// `frame_size` its size; a cursor outside that box becomes "no pointer".
    /// `press_down` is the authoritative current button state, so a hold that
    /// produced no `Pressed` event this frame still reads as held.
    pub fn apply(
        &mut self,
        events: &[InputEvent],
        frame_origin_px: (i32, i32),
        frame_size: (u32, u32),
        now: f32,
        press_down: bool,
    ) {
        self.held = press_down;
        for event in events {
            match event {
                InputEvent::Moved(cursor) => {
                    self.cursor = normalise(*cursor, frame_origin_px, frame_size);
                }
                InputEvent::Pressed(cursor) => {
                    self.cursor = normalise(*cursor, frame_origin_px, frame_size);
                    self.pressed_at = Some(now);
                    self.held = true;
                }
                InputEvent::Released(cursor) => {
                    self.cursor = normalise(*cursor, frame_origin_px, frame_size);
                    self.held = false;
                }
                InputEvent::Panic => {}
            }
        }
    }

    /// Fold a one-shot batch of events, for callers that do not keep a snapshot
    /// between frames (tests, or a replay).
    pub fn from_events(
        events: &[InputEvent],
        frame_origin_px: (i32, i32),
        frame_size: (u32, u32),
        now: f32,
    ) -> Self {
        let mut snapshot = Self::new();
        snapshot.apply(events, frame_origin_px, frame_size, now, false);
        snapshot
    }

    /// The [`InputState`] to hand the renderer for the frame at `now`.
    ///
    /// While held, `hold` is set beyond the elapsed press age so `press.x` reads
    /// 1.0; once released `hold` is 0.0, so `press.x` is 0.0 but `press.y` keeps
    /// counting up from `pressed_at` — the behaviour a ripple needs.
    pub fn to_state(&self, now: f32) -> InputState {
        let hold = match self.pressed_at {
            Some(start) if self.held => (now - start).max(0.0) + 1.0,
            _ => 0.0,
        };
        InputState {
            cursor: self.cursor,
            pressed_at: self.pressed_at,
            hold,
        }
    }

    /// The normalised cursor, if the pointer was inside the frame.
    pub const fn cursor(&self) -> Option<(f32, f32)> {
        self.cursor
    }
}

/// Map a screen-pixel cursor into `0..1` inside the frame, or `None` if outside.
fn normalise(cursor: Cursor, origin: (i32, i32), size: (u32, u32)) -> Option<(f32, f32)> {
    if size.0 == 0 || size.1 == 0 {
        return None;
    }
    let x = (cursor.x - origin.0 as f32) / size.0 as f32;
    let y = (cursor.y - origin.1 as f32) / size.1 as f32;
    if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) {
        Some((x, y))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(bytes: &[u8], index: usize) -> f32 {
        let offset = index * 4;
        f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
    }

    #[test]
    fn the_layout_is_two_vec2s() {
        // cursor at 0, press at 8 — both 8-byte aligned, struct 16 bytes.
        assert_eq!(INPUT_SIZE, 16);
        let packed = InputState::hovering(0.25, 0.75).pack(0.0);
        assert_eq!(read(&packed, 0), 0.25);
        assert_eq!(read(&packed, 1), 0.75);
        assert_eq!(read(&packed, 2), 0.0);
    }

    #[test]
    fn idle_says_there_is_no_pointer() {
        // A shader tests `input.cursor.x < 0.0` for "nobody is touching me",
        // so the sentinel has to be outside the unit square, not merely unused.
        let packed = InputState::idle().pack(3.0);
        assert_eq!(read(&packed, 0), -1.0);
        assert_eq!(read(&packed, 1), -1.0);
        // Negative `since` means "never pressed", distinct from "just pressed".
        assert_eq!(read(&packed, 2), 0.0);
        assert_eq!(read(&packed, 3), -1.0);
        assert!(InputState::idle().is_idle());
    }

    #[test]
    fn a_click_is_down_for_one_frame_and_then_counts_up() {
        let input = InputState {
            cursor: Some((0.5, 0.5)),
            pressed_at: Some(1.0),
            hold: 1.0 / 60.0,
        };

        // The frame it happens on.
        let at_press = input.pack(1.0);
        assert_eq!(read(&at_press, 2), 1.0);
        assert_eq!(read(&at_press, 3), 0.0);

        // A second later: released, and the shader can use the elapsed time to
        // grow a ring.
        let later = input.pack(2.0);
        assert_eq!(read(&later, 2), 0.0);
        assert!((read(&later, 3) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn a_frame_before_the_press_is_not_negative_time() {
        // Clamped, not wrapped: a shader multiplying by a negative age draws
        // rings that collapse inward before the click even happens.
        let input = InputState {
            cursor: Some((0.5, 0.5)),
            pressed_at: Some(2.0),
            hold: 0.016,
        };
        let packed = input.pack(0.5);
        assert_eq!(read(&packed, 2), 0.0);
        assert_eq!(read(&packed, 3), 0.0);
    }

    #[test]
    fn input_snapshot_maps_out_of_bounds_to_sentinel() {
        // A pointer outside the overlay is "no pointer", not a clamped edge.
        let origin = (0, 0);
        let size = (100, 50);
        let inside = InputSnapshot::from_events(
            &[InputEvent::Moved(Cursor { x: 50.0, y: 25.0 })],
            origin,
            size,
            0.0,
        );
        assert_eq!(inside.cursor(), Some((0.5, 0.5)));

        let outside = InputSnapshot::from_events(
            &[InputEvent::Moved(Cursor { x: -5.0, y: 200.0 })],
            origin,
            size,
            0.0,
        );
        assert_eq!(outside.cursor(), None);
        assert_eq!(outside.to_state(0.0).cursor, None);
    }

    #[test]
    fn pressed_age_keeps_growing_after_release() {
        let origin = (0, 0);
        let size = (100, 100);
        let at = Cursor { x: 50.0, y: 50.0 };
        let mut snapshot = InputSnapshot::new();
        snapshot.apply(&[InputEvent::Pressed(at)], origin, size, 1.0, true);

        // The frame it happens on: held, age zero.
        let pressed = snapshot.to_state(1.0).pack(1.0);
        assert_eq!(read(&pressed, 2), 1.0);
        assert_eq!(read(&pressed, 3), 0.0);

        // Released a moment later; the age still climbs for a ripple.
        snapshot.apply(&[InputEvent::Released(at)], origin, size, 1.5, false);
        let just_after = snapshot.to_state(1.5).pack(1.5);
        assert_eq!(read(&just_after, 2), 0.0);
        let later = snapshot.to_state(3.0).pack(3.0);
        assert_eq!(read(&later, 2), 0.0);
        assert!((read(&later, 3) - 2.0).abs() < 1e-5);
    }
}
