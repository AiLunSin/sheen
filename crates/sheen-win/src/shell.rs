//! Explorer's icon layer: the one place the overlay is reparented.
//!
//! Windows has no public "below the desktop icons" stacking band. What the
//! system does expose is the shell's own window structure: Explorer owns the
//! desktop icons through `SHELLDLL_DefView`, which lives under `Progman` or under
//! a `WorkerW`, with the wallpaper usually hosted by a `WorkerW` below it.
//! Parenting the overlay into that host, marking it `WS_CHILD` so the host
//! honours intermediate child z-order, and inserting it directly after
//! `SHELLDLL_DefView` puts it behind the icons and above the wallpaper.
//!
//! `SetWindowBand`/`CreateWindowInBand` are not a usable alternative: they are
//! missing from the import library, only exported at runtime, and
//! `SetWindowBand` returns `ERROR_ACCESS_DENIED` for a window that was not
//! created in a band (`CreateWindowInBand` fixes the band at creation, so it
//! cannot hot-switch). See the P4 implementation note in the spec.
//!
//! That reparent is a real placement, but it is not a supported contract:
//!
//! * it depends on the shell structure, which differs between Explorer versions
//!   and changes when "show desktop icons" is toggled;
//! * `explorer.exe` restarting destroys the host handle, so the layer has to be
//!   re-resolved and re-attached (see `Overlay::refresh_icon_layer`);
//! * a reparented window is a child window, not a top-level one, and the
//!   DirectComposition target must not be topmost or DWM ignores the child
//!   z-order, so the caller must rebuild the target and keep reporting the
//!   placement as approximate rather than exact.
//!
//! This module only *does* the reparent; the honesty lives in
//! `window::set_z_order` and the placement report it returns.

use windows::Win32::Foundation::{FALSE, HWND, LPARAM, POINT, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Gdi::MapWindowPoints;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, GA_PARENT, GW_CHILD, GW_HWNDNEXT, GWL_STYLE,
    GetAncestor, GetClassNameW, GetWindow, GetWindowLongW, GetWindowRect, HWND_BOTTOM,
    HWND_NOTOPMOST, IsWindow, SMTO_ABORTIFHUNG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SendMessageTimeoutW, SetParent, SetWindowLongW, SetWindowPos, WS_CHILD, WS_POPUP,
};
use windows::core::{PCWSTR, w};

/// The shell window that hosts the desktop icons.
const PROGMAN: PCWSTR = w!("Progman");
/// Progman's English title. `FindWindowW(class, null)` does not match it on
/// every Windows build, so the title is tried before enumerating windows.
const PROGRAM_MANAGER: PCWSTR = w!("Program Manager");
/// One of Explorer's wallpaper/icon host windows.
const WORKERW: PCWSTR = w!("WorkerW");
/// The icon view itself.
const DEFVIEW: PCWSTR = w!("SHELLDLL_DefView");
/// Undocumented Progman message that asks Explorer to spawn its `WorkerW`
/// window. Sent best-effort: if the shell ignores it, the visible host is still
/// found by enumeration.
const WM_SPAWN_WORKER: u32 = 0x052C;

/// The payload for [`match_top_level_class`].
struct ClassSearch {
    class: &'static str,
    found: HWND,
}

/// `EnumWindows` callback: record the first top-level window of a class.
unsafe extern "system" fn match_top_level_class(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
    // SAFETY: the caller passes a `*mut ClassSearch` for the duration of the
    // synchronous `EnumWindows` call.
    let search = unsafe { &mut *(lparam.0 as *mut ClassSearch) };
    let mut buffer = [0u16; 64];
    // SAFETY: hwnd comes from EnumWindows and buffer is a valid out-slice.
    let len = unsafe { GetClassNameW(hwnd, &mut buffer) };
    let len = usize::try_from(len).unwrap_or(0).min(buffer.len());
    if String::from_utf16_lossy(&buffer[..len]).eq_ignore_ascii_case(search.class) {
        search.found = hwnd;
        return FALSE;
    }
    TRUE
}

