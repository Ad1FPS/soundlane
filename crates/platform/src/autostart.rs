//! Per-user auto-start registration in the Windows registry.
//!
//! Only the current user's `Run` key is used, so no administrator rights are
//! required. Values written here are ordinary `REG_SZ` values named after the
//! application.

use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE,
    REG_SAM_FLAGS, REG_SZ, REG_VALUE_TYPE,
};

use crate::error::{PlatformError, Result};

/// The per-user registry key that Windows runs at logon.
const RUN_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Run value name used by this build.
pub const APP_NAME: &str = "Soundlane";

/// Run value name used before the product rename.
pub const LEGACY_APP_NAME: &str = "RustSoundMixer";

/// Converts a string into a null-terminated UTF-16 buffer.
fn to_wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Converts a raw Win32 status code into the crate error type.
fn win32_error(status: WIN32_ERROR) -> PlatformError {
    PlatformError::Windows(windows::core::Error::from_hresult(
        windows::core::HRESULT::from_win32(status.0),
    ))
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

/// Opens the current user's `Run` key with the requested access.
///
/// Returns `Ok(None)` when the key does not exist.
fn open_run_key(access: REG_SAM_FLAGS) -> Result<Option<RegKey>> {
    let subkey = to_wide(RUN_KEY_PATH);
    let mut key = HKEY::default();

    // SAFETY: `subkey` is a null-terminated wide string that stays alive for
    // the duration of the call, and `key` is a valid out-parameter.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            access,
            &mut key,
        )
    };

    if status == ERROR_SUCCESS {
        Ok(Some(RegKey(key)))
    } else if status == ERROR_FILE_NOT_FOUND {
        Ok(None)
    } else {
        Err(win32_error(status))
    }
}

/// Creates (or opens) the current user's `Run` key for writing values.
fn create_run_key() -> Result<RegKey> {
    let subkey = to_wide(RUN_KEY_PATH);
    let mut key = HKEY::default();

    // SAFETY: `subkey` is a null-terminated wide string that stays alive for
    // the duration of the call, `key` is a valid out-parameter, and passing
    // null for the class and security attributes is permitted by the API.
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
    };

    if status == ERROR_SUCCESS {
        Ok(RegKey(key))
    } else {
        Err(win32_error(status))
    }
}

/// Encodes a string as the bytes of a null-terminated UTF-16LE `REG_SZ` value.
fn encode_wide_bytes(value: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(value.len().saturating_mul(2).saturating_add(2));
    for unit in to_wide(value) {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

/// Reads the `Run` value named `app_name`.
///
/// Returns `Ok(None)` when the value does not exist or is not a string.
fn read_run_value(app_name: &str) -> Result<Option<String>> {
    let Some(key) = open_run_key(KEY_QUERY_VALUE)? else {
        return Ok(None);
    };

    let value_name = to_wide(app_name);
    let mut value_type = REG_VALUE_TYPE::default();
    let mut size = 0u32;

    // SAFETY: `key` is an open key, `value_name` is a null-terminated wide
    // string that stays alive for the call, and the out-parameters are valid.
    let status = unsafe {
        RegQueryValueExW(
            key.0,
            PCWSTR(value_name.as_ptr()),
            None,
            Some(&mut value_type),
            None,
            Some(&mut size),
        )
    };

    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if status != ERROR_SUCCESS {
        return Err(win32_error(status));
    }
    if value_type != REG_SZ {
        return Ok(None);
    }

    let mut data = vec![0u8; size as usize];

    // SAFETY: `data` has exactly `size` bytes of capacity, and the API writes
    // at most `size` bytes into it.
    let status = unsafe {
        RegQueryValueExW(
            key.0,
            PCWSTR(value_name.as_ptr()),
            None,
            Some(&mut value_type),
            Some(data.as_mut_ptr()),
            Some(&mut size),
        )
    };

    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if status != ERROR_SUCCESS {
        return Err(win32_error(status));
    }

    data.truncate(size as usize);
    let units: Vec<u16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|&unit| unit != 0)
        .collect();

    Ok(Some(String::from_utf16_lossy(&units)))
}

/// Builds the command line stored in the `Run` value.
///
/// The executable path is always quoted so that paths containing spaces are
/// handled correctly. When `args` is empty no trailing space is added.
pub fn build_command_line(exe_path: &Path, args: &str) -> String {
    let quoted = format!("\"{}\"", exe_path.display());
    if args.is_empty() {
        quoted
    } else {
        format!("{quoted} {args}")
    }
}

/// Registers the application to start at logon for the current user.
pub fn set_autostart(app_name: &str, exe_path: &Path, args: &str) -> Result<()> {
    let command_line = build_command_line(exe_path, args);
    let key = create_run_key()?;
    let value_name = to_wide(app_name);
    let data = encode_wide_bytes(&command_line);

    // SAFETY: `key` is an open key with `KEY_SET_VALUE`, `value_name` is a
    // null-terminated wide string that stays alive for the call, and `data`
    // contains a complete null-terminated UTF-16LE string.
    let status = unsafe {
        RegSetValueExW(
            key.0,
            PCWSTR(value_name.as_ptr()),
            None,
            REG_SZ,
            Some(&data),
        )
    };

    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(win32_error(status))
    }
}

