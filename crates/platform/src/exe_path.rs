//! Finding executable paths for applications that are not currently running.
//!
//! Groups only store executable names. The audio-session lookup can
//! fill in paths for running apps, but applications that are not running
//! still need to be found on disk. This module searches the same places
//! Windows uses, in a deliberately cheap-to-expensive order:
//!
//! 1. `App Paths` registry entries.
//! 2. Start Menu shortcuts, by resolving their targets.
//! 3. Uninstall registry entries (`DisplayIcon` and `InstallLocation`).
//! 4. Shallow directory searches under the common install roots.
//!
//! Packaged applications often expose an unreadable reparse-point stub under
//! `WindowsApps`. Such files are skipped by [`find_exe_path`]; the icon service
//! can fall back to a matching Start Menu shortcut through
//! [`find_shortcut_icon`].

use std::ffi::OsStr;
use std::fs::{self, File};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, RPC_E_CHANGED_MODE};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_READ, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink, SLGP_RAWPATH};

/// Registry subkey that stores one executable per application.
const APP_PATHS_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\App Paths";
/// Uninstall keys for 64-bit and 32-bit (WOW64) views of the registry.
const UNINSTALL_KEYS: [&str; 2] = [
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
    r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
];
/// Start Menu folders are searched this many directories deep.
const START_MENU_MAX_DEPTH: usize = 4;
/// `%LOCALAPPDATA%\Programs` and Program Files are searched this deep.
const INSTALL_ROOT_MAX_DEPTH: usize = 3;
/// `%LOCALAPPDATA%` itself is only searched two levels deep, to avoid walking
/// the whole user profile (which contains large unrelated trees).
const LOCALAPPDATA_MAX_DEPTH: usize = 2;
/// Maximum size of a registry string read from the shell keys.
const MAX_REGISTRY_STRING_BYTES: u32 = 64 * 1024;

/// Finds a readable executable named `process_name`, case-insensitively.
///
/// The registry is searched first, then Start Menu shortcuts, then uninstall
/// entries, and finally the common installation directories. Files that exist
/// but cannot be opened for reading (for example packaged-app stubs under
/// `WindowsApps`) are ignored. Returns `None` when no readable matching file is
/// found.
pub fn find_exe_path(process_name: &str) -> Option<PathBuf> {
    let name = process_name.trim();
    if name.is_empty() {
        return None;
    }

    if let Some(path) = app_paths_lookup(name) {
        return Some(path);
    }
    if let Some(path) = start_menu_target_lookup(name) {
        return Some(path);
    }
    if let Some(path) = uninstall_lookup(name) {
        return Some(path);
    }
    shallow_directory_lookup(name)
}

/// Finds the Start Menu shortcut that should supply the icon for `process_name`.
///
/// Matching ignores the executable extension and the packaging suffixes
/// `.Client` and `.WinUI`, so `Emby.Client.WinUI.exe` matches `Emby.lnk`.
/// Returns the shortcut's icon location when it points at a readable file, then
/// its target executable, and finally the shortcut itself. The shortcut itself
/// is still useful because the shell can extract its cached icon even when the
/// packaged target is unreadable.
pub fn find_shortcut_icon(process_name: &str) -> Option<PathBuf> {
    find_shortcut_icon_candidates(process_name)
        .into_iter()
        .next()
}

/// Returns every usable icon source for the matching Start Menu shortcut.
///
/// The order is icon location, target executable, then the shortcut itself.
/// Callers that can retry extraction should try each candidate in turn.
pub fn find_shortcut_icon_candidates(process_name: &str) -> Vec<PathBuf> {
    let Some(shortcut) = find_start_menu_shortcut(process_name) else {
        return Vec::new();
    };

    let mut candidates = Vec::new();
    if let Some(info) = resolve_shortcut(&shortcut) {
        if let Some(icon) = info.icon.filter(|path| readable_file(path)) {
            candidates.push(icon);
        }
        if let Some(target) = info.target.filter(|path| readable_file(path)) {
            if !candidates.contains(&target) {
                candidates.push(target);
            }
        }
    }
    if readable_file(&shortcut) && !candidates.contains(&shortcut) {
        candidates.push(shortcut);
    }
    candidates
}

