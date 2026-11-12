//! Native window icon for the main window.
//!
//! Slint's software renderer on winit does not always forward the declarative
//! `Window.icon` property to the OS, so the main window also asks Win32 to load
//! icon resource 1 from the executable and assign it to both the large and
//! small window icons. The resource is embedded by the app's build script.

use std::ffi::c_void;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, HINSTANCE, HMODULE, HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, LoadIconW, LoadImageW, SendMessageW, ICON_BIG, ICON_SMALL, IMAGE_ICON,
    LR_DEFAULTCOLOR, LR_SHARED, SM_CXICON, SM_CXSMICON, WM_SETICON,
};

use crate::{PlatformError, Result};

/// Numeric identifier of the embedded icon resource.
///
/// This must stay in sync with the `1 ICON "<path>"` entry that
/// `crates/app/build.rs` writes into the executable's resource script.
const APP_ICON_RESOURCE_ID: usize = 1;

// `GetModuleHandleW` lives in the windows crate's `Win32_System_LibraryLoader`
// feature, which this crate does not enable. Declare the single kernel32 entry
// point locally rather than widening the feature set for one call.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(module_name: *const u16) -> *mut c_void;
}

/// Encodes a numeric resource id the way Windows' `MAKEINTRESOURCEW` does.
fn int_resource(id: usize) -> PCWSTR {
    PCWSTR(std::ptr::without_provenance(id))
}

/// Returns the module handle of the running executable.
///
/// An explicit module handle is required: `LoadImageW` with a null instance
/// means "OEM image or image file", not "the current executable", which makes
/// it fail with `ERROR_RESOURCE_TYPE_NOT_FOUND` for an embedded icon.
fn current_module() -> Result<HMODULE> {
    // SAFETY: A null module name asks for the module of the current process.
    let raw = unsafe { GetModuleHandleW(std::ptr::null()) };
    if raw.is_null() {
        return Err(windows::core::Error::from_thread().into());
    }
    Ok(HMODULE(raw))
}

/// Loads icon resource 1 at `size` pixels, falling back to `LoadIconW`.
///
/// `LoadIconW` ignores the requested size and returns the system-sized icon;
/// it only runs when `LoadImageW` could not produce a handle.
fn load_icon(module: HINSTANCE, size: i32) -> Option<HANDLE> {
    let resource = int_resource(APP_ICON_RESOURCE_ID);
    // SAFETY: `module` is the current executable, `resource` is a valid numeric
    // resource id, and the flags ask for a shared, default-colour icon. Both
    // calls return null/invalid handles on failure, which are filtered out.
    unsafe {
        LoadImageW(
            Some(module),
            resource,
            IMAGE_ICON,
            size,
            size,
            LR_DEFAULTCOLOR | LR_SHARED,
        )
        .ok()
        .filter(|icon| !icon.is_invalid())
        .or_else(|| {
            LoadIconW(Some(module), resource)
                .ok()
                .map(|icon| HANDLE(icon.0))
                .filter(|icon| !icon.is_invalid())
        })
    }
}

/// Assigns the executable's icon resource 1 to a window.
///
/// `hwnd` is the raw Win32 handle of an existing top-level window. The loaded
/// icon is shared with the system, so Windows keeps it alive while it is
/// assigned to the window.
///
/// Returns `Ok(true)` when at least one icon size was assigned and `Ok(false)`
/// when the executable has no usable icon resource. The latter is not an error:
/// callers can log it at info level and keep the window's default icon.
pub fn set_window_icon(hwnd: isize) -> Result<bool> {
    if hwnd == 0 {
        return Err(PlatformError::Other(
            "cannot set the window icon: the window handle is null".to_owned(),
        ));
    }

    let module = current_module()?;
    let instance = HINSTANCE(module.0);
    // SAFETY: `GetSystemMetrics` only reads a system value and has no
    // preconditions.
    let (big_size, small_size) =
        unsafe { (GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CXSMICON)) };
    let big = load_icon(instance, big_size);
    let small = load_icon(instance, small_size);
    if big.is_none() && small.is_none() {
        return Ok(false);
    }

    let window = HWND(hwnd as *mut c_void);
    for (index, icon) in [(ICON_BIG, big), (ICON_SMALL, small)] {
        let Some(icon) = icon else {
            continue;
        };
        // SAFETY: `window` is a live top-level window and `icon` is a valid
        // handle returned above. WM_SETICON only stores the handle.
        unsafe {
            SendMessageW(
                window,
                WM_SETICON,
                Some(WPARAM(index as usize)),
                Some(LPARAM(icon.0 as isize)),
            );
        }
    }
    Ok(true)
}
