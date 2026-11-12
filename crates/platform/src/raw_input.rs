//! Removal of the Win32 raw-input registrations the window backend installs.
//!
//! Windows skips `WH_KEYBOARD_LL` hooks when the first-executed low-level hook
//! belongs to a process that registered for raw keyboard input. The Slint/winit
//! backend registers raw input for the keyboard and mouse top-level collections
//! even though this app never consumes `DeviceEvent`s, so those registrations
//! are removed here.

use std::panic::{catch_unwind, AssertUnwindSafe};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::{
    GetRegisteredRawInputDevices, RegisterRawInputDevices, RAWINPUTDEVICE, RAWINPUTDEVICE_FLAGS,
    RIDEV_REMOVE,
};

/// Result of one raw-input cleanup pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawInputRemoval {
    /// Number of top-level collections registered for this process before.
    pub before: usize,
    /// Number of top-level collections still registered after the removal.
    pub after: usize,
    /// Whether the query/removal calls succeeded and nothing is left registered.
    pub ok: bool,
}

/// Maps registered top-level collections to their `RIDEV_REMOVE` counterparts.
///
/// `RIDEV_REMOVE` ignores the target window, so every mapped entry has
/// `RIDEV_REMOVE` as its flags and no target. The usage page and usage are
/// preserved so the removal addresses exactly what was registered.
pub fn removal_entries(registered: &[(u16, u16, u32)]) -> Vec<(u16, u16, u32)> {
    registered
        .iter()
        .map(|&(usage_page, usage, _flags)| (usage_page, usage, RIDEV_REMOVE.0))
        .collect()
}

/// Number of bytes Windows expects for a [`RAWINPUTDEVICE`].
fn device_size() -> u32 {
    std::mem::size_of::<RAWINPUTDEVICE>() as u32
}

/// Queries the top-level collections registered for the current process.
///
/// `GetRegisteredRawInputDevices` with a null buffer only reports the count.
/// The registration set can change between the count and the fetch (for example
/// while winit creates a window), so a failed fetch is retried a few times.
fn query_registered() -> windows::core::Result<Vec<RAWINPUTDEVICE>> {
    for _ in 0..3 {
        let mut count = 0u32;
        // SAFETY: a null buffer is the documented way to ask for the count
        // only; `count` is a valid out pointer and `cbSize` matches the struct.
        unsafe {
            GetRegisteredRawInputDevices(None, &mut count, device_size());
        }
        if count == 0 {
            return Ok(Vec::new());
        }

        let mut devices = vec![RAWINPUTDEVICE::default(); count as usize];
        let mut written = count;
        // SAFETY: `devices` has room for `count` entries, `written` starts at
        // that capacity, and both the buffer and out pointer are valid for the
        // duration of the call. Windows writes at most `written` entries.
        let copied = unsafe {
            GetRegisteredRawInputDevices(Some(devices.as_mut_ptr()), &mut written, device_size())
        };
        if copied > 0 {
            devices.truncate((copied as usize).min(devices.len()));
            return Ok(devices);
        }
        // The set changed between the two calls; ask again for the new count.
    }

    Err(windows::core::Error::from_thread())
}

/// Fetches the registered entries as plain tuples.
fn query_entries() -> windows::core::Result<Vec<(u16, u16, u32)>> {
    Ok(query_registered()?
        .into_iter()
        .map(|device| (device.usUsagePage, device.usUsage, device.dwFlags.0))
        .collect())
}

/// Removes every raw-input registration owned by the current process.
///
/// The registrations the window backend installed are all removed in one
/// `RegisterRawInputDevices` call. This function never panics; a failure is
/// reported through [`RawInputRemoval::ok`].
pub fn remove_raw_input_registrations() -> RawInputRemoval {
    catch_unwind(AssertUnwindSafe(remove_inner)).unwrap_or(RawInputRemoval {
        before: 0,
        after: 0,
        ok: false,
    })
}

fn remove_inner() -> RawInputRemoval {
    let registered = match query_entries() {
        Ok(registered) => registered,
        Err(_) => {
            return RawInputRemoval {
                before: 0,
                after: 0,
                ok: false,
            };
        }
    };
    let before = registered.len();
    let mut ok = true;

    if !registered.is_empty() {
        let devices: Vec<RAWINPUTDEVICE> = removal_entries(&registered)
            .into_iter()
            .map(|(usage_page, usage, flags)| RAWINPUTDEVICE {
                usUsagePage: usage_page,
                usUsage: usage,
                dwFlags: RAWINPUTDEVICE_FLAGS(flags),
                hwndTarget: HWND::default(),
            })
            .collect();
        // SAFETY: every entry comes from the query above, the buffer is valid
        // for `devices.len()` entries, and `cbSize` matches the struct. A failed
        // call is reported instead of panicking.
        if unsafe { RegisterRawInputDevices(&devices, device_size()) }.is_err() {
            ok = false;
        }
    }

    let after = match query_entries() {
        Ok(entries) => entries.len(),
        Err(_) => {
            ok = false;
            // The count is unknown; report the pre-removal count rather than
            // claiming that nothing is registered anymore.
            before
        }
    };

    RawInputRemoval {
        before,
        after,
        ok: ok && after == 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_one_registration_to_a_remove_entry() {
        assert_eq!(
            removal_entries(&[(0x01, 0x06, 0x200)]),
            vec![(0x01, 0x06, RIDEV_REMOVE.0)]
        );
    }

    #[test]
    fn maps_every_registration_generically() {
        let registered = [(0x01, 0x02, 0x200), (0x0C, 0x01, 0x100), (0xFF, 0x42, 0)];
        assert_eq!(
            removal_entries(&registered),
            vec![
                (0x01, 0x02, RIDEV_REMOVE.0),
                (0x0C, 0x01, RIDEV_REMOVE.0),
                (0xFF, 0x42, RIDEV_REMOVE.0),
            ]
        );
    }

    #[test]
    fn overwrites_existing_flags_with_remove() {
        for flags in [0, 0x100, 0x200, 0x300, u32::MAX] {
            let entries = removal_entries(&[(0x01, 0x06, flags)]);
            assert_eq!(entries[0].2, RIDEV_REMOVE.0);
        }
    }

    #[test]
    fn empty_input_produces_no_entries() {
        assert!(removal_entries(&[]).is_empty());
    }

    #[test]
    fn preserves_order_and_usage_values() {
        let registered = [(0x01, 0x06, 0x200), (0x01, 0x02, 0x200)];
        let entries = removal_entries(&registered);
        assert_eq!(entries.len(), registered.len());
        for (entry, original) in entries.iter().zip(registered.iter()) {
            assert_eq!((entry.0, entry.1), (original.0, original.1));
        }
    }

    #[test]
    fn removal_runs_without_panicking_in_a_process_with_no_registrations() {
        // The test process never registers for raw input, so Windows reports
        // zero collections before and after the call.
        let removal = remove_raw_input_registrations();
        assert_eq!(removal.before, 0, "unexpected raw-input registrations");
        assert_eq!(removal.after, 0);
        assert!(removal.ok, "removal should succeed with nothing registered");
    }
}
