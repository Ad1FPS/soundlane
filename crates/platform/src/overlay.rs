//! Thin Win32 helpers for the volume overlay window.
//!
//! Everything here is a small, direct wrapper around one Windows call. The
//! overlay needs a layered, click-through, non-activating topmost window that
//! the Slint winit backend does not expose directly, plus a work-area query so
//! it can be placed at the bottom centre of the primary monitor.

use windows::Win32::Foundation::{COLORREF, HWND, POINT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW, SetLayeredWindowAttributes,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, GWL_EXSTYLE, HWND_TOPMOST, LWA_COLORKEY,
    SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNOACTIVATE,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

use crate::{PlatformError, Result};

/// Extended styles that keep the overlay out of Alt+Tab, the taskbar, and the
/// mouse hit-test path, and stop it from ever taking activation.
const OVERLAY_EX_STYLE: isize =
    (WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) as isize;

/// Colour key for the space around the rounded pill.
///
/// Slint's software renderer produces premultiplied RGBA in a GDI surface, and
/// GDI blits do not alpha-blend that surface onto the desktop. Painting the
/// transparent area as pure black and keying that colour out keeps the pill's
/// rounded corners and the space around it transparent while leaving the pill
/// itself opaque and legible.
const OVERLAY_COLOR_KEY: COLORREF = COLORREF(0);

/// Applies the extended styles and topmost placement to an overlay window.
///
/// `hwnd` is the raw Win32 handle obtained from Slint. The call is idempotent,
/// so a caller that can only resolve the handle after the first show may retry.
pub fn apply_overlay_window_style(hwnd: isize) -> Result<()> {
    if hwnd == 0 {
        return Err(PlatformError::Other(
            "cannot style the overlay: the window handle is null".to_string(),
        ));
    }
    let window = HWND(hwnd as *mut core::ffi::c_void);

    // SAFETY: `window` is a handle supplied by Slint for a live window. Both
    // calls merely read/write that window's extended style bits.
    unsafe {
        let current = GetWindowLongPtrW(window, GWL_EXSTYLE);
        SetWindowLongPtrW(window, GWL_EXSTYLE, current | OVERLAY_EX_STYLE);
    }

    // A layered window needs either SetLayeredWindowAttributes or
    // UpdateLayeredWindow before Windows will composite it. A black colour key
    // punches out the transparent area around the rounded pill.
    // SAFETY: `window` is the same live top-level window; the colour key and
    // alpha are constants and no other state is borrowed.
    unsafe {
        SetLayeredWindowAttributes(window, OVERLAY_COLOR_KEY, 255, LWA_COLORKEY)?;
    }

    // SAFETY: `window` is a live top-level window. The flags request a z-order
    // change only, so the position and size are not consulted.
    unsafe {
        SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        )?;
    }
    Ok(())
}

/// Shows the overlay without activating it or moving keyboard focus.
pub fn show_no_activate(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let window = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: `window` is a live handle. `SW_SHOWNOACTIVATE` explicitly asks
    // Windows to show the window without activating it.
    unsafe {
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
    }
}

/// Returns the primary monitor's work area as `(left, top, right, bottom)`.
///
/// The work area excludes the taskbar and other appbars. If Windows cannot
/// report a monitor, the full primary screen rectangle is used.
pub fn primary_monitor_work_area() -> (i32, i32, i32, i32) {
    // SAFETY: `MonitorFromPoint` takes a plain POINT and a flag. The point only
    // selects the monitor containing it; with the primary flag it is not used
    // as a hit test on our own window.
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..MONITORINFO::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let work = info.rcWork;
            return (work.left, work.top, work.right, work.bottom);
        }

        let width = GetSystemMetrics(SM_CXSCREEN);
        let height = GetSystemMetrics(SM_CYSCREEN);
        (0, 0, width, height)
    }
}

/// Returns the current foreground window handle, or `0` when there is none.
///
/// The app compares this with the main window's handle so the overlay can stay
/// out of the way while the main window is already showing the change.
pub fn foreground_window() -> isize {
    // SAFETY: `GetForegroundWindow` has no preconditions and reports the
    // absence of a foreground window as a null handle.
    unsafe { GetForegroundWindow().0 as isize }
}