/// Removes the application's logon registration.
///
/// A missing value (or a missing `Run` key) is not treated as an error.
pub fn remove_autostart(app_name: &str) -> Result<()> {
    let Some(key) = open_run_key(KEY_SET_VALUE)? else {
        return Ok(());
    };

    let value_name = to_wide(app_name);

    // SAFETY: `key` is an open key with `KEY_SET_VALUE` and `value_name` is a
    // null-terminated wide string that stays alive for the call.
    let status = unsafe { RegDeleteValueW(key.0, PCWSTR(value_name.as_ptr())) };

    if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(win32_error(status))
    }
}

/// Returns whether the application is currently registered to start at logon.
pub fn is_autostart_enabled(app_name: &str) -> Result<bool> {
    Ok(read_run_value(app_name)?.is_some())
}

/// What a startup autostart migration should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyMigration {
    /// No old registration exists; there is nothing to do.
    None,
    /// The old registration exists without a new one: move it forward.
    Move,
    /// Both exist: the new value wins, so only the old one is removed.
    DropLegacy,
}

/// Decides how to handle a pre-rename autostart value.
///
/// Pure so the policy can be tested without touching the registry.
pub fn migration_plan(legacy_present: bool, new_present: bool) -> LegacyMigration {
    match (legacy_present, new_present) {
        (false, _) => LegacyMigration::None,
        (true, true) => LegacyMigration::DropLegacy,
        (true, false) => LegacyMigration::Move,
    }
}

/// Moves an old `RustSoundMixer` Run value to [`APP_NAME`].
///
/// The new value points at `exe_path` with `args`, matching what the settings
/// toggle writes, so a stale executable path in the old entry is not preserved.
pub fn migrate_legacy_autostart(exe_path: &Path, args: &str) -> Result<LegacyMigration> {
    let plan = migration_plan(
        read_run_value(LEGACY_APP_NAME)?.is_some(),
        read_run_value(APP_NAME)?.is_some(),
    );
    match plan {
        LegacyMigration::None => {}
        LegacyMigration::DropLegacy => remove_autostart(LEGACY_APP_NAME)?,
        LegacyMigration::Move => {
            set_autostart(APP_NAME, exe_path, args)?;
            remove_autostart(LEGACY_APP_NAME)?;
        }
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_command_line_quotes_the_executable() {
        assert_eq!(
            build_command_line(Path::new(r"C:\Windows\System32\notepad.exe"), ""),
            r#""C:\Windows\System32\notepad.exe""#
        );
    }

    #[test]
    fn build_command_line_keeps_spaces_inside_quotes() {
        assert_eq!(
            build_command_line(Path::new(r"C:\Program Files\Mixer\mixer.exe"), ""),
            r#""C:\Program Files\Mixer\mixer.exe""#
        );
    }

    #[test]
    fn build_command_line_has_no_trailing_space_without_args() {
        let command = build_command_line(Path::new(r"C:\app.exe"), "");
        assert!(!command.ends_with(' '));
        assert_eq!(command, r#""C:\app.exe""#);
    }

    #[test]
    fn build_command_line_appends_args_with_spaces() {
        assert_eq!(
            build_command_line(Path::new(r"C:\app.exe"), r#"--profile "Work Laptop""#),
            r#""C:\app.exe" --profile "Work Laptop""#
        );
    }

    /// Removes the test value on drop, including when an assertion fails.
    struct CleanupGuard(String);

    impl Drop for CleanupGuard {
        fn drop(&mut self) {
            let _ = remove_autostart(&self.0);
        }
    }

    /// `HRESULT_FROM_WIN32(ERROR_ACCESS_DENIED)`.
    const ACCESS_DENIED_HRESULT: i32 = 0x8007_0005_u32 as i32;

    fn is_access_denied(error: &PlatformError) -> bool {
        matches!(
            error,
            PlatformError::Windows(win) if win.code().0 == ACCESS_DENIED_HRESULT
        )
    }

    #[test]
    fn migration_plan_ignores_a_missing_legacy_value() {
        assert_eq!(migration_plan(false, false), LegacyMigration::None);
        assert_eq!(migration_plan(false, true), LegacyMigration::None);
    }

    #[test]
    fn migration_plan_moves_a_legacy_value() {
        assert_eq!(migration_plan(true, false), LegacyMigration::Move);
    }

    #[test]
    fn migration_plan_drops_the_legacy_value_when_the_new_one_exists() {
        assert_eq!(migration_plan(true, true), LegacyMigration::DropLegacy);
    }

    #[test]
    fn autostart_round_trip() {
        let app_name = format!("SoundlaneTest-{}", std::process::id());
        let _cleanup = CleanupGuard(app_name.clone());
        let exe_path = Path::new(r"C:\Windows\System32\notepad.exe");
        let args = "--minimized";
        let expected = build_command_line(exe_path, args);

        if let Err(error) = set_autostart(&app_name, exe_path, args) {
            // Some sandboxed environments deny writes to the user's registry
            // hive. There is nothing to assert or clean up in that case.
            if is_access_denied(&error) {
                eprintln!(
                    "skipping live autostart round trip: registry writes are denied here: {error}"
                );
                return;
            }
            panic!("set autostart value: {error}");
        }

        assert!(
            is_autostart_enabled(&app_name).expect("query autostart value"),
            "value should be enabled after set"
        );
        assert_eq!(
            read_run_value(&app_name)
                .expect("read back autostart value")
                .as_deref(),
            Some(expected.as_str())
        );

        remove_autostart(&app_name).expect("remove autostart value");
        assert!(
            !is_autostart_enabled(&app_name).expect("query removed autostart value"),
            "value should be disabled after removal"
        );
    }
}
