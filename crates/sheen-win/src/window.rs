//! The one window this project puts on screen.
//!
//! The shape is deliberate and each style bit is load-bearing:
//!
//! ```text
//! WS_EX_NOREDIRECTIONBITMAP  no redirection surface: there is nothing to paint
//!                            into, so the window is only what DirectComposition
//!                            composites. Without it the window is an opaque box.
//! WS_EX_TRANSPARENT          mouse input falls through to the window below.
//! WS_EX_TOOLWINDOW           no taskbar entry, no Alt-Tab entry.
//! WS_EX_NOACTIVATE           clicking it never steals focus from your editor.
//! WS_EX_TOPMOST              above normal windows.
//! ```
//!
//! Layers, top to bottom: this window's DirectComposition tree holds one visual,
//! the visual holds a swapchain that wgpu's own D3D12 queue presents into. wgpu
//! does the `SetContent`, but **not** the `Commit` — that is ours, and forgetting
//! it is the classic "everything succeeded and nothing is on screen".

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, Once};

use crate::shell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, RegisterHotKey, VK_ESCAPE, VK_F8,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GW_HWNDPREV, GWL_EXSTYLE,
    GetForegroundWindow, GetShellWindow, GetWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, HTCLIENT, HTTRANSPARENT,
    HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, IsWindowVisible, LWA_ALPHA, MSG,
    PM_REMOVE, PeekMessageW, PostQuitMessage, RegisterClassW, SPI_GETWORKAREA, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageW, SetLayeredWindowAttributes,
    SetWindowDisplayAffinity, SetWindowLongW, SetWindowPos, ShowWindow, SystemParametersInfoW,
    TranslateMessage, WDA_EXCLUDEFROMCAPTURE, WM_DESTROY, WM_DPICHANGED, WM_HOTKEY, WM_NCHITTEST,
    WM_QUIT, WM_SIZE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use sheen_core::{Placement, PlacementReport, RegionConfig, ZOrder};
use windows::core::{Interface, PCWSTR, w};

use crate::OverlayError;

/// Window class name. Registered once per process.
const CLASS_NAME: PCWSTR = w!("SheenOverlay");

/// The visual, its composition device, and the window it belongs to.
///
/// Kept together because the lifetimes are not independent: the visual must
/// outlive the wgpu surface built from it, the device must outlive the visual,
/// and the window must outlive all three. Declaring one struct and dropping it
/// last is the only arrangement that is easy to get right.
/// How the overlay treats the mouse.
///
/// The single source of truth is [`sheen_core::platform::Interaction`]; this
/// re-export keeps existing `sheen_win::window::Interaction` paths working.
/// `PassThrough` and `Soft` both let clicks fall through (the
/// `WS_EX_TRANSPARENT` bit stays set); `Hard` clears it. The panic escape
/// (Escape) always returns to pass-through and hides.
pub use sheen_core::platform::Interaction;

pub struct Overlay {
    /// The window handle, for probes and geometry.
    pub hwnd: HWND,
    /// The visual wgpu is given; see [`Self::visual_ptr`].
    pub visual: IDCompositionVisual,
    device: IDCompositionDevice,
    _d3d11: ID3D11Device,
    /// Whether `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` succeeded, so
    /// the window is invisible to screen capture (screenshot self-checks can't
    /// see it — that is by design, not a failure to draw).
    capture_excluded: bool,
    /// The Explorer icon host this window is parented into, when `icon_below`
    /// was applied. Per-overlay (not global) because the multi-window path owns
    /// several windows at once.
    icon_layer: Mutex<Option<shell::IconLayer>>,
    /// How many times the icon layer was re-resolved after Explorer restarted.
    icon_reattaches: AtomicU32,
    /// The last icon-layer downgrade, if re-attaching failed.
    icon_degraded: Mutex<Option<String>>,
    /// The current DirectComposition target. Recreated when the topmost flag has
    /// to change (the flag is fixed at creation and pins the window's z-order).
    target: Mutex<IDCompositionTarget>,
    /// Whether [`Self::target`] was created topmost.
    target_topmost: AtomicBool,
}

/// What happened to the icon-layer attachment on this frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IconLayerEvent {
    /// No icon-layer attachment was requested.
    Inactive,
    /// Attached and the host is still alive.
    Stable,
    /// The host vanished (Explorer restart) and the window was re-attached.
    Reattached,
    /// The host vanished and could not be re-attached; the window fell back.
    Degraded(String),
}

/// The report a requested z-order can honestly produce today. `above` is exact;
/// `below`/`icon_above` are approximations that depend on Explorer. `icon_below`
/// is applied by reparenting into the icon host (see [`crate::shell`]); this
/// fallback is what is reported when that reparent is not attempted or fails.
fn report_for(requested: ZOrder) -> PlacementReport {
    match requested {
        ZOrder::AboveWindows => PlacementReport::exact(ZOrder::AboveWindows),
        ZOrder::BelowWindows => PlacementReport::approximate(
            ZOrder::BelowWindows,
            ZOrder::BelowWindows,
            "a layered overlay just above Progman is grouped into the DWM desktop band and not composited; a true below_windows band needs the undocumented SetWindowBand",
        ),
        ZOrder::IconAbove => PlacementReport::approximate(
            ZOrder::IconAbove,
            ZOrder::AboveWindows,
            "icons sit at the top of the normal band; treated as above ordinary windows",
        ),
        ZOrder::IconBelow => PlacementReport {
            requested,
            effective: None,
            exact: false,
            degrade_reason: Some(
                "icon_below was not attached to Explorer's icon host; no effective layer".into(),
            ),
        },
    }
}

