//! `WM_APPCOMMAND` interception for the app's own windows.
//!
//! When our window is the foreground window, Windows may turn a hardware volume
//! knob into `WM_APPCOMMAND` messages instead of delivering `WH_KEYBOARD_LL`
//! events. Subclassing the window lets the app handle those messages itself and
//! stop Windows from also changing the system volume.

use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};

use crate::{PlatformError, Result};

/// The message Windows sends for an app command.
pub const WM_APPCOMMAND: u32 = 0x0319;

/// `APPCOMMAND_VOLUME_MUTE`.
pub const APPCOMMAND_VOLUME_MUTE: u32 = 8;
/// `APPCOMMAND_VOLUME_DOWN`.
pub const APPCOMMAND_VOLUME_DOWN: u32 = 9;
/// `APPCOMMAND_VOLUME_UP`.
pub const APPCOMMAND_VOLUME_UP: u32 = 10;

/// A volume-related app command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppCommand {
    /// Increase the volume.
    VolumeUp,
    /// Decrease the volume.
    VolumeDown,
    /// Toggle mute.
    VolumeMute,
}

impl AppCommand {
    /// Canonical name used in log lines.
    pub fn label(self) -> &'static str {
        match self {
            Self::VolumeUp => "VolumeUp",
            Self::VolumeDown => "VolumeDown",
            Self::VolumeMute => "VolumeMute",
        }
    }
}

/// Decodes the command from a `WM_APPCOMMAND` `lParam`.
///
/// `GET_APPCOMMAND_LPARAM(lParam)` is `HIWORD(lParam) & ~0xF000`: the low twelve
/// bits of the high word are the command, and the high nibble carries device
/// flags that must be ignored. The low word (key/mouse flags) is irrelevant.
pub fn decode_appcommand(lparam: isize) -> Option<AppCommand> {
    let high_word = ((lparam as usize) >> 16) & 0xFFFF;
    let command = (high_word & 0x0FFF) as u32;
    match command {
        APPCOMMAND_VOLUME_UP => Some(AppCommand::VolumeUp),
        APPCOMMAND_VOLUME_DOWN => Some(AppCommand::VolumeDown),
        APPCOMMAND_VOLUME_MUTE => Some(AppCommand::VolumeMute),
        _ => None,
    }
}

type Callback = dyn Fn(AppCommand) -> bool + Send + Sync + 'static;

/// Identifier for the one subclass this crate installs per window.
const SUBCLASS_ID: usize = 0x5253_4D41; // "RSMA"

/// A live `SetWindowSubclass` installation.
///
/// Keeps the callback alive and removes the subclass on drop (best effort: a
/// window destroyed before the drop cannot be un-subclassed, which is harmless
/// because no more messages can reach it).
pub struct AppCommandInterceptor {
    window: HWND,
    callback: *mut Box<Callback>,
    installed: bool,
}

impl AppCommandInterceptor {
    /// Subclasses `hwnd` and calls `callback` for volume app commands.
    ///
    /// The callback runs on the window's owning thread (the thread that
    /// installed the subclass) and must return `true` when it handled the
    /// command. A handled command returns `1` from the window procedure and the
    /// default processing that changes the system volume is skipped.
    pub fn install<F>(hwnd: isize, callback: F) -> Result<Self>
    where
        F: Fn(AppCommand) -> bool + Send + Sync + 'static,
    {
        if hwnd == 0 {
            return Err(PlatformError::Other(
                "cannot install the app-command interceptor: the window handle is null".to_owned(),
            ));
        }

        // The extra `Box` keeps `dwRefData` a thin pointer: a raw trait-object
        // pointer would be fat and cannot be stored in a `usize`.
        let callback: Box<Callback> = Box::new(callback);
        let raw = Box::into_raw(Box::new(callback));
        let window = HWND(hwnd as *mut c_void);
        // SAFETY: `window` is a live top-level window supplied by the caller,
        // the subclass proc matches the required signature, and `raw` stays
        // allocated until this value is dropped. `dwRefData` is only read by
        // the proc while the subclass is installed.
        let installed =
            unsafe { SetWindowSubclass(window, Some(subclass_proc), SUBCLASS_ID, raw as usize) };
        if !installed.as_bool() {
            // SAFETY: installation failed, so the proc can never have received
            // this pointer. Reclaim the allocation exactly once.
            unsafe { drop(Box::from_raw(raw)) };
            return Err(windows::core::Error::from_thread().into());
        }

        Ok(Self {
            window,
            callback: raw,
            installed: true,
        })
    }
}

impl Drop for AppCommandInterceptor {
    fn drop(&mut self) {
        if self.installed {
            // SAFETY: this removes the exact subclass installation created in
            // `install`. The return value is ignored; a window that was already
            // destroyed no longer dispatches messages.
            unsafe {
                let _ = RemoveWindowSubclass(self.window, Some(subclass_proc), SUBCLASS_ID);
            }
            self.installed = false;
        }
        if !self.callback.is_null() {
            // SAFETY: the subclass is removed, so no window proc can read the
            // callback anymore. The pointer came from `Box::into_raw` above and
            // is reclaimed exactly once.
            unsafe { drop(Box::from_raw(self.callback)) };
            self.callback = std::ptr::null_mut();
        }
    }
}

