//! Audio-session enumeration and per-application volume control.
//!
//! Sessions are discovered on every active render endpoint, not only the
//! default device, so an application that plays to a non-default output is
//! still found.
//!
//! Every public operation re-enumerates sessions from scratch. Applications
//! that start playing after an earlier call are therefore picked up
//! automatically; this crate deliberately installs no COM notification
//! callbacks.

use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Foundation::{CloseHandle, S_OK};
use windows::Win32::Media::Audio::{
    eRender, IAudioSessionControl2, IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator,
    ISimpleAudioVolume, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::error::{AudioError, Result};

/// A single audio session on an active render endpoint.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioSession {
    /// Endpoint id (`IMMDevice::GetId`) of the render device hosting the session.
    pub device_id: String,
    /// Process ID that owns the session.
    pub pid: u32,
    /// Executable file name of the owning process (for example, `brave.exe`).
    ///
    /// This is empty when the process cannot be opened, including for the
    /// system sounds session.
    pub exe_name: String,
    /// Full executable path of the owning process (for example,
    /// `C:\Program Files\Brave\brave.exe`).
    ///
    /// This is empty when the process cannot be opened, including for the
    /// system sounds session.
    pub exe_path: String,
    /// Session volume in the range `0.0..=1.0`.
    pub volume: f32,
    /// Whether the session is muted.
    pub muted: bool,
    /// Whether this is the shared system sounds session.
    pub is_system_sounds: bool,
}

/// Lists the audio sessions of every active render endpoint.
///
/// The caller must initialize COM on the calling thread first, for example
/// with [`crate::ComGuard`]. Sessions are enumerated afresh on each call, so
/// applications that started playing after a previous call are included.
pub fn list_sessions() -> Result<Vec<AudioSession>> {
    let mut sessions = Vec::new();

    for_each_session(|device_id, control2, volume_control| {
        // SAFETY: `control2` is a valid COM interface.
        let pid = match unsafe { control2.GetProcessId() } {
            Ok(pid) => pid,
            Err(_) => return,
        };

        // `IsSystemSoundsSession` returns `S_OK` for the system sounds session
        // and `S_FALSE` otherwise; both are success HRESULTs.
        // SAFETY: `control2` is a valid COM interface.
        let is_system_sounds = unsafe { control2.IsSystemSoundsSession() } == S_OK;

        // PID 0 sessions are not backed by a user process, except for the
        // system sounds session, which is still useful to enumerate.
        if pid == 0 && !is_system_sounds {
            return;
        }

        // SAFETY: `volume_control` is a valid COM interface.
        let volume = match unsafe { volume_control.GetMasterVolume() } {
            Ok(volume) => volume,
            Err(_) => return,
        };

        // SAFETY: `volume_control` is a valid COM interface.
        let muted = match unsafe { volume_control.GetMute() } {
            Ok(muted) => muted.as_bool(),
            Err(_) => return,
        };

        let exe_path = exe_path_for_pid(pid);

        sessions.push(AudioSession {
            device_id: device_id.to_owned(),
            pid,
            exe_name: file_name_from_path(&exe_path),
            exe_path,
            volume,
            muted,
            is_system_sounds,
        });
    })?;

    Ok(sessions)
}

/// Sets the master volume of every session whose executable matches `exe_name`.
///
/// Matching is case-insensitive and ignores surrounding whitespace. Sessions
/// are re-enumerated on every call, so applications that start playing later
/// are picked up automatically. The volume is clamped to `0.0..=1.0`.
///
/// Returns the number of sessions that were changed; zero is not an error. A
/// session that disappears or rejects the change is skipped.
pub fn set_exe_volume(exe_name: &str, volume: f32) -> Result<usize> {
    let volume = volume.clamp(0.0, 1.0);
    let mut changed = 0;

    for_each_matching_session(exe_name, |volume_control| {
        // SAFETY: `volume_control` is a valid COM interface and the all-zero
        // GUID means "no event context".
        if unsafe { volume_control.SetMasterVolume(volume, &GUID::zeroed()) }.is_ok() {
            changed += 1;
        }
    })?;

    Ok(changed)
}

/// Mutes or unmutes every session whose executable matches `exe_name`.
///
/// Matching is case-insensitive and ignores surrounding whitespace. Sessions
/// are re-enumerated on every call, so applications that start playing later
/// are picked up automatically.
///
/// Returns the number of sessions that were changed; zero is not an error. A
/// session that disappears or rejects the change is skipped.
pub fn set_exe_mute(exe_name: &str, muted: bool) -> Result<usize> {
    let mut changed = 0;

    for_each_matching_session(exe_name, |volume_control| {
        // SAFETY: `volume_control` is a valid COM interface and the all-zero
        // GUID means "no event context".
        if unsafe { volume_control.SetMute(muted, &GUID::zeroed()) }.is_ok() {
            changed += 1;
        }
    })?;

    Ok(changed)
}