/// The extended style for a z-order. Only `WS_EX_TOPMOST` changes: every other
/// bit is set for a separate reason and must survive a layer switch.
const fn z_order_ex_style(current: u32, requested: ZOrder) -> u32 {
    if matches!(requested, ZOrder::AboveWindows) {
        current | WS_EX_TOPMOST.0
    } else {
        current & !WS_EX_TOPMOST.0
    }
}

/// Decide what to report when the shell host's liveness is checked.
///
/// Pure on purpose: the Explorer-restart path is machine-testable without
/// restarting Explorer. The caller performs the attach and passes the result.
fn recovery_event(host_alive: bool, reattached: Option<shell::IconLayer>) -> IconLayerEvent {
    if host_alive {
        IconLayerEvent::Stable
    } else if reattached.is_some() {
        IconLayerEvent::Reattached
    } else {
        IconLayerEvent::Degraded(
            "Explorer's icon layer went away (explorer.exe restart or a shell reload) and could not be re-attached; the overlay fell back to the bottom of the normal window band"
                .into(),
        )
    }
}

impl Overlay {
    /// Create the window and an empty composition tree, centred on the work
    /// area. Not shown yet — `ShowWindow` is a separate step so a caller can
    /// capture the screen underneath first.
    pub fn create(width: i32, height: i32) -> Result<Self, OverlayError> {
        let (x, y) = centred(width, height)?;
        Self::create_at(x, y, width, height)
    }

    /// Create the window at an explicit screen position, in physical pixels.
    pub fn create_at(x: i32, y: i32, width: i32, height: i32) -> Result<Self, OverlayError> {
        // Before anything else: a DPI-unaware process gets a *scaled* window,
        // so a 480x320 window covers 960x640 physical pixels at 200%, the
        // swapchain is stretched, and every coordinate the effect computes is
        // wrong by the scale factor. An overlay has to be per-monitor aware.
        // Failure here only means someone already set it.
        ensure_dpi_awareness();

        let instance = unsafe { GetModuleHandleW(None) }
            .map_err(|e| OverlayError::new("get_module_handle", e))?;

        let class = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        // A zero atom means registration failed — except when this process
        // already registered the class. The multi-window overlay creates several
        // windows with this one class, so "already exists" is success.
        let atom = unsafe { RegisterClassW(&class) };
        if atom == 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(1410) {
                return Err(OverlayError::new("register_class", error));
            }
        }