/// The first top-level window whose class matches. Used only when the two
/// documented lookups miss, because `FindWindow`'s null-title wildcard is not
/// reliable across Windows builds.
fn top_level_with_class(class: &'static str) -> Option<HWND> {
    let mut search = ClassSearch {
        class,
        found: HWND::default(),
    };
    // SAFETY: the callback is synchronous and only writes to `search`.
    unsafe {
        let _ = EnumWindows(
            Some(match_top_level_class),
            LPARAM((&raw mut search).cast::<core::ffi::c_void>() as isize),
        );
    }
    (!search.found.0.is_null()).then_some(search.found)
}

/// Whether `parent` has a direct `SHELLDLL_DefView` child.
fn hosts_icons(parent: HWND) -> bool {
    // SAFETY: parent is a live shell window.
    unsafe { FindWindowExW(Some(parent), None, DEFVIEW, PCWSTR::null()) }
        .is_ok_and(|view| !view.0.is_null())
}

/// Find Progman, the shell's desktop window.
fn progman() -> Option<HWND> {
    // SAFETY: both lookups take optional strings and return a handle.
    if let Ok(found) = unsafe { FindWindowW(PROGMAN, PCWSTR::null()) }
        && !found.0.is_null()
    {
        return Some(found);
    }
    if let Ok(found) = unsafe { FindWindowW(PROGMAN, PROGRAM_MANAGER) }
        && !found.0.is_null()
    {
        return Some(found);
    }
    top_level_with_class("Progman")
}

/// A live attachment to the icon host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IconLayer {
    /// The `WorkerW`/`Progman` handle the overlay is parented to.
    pub host: isize,
}

/// Convert an opaque handle back to `HWND`.
fn handle(value: isize) -> HWND {
    HWND(value as *mut core::ffi::c_void)
}

/// Whether a window handle still names a live window.
#[must_use]
pub fn is_live(value: isize) -> bool {
    if value == 0 {
        return false;
    }
    // SAFETY: IsWindow only queries the handle; a stale handle is a documented
    // "false", not an access to freed memory.
    unsafe { IsWindow(Some(handle(value))).as_bool() }
}

/// The window's screen rectangle, in physical pixels.
fn screen_rect(window: HWND) -> Result<RECT, String> {
    let mut rect = RECT::default();
    // SAFETY: window is a live handle owned by the caller's Overlay.
    unsafe { GetWindowRect(window, &mut rect) }
        .map_err(|error| format!("GetWindowRect: {error}"))?;
    Ok(rect)
}

/// Find the window that currently hosts the desktop icons.
///
/// `Progman` is asked to spawn its `WorkerW` first; some Explorer versions then
/// keep `SHELLDLL_DefView` under `Progman` directly, so both shapes are checked.
fn icons_host() -> Option<HWND> {
    let progman = progman();
    if let Some(progman) = progman {
        // Best-effort nudge; a hung shell must not block the overlay's start-up.
        // SAFETY: the message has no pointer payload and is bounded to 500 ms.
        unsafe {
            let _ = SendMessageTimeoutW(
                progman,
                WM_SPAWN_WORKER,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                500,
                None,
            );
        }
    }

    // The WorkerW that owns SHELLDLL_DefView is the icon host.
    let mut after: Option<HWND> = None;
    loop {
        // SAFETY: enumeration takes a previous sibling handle, not a pointer.
        // windows-rs reports "no more windows" as an error, so a failure ends
        // this loop instead of aborting the whole search.
        let Ok(worker) = (unsafe { FindWindowExW(None, after, WORKERW, PCWSTR::null()) }) else {
            break;
        };
        if worker.0.is_null() {
            break;
        }
        if hosts_icons(worker) {
            return Some(worker);
        }
        after = Some(worker);
    }

    // Some shells nest that WorkerW under Progman instead of at top level.
    if let Some(progman) = progman {
        let mut after: Option<HWND> = None;
        loop {
            // SAFETY: same sibling enumeration, scoped to Progman's children.
            let worker = unsafe { FindWindowExW(Some(progman), after, WORKERW, PCWSTR::null()) }
                .unwrap_or_default();
            if worker.0.is_null() {
                break;
            }
            if hosts_icons(worker) {
                return Some(worker);
            }
            after = Some(worker);
        }
        // Older/newer shells keep the icon view directly under Progman.
        if hosts_icons(progman) {
            return Some(progman);
        }
    }
    None
}

