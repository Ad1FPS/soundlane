//! Reads the Windows app theme preference.
//!
//! Windows stores whether apps should use the light theme as a DWORD under the
//! current user's `Themes\Personalize` key. Only the current user is relevant,
//! so no administrator rights are needed.

use windows::core::PCWSTR;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
    REG_DWORD, REG_VALUE_TYPE,
};

/// Per-user key that stores the app and taskbar theme preferences.
const PERSONALIZE_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
/// Value name storing `1` for light app windows and `0` for dark ones.
const APPS_USE_LIGHT_THEME: &str = "AppsUseLightTheme";
/// Value name storing `1` for a light taskbar and `0` for a dark one.
const SYSTEM_USES_LIGHT_THEME: &str = "SystemUsesLightTheme";

/// Converts a string into a null-terminated UTF-16 buffer.
fn to_wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Owned registry key handle that is always closed on drop.
struct RegKey(HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an open registry key owned by this guard, and it
        // is closed exactly once here.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// Returns whether the Windows app theme is currently the light theme.
///
/// Returns `false` on any error, including a missing key, a missing value, or a
/// value that is not a `REG_DWORD`.
pub fn system_uses_light_theme() -> bool {
    read_light_theme_flag(APPS_USE_LIGHT_THEME)
}

/// Returns whether the Windows taskbar currently uses its light theme.
///
/// This follows the taskbar setting rather than the app setting, so it matches
/// the background the tray icon is drawn on. Returns `false` on any error.
pub fn system_taskbar_uses_light_theme() -> bool {
    read_light_theme_flag(SYSTEM_USES_LIGHT_THEME)
}

/// Reads one `1`/`0` DWORD under the current user's `Personalize` key.
fn read_light_theme_flag(value: &str) -> bool {
    let subkey = to_wide(PERSONALIZE_KEY_PATH);
    let mut key = HKEY::default();

    // SAFETY: `subkey` is a null-terminated wide string that stays alive for
    // the duration of the call, and `key` is a valid out-parameter.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_QUERY_VALUE,
            &mut key,
        )
    };
    if status != ERROR_SUCCESS {
        return false;
    }
    let key = RegKey(key);

    let value_name = to_wide(value);
    let mut value_type = REG_VALUE_TYPE::default();
    let mut data: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;

    // SAFETY: `key` is an open key with `KEY_QUERY_VALUE`, `value_name` is a
    // null-terminated wide string that stays alive for the call, and the
    // out-parameters point at storage large enough for a DWORD.
    let status = unsafe {
        RegQueryValueExW(
            key.0,
            PCWSTR(value_name.as_ptr()),
            None,
            Some(&mut value_type),
            Some((&mut data as *mut u32).cast::<u8>()),
            Some(&mut size),
        )
    };

    status == ERROR_SUCCESS && value_type == REG_DWORD && data == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_theme_query_never_panics() {
        // The result depends on the machine's current setting; the contract
        // that matters here is that any failure is reported as dark.
        let _ = system_uses_light_theme();
    }

    #[test]
    fn taskbar_theme_query_never_panics() {
        // As above: only the no-panic and false-on-error contract is portable.
        let _ = system_taskbar_uses_light_theme();
    }
}