/// Reads an executable path from `HKCU`/`HKLM` `App Paths`.
fn app_paths_lookup(process_name: &str) -> Option<PathBuf> {
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        let subkey = format!("{APP_PATHS_KEY}\\{process_name}");
        let Some(key) = open_registry_key(root, &subkey, KEY_QUERY_VALUE) else {
            continue;
        };
        let Some(value) = read_registry_string(key.0, "") else {
            continue;
        };
        if let Some(path) = app_path_candidate(&value, process_name) {
            return Some(path);
        }
    }
    None
}

/// Resolves one registry `App Paths` default value into an existing executable.
fn app_path_candidate(value: &str, process_name: &str) -> Option<PathBuf> {
    let path = PathBuf::from(unquote(&expand_env_vars(value)));
    (file_name_matches(&path, process_name) && readable_file(&path)).then_some(path)
}

/// Walks the Start Menu shortcuts and returns a target matching the file name.
fn start_menu_target_lookup(process_name: &str) -> Option<PathBuf> {
    for shortcut in start_menu_shortcuts() {
        let Some(info) = resolve_shortcut(&shortcut) else {
            continue;
        };
        let Some(target) = info.target else {
            continue;
        };
        if file_name_matches(&target, process_name) && readable_file(&target) {
            return Some(target);
        }
    }
    None
}

/// Walks the Start Menu shortcuts and returns one whose name matches the
/// process name stem.
fn find_start_menu_shortcut(process_name: &str) -> Option<PathBuf> {
    let wanted = process_stem(process_name);
    if wanted.is_empty() {
        return None;
    }
    start_menu_shortcuts().into_iter().find(|shortcut| {
        shortcut
            .file_stem()
            .and_then(OsStr::to_str)
            .is_some_and(|stem| process_stem(stem) == wanted)
    })
}

/// Searches uninstall entries for a `DisplayIcon` or `InstallLocation`.
fn uninstall_lookup(process_name: &str) -> Option<PathBuf> {
    for uninstall_key in UNINSTALL_KEYS {
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            let Some(key) = open_registry_key(root, uninstall_key, KEY_READ) else {
                continue;
            };
            let mut index = 0;
            while let Some(subkey) = enumerate_subkey(key.0, index) {
                index += 1;

                let Some(entry) = open_registry_key(key.0, &subkey, KEY_QUERY_VALUE) else {
                    continue;
                };
                let display_icon = read_registry_string(entry.0, "DisplayIcon");
                let install_location = read_registry_string(entry.0, "InstallLocation");
                if let Some(path) = uninstall_candidate(
                    display_icon.as_deref(),
                    install_location.as_deref(),
                    process_name,
                ) {
                    return Some(path);
                }
            }
        }
    }
    None
}

/// Picks the first usable uninstall-registry candidate.
fn uninstall_candidate(
    display_icon: Option<&str>,
    install_location: Option<&str>,
    process_name: &str,
) -> Option<PathBuf> {
    if let Some(value) = display_icon {
        if let Some(path) = display_icon_candidate(value, process_name) {
            return Some(path);
        }
    }
    if let Some(value) = install_location {
        if let Some(path) = install_location_candidate(value, process_name) {
            return Some(path);
        }
    }
    None
}

/// Resolves a `DisplayIcon` value such as `"C:\Apps\a.exe",0`.
fn display_icon_candidate(value: &str, process_name: &str) -> Option<PathBuf> {
    let parsed = display_icon_path(value)?;
    let path = PathBuf::from(expand_env_vars(&parsed));
    (file_name_matches(&path, process_name) && readable_file(&path)).then_some(path)
}

/// Joins an `InstallLocation` with the process name and checks the result.
fn install_location_candidate(value: &str, process_name: &str) -> Option<PathBuf> {
    let location = unquote(&expand_env_vars(value));
    if location.is_empty() {
        return None;
    }
    child_named(Path::new(&location), process_name)
}