/// Parent `window` into the icon host, below the icon view.
///
/// The window keeps its screen position: after `SetParent`, coordinates are
/// relative to the host's client area, so the old screen rectangle is mapped.
///
/// # Errors
/// A plain reason when the shell structure is missing or the reparent fails;
/// the caller turns that into an honest downgrade, not a panic.
pub fn attach(window: HWND) -> Result<IconLayer, String> {
    let host = icons_host().ok_or_else(|| {
        "Explorer's SHELLDLL_DefView was not found (no desktop icons or an unknown shell)"
            .to_string()
    })?;
    let rect = screen_rect(window)?;

    // Leaving the topmost band needs `SetWindowPos(HWND_NOTOPMOST)`; clearing
    // the style bit alone keeps the window in the topmost band until a z-order
    // change, and a topmost window ignores child z-order insertion.
    unsafe {
        SetWindowPos(
            window,
            Some(HWND_NOTOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    }
    .map_err(|error| format!("SetWindowPos(not topmost): {error}"))?;

    // A `WS_POPUP` window that is merely `SetParent`ed only honours the extremes
    // of the host's child z-order (top or bottom). Marking it `WS_CHILD` makes
    // the host treat it as a real sibling, so it can sit *between* the icon view
    // and the wallpaper worker below it.
    let style = unsafe { GetWindowLongW(window, GWL_STYLE) };
    unsafe {
        SetWindowLongW(window, GWL_STYLE, style | WS_CHILD.0 as i32);
    }

    // SAFETY: both handles are live; SetParent returns the previous parent.
    if let Err(error) = unsafe { SetParent(window, Some(host)) } {
        unsafe {
            SetWindowLongW(window, GWL_STYLE, style);
        }
        return Err(format!("SetParent(icon host): {error}"));
    }

    // `GetParent` reports the *owner* for a `WS_POPUP` window, so it cannot
    // verify a reparent. `GetAncestor(GA_PARENT)` reads the parent `SetParent`
    // actually installed.
    if !is_parented_to(window, host) {
        let _ = unsafe { SetParent(window, None) };
        unsafe {
            SetWindowLongW(window, GWL_STYLE, style);
        }
        return Err("the icon host did not adopt the overlay window".to_string());
    }

    let mut points = [POINT {
        x: rect.left,
        y: rect.top,
    }];
    // SAFETY: one POINT in, one POINT out; no allocation.
    unsafe {
        MapWindowPoints(None, Some(host), &mut points);
    }
    // Place directly *below* the icon view. `HWND_BOTTOM` would put the overlay
    // under the wallpaper WorkerW that the icon view sits above, i.e. invisible.
    let view = unsafe { FindWindowExW(Some(host), None, DEFVIEW, PCWSTR::null()) }.ok();
    let insert_after = view.filter(|view| !view.0.is_null()).unwrap_or(HWND_BOTTOM);
    // SAFETY: host/window are live; inserting after the icon view puts the
    // overlay behind the icons and above whatever is below them.
    unsafe {
        SetWindowPos(
            window,
            Some(insert_after),
            points[0].x,
            points[0].y,
            (rect.right - rect.left).max(1),
            (rect.bottom - rect.top).max(1),
            SWP_NOACTIVATE,
        )
    }
    .map_err(|error| format!("SetWindowPos(icon layer): {error}"))?;

    let layer = IconLayer {
        host: host.0 as isize,
    };
    if !ordered_below_icons(window, layer) {
        let _ = detach(window);
        return Err(
            "the shell refused to place the overlay between the icons and the wallpaper"
                .to_string(),
        );
    }
    Ok(layer)
}

/// Whether `window`'s parent is exactly `host`.
fn is_parented_to(window: HWND, host: HWND) -> bool {
    // SAFETY: both handles are live and owned by the caller.
    (unsafe { GetAncestor(window, GA_PARENT) }) == host
}

/// Whether the overlay is still parented into the recorded icon host.
#[must_use]
pub fn still_attached(window: HWND, layer: IconLayer) -> bool {
    if !is_live(layer.host) {
        return false;
    }
    is_parented_to(window, handle(layer.host))
}

/// Whether the overlay is ordered *below* the icon view inside the host.
///
/// Child z-order is topmost first, so a window that appears later than
/// `SHELLDLL_DefView` in the sibling chain is behind the icons. This is the
/// machine-readable half of the placement: pixels cannot be compared because the
/// overlay is excluded from screen capture on purpose.
#[must_use]
pub fn ordered_below_icons(window: HWND, layer: IconLayer) -> bool {
    if !still_attached(window, layer) {
        return false;
    }
    let host = handle(layer.host);
    // SAFETY: host is live; the view is a direct child when it exists at all.
    let Ok(view) = (unsafe { FindWindowExW(Some(host), None, DEFVIEW, PCWSTR::null()) }) else {
        return false;
    };
    if view.0.is_null() {
        return false;
    }
    // SAFETY: GW_CHILD returns the topmost child; the chain ends in NULL.
    let mut cursor = unsafe { GetWindow(host, GW_CHILD) }.unwrap_or_default();
    let mut seen_view = false;
    while !cursor.0.is_null() {
        if cursor == view {
            seen_view = true;
        } else if cursor == window {
            return seen_view;
        }
        // SAFETY: cursor is a live sibling in the same parent chain.
        cursor = unsafe { GetWindow(cursor, GW_HWNDNEXT) }.unwrap_or_default();
    }
    false
}

/// Return the overlay to a top-level window, keeping its screen rectangle.
///
/// Used when switching away from `icon_below` and when a lost shell layer
/// cannot be re-attached.
pub fn detach(window: HWND) -> Result<(), String> {
    // SAFETY: the window is live; GetWindowRect reports screen coordinates even
    // while it is a child.
    let rect = screen_rect(window)?;
    // Restore the top-level styles before unparenting: a `WS_CHILD` window with
    // no parent is not a valid top-level overlay.
    let style = unsafe { GetWindowLongW(window, GWL_STYLE) };
    unsafe {
        SetWindowLongW(
            window,
            GWL_STYLE,
            (style & !(WS_CHILD.0 as i32)) | WS_POPUP.0 as i32,
        );
    }
    // SAFETY: SetParent(.., None) makes it top-level again.
    unsafe { SetParent(window, None) }.map_err(|error| format!("SetParent(None): {error}"))?;
    // Child coordinates became screen coordinates at the same values; move back
    // to the rectangle it had before detaching so it does not jump.
    // SAFETY: the window is live and its size is at least 1x1.
    unsafe {
        SetWindowPos(
            window,
            Some(HWND_BOTTOM),
            rect.left,
            rect.top,
            (rect.right - rect.left).max(1),
            (rect.bottom - rect.top).max(1),
            SWP_NOACTIVATE,
        )
    }
    .map_err(|error| format!("SetWindowPos(detach): {error}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_released_handle_is_not_live() {
        // The Explorer-restart detector hinges on this: a destroyed host must
        // read as gone instead of being trusted.
        assert!(!is_live(0));
        // A handle that was never a window.
        assert!(!is_live(0x1234_5678));
    }
}