        let ex_style = WS_EX_NOREDIRECTIONBITMAP
            | WS_EX_TRANSPARENT
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE
            | WS_EX_TOPMOST
            | WS_EX_LAYERED;

        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                CLASS_NAME,
                CLASS_NAME,
                WS_POPUP,
                x,
                y,
                width,
                height,
                None,
                None,
                Some(instance.into()),
                None,
            )
        }
        .map_err(|e| OverlayError::new("create_window", e))?;

        // Layered + transparent makes clicks fall through to windows below across
        // process boundaries. `WS_EX_TRANSPARENT` alone does not do that for a
        // DComp / NOREDIRECTIONBITMAP window. The alpha must stay 255: a zero
        // window alpha hides the DComp visual too (verified on hardware), so the
        // effect vanishes while clicks pass through.
        unsafe {
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)
                .map_err(|e| OverlayError::new("set_layered", e))?;
        }

        // Exclude this overlay from screen capture so the GDI/DXGI grab that feeds
        // binding 0 photographs the desktop *behind* it, not the effect itself
        // (otherwise it self-captures and saturates to white). Best-effort:
        // WDA_EXCLUDEFROMCAPTURE needs Win10 2004+; an older OS just keeps the seam.
        let capture_excluded =
            unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok() };

        // DirectComposition only needs a DXGI device to hang off; the pixels
        // themselves come from wgpu's own D3D12 device. D3D11 is the shortest
        // path to an `IDXGIDevice` and costs one object.
        let d3d11 = create_d3d11();
        let dxgi: IDXGIDevice = d3d11
            .cast()
            .map_err(|e| OverlayError::new("cast_idxgidevice", e))?;

        let device: IDCompositionDevice = unsafe { DCompositionCreateDevice(&dxgi) }
            .map_err(|e| OverlayError::new("dcomp_create_device", e))?;
        let target = unsafe { device.CreateTargetForHwnd(hwnd, true) }
            .map_err(|e| OverlayError::new("dcomp_create_target", e))?;
        let visual = unsafe { device.CreateVisual() }
            .map_err(|e| OverlayError::new("dcomp_create_visual", e))?;
        unsafe { target.SetRoot(&visual) }.map_err(|e| OverlayError::new("dcomp_set_root", e))?;

        let overlay = Self {
            hwnd,
            visual,
            device,
            _d3d11: d3d11,
            capture_excluded,
            icon_layer: Mutex::new(None),
            icon_reattaches: AtomicU32::new(0),
            icon_degraded: Mutex::new(None),
            target: Mutex::new(target),
            target_topmost: AtomicBool::new(true),
        };
        // Publish the (still empty) tree before a swapchain is attached, so a
        // failure here is reported as a composition failure rather than as a
        // surface failure.
        overlay.commit()?;
        Ok(overlay)
    }

    /// Whether the window is excluded from screen capture
    /// (`WDA_EXCLUDEFROMCAPTURE`). When true, screenshot-based self-checks cannot
    /// see the overlay by design.
    #[must_use]
    pub fn is_capture_excluded(&self) -> bool {
        self.capture_excluded
    }

    /// The pointer wgpu wants for [`wgpu::SurfaceTargetUnsafe::CompositionVisual`].
    ///
    /// Borrowed, not cloned: wgpu keeps its own reference for the life of the
    /// surface, and this struct keeps ours.
    pub fn visual_ptr(&self) -> *mut c_void {
        self.visual.as_raw()
    }

    /// Build the wgpu surface on this window's visual.
    ///
    /// This is the whole bridge, and it is one call: `CompositionVisual` makes
    /// the hal create a composition swapchain from wgpu's own queue and
    /// `SetContent` it. It does **not** commit — see [`Self::commit`].
    ///
    /// # Safety
    /// The visual must outlive the surface. It does: this struct owns it, and
    /// the surface is dropped before this struct everywhere it is used.
    pub fn create_surface(
        &self,
        instance: &wgpu::Instance,
    ) -> Result<wgpu::Surface<'static>, OverlayError> {
        unsafe {
            instance
                .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CompositionVisual(
                    self.visual_ptr(),
                ))
                .map_err(|e| OverlayError::new("create_surface", e))
        }
    }

    /// Make Escape quit, globally.
    ///
    /// A click-through window never gets keyboard focus, and it is a full-screen
    /// transparent layer — so without a global escape hatch it cannot be closed.
    /// That is not a nice-to-have: a stuck overlay covers the desktop.
    pub fn register_exit_hotkey(&self) -> Result<(), OverlayError> {
        self.register_hotkeys(true)
    }

    /// Register only Escape.
    ///
    /// The multi-window overlay has several windows and one shared click-through
    /// state; a per-window F8 would toggle exactly one region, so that mode
    /// registers the panic exit only and leaves F8 to the single-window overlay.
    pub fn register_escape_hotkey(&self) -> Result<(), OverlayError> {
        self.register_hotkeys(false)
    }

    fn register_hotkeys(&self, click_toggle: bool) -> Result<(), OverlayError> {
        let register = |id: i32, vk: u32| unsafe {
            RegisterHotKey(Some(self.hwnd), id, HOT_KEY_MODIFIERS(0), vk)
                .map_err(|e| OverlayError::new("register_hotkey", e))
        };
        // Esc: the panic exit, works from anywhere.
        register(HOTKEY_EXIT, u32::from(VK_ESCAPE.0))?;
        // F8: toggle click-through (Soft) <-> consume clicks (Hard) at runtime.
        if click_toggle {
            register(HOTKEY_TOGGLE, u32::from(VK_F8.0))?;
        }
        Ok(())
    }

    /// Publish pending composition changes.
    ///
    /// Called once after creating the tree and again after the swapchain is
    /// attached. wgpu sets the visual's content but never commits it — a
    /// missing commit looks exactly like a working window with no pixels.
    pub fn commit(&self) -> Result<(), OverlayError> {
        unsafe { self.device.Commit() }.map_err(|e| OverlayError::new("dcomp_commit", e))
    }

    /// Show without activating, so the window never takes focus.
    pub fn show(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
    }

    /// Hide it again. The probe needs this: a baseline captured while the
    /// window is gone, and a second capture moments later with it back, is the
    /// only pair that can be compared on a desktop that is itself moving.
    pub fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    /// The window rectangle in screen coordinates.
    pub fn rect(&self) -> Result<RECT, OverlayError> {
        let mut rect = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut rect) }
            .map_err(|e| OverlayError::new("get_window_rect", e))?;
        Ok(rect)
    }

    /// The window's DPI. 96 is 100%; 144 is 150%.
    pub fn dpi(&self) -> u32 {
        unsafe { GetDpiForWindow(self.hwnd) }
    }

    /// Whether Windows considers the window visible.
    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd).as_bool() }
    }

    /// The extended style actually in effect, so the probe reports bits rather
    /// than intentions.
    pub fn ex_style(&self) -> u32 {
        unsafe { GetWindowLongW(self.hwnd, GWL_EXSTYLE) as u32 }
    }

    /// Ask the window what it would do with a click at its centre.
    ///
    /// This is the click-through assertion. `WM_NCHITTEST` is the message the
    /// system sends to decide who owns a mouse event, and `HTTRANSPARENT` is
    /// the answer that hands it to the window underneath. Asking beats
    /// inferring: `WindowFromPoint` has its own rules and would tell us about
    /// z-order, not about hit-testing.
    pub fn hit_test(&self) -> i32 {
        let rect = self.rect().unwrap_or_default();
        let (x, y) = ((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2);
        let lparam = LPARAM(((y as i64) << 16 | (x as i64 & 0xffff)) as isize);
        let result = unsafe { SendMessageW(self.hwnd, WM_NCHITTEST, None, Some(lparam)) };
        result.0 as i32
    }

    /// Whether the click-through bit is set in the live window style.
    pub fn click_through_style(&self) -> bool {
        self.ex_style() & WS_EX_TRANSPARENT.0 != 0
    }

    /// Switch how the window treats the mouse by setting or clearing
    /// `WS_EX_TRANSPARENT`.
    pub fn set_interaction(&self, mode: Interaction) {
        let current = self.ex_style();
        let updated = if mode.click_through() {
            current | WS_EX_TRANSPARENT.0
        } else {
            current & !WS_EX_TRANSPARENT.0
        };
        // SAFETY: hwnd is a live window owned by this Overlay.
        unsafe {
            SetWindowLongW(self.hwnd, GWL_EXSTYLE, updated as i32);
        }
    }

    /// Apply a requested placement.
    ///
    /// Only `WS_EX_TOPMOST` is touched among the style bits; the other four
    /// (`TRANSPARENT`/`NOACTIVATE`/`NOREDIRECTIONBITMAP`/`TOOLWINDOW`) are never
    /// removed. `above_windows` is exact; `below_windows` and
    /// `icon_above` are approximations reported via [`report_for`].
    ///
    /// # Errors
    /// [`OverlayError`] if the placement is malformed or the window call fails.
    /// Recreate the DirectComposition target with a different topmost flag.
    ///
    /// `CreateTargetForHwnd`'s `topmost` argument is fixed for the target's
    /// lifetime and pins the window's composition z-order: a target created
    /// topmost keeps the window above every normal window no matter what
    /// `SetWindowPos`/`WS_EX_TOPMOST` say. Crossing the topmost boundary (which
    /// `below_windows` and `icon_below` do) therefore has to rebuild the target.
    /// The visual and the wgpu surface are bound to the HWND, not the target, so
    /// they move across unchanged.
    fn set_target_topmost(&self, topmost: bool) -> Result<(), OverlayError> {
        if self.target_topmost.load(Ordering::Relaxed) == topmost {
            return Ok(());
        }
        let target = unsafe { self.device.CreateTargetForHwnd(self.hwnd, topmost) }
            .map_err(|e| OverlayError::new("dcomp_create_target", e))?;
        {
            let old = self
                .target
                .lock()
                .map_err(|_| OverlayError::new("dcomp_target", "target lock poisoned"))?;
            // A visual can only be the root of one target.
            let _ = unsafe { old.SetRoot(None) };
        }
        unsafe { target.SetRoot(&self.visual) }
            .map_err(|e| OverlayError::new("dcomp_set_root", e))?;
        self.commit()?;
        let mut guard = self
            .target
            .lock()
            .map_err(|_| OverlayError::new("dcomp_target", "target lock poisoned"))?;
        *guard = target;
        self.target_topmost.store(topmost, Ordering::Relaxed);
        Ok(())
    }

    pub fn set_z_order(&self, placement: &Placement) -> Result<PlacementReport, OverlayError> {
        placement
            .validate()
            .map_err(|message| OverlayError::new("placement", message))?;

        // The composition target's topmost flag pins the z-order in DWM, so it
        // has to be rebuilt before the Win32 band is changed. `icon_above` keeps
        // the topmost target: with no separate public band it still reports as
        // the documented `above_windows` downgrade.
        let keep_topmost = !matches!(
            placement.requested,
            ZOrder::BelowWindows | ZOrder::IconBelow
        );
        self.set_target_topmost(keep_topmost)?;

        let current = self.ex_style();
        let updated = z_order_ex_style(current, placement.requested);
        if updated != current {
            // SAFETY: hwnd is a live window owned by this Overlay.
            unsafe {
                SetWindowLongW(self.hwnd, GWL_EXSTYLE, updated as i32);
            }
        }

        // `icon_below` is applied by reparenting into Explorer's icon host. It
        // is the only branch that does not use `SetWindowPos` on a top-level
        // window, so handle it before the band arithmetic.
        if matches!(placement.requested, ZOrder::IconBelow) {
            return Ok(self.apply_icon_layer());
        }

        // Any other band is a top-level band: make sure a previous icon-layer
        // reparent is undone first, or `SetWindowPos` would address the host's
        // client coordinates instead of the screen's.
        self.forget_icon_layer();

        let insert_after = match placement.requested {
            ZOrder::AboveWindows => Some(HWND_TOPMOST),
            // Below normal windows but above the wallpaper: sit just above the
            // shell (Progman), not at HWND_BOTTOM (which sinks under it).
            //
            // `hWndInsertAfter` names the window that *precedes* ours, so passing
            // Progman puts us immediately below the desktop. Pass whatever is
            // currently above Progman instead; if nothing is, HWND_TOP of the
            // non-topmost band is the same place.
            ZOrder::BelowWindows => {
                // SAFETY: both calls take a live handle / no args.
                let shell = unsafe { GetShellWindow() };
                if shell.0.is_null() {
                    Some(HWND_BOTTOM)
                } else {
                    let prev = unsafe { GetWindow(shell, GW_HWNDPREV) };
                    match prev {
                        Ok(prev) if !prev.0.is_null() => Some(prev),
                        _ => Some(HWND_TOP),
                    }
                }
            }
            ZOrder::IconAbove => Some(HWND_NOTOPMOST),
            // Handled above; listed so the match stays total without a wildcard.
            ZOrder::IconBelow => Some(HWND_BOTTOM),
        };
        // SAFETY: hwnd is a live window owned by this Overlay.
        unsafe {
            SetWindowPos(
                self.hwnd,
                insert_after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .map_err(|err| OverlayError::new("placement", err))?;
        }
        Ok(report_for(placement.requested))
    }

    /// Apply `icon_below` by parenting into Explorer's icon host.
    ///
    /// Success is still reported as **approximate**: the reparent really does
    /// put the window behind the icons, but the shell structure it relies on is
    /// not a supported contract (see [`crate::shell`]).
    fn apply_icon_layer(&self) -> PlacementReport {
        match shell::attach(self.hwnd) {
            Ok(layer) => {
                if let Ok(mut guard) = self.icon_layer.lock() {
                    *guard = Some(layer);
                }
                // Reparenting can reset the display affinity; re-assert it so
                // the capture feeding binding 0 still does not photograph the
                // overlay itself.
                // Reparenting can reset the display affinity; re-assert it so
                // the capture feeding binding 0 still does not photograph the
                // overlay itself.
                // SAFETY: hwnd is a live window owned by this Overlay.
                let _ = unsafe { SetWindowDisplayAffinity(self.hwnd, WDA_EXCLUDEFROMCAPTURE) };
                PlacementReport::approximate(
                    ZOrder::IconBelow,
                    ZOrder::IconBelow,
                    "placed between Explorer's SHELLDLL_DefView (icons) and the wallpaper WorkerW by reparenting; Explorer-specific and not guaranteed exact across shell versions or restarts",
                )
            }
            Err(reason) => {
                self.forget_icon_layer();
                let _ = shell::detach(self.hwnd);
                // SAFETY: hwnd is a live window owned by this Overlay.
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        Some(HWND_BOTTOM),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                PlacementReport {
                    requested: ZOrder::IconBelow,
                    effective: None,
                    exact: false,
                    degrade_reason: Some(format!(
                        "{reason}; the overlay stayed at the bottom of the normal window band"
                    )),
                }
            }
        }
    }

    /// Drop an icon-layer attachment, returning the window to top-level.
    fn forget_icon_layer(&self) {
        let attached = self
            .icon_layer
            .lock()
            .map(|mut guard| guard.take())
            .unwrap_or(None);
        if attached.is_some() {
            let _ = shell::detach(self.hwnd);
        }
    }

    /// Re-check the icon host and re-attach it if Explorer restarted.
    ///
    /// The frame loop calls this once per frame: `IsWindow` on one handle is
    /// cheap, and re-attaching is only attempted when the host is actually
    /// gone. A failure is reported, never hidden.
    pub fn refresh_icon_layer(&self) -> IconLayerEvent {
        let attached = self.icon_layer.lock().ok().and_then(|guard| *guard);
        let Some(layer) = attached else {
            return IconLayerEvent::Inactive;
        };
        if shell::still_attached(self.hwnd, layer) {
            return recovery_event(true, None);
        }

        if let Ok(mut guard) = self.icon_layer.lock() {
            *guard = None;
        }
        let reattached = shell::attach(self.hwnd).ok();
        let event = recovery_event(false, reattached);
        if matches!(event, IconLayerEvent::Reattached) {
            if let Ok(mut guard) = self.icon_layer.lock() {
                *guard = reattached;
            }
            self.icon_reattaches.fetch_add(1, Ordering::Relaxed);
            // SAFETY: hwnd is a live window owned by this Overlay.
            let _ = unsafe { SetWindowDisplayAffinity(self.hwnd, WDA_EXCLUDEFROMCAPTURE) };
        } else if let IconLayerEvent::Degraded(reason) = &event {
            let _ = shell::detach(self.hwnd);
            // SAFETY: hwnd is a live window owned by this Overlay.
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_BOTTOM),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            if let Ok(mut guard) = self.icon_degraded.lock() {
                *guard = Some(reason.clone());
            }
        }
        event
    }

    /// The icon host handle, when `icon_below` is attached.
    #[must_use]
    pub fn icon_layer_host(&self) -> Option<i64> {
        self.icon_layer
            .lock()
            .ok()
            .and_then(|guard| guard.map(|layer| layer.host as i64))
    }

    /// Whether the attached overlay sits below `SHELLDLL_DefView` in the host's
    /// child order. Pixels cannot prove this because capture exclusion hides the
    /// overlay from every screenshot API by design; the sibling chain can.
    #[must_use]
    pub fn icon_layer_below_icons(&self) -> bool {
        let layer = self.icon_layer.lock().ok().and_then(|guard| *guard);
        layer.is_some_and(|layer| shell::ordered_below_icons(self.hwnd, layer))
    }

    /// How many times the icon layer was re-attached after a shell restart.
    #[must_use]
    pub fn icon_reattaches(&self) -> u64 {
        u64::from(self.icon_reattaches.load(Ordering::Relaxed))
    }

    /// The last icon-layer downgrade, if re-attaching failed.
    #[must_use]
    pub fn icon_degraded(&self) -> Option<String> {
        self.icon_degraded
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    /// Re-read the window's actual placement as a report.
    pub fn current_placement(&self) -> PlacementReport {
        let layer = self.icon_layer.lock().ok().and_then(|guard| *guard);
        if let Some(layer) = layer
            && shell::still_attached(self.hwnd, layer)
        {
            return PlacementReport::approximate(
                ZOrder::IconBelow,
                ZOrder::IconBelow,
                "attached to Explorer's icon host (approximate: the exact band depends on the shell)",
            );
        }
        if self.ex_style() & WS_EX_TOPMOST.0 != 0 {
            PlacementReport::exact(ZOrder::AboveWindows)
        } else {
            PlacementReport::approximate(
                ZOrder::BelowWindows,
                ZOrder::BelowWindows,
                "not topmost; exact band is Explorer-dependent",
            )
        }
    }

    /// Install a per-region hit mask. Clears `WS_EX_TRANSPARENT` so Windows sends
    /// `WM_NCHITTEST`; that handler then answers per region (consume vs pass
    /// through). Per-region *visibility* (alpha) masking is a separate, later step.
    ///
    /// # Errors
    /// [`OverlayError`] if the region config is invalid.
    pub fn set_regions(&self, config: RegionConfig) -> Result<(), OverlayError> {
        config
            .validate()
            .map_err(|message| OverlayError::new("regions", message))?;
        if let Ok(mut guard) = REGIONS.lock() {
            *guard = Some(config);
        }
        let current = self.ex_style();
        // SAFETY: hwnd is a live window owned by this Overlay.
        unsafe {
            SetWindowLongW(
                self.hwnd,
                GWL_EXSTYLE,
                (current & !WS_EX_TRANSPARENT.0) as i32,
            );
        }
        Ok(())
    }

    /// Drop the region mask and return to whole-window click-through.
    pub fn clear_regions(&self) {
        if let Ok(mut guard) = REGIONS.lock() {
            *guard = None;
        }
        let current = self.ex_style();
        // SAFETY: hwnd is a live window owned by this Overlay.
        unsafe {
            SetWindowLongW(
                self.hwnd,
                GWL_EXSTYLE,
                (current | WS_EX_TRANSPARENT.0) as i32,
            );
        }
    }

    /// Follow a target window: each frame `apply_follow` moves/resizes the overlay
    /// onto the target's rect using only documented `GetWindowRect`/`SetWindowPos`.
    pub fn follow_target(&self, target: sheen_core::TargetWindow) {
        if let Ok(mut guard) = FOLLOW.lock() {
            *guard = Some(target);
        }
    }

    /// Stop following and leave the overlay where it is.
    pub fn stop_follow(&self) {
        if let Ok(mut guard) = FOLLOW.lock() {
            *guard = None;
        }
    }

    /// Sync the overlay to the followed target, if any. Returns `false` when the
    /// target vanished (follow stops and the caller can fall back / hide).
    pub fn apply_follow(&self) -> bool {
        let target = {
            match FOLLOW.lock() {
                Ok(guard) => guard.clone(),
                Err(_) => None,
            }
        };
        let Some(target) = target else {
            return true;
        };
        let mut rect = RECT::default();
        // SAFETY: GetWindowRect on a stale handle returns Err; it never owns it.
        if unsafe { GetWindowRect(HWND(target.hwnd as *mut core::ffi::c_void), &mut rect) }.is_err()
        {
            self.stop_follow();
            return false;
        }
        let width = (rect.right - rect.left).max(1);
        let height = (rect.bottom - rect.top).max(1);
        // SAFETY: hwnd is a live window owned by this Overlay.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                rect.left,
                rect.top,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        true
    }

    /// Pump pending messages. Returns `false` once the user asked to stop
    /// (Escape) or the window is gone.
    pub fn pump(&self) -> bool {
        if QUIT.load(Ordering::Relaxed) {
            return false;
        }
        let mut msg = MSG::default();
        loop {
            let has = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) };
            if !has.as_bool() {
                return !QUIT.load(Ordering::Relaxed);
            }
            if msg.message == WM_QUIT {
                return false;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Set when Escape is pressed or the window is destroyed. `wnd_proc` is a plain
/// `extern "system"` function with no user data, so the flag has to live
/// somewhere global; there is exactly one overlay window per process, which is
/// what makes a global honest here.
static QUIT: AtomicBool = AtomicBool::new(false);
/// Id for the escape hatch hotkey; any non-zero value will do.
const HOTKEY_EXIT: i32 = 1;
/// Id for the click-through toggle hotkey.
const HOTKEY_TOGGLE: i32 = 2;

/// A resize/DPI change noticed by `wnd_proc`, handed to the frame loop.
///
/// `wnd_proc` is a plain `extern "system"` function with no user data, so the
/// signal has to live somewhere global. High-frequency drag events are collapsed
/// by overwriting the fields and setting one flag; the loop reads the latest.
pub struct ResizeSignal {
    requested: AtomicBool,
    width: AtomicU32,
    height: AtomicU32,
    dpi: AtomicU32,
}

impl ResizeSignal {
    /// A fresh, empty signal.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            requested: AtomicBool::new(false),
            width: AtomicU32::new(0),
            height: AtomicU32::new(0),
            dpi: AtomicU32::new(0),
        }
    }

    /// Record the latest requested size and DPI. Overwrites any pending value, so
    /// a burst of drag events coalesces into one rebuild at the newest size.
    pub fn publish(&self, size: (u32, u32), dpi: u32) {
        self.width.store(size.0, Ordering::Relaxed);
        self.height.store(size.1, Ordering::Relaxed);
        self.dpi.store(dpi, Ordering::Relaxed);
        self.requested.store(true, Ordering::Release);
    }

    /// Take the pending change, if any. Consumes the flag, so each request is
    /// applied once.
    pub fn take(&self) -> Option<((u32, u32), u32)> {
        if self.requested.swap(false, Ordering::AcqRel) {
            Some((
                (
                    self.width.load(Ordering::Relaxed),
                    self.height.load(Ordering::Relaxed),
                ),
                self.dpi.load(Ordering::Relaxed),
            ))
        } else {
            None
        }
    }

    /// Minimum milliseconds to wait for the drag to settle before rebuilding.
    /// A fixed small debounce: the loop applies the latest requested size.
    #[must_use]
    pub const fn debounce_ms(&self) -> u32 {
        16
    }
}

impl Default for ResizeSignal {
    fn default() -> Self {
        Self::new()
    }
}

/// Process-wide resize signal. There is exactly one overlay window per process,
/// which is what makes a global honest here.
static RESIZE: ResizeSignal = ResizeSignal::new();

/// The active per-region hit mask, if any. `wnd_proc` has no user data, so the
/// frame loop publishes it here; `WM_NCHITTEST` reads it.
static REGIONS: Mutex<Option<RegionConfig>> = Mutex::new(None);

/// Whether a point falls in a region that consumes the click.
fn regions_consume_point(config: &RegionConfig, px: u32, py: u32) -> bool {
    config
        .hit_test(px, py)
        .map(|index| config.regions[index].consumes_click)
        .unwrap_or(false)
}

/// The window the overlay is following, if any. Polled with documented APIs only
/// (no cross-process hook, no reparent), so it cannot destabilise the target.
static FOLLOW: Mutex<Option<sheen_core::TargetWindow>> = Mutex::new(None);

/// The current foreground window as a follow target. Documented APIs only:
/// `GetForegroundWindow` + process id + text. `None` when there is no foreground
/// window (e.g. the desktop is focused).
#[must_use]
pub fn foreground_window() -> Option<sheen_core::TargetWindow> {
    // SAFETY: returns a window handle or null; we check null before use.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: hwnd is a valid foreground window handle.
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    // SAFETY: title APIs take the window handle and return a length / fill buffer.
    let len = unsafe { GetWindowTextLengthW(hwnd) }.max(0) as usize;
    let mut buffer = vec![0u16; len + 1];
    let written = unsafe { GetWindowTextW(hwnd, &mut buffer) }.max(0) as usize;
    let title = String::from_utf16_lossy(&buffer[..written]);
    Some(sheen_core::TargetWindow {
        hwnd: hwnd.0 as i64,
        title,
        pid,
    })
}

/// Take a pending resize/DPI change, if any. The frame loop calls this once per
/// frame.
#[must_use]
pub fn take_resize() -> Option<((u32, u32), u32)> {
    RESIZE.take()
}

/// Make the process per-monitor v2 DPI-aware exactly once. Must run before any
/// coordinate query (`work_area`, `GetWindowRect`) so those return physical
/// pixels; a DPI-unaware `work_area` returns logical size and the window then
/// covers only part of the screen.
pub fn ensure_dpi_awareness() {
    DPI_ONCE.call_once(|| {
        // SAFETY: sets process DPI awareness; an earlier set is harmless (Once).
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
    });
}

static DPI_ONCE: Once = Once::new();

/// The primary monitor's work area in physical pixels: the part of the screen
/// not covered by the taskbar — which is exactly the area an overlay should
/// cover and a full-screen one should not.
pub fn work_area() -> Result<(i32, i32, u32, u32), OverlayError> {
    ensure_dpi_awareness();
    let mut area = RECT::default();
    unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&raw mut area).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .map_err(|e| OverlayError::new("get_work_area", e))?;
    Ok((
        area.left,
        area.top,
        (area.right - area.left) as u32,
        (area.bottom - area.top) as u32,
    ))
}