/// Searches the common installation roots with bounded recursion.
fn shallow_directory_lookup(process_name: &str) -> Option<PathBuf> {
    let mut roots = Vec::new();
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        let local_app_data = PathBuf::from(local_app_data);
        roots.push((local_app_data.join("Programs"), INSTALL_ROOT_MAX_DEPTH));
        roots.push((local_app_data, LOCALAPPDATA_MAX_DEPTH));
    }
    if let Some(program_files) = std::env::var_os("ProgramFiles") {
        roots.push((PathBuf::from(program_files), INSTALL_ROOT_MAX_DEPTH));
    }
    if let Some(program_files_x86) = std::env::var_os("ProgramFiles(x86)") {
        roots.push((PathBuf::from(program_files_x86), INSTALL_ROOT_MAX_DEPTH));
    }
    find_named_file_in_roots(&roots, process_name)
}

/// Searches each `(root, max_depth)` pair in order.
fn find_named_file_in_roots(roots: &[(PathBuf, usize)], process_name: &str) -> Option<PathBuf> {
    roots
        .iter()
        .find_map(|(root, max_depth)| find_named_file(root, *max_depth, process_name))
}

/// Looks for `process_name` in `dir` and its subdirectories up to `max_depth`.
///
/// `max_depth` counts directories below `dir`; zero still checks files directly
/// inside `dir`.
fn find_named_file(dir: &Path, max_depth: usize, process_name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut directories = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if file_name_matches(&path, process_name) && readable_file(&path) {
            return Some(path);
        }
        if max_depth > 0 {
            if let Ok(file_type) = entry.file_type() {
                if file_type.is_dir() && !file_type.is_symlink() {
                    directories.push(path);
                }
            }
        }
    }
    if max_depth == 0 {
        return None;
    }

    for directory in directories {
        if let Some(path) = find_named_file(&directory, max_depth - 1, process_name) {
            return Some(path);
        }
    }
    None
}

/// Returns a readable child whose file name matches case-insensitively.
fn child_named(dir: &Path, process_name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if file_name_matches(&path, process_name) && readable_file(&path) {
            return Some(path);
        }
    }
    None
}

/// Splits a `DisplayIcon` value into its path part.
///
/// Handles both quoted (`"C:\x\a.exe",0`) and unquoted (`C:\x\a.exe,-12`)
/// forms. A comma is only treated as an icon-index separator when everything
/// after it is an optionally negative integer, so paths containing commas are
/// preserved.
fn display_icon_path(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let path = rest[..end].trim();
        return (!path.is_empty()).then(|| path.to_string());
    }

    let mut path = trimmed;
    if let Some((prefix, suffix)) = trimmed.rsplit_once(',') {
        let suffix = suffix.trim();
        let digits = suffix.strip_prefix('-').unwrap_or(suffix);
        if !digits.is_empty() && digits.chars().all(|character| character.is_ascii_digit()) {
            path = prefix.trim();
        }
    }
    (!path.is_empty()).then(|| path.to_string())
}

/// Returns the executable stem used to compare a process with a shortcut name.
///
/// Lowercases the name and repeatedly removes `.exe`, `.client`, and `.winui`
/// suffixes, so `Emby.Client.WinUI.exe` becomes `emby`.
fn process_stem(name: &str) -> String {
    let mut stem = name.trim().to_lowercase();
    loop {
        let before = stem.clone();
        for suffix in [".exe", ".client", ".winui"] {
            if let Some(stripped) = stem.strip_suffix(suffix) {
                stem = stripped.to_string();
            }
        }
        if stem == before {
            break;
        }
    }
    stem.trim_end_matches('.').to_string()
}

/// Expands `%VAR%` references in a registry or shortcut string.
fn expand_env_vars(value: &str) -> String {
    let mut expanded = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find('%') {
        let after_start = &rest[start + 1..];
        let Some(end) = after_start.find('%') else {
            break;
        };
        let variable = &after_start[..end];
        let Some(replacement) = std::env::var_os(variable) else {
            expanded.push_str(&rest[..=start]);
            rest = after_start;
            continue;
        };
        expanded.push_str(&rest[..start]);
        expanded.push_str(&replacement.to_string_lossy());
        rest = &after_start[end + 1..];
    }
    expanded.push_str(rest);
    expanded
}

