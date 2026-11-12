//! Small, dependency-free queries about the current Windows session.

use std::path::Path;

use windows::core::PWSTR;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId, SM_CXSMICON,
};

/// Attaches this GUI-subsystem process to the console it was launched from.
///
/// Release builds have no console of their own, so the CLI flags would
/// otherwise print nowhere when run from a terminal. Failure only means there
/// is no parent console (for example a double-click), which is fine.
pub fn attach_parent_console() {
    // SAFETY: AttachConsole takes a process id sentinel and has no pointer
    // preconditions. A failure is expected and ignored.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// Returns the file name of the process owning the foreground window.
///
/// The lookup is best-effort and cheap: it only opens the window's process with
/// the limited-information right and never waits for the window to respond.
/// Any failed step returns `None` instead of panicking or blocking.
pub fn foreground_process_name() -> Option<String> {
    // SAFETY: The window handle comes from GetForegroundWindow, the process id
    // is written by GetWindowThreadProcessId, the path buffer is valid for the
    // length passed, and the process handle is closed exactly once.
    unsafe {
        let window = GetForegroundWindow();
        if window.0.is_null() {
            return None;
        }

        let mut process_id = 0u32;
        GetWindowThreadProcessId(window, Some(&mut process_id));
        if process_id == 0 {
            return None;
        }

        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id).ok()?;
        let mut buffer = [0u16; 1024];
        let mut length = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(process);
        result.ok()?;

        let path = String::from_utf16_lossy(&buffer[..length as usize]);
        Path::new(&path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
    }
}

/// Smallest icon size accepted from Windows, matching the compact renderer.
const MIN_ICON_SIZE: i32 = 16;
/// Largest icon size accepted from Windows, keeping the tray icon sane on
/// unusual or broken DPI configurations.
const MAX_ICON_SIZE: i32 = 48;

/// Returns the system's small-icon size, clamped to `16..=48`.
///
/// The value comes from `GetSystemMetrics(SM_CXSMICON)` and follows the current
/// DPI. A failed measurement (reported as `0`) falls back to 16.
pub fn small_icon_size() -> u32 {
    // SAFETY: `GetSystemMetrics` takes only a metric index and has no
    // preconditions. It reports failure by returning 0.
    let measured = unsafe { GetSystemMetrics(SM_CXSMICON) };
    u32::try_from(measured.clamp(MIN_ICON_SIZE, MAX_ICON_SIZE)).unwrap_or(MIN_ICON_SIZE as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_icon_size_stays_in_the_supported_range() {
        let size = small_icon_size();
        assert!(
            (16..=48).contains(&size),
            "small icon size {size} is outside 16..=48"
        );
        assert_eq!(size, small_icon_size(), "the metric should be stable");
    }
}
