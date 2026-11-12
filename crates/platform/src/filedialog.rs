//! Native file dialogs.

use std::mem::size_of;
use std::path::PathBuf;

use windows::core::PCWSTR;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};

/// Shows the native "Open File" dialog filtered to `*.exe` files.
///
/// Returns the chosen absolute path, or `None` when the user cancels or the
/// dialog cannot be shown. The dialog has no owner window, so it can be shown
/// from any thread, including a background worker. It is a thin wrapper around
/// `GetOpenFileNameW`; it has no useful unit test because it needs a user.
pub fn pick_exe_file(title: &str) -> Option<PathBuf> {
    let filter = "Applications (*.exe)\0*.exe\0\0";
    let title_wide = wide(title);
    let filter_wide = wide(filter);
    let default_extension = wide(&default_extension(filter));

    // MAX_PATH-sized buffers are not enough for long paths; 32K UTF-16 units
    // matches the maximum length accepted by the wide Windows APIs.
    let mut file_buffer = vec![0u16; 32 * 1024];

    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: PCWSTR(filter_wide.as_ptr()),
        lpstrFile: windows::core::PWSTR(file_buffer.as_mut_ptr()),
        nMaxFile: file_buffer.len() as u32,
        lpstrTitle: PCWSTR(title_wide.as_ptr()),
        lpstrDefExt: PCWSTR(default_extension.as_ptr()),
        Flags: OFN_FILEMUSTEXIST
            | OFN_PATHMUSTEXIST
            | OFN_NOCHANGEDIR
            | OFN_HIDEREADONLY
            | OFN_EXPLORER,
        ..Default::default()
    };

    // SAFETY: All pointers in `dialog` refer to local buffers that outlive the
    // call, `nMaxFile` describes the writable `lpstrFile` buffer exactly, and
    // the filter, title, and extension strings are null-terminated UTF-16.
    let accepted = unsafe { GetOpenFileNameW(&mut dialog) };
    if !accepted.as_bool() {
        return None;
    }

    let length = file_buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(file_buffer.len());
    if length == 0 {
        return None;
    }
    let path = String::from_utf16_lossy(&file_buffer[..length]);
    (!path.trim().is_empty()).then(|| PathBuf::from(path))
}

/// Extracts the first `*.ext` pattern from a Win32 filter as the default
/// extension.
fn default_extension(filter: &str) -> String {
    filter
        .split('\0')
        .find_map(|part| part.strip_prefix("*."))
        .unwrap_or("")
        .to_string()
}

/// Encodes `text` as null-terminated UTF-16 for a wide Windows API.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_extension_uses_the_first_pattern() {
        assert_eq!(default_extension("Settings (*.json)\0*.json\0\0"), "json");
        assert_eq!(default_extension("Applications (*.exe)\0*.exe\0\0"), "exe");
        assert_eq!(default_extension("All files\0*.*\0\0"), "*");
        assert_eq!(default_extension(""), "");
    }
}