/// Removes one pair of surrounding double quotes and trims whitespace.
fn unquote(value: &str) -> String {
    let trimmed = value.trim();
    trimmed
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

/// Whether `path` names a file called `process_name`, case-insensitively.
fn file_name_matches(path: &Path, process_name: &str) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.to_lowercase() == process_name.trim().to_lowercase())
}

/// Whether `path` is a file that can actually be opened for reading.
fn readable_file(path: &Path) -> bool {
    path.is_file() && File::open(path).is_ok()
}

/// Converts a string into a null-terminated UTF-16 buffer.
fn to_wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Decodes a null-terminated or fixed-size UTF-16 buffer into a path.
fn wide_buffer_to_path(buffer: &[u16]) -> Option<PathBuf> {
    let length = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..length]);
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(PathBuf::from(expand_env_vars(text)))
    }
}

/// Owned registry key handle that is always closed on drop.
pub(crate) struct RegKey(pub(crate) HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an open registry key owned by this guard and is
        // closed exactly once here.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// Opens a registry key under `root`.
pub(crate) fn open_registry_key(
    root: HKEY,
    subkey: &str,
    flags: windows::Win32::System::Registry::REG_SAM_FLAGS,
) -> Option<RegKey> {
    let subkey = to_wide(subkey);
    let mut key = HKEY::default();
    // SAFETY: `subkey` is a null-terminated wide string that stays alive for
    // the call, and `key` is a valid out-parameter.
    let status = unsafe { RegOpenKeyExW(root, PCWSTR(subkey.as_ptr()), None, flags, &mut key) };
    (status == ERROR_SUCCESS).then_some(RegKey(key))
}

/// Reads a string value from an open registry key.
pub(crate) fn read_registry_string(key: HKEY, value_name: &str) -> Option<String> {
    let value_name = to_wide(value_name);
    let mut value_type = REG_VALUE_TYPE::default();
    let mut size = 0u32;

    // SAFETY: `key` is open, `value_name` is null-terminated, and the remaining
    // out-parameters point at valid local storage. `None` data requests the
    // required byte length without writing anything.
    let status = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(value_name.as_ptr()),
            None,
            Some(&mut value_type),
            None,
            Some(&mut size),
        )
    };
    if status != ERROR_SUCCESS
        || size == 0
        || size > MAX_REGISTRY_STRING_BYTES
        || (value_type != REG_SZ && value_type != REG_EXPAND_SZ)
    {
        return None;
    }

    let mut data = vec![0u8; size as usize];
    let mut read_size = size;
    // SAFETY: `data` has exactly `size` bytes, which is the length reported by
    // the first query, and `read_size` is a valid in/out length.
    let status = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(value_name.as_ptr()),
            None,
            Some(&mut value_type),
            Some(data.as_mut_ptr()),
            Some(&mut read_size),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }

    let units: Vec<u16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    let length = units
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(units.len());
    let text = String::from_utf16_lossy(&units[..length]);
    Some(if value_type == REG_EXPAND_SZ {
        expand_env_vars(&text)
    } else {
        text
    })
}