/// Returns the maximum volume among the sessions whose executable matches
/// `exe_name`, or `None` when the application has no session.
///
/// Matching is case-insensitive and ignores surrounding whitespace. Sessions
/// are re-enumerated on every call. Sessions whose volume cannot be read are
/// skipped.
pub fn get_exe_volume(exe_name: &str) -> Result<Option<f32>> {
    let mut max_volume: Option<f32> = None;

    for_each_matching_session(exe_name, |volume_control| {
        // SAFETY: `volume_control` is a valid COM interface.
        if let Ok(volume) = unsafe { volume_control.GetMasterVolume() } {
            max_volume = Some(max_volume.map_or(volume, |current| current.max(volume)));
        }
    })?;

    Ok(max_volume)
}

/// Returns whether every session whose executable matches `exe_name` is muted.
///
/// The result is `Some(true)` only when the application has at least one
/// matching session and all of them are muted. It is `None` when the
/// application has no matching session. Matching is case-insensitive and
/// ignores surrounding whitespace. Sessions are re-enumerated on every call; a
/// matching session whose mute state cannot be read makes the result
/// `Some(false)` rather than aborting the call.
pub fn get_exe_mute(exe_name: &str) -> Result<Option<bool>> {
    let mut found = false;
    let mut all_muted = true;

    for_each_matching_session(exe_name, |volume_control| {
        // SAFETY: `volume_control` is a valid COM interface.
        match unsafe { volume_control.GetMute() } {
            Ok(muted) => {
                found = true;
                all_muted &= muted.as_bool();
            }
            Err(_) => {
                // A matching session exists, but its state cannot be confirmed
                // as muted, so the aggregate answer must not claim it is.
                found = true;
                all_muted = false;
            }
        }
    })?;

    Ok(found.then_some(all_muted))
}

/// Runs `visit` for every session on every active render endpoint.
///
/// Failures from a single endpoint or session are skipped, so a session that
/// disappears between enumeration and use cannot abort the whole operation.
/// Only failing to create the device enumerator or enumerate endpoints is
/// reported as an error.
fn for_each_session<F>(mut visit: F) -> Result<()>
where
    F: FnMut(&str, &IAudioSessionControl2, &ISimpleAudioVolume),
{
    // SAFETY: COM is initialized by the caller, and the CLSID/IID pair comes
    // from the windows crate bindings.
    let device_enumerator: IMMDeviceEnumerator = unsafe {
        CoCreateInstance(
            &MMDeviceEnumerator,
            None::<&windows::core::IUnknown>,
            CLSCTX_ALL,
        )?
    };

    // SAFETY: `device_enumerator` is a valid COM interface. Only active render
    // endpoints are requested.
    let devices = unsafe { device_enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)? };

    // SAFETY: `devices` is a valid COM interface.
    let device_count = unsafe { devices.GetCount()? };

    for device_index in 0..device_count {
        // SAFETY: `device_index` is in `0..device_count`, as reported by the
        // device collection.
        let device = match unsafe { devices.Item(device_index) } {
            Ok(device) => device,
            Err(_) => continue,
        };

        let device_id = match device_id_for(&device) {
            Ok(device_id) => device_id,
            Err(_) => continue,
        };

        // SAFETY: `device` is a valid COM interface; `Activate` returns the
        // session manager for this endpoint.
        let session_manager: IAudioSessionManager2 =
            match unsafe { device.Activate(CLSCTX_ALL, None) } {
                Ok(session_manager) => session_manager,
                Err(_) => continue,
            };

        // SAFETY: `session_manager` is a valid COM interface.
        let session_enumerator = match unsafe { session_manager.GetSessionEnumerator() } {
            Ok(session_enumerator) => session_enumerator,
            Err(_) => continue,
        };

        // SAFETY: `session_enumerator` is a valid COM interface.
        let session_count = match unsafe { session_enumerator.GetCount() } {
            Ok(session_count) => session_count,
            Err(_) => continue,
        };

        for session_index in 0..session_count {
            // SAFETY: `session_index` is in `0..session_count`, as reported by
            // the session enumerator.
            let control = match unsafe { session_enumerator.GetSession(session_index) } {
                Ok(control) => control,
                Err(_) => continue,
            };

            let control2: IAudioSessionControl2 = match control.cast() {
                Ok(control2) => control2,
                Err(_) => continue,
            };
            let volume_control: ISimpleAudioVolume = match control.cast() {
                Ok(volume_control) => volume_control,
                Err(_) => continue,
            };

            visit(&device_id, &control2, &volume_control);
        }
    }

    Ok(())
}