/// Window subclass procedure that handles `WM_APPCOMMAND`.
unsafe extern "system" fn subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _subclass_id: usize,
    ref_data: usize,
) -> LRESULT {
    if message == WM_APPCOMMAND && ref_data != 0 {
        if let Some(command) = decode_appcommand(lparam.0) {
            // SAFETY: `ref_data` points to the thin `Box<Box<Callback>>`
            // allocated in `install`, and remains valid until after the
            // subclass is removed in `Drop`.
            let holder = unsafe { &*(ref_data as *const Box<Callback>) };
            let callback: &Callback = holder;
            // A panic must never unwind across the FFI boundary; treat it as
            // "not handled" and let Windows do its normal processing.
            let handled = catch_unwind(AssertUnwindSafe(|| callback(command))).unwrap_or(false);
            if handled {
                return LRESULT(1);
            }
        }
    }

    // SAFETY: every argument is forwarded unchanged from the window procedure,
    // and the subclass is removed only after the window stops dispatching.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, SendMessageW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
    };

    use super::*;

    /// Builds a `WM_APPCOMMAND` lParam with optional device bits in the high
    /// nibble and low-word key/mouse flags.
    fn appcommand_lparam(command: u32, device: u32, low_word: u32) -> isize {
        let high = (command & 0x0FFF) | ((device & 0xF) << 12);
        // Go through i32 so bit 31 stays set when widened to a 64-bit isize,
        // matching the sign-extended lParam Windows actually passes.
        ((u32::from(high as u16) << 16) | low_word) as i32 as isize
    }

    #[test]
    fn decodes_each_volume_command() {
        assert_eq!(
            decode_appcommand(appcommand_lparam(APPCOMMAND_VOLUME_UP, 0, 0)),
            Some(AppCommand::VolumeUp)
        );
        assert_eq!(
            decode_appcommand(appcommand_lparam(APPCOMMAND_VOLUME_DOWN, 0, 0)),
            Some(AppCommand::VolumeDown)
        );
        assert_eq!(
            decode_appcommand(appcommand_lparam(APPCOMMAND_VOLUME_MUTE, 0, 0)),
            Some(AppCommand::VolumeMute)
        );
    }

    #[test]
    fn ignores_unrelated_commands() {
        for command in [0, 1, 7, 11, 12, 20, 0x0FFF] {
            assert_eq!(decode_appcommand(appcommand_lparam(command, 0, 0)), None);
        }
    }

    #[test]
    fn ignores_device_bits_in_the_high_nibble() {
        for device in 0..=0xF {
            assert_eq!(
                decode_appcommand(appcommand_lparam(APPCOMMAND_VOLUME_UP, device, 0)),
                Some(AppCommand::VolumeUp)
            );
        }
    }

    #[test]
    fn ignores_key_and_mouse_flags_in_the_low_word() {
        assert_eq!(
            decode_appcommand(appcommand_lparam(APPCOMMAND_VOLUME_DOWN, 0, 0xFFFF)),
            Some(AppCommand::VolumeDown)
        );
    }

    #[test]
    fn decodes_a_negative_lparam() {
        // Device bit 8 makes the high bit of the 32-bit lParam set, so it is
        // negative when interpreted as a signed integer.
        let lparam = appcommand_lparam(APPCOMMAND_VOLUME_UP, 8, 0);
        assert!(lparam < 0, "test lParam should be negative");
        assert_eq!(decode_appcommand(lparam), Some(AppCommand::VolumeUp));
    }

    #[test]
    fn decodes_negative_lparam_with_low_word_flags() {
        let lparam = appcommand_lparam(APPCOMMAND_VOLUME_MUTE, 0xF, 0x00FF);
        assert!(lparam < 0, "test lParam should be negative");
        assert_eq!(decode_appcommand(lparam), Some(AppCommand::VolumeMute));
    }

    #[test]
    fn hidden_message_window_receives_the_intercepted_command() {
        // The window has no parent UI and is never shown; `HWND_MESSAGE` makes
        // it a message-only window, so this test does not create a visible GUI.
        // SAFETY: the predefined STATIC class, a message-only parent, and all
        // zero sizes/styles are valid arguments. The returned handle is checked.
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                windows::core::w!("STATIC"),
                windows::core::w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("create a hidden message-only window");
        let _cleanup = WindowCleanup(window);

        let called = Arc::new(AtomicBool::new(false));
        let called_for_callback = called.clone();
        let interceptor = AppCommandInterceptor::install(window.0 as isize, move |command| {
            assert_eq!(command, AppCommand::VolumeUp);
            called_for_callback.store(true, Ordering::SeqCst);
            true
        })
        .expect("install the app-command interceptor");

        let lparam = appcommand_lparam(APPCOMMAND_VOLUME_UP, 0, 0);
        // SAFETY: `window` is alive for the duration of this test and the
        // message/wParam/lParam are plain values. SendMessageW dispatches
        // synchronously on this thread.
        let result =
            unsafe { SendMessageW(window, WM_APPCOMMAND, Some(WPARAM(0)), Some(LPARAM(lparam))) };

        assert_eq!(result.0, 1, "handled commands must return 1");
        assert!(called.load(Ordering::SeqCst), "the callback must run");
        drop(interceptor);
    }

    /// Destroys the hidden test window even if an assertion panics.
    struct WindowCleanup(HWND);

    impl Drop for WindowCleanup {
        fn drop(&mut self) {
            // SAFETY: this is the message-only window created in the test and
            // the interceptor has been removed before this guard drops.
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }
}