/// Returns one subkey name of `key`, or `None` by the end of the enumeration.
pub(crate) fn enumerate_subkey(key: HKEY, index: u32) -> Option<String> {
    let mut buffer = [0u16; 512];
    let mut length = buffer.len() as u32;
    // SAFETY: `key` is open for reading, `buffer` has room for `length` UTF-16
    // units, and the other optional out-parameters are omitted.
    let status = unsafe {
        RegEnumKeyExW(
            key,
            index,
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut length,
            None,
            None,
            None,
            None,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    Some(String::from_utf16_lossy(&buffer[..length as usize]))
}

/// One resolved Start Menu shortcut.
struct ShortcutInfo {
    target: Option<PathBuf>,
    icon: Option<PathBuf>,
}

/// Loads a `.lnk` file with `IShellLinkW` and returns its target and icon.
fn resolve_shortcut(shortcut: &Path) -> Option<ShortcutInfo> {
    let _com = ComInitGuard::new()?;
    let wide_path: Vec<u16> = shortcut
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `ShellLink` is a registered COM class and COM is initialized for
    // this thread by the guard above.
    let link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let persist: IPersistFile = link.cast().ok()?;

    // SAFETY: `persist` is a valid interface and `wide_path` is a
    // null-terminated path that outlives the call.
    unsafe { persist.Load(PCWSTR(wide_path.as_ptr()), STGM_READ) }.ok()?;

    let mut target_buffer = [0u16; 1024];
    // SAFETY: `link` is a loaded shell link, the buffer is writable, and a null
    // `WIN32_FIND_DATAW` is allowed.
    let target = unsafe {
        link.GetPath(
            &mut target_buffer,
            std::ptr::null_mut(),
            SLGP_RAWPATH.0 as u32,
        )
    }
    .ok()
    .and_then(|()| wide_buffer_to_path(&target_buffer));

    let mut icon_buffer = [0u16; 1024];
    let mut icon_index = 0i32;
    // SAFETY: `link` is loaded and both out-parameters are valid stack values.
    let icon = unsafe { link.GetIconLocation(&mut icon_buffer, &mut icon_index) }
        .ok()
        .and_then(|()| wide_buffer_to_path(&icon_buffer));

    Some(ShortcutInfo { target, icon })
}

/// Returns every `.lnk` file under the two Start Menu program folders.
fn start_menu_shortcuts() -> Vec<PathBuf> {
    let mut shortcuts = Vec::new();
    for root in start_menu_roots() {
        collect_shortcuts(&root, 0, START_MENU_MAX_DEPTH, &mut shortcuts);
    }
    shortcuts
}

/// Returns the per-user and all-users Start Menu program folders.
fn start_menu_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(app_data) = std::env::var_os("APPDATA") {
        roots.push(PathBuf::from(app_data).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Some(program_data) = std::env::var_os("PROGRAMDATA") {
        roots.push(PathBuf::from(program_data).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    roots
}

/// Recursively collects shortcuts without following directory reparse points.
fn collect_shortcuts(dir: &Path, depth: usize, max_depth: usize, shortcuts: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            if depth < max_depth {
                collect_shortcuts(&path, depth + 1, max_depth, shortcuts);
            }
        } else if path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|extension| extension.eq_ignore_ascii_case("lnk"))
        {
            shortcuts.push(path);
        }
    }
}

/// Temporary COM initialization owned by one resolver call.
struct ComInitGuard {
    owns_initialization: bool,
}

impl ComInitGuard {
    fn new() -> Option<Self> {
        // SAFETY: `None` is an allowed reserved argument and the flags value is
        // one of the documented `COINIT_*` constants.
        let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if result == RPC_E_CHANGED_MODE {
            // COM is already initialized in another apartment model. This guard
            // did not acquire a reference and must not release one.
            return Some(Self {
                owns_initialization: false,
            });
        }
        result.ok().ok()?;
        Some(Self {
            owns_initialization: true,
        })
    }
}

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.owns_initialization {
            // SAFETY: The flag is set only after a successful `CoInitializeEx`
            // call whose reference this guard has not released yet.
            unsafe { CoUninitialize() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static FIXTURE_SEQUENCE: AtomicU32 = AtomicU32::new(0);

    /// Temporary fixture directory under `target/test-tmp`, removed on drop.
    struct Fixture {
        path: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let sequence = FIXTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-tmp")
                .join(format!(
                    "path-resolution-{}-{name}-{sequence}",
                    std::process::id()
                ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create fixture directory");
            Self { path }
        }

        fn file(&self, relative: &str) -> PathBuf {
            let path = self.path.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("create fixture parent");
            }
            fs::write(&path, b"fixture").expect("write fixture file");
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn display_icon_path_handles_quoted_unquoted_and_comma_paths() {
        assert_eq!(
            display_icon_path(r#""C:\Apps\Feishin.exe",0"#).as_deref(),
            Some(r"C:\Apps\Feishin.exe")
        );
        assert_eq!(
            display_icon_path(r"C:\Apps\Feishin.exe,0").as_deref(),
            Some(r"C:\Apps\Feishin.exe")
        );
        assert_eq!(
            display_icon_path(r"C:\Apps\Feishin.exe,-12").as_deref(),
            Some(r"C:\Apps\Feishin.exe")
        );
        assert_eq!(
            display_icon_path(r"C:\Apps\with,comma\app.exe").as_deref(),
            Some(r"C:\Apps\with,comma\app.exe")
        );
        assert_eq!(display_icon_path("   "), None);
        assert_eq!(display_icon_path(r#""C:\Apps\broken.exe"#), None);
    }

    #[test]
    fn display_icon_candidate_uses_existing_fixture_file() {
        let fixture = Fixture::new("display-icon");
        let executable = fixture.file("Feishin.exe");
        let value = format!("\"{}\",0", executable.display());

        assert_eq!(
            display_icon_candidate(&value, "feishin.EXE"),
            Some(executable)
        );
        assert_eq!(display_icon_candidate(&value, "other.exe"), None);
    }

    #[test]
    fn uninstall_candidate_falls_back_to_install_location() {
        let fixture = Fixture::new("install-location");
        let executable = fixture.file("Feishin.exe");

        assert_eq!(
            uninstall_candidate(
                Some(r#""C:\missing.exe",0"#),
                Some(&fixture.path.to_string_lossy()),
                "Feishin.exe"
            ),
            Some(executable)
        );
        assert_eq!(
            uninstall_candidate(None, Some(&fixture.path.to_string_lossy()), "missing.exe"),
            None
        );
    }

    #[test]
    fn uninstall_candidate_rejects_a_wrong_display_icon_name() {
        let fixture = Fixture::new("wrong-display-icon");
        let executable = fixture.file("other.exe");
        let value = format!("\"{}\",0", executable.display());

        assert_eq!(uninstall_candidate(Some(&value), None, "Feishin.exe"), None);
    }

    #[test]
    fn app_path_candidate_requires_matching_name_and_readable_file() {
        let fixture = Fixture::new("app-path");
        let executable = fixture.file("Brave.exe");

        assert_eq!(
            app_path_candidate(&executable.to_string_lossy(), "brave.exe"),
            Some(executable)
        );
        assert_eq!(
            app_path_candidate(&fixture.path.to_string_lossy(), "fixture"),
            None
        );
        assert_eq!(
            app_path_candidate(r"C:\missing\brave.exe", "brave.exe"),
            None
        );
    }

    #[test]
    fn shallow_search_finds_files_at_allowed_depths() {
        let fixture = Fixture::new("shallow-depth");
        let direct = fixture.file("Direct.exe");
        let nested = fixture.file("One/Two/Three/Nested.exe");

        assert_eq!(
            find_named_file_in_roots(
                &[(fixture.path.clone(), INSTALL_ROOT_MAX_DEPTH)],
                "direct.exe"
            ),
            Some(direct)
        );
        assert_eq!(
            find_named_file_in_roots(
                &[(fixture.path.clone(), INSTALL_ROOT_MAX_DEPTH)],
                "nested.exe"
            ),
            Some(nested)
        );
        assert_eq!(
            find_named_file_in_roots(&[(fixture.path.clone(), 2)], "nested.exe"),
            None
        );
    }

    #[test]
    fn shallow_search_matches_names_case_insensitively() {
        let fixture = Fixture::new("case-insensitive");
        let executable = fixture.file("CamelCase.EXE");

        assert_eq!(
            find_named_file_in_roots(&[(fixture.path.clone(), 0)], "camelcase.exe"),
            Some(executable)
        );
    }

    #[test]
    fn readable_file_rejects_directories_and_missing_files() {
        let fixture = Fixture::new("readable");
        fixture.file("present.exe");

        assert!(readable_file(&fixture.path.join("present.exe")));
        assert!(!readable_file(&fixture.path.join("missing.exe")));
        assert!(!readable_file(&fixture.path));
    }

    #[test]
    fn unreadable_files_are_skipped_like_windowsapps_stubs() {
        use std::os::windows::fs::OpenOptionsExt;

        let fixture = Fixture::new("unreadable");
        let locked = fixture.file("Locked.exe");
        // Share mode 0 makes the file impossible to open while the handle is
        // held, matching the access failure of packaged-app stubs.
        let _held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&locked)
            .expect("open fixture exclusively");

        assert!(!readable_file(&locked));
        assert_eq!(
            find_named_file_in_roots(&[(fixture.path.clone(), 0)], "locked.exe"),
            None
        );
    }

    #[test]
    fn process_stem_ignores_packaging_suffixes() {
        assert_eq!(process_stem("Emby.Client.WinUI.exe"), "emby");
        assert_eq!(process_stem("EMBY.EXE"), "emby");
        assert_eq!(process_stem("Feishin.exe"), "feishin");
        assert_eq!(process_stem("  Brave.EXE  "), "brave");
        assert_eq!(process_stem(""), "");
    }

    #[test]
    fn shortcut_names_match_normalized_process_stems() {
        let fixture = Fixture::new("shortcut-names");
        let emby = fixture.file("Emby.lnk");
        let feishin = fixture.file("Feishin.lnk");
        let other = fixture.file("Other.lnk");

        let stems: Vec<(PathBuf, String)> = [emby, feishin, other]
            .into_iter()
            .map(|path| {
                let stem = path
                    .file_stem()
                    .and_then(OsStr::to_str)
                    .unwrap_or_default()
                    .to_string();
                (path, process_stem(&stem))
            })
            .collect();

        assert_eq!(stems[0].1, process_stem("Emby.Client.WinUI.exe"));
        assert_eq!(stems[1].1, process_stem("Feishin.exe"));
        assert_ne!(stems[2].1, process_stem("Emby.Client.WinUI.exe"));
    }

    #[test]
    fn environment_expansion_leaves_unknown_variables_intact() {
        assert_eq!(expand_env_vars("plain"), "plain");
        assert_eq!(
            expand_env_vars("%SOUNDLANE_UNKNOWN_VAR%\\app.exe"),
            "%SOUNDLANE_UNKNOWN_VAR%\\app.exe"
        );
    }

    #[test]
    #[ignore = "writes a machine-specific resolution report to target/screenshots/path-resolution.txt"]
    fn writes_path_resolution_report() {
        let names = ["brave.exe", "Feishin.exe", "Emby.Client.WinUI.exe"];
        let mut report = String::new();
        report.push_str("Task 033 path resolution probe\n");
        report.push_str("Machine-specific; generated by the ignored platform test.\n\n");

        for name in names {
            let path = find_exe_path(name);
            let source = if app_paths_lookup(name).is_some() {
                "App Paths registry"
            } else if start_menu_target_lookup(name).is_some() {
                "Start Menu shortcut target"
            } else if uninstall_lookup(name).is_some() {
                "Uninstall registry"
            } else if shallow_directory_lookup(name).is_some() {
                "Shallow directory search"
            } else {
                "not found"
            };
            report.push_str(&format!("{name}: "));
            match path {
                Some(path) => {
                    report.push_str(&format!(
                        "{}\n  exe source: {source}\n  icon source: executable\n",
                        path.display()
                    ));
                }
                None => {
                    let shortcut = find_start_menu_shortcut(name);
                    let icon = find_shortcut_icon(name);
                    report.push_str("not found\n");
                    report.push_str(&format!(
                        "  shortcut: {}\n  icon source: {}\n",
                        shortcut
                            .as_ref()
                            .map_or_else(|| "none".to_string(), |path| path.display().to_string()),
                        icon.as_ref().map_or_else(
                            || "none (letter badge remains)".to_string(),
                            |path| path.display().to_string()
                        )
                    ));
                }
            }
            if let Some(shortcut_icon) = find_shortcut_icon(name) {
                let extracted = crate::icons::extract_icon(&shortcut_icon, 32).is_ok();
                report.push_str(&format!(
                    "  Start Menu icon fallback: {} (extract: {})\n",
                    shortcut_icon.display(),
                    if extracted { "ok" } else { "failed" }
                ));
            }
        }

        let report_path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/screenshots/path-resolution.txt");
        if let Some(parent) = report_path.parent() {
            fs::create_dir_all(parent).expect("create target/screenshots directory");
        }
        fs::write(&report_path, report).expect("write path resolution report");
    }
}
