//! Verifies that the release executable embeds icon resource 1.
//!
//! The executable is mapped as a data file, so neither a window nor the GUI is
//! needed: Win32 resolves `MAKEINTRESOURCEW(1)` directly from the image.
//!
//! Usage: `cargo run -p mixer-platform --example icon_from_exe [exe-path]`

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HMODULE};
use windows::Win32::UI::WindowsAndMessaging::{LoadImageW, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED};

/// `LOAD_LIBRARY_AS_DATAFILE`: map the file as data instead of executing it.
const LOAD_LIBRARY_AS_DATAFILE: u32 = 0x0000_0002;
/// `LOAD_LIBRARY_AS_IMAGE_RESOURCE`: let `LoadImageW` resolve resources.
const LOAD_LIBRARY_AS_IMAGE_RESOURCE: u32 = 0x0000_0020;

// `LoadLibraryExW` lives in the windows crate's `Win32_System_LibraryLoader`
// feature, which this crate does not enable. Declare the two kernel32 entry
// points locally instead of widening the feature set for one example.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(file_name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
    fn GetLastError() -> u32;
}

fn main() -> ExitCode {
    let path = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"target\release\soundlane.exe"));
    match verify(&path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("FAILED: {message}");
            ExitCode::FAILURE
        }
    }
}

fn verify(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err(format!(
            "{} does not exist; run `cargo build --release -p soundlane` first",
            path.display()
        ));
    }
    let canonical = path
        .canonicalize()
        .map_err(|error| format!("could not resolve {}: {error}", path.display()))?;
    let wide: Vec<u16> = canonical
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `wide` is null-terminated and outlives the call. The flags map
    // the image as data, so no code from the executable runs.
    let raw_module = unsafe {
        LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE,
        )
    };
    if raw_module.is_null() {
        // SAFETY: No preconditions; reads the calling thread's last error.
        let error = unsafe { GetLastError() };
        return Err(format!(
            "LoadLibraryExW({}) failed: {error} (0x{error:08X})",
            canonical.display()
        ));
    }

    let module = HMODULE(raw_module);
    let result = load_icon(module);
    // SAFETY: `module` was returned by LoadLibraryExW and is still loaded.
    unsafe {
        FreeLibrary(module.0);
    }
    result
}

fn load_icon(module: HMODULE) -> Result<(), String> {
    let instance = HINSTANCE(module.0);
    // SAFETY: `instance` is the mapped executable and 1 is a numeric resource
    // id. LR_SHARED keeps the icon alive even after the module is unmapped.
    match unsafe {
        LoadImageW(
            Some(instance),
            PCWSTR(std::ptr::without_provenance(1)),
            IMAGE_ICON,
            32,
            32,
            LR_DEFAULTCOLOR | LR_SHARED,
        )
    } {
        Ok(icon) => {
            assert!(!icon.is_invalid(), "LoadImageW returned an invalid handle");
            println!(
                "OK: loaded icon resource 1 at 32x32 from the release executable (HICON {:?})",
                icon.0
            );
            Ok(())
        }
        Err(error) => Err(format!(
            "LoadImageW(MAKEINTRESOURCEW(1), 32x32) failed: {error}"
        )),
    }
}
