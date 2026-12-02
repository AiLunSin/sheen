//! Global pointer input for binding 5.
//!
//! A click-through overlay never receives mouse messages, so the pointer
//! position has to come from a global read. This
//! polls `GetCursorPos` and `GetAsyncKeyState` — cheap, low-frequency, and enough
//! for the first version. A `WH_MOUSE_LL` hook would be more precise but needs
//! care around the panic chord; that is a later swap behind the same trait.
//!
//! It implements the platform-agnostic [`InputSource`]; turning its events into
//! the 16-byte block the shader reads is [`sheen_core::InputSnapshot`]'s job, so
//! nothing downstream of this file changes if the backend does.

use sheen_core::platform::{Cursor, InputEvent, InputSource};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

/// A global pointer reader. Holds just enough state to emit press/release edges.
pub struct WinInput {
    last_pos: Option<(i32, i32)>,
    last_button: bool,
}

impl Default for WinInput {
    fn default() -> Self {
        Self::new()
    }
}

impl WinInput {
    /// A reader with no prior state: the next position looks like a move and a
    /// button that is already down looks like a fresh press.
    #[must_use]
    pub fn new() -> Self {
        Self {
            last_pos: None,
            last_button: false,
        }
    }

    /// The live left-button state, independent of any event. Asked once per frame
    /// so a hold with no new event still reads as held.
    #[must_use]
    pub fn is_pressed(&self) -> bool {
        button_down()
    }
}

impl InputSource for WinInput {
    fn cursor(&self) -> Option<Cursor> {
        let mut point = POINT::default();
        // SAFETY: GetCursorPos writes exactly one POINT and owns no handle.
        match unsafe { GetCursorPos(&mut point) } {
            Ok(()) => Some(Cursor {
                x: point.x as f32,
                y: point.y as f32,
            }),
            Err(_) => None,
        }
    }

    fn poll(&mut self) -> Option<InputEvent> {
        let cursor = self.cursor()?;
        let button = button_down();
        let pos = (cursor.x as i32, cursor.y as i32);
        let event = classify(self.last_button, button, self.last_pos, pos, cursor);
        self.last_button = button;
        self.last_pos = Some(pos);
        event
    }
}

/// Decide the event (if any) implied by a state transition. Pure, so the edge
/// logic is tested without a real pointer.
fn classify(
    last_button: bool,
    button: bool,
    last_pos: Option<(i32, i32)>,
    pos: (i32, i32),
    cursor: Cursor,
) -> Option<InputEvent> {
    if button && !last_button {
        Some(InputEvent::Pressed(cursor))
    } else if !button && last_button {
        Some(InputEvent::Released(cursor))
    } else if last_pos != Some(pos) {
        Some(InputEvent::Moved(cursor))
    } else {
        None
    }
}

/// Whether the left mouse button is currently down.
fn button_down() -> bool {
    // SAFETY: GetAsyncKeyState takes a virtual-key code and reads no memory we
    // own. The high bit is set while the key is down.
    let state = unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON.0)) };
    (state as u16 & 0x8000) != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32, y: f32) -> Cursor {
        Cursor { x, y }
    }

    #[test]
    fn a_new_press_is_reported_once_as_pressed() {
        let cursor = at(10.0, 20.0);
        assert!(matches!(
            classify(false, true, Some((10, 20)), (10, 20), cursor),
            Some(InputEvent::Pressed(_))
        ));
        // Button held, no position change: nothing new.
        assert!(classify(true, true, Some((10, 20)), (10, 20), cursor).is_none());
    }

    #[test]
    fn a_release_is_reported_as_released() {
        assert!(matches!(
            classify(true, false, Some((10, 20)), (10, 20), at(10.0, 20.0)),
            Some(InputEvent::Released(_))
        ));
    }

    #[test]
    fn movement_while_held_is_a_move_and_stillness_is_none() {
        assert!(matches!(
            classify(true, true, Some((10, 20)), (11, 21), at(11.0, 21.0)),
            Some(InputEvent::Moved(_))
        ));
        assert!(classify(false, false, Some((10, 20)), (10, 20), at(10.0, 20.0)).is_none());
    }
}