/// Create a D3D11 device for the composition tree, hardware first.
fn create_d3d11() -> ID3D11Device {
    let levels = [D3D_FEATURE_LEVEL_11_0];
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let mut device: Option<ID3D11Device> = None;
        let result = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&raw mut device),
                None,
                None,
            )
        };
        if result.is_ok()
            && let Some(device) = device
        {
            return device;
        }
    }
    // DirectComposition cannot exist without one of these, so returning a
    // bogus device would only move the failure one step later with a worse
    // message. Panic here is the honest option; the caller sees the stage.
    panic!(
        "no D3D11 device available: DirectComposition needs one even though wgpu does not use it"
    );
}

/// Top-left corner that centres a `width`x`height` window on the work area.
fn centred(width: i32, height: i32) -> Result<(i32, i32), OverlayError> {
    let mut area = RECT::default();
    unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&raw mut area).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .map_err(|e| OverlayError::new("get_work_area", e))?;

    let x = area.left + ((area.right - area.left) - width).max(0) / 2;
    let y = area.top + ((area.bottom - area.top) - height).max(0) / 2;
    Ok((x, y))
}

/// Kept trivial on purpose: this window has no widgets, no cursor and no
/// content it paints itself. It answers hit-testing and lets the compositor do
/// the rest.
unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => {
            // Per-region hit mask when regions are configured; otherwise fully
            // transparent (the whole overlay passes clicks through).
            let consume = {
                let guard = REGIONS.lock().ok();
                match guard.as_ref().and_then(|g| g.as_ref()) {
                    Some(config) => {
                        let screen_x = (lparam.0 & 0xffff) as u16 as i16 as i32;
                        let screen_y = ((lparam.0 >> 16) & 0xffff) as u16 as i16 as i32;
                        let mut rect = RECT::default();
                        // SAFETY: hwnd is the window this proc belongs to.
                        let ok = unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok();
                        if ok && screen_x >= rect.left && screen_y >= rect.top {
                            let px = (screen_x - rect.left) as u32;
                            let py = (screen_y - rect.top) as u32;
                            regions_consume_point(config, px, py)
                        } else {
                            false
                        }
                    }
                    None => false,
                }
            };
            if consume {
                LRESULT(HTCLIENT as isize)
            } else {
                LRESULT(HTTRANSPARENT as isize)
            }
        }
        WM_SIZE => {
            // The client area changed: publish the new physical size so the loop
            // can rebuild targets and the swapchain.
            let width = (lparam.0 & 0xffff) as u32;
            let height = ((lparam.0 >> 16) & 0xffff) as u32;
            if width > 0 && height > 0 {
                // SAFETY: hwnd belongs to this proc.
                let dpi = unsafe { GetDpiForWindow(hwnd) };
                RESIZE.publish((width, height), dpi);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_DPICHANGED => {
            // wparam low word is the new DPI; lparam points at the recommended
            // new window rectangle. Apply that rectangle (no z-order/focus
            // change) and publish the size so the loop rebuilds at the new DPI.
            let dpi = (wparam.0 & 0xffff) as u32;
            // SAFETY: lparam is a valid RECT* per the WM_DPICHANGED contract.
            let rect = unsafe { *(lparam.0 as *const RECT) };
            let width = (rect.right - rect.left).max(1) as u32;
            let height = (rect.bottom - rect.top).max(1) as u32;
            RESIZE.publish((width, height), dpi);
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    rect.left,
                    rect.top,
                    width as i32,
                    height as i32,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            if (wparam.0 as i32) == HOTKEY_TOGGLE {
                // F8 flips the click-through bit: Soft (clicks fall through) <->
                // Hard (the window consumes them). Toggling it here leaves the
                // other style bits intact.
                // SAFETY: hwnd belongs to this proc.
                unsafe {
                    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                    let updated = ex ^ WS_EX_TRANSPARENT.0;
                    SetWindowLongW(hwnd, GWL_EXSTYLE, updated as i32);
                }
                return LRESULT(0);
            }
            // Esc: the panic chord works from anywhere, even without focus.
            QUIT.store(true, Ordering::Relaxed);
            LRESULT(0)
        }
        WM_DESTROY => {
            QUIT.store(true, Ordering::Relaxed);
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_signal_debounces() {
        // High-frequency events collapse to the newest size; each request is
        // consumed exactly once so the loop rebuilds once per settled drag.
        let signal = ResizeSignal::new();
        assert!(signal.take().is_none());
        signal.publish((100, 80), 96);
        signal.publish((200, 160), 144);
        assert_eq!(signal.take(), Some(((200, 160), 144)));
        assert!(signal.take().is_none());
        assert_eq!(signal.debounce_ms(), 16);
    }

    #[test]
    fn interaction_soft_reads_cursor_while_click_through() {
        // Soft keeps clicks falling through (the bit stays set) *and* the host
        // still reads the pointer globally — that pairing is the whole point.
        assert!(
            Interaction::Soft.click_through(),
            "Soft must stay click-through"
        );
        assert!(Interaction::PassThrough.click_through());
        assert!(!Interaction::Hard.click_through(), "Hard consumes clicks");
        assert_eq!(Interaction::Soft.name(), "soft");
        assert_eq!(Interaction::default(), Interaction::Soft);
    }

    #[test]
    fn placement_reports_mark_exact_only_when_exact() {
        assert!(report_for(ZOrder::AboveWindows).is_exact());
        assert!(!report_for(ZOrder::BelowWindows).is_exact());
        assert!(!report_for(ZOrder::IconAbove).is_exact());
        let icon_below = report_for(ZOrder::IconBelow);
        assert!(!icon_below.is_exact());
        assert!(icon_below.effective.is_none());
    }

    #[test]
    fn icon_below_reports_approx_and_gap() {
        // The reparent path is a real placement, but never an exact contract:
        // the shell it depends on is not public API. Even a successful attach
        // must report `exact=false` with a reason, and the gap id must exist in
        // the one status table every front end prints.
        let attached = PlacementReport::approximate(
            ZOrder::IconBelow,
            ZOrder::IconBelow,
            "reparented into Explorer's SHELLDLL_DefView host",
        );
        assert!(!attached.is_exact());
        assert_eq!(attached.effective, Some(ZOrder::IconBelow));
        assert!(attached.degrade_reason.is_some());
        let gap = sheen_gpu::status::placement_gaps()
            .into_iter()
            .find(|gap| gap.id == "icon_below");
        let gap = gap.expect("icon_below must stay a stable placement gap");
        assert_eq!(gap.category.name(), "platform_approx");
    }

    #[test]
    fn icon_below_keeps_other_style_bits() {
        // Only `WS_EX_TOPMOST` may change with the band. If any of the other
        // bits were dropped, click-through, the composition-only surface or the
        // no-focus behaviour would break silently.
        let current = WS_EX_NOREDIRECTIONBITMAP.0
            | WS_EX_TRANSPARENT.0
            | WS_EX_TOOLWINDOW.0
            | WS_EX_NOACTIVATE.0
            | WS_EX_TOPMOST.0
            | WS_EX_LAYERED.0;
        let below_icons = z_order_ex_style(current, ZOrder::IconBelow);
        assert_eq!(below_icons & WS_EX_TOPMOST.0, 0, "topmost must be cleared");
        for bit in [
            WS_EX_NOREDIRECTIONBITMAP,
            WS_EX_TRANSPARENT,
            WS_EX_TOOLWINDOW,
            WS_EX_NOACTIVATE,
            WS_EX_LAYERED,
        ] {
            assert_ne!(below_icons & bit.0, 0, "style bit {:?} was dropped", bit);
        }
        // Switching back restores topmost and still keeps everything else.
        let back = z_order_ex_style(below_icons, ZOrder::AboveWindows);
        assert_ne!(back & WS_EX_TOPMOST.0, 0);
        assert_ne!(back & WS_EX_TRANSPARENT.0, 0);
    }

    #[test]
    fn explorer_restart_rehooks_or_degrades() {
        // Explorer restart: a live host is stable; a dead host re-attaches when
        // it can and otherwise reports a downgrade instead of pretending the
        // window is still below the icons.
        assert_eq!(recovery_event(true, None), IconLayerEvent::Stable);
        assert_eq!(
            recovery_event(false, Some(shell::IconLayer { host: 1 })),
            IconLayerEvent::Reattached
        );
        match recovery_event(false, None) {
            IconLayerEvent::Degraded(reason) => {
                assert!(reason.contains("Explorer"), "{reason}");
                assert!(reason.contains("fell back"), "{reason}");
            }
            other => panic!("expected a downgrade, got {other:?}"),
        }
        assert!(!shell::is_live(0), "a released shell handle is not live");
    }

    #[test]
    fn region_hit_mask_is_per_point() {
        use sheen_core::{OverlapRule, RegionLayer, RegionRect};
        let config = sheen_core::RegionConfig {
            regions: vec![
                RegionLayer {
                    rect: RegionRect {
                        x: 0,
                        y: 0,
                        w: 10,
                        h: 10,
                    },
                    placement: None,
                    consumes_click: true,
                    visible: true,
                },
                RegionLayer {
                    rect: RegionRect {
                        x: 20,
                        y: 0,
                        w: 10,
                        h: 10,
                    },
                    placement: None,
                    consumes_click: false,
                    visible: true,
                },
            ],
            overlap_rule: OverlapRule::LaterWins,
        };
        assert!(
            regions_consume_point(&config, 5, 5),
            "inside consuming region"
        );
        assert!(
            !regions_consume_point(&config, 25, 5),
            "inside pass-through region"
        );
        assert!(
            !regions_consume_point(&config, 50, 50),
            "outside all regions"
        );
    }
}