/// Runs `visit` for every session whose executable matches `exe_name`.
fn for_each_matching_session<F>(exe_name: &str, mut visit: F) -> Result<()>
where
    F: FnMut(&ISimpleAudioVolume),
{
    for_each_session(|_device_id, control2, volume_control| {
        // SAFETY: `control2` is a valid COM interface.
        let pid = match unsafe { control2.GetProcessId() } {
            Ok(pid) => pid,
            Err(_) => return,
        };

        if exe_matches(&exe_name_for_pid(pid), exe_name) {
            visit(volume_control);
        }
    })
}

/// Returns whether two executable names match case-insensitively, ignoring
/// surrounding whitespace.
fn exe_matches(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// Returns the endpoint id of `device`.
pub(crate) fn device_id_for(device: &IMMDevice) -> Result<String> {
    // SAFETY: `device` is a valid COM interface. On success `GetId` returns a
    // null-terminated string allocated with `CoTaskMemAlloc`.
    let raw_id = unsafe { device.GetId()? };

    if raw_id.is_null() {
        return Err(AudioError::Other("audio endpoint id is null".to_owned()));
    }

    // SAFETY: `raw_id` points to a null-terminated UTF-16 string allocated by
    // `GetId`.
    let result = unsafe { raw_id.to_string() };
    // SAFETY: `raw_id` was allocated with `CoTaskMemAlloc` by `GetId` and is
    // freed exactly once here, after it has been copied into a `String`.
    unsafe { CoTaskMemFree(Some(raw_id.0 as *const core::ffi::c_void)) };

    result.map_err(|error| AudioError::Other(error.to_string()))
}

/// Returns the executable file name for `pid`, or an empty string when the
/// process cannot be opened or queried.
pub(crate) fn exe_name_for_pid(pid: u32) -> String {
    file_name_from_path(&exe_path_for_pid(pid))
}

/// Returns the full executable path for `pid`, or an empty string when the
/// process cannot be opened or queried.
fn exe_path_for_pid(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }

    // SAFETY: The requested access is limited to querying process information,
    // and the handle is closed below.
    let process = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(process) => process,
        Err(_) => return String::new(),
    };

    // Large enough for the maximum Windows path length.
    let mut buffer = vec![0u16; 32 * 1024];
    let mut size = buffer.len() as u32;

    // SAFETY: `buffer` is writable for `size` UTF-16 code units and `process`
    // is a valid handle returned by `OpenProcess`.
    let query_result = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut size,
        )
    };

    // SAFETY: `process` is still open and is closed exactly once here.
    let _ = unsafe { CloseHandle(process) };

    if query_result.is_err() {
        return String::new();
    }

    String::from_utf16_lossy(&buffer[..size as usize])
}

/// Extracts the file name from a Windows or Unix-style path.
fn file_name_from_path(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or(path).to_string()
}

#[cfg(test)]
mod tests {
    use super::{exe_matches, file_name_from_path};

    #[test]
    fn extracts_name_from_windows_path() {
        assert_eq!(
            file_name_from_path(r"C:\Program Files\Brave\brave.exe"),
            "brave.exe"
        );
    }

    #[test]
    fn extracts_name_from_forward_slash_path() {
        assert_eq!(
            file_name_from_path("C:/Program Files/Brave/brave.exe"),
            "brave.exe"
        );
    }

    #[test]
    fn extracts_name_from_mixed_separators() {
        assert_eq!(
            file_name_from_path(r"C:/Program Files\Brave/brave.exe"),
            "brave.exe"
        );
    }

    #[test]
    fn keeps_bare_file_name() {
        assert_eq!(file_name_from_path("brave.exe"), "brave.exe");
    }

    #[test]
    fn keeps_unicode_file_name() {
        assert_eq!(file_name_from_path(r"C:\Tools\música.exe"), "música.exe");
    }

    #[test]
    fn exe_matches_case_insensitively() {
        assert!(exe_matches("BRAVE.EXE", "brave.exe"));
        assert!(exe_matches("Brave.Exe", "bRaVe.eXe"));
    }

    #[test]
    fn exe_matches_ignores_surrounding_whitespace() {
        assert!(exe_matches("  brave.exe\t", "\nbrave.exe "));
    }

    #[test]
    fn exe_matches_combines_whitespace_and_case() {
        assert!(exe_matches(" Steam.EXE ", "steam.exe"));
    }

    #[test]
    fn exe_matches_rejects_different_names() {
        assert!(!exe_matches("brave.exe", "steam.exe"));
    }

    #[test]
    fn exe_matches_rejects_empty_and_non_empty() {
        assert!(!exe_matches("   ", "brave.exe"));
        assert!(!exe_matches("", "brave.exe"));
    }

    #[test]
    fn exe_matches_accepts_two_empty_names() {
        assert!(exe_matches("", "   "));
    }
}
