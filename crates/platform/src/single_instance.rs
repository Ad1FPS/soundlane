//! Single-instance guard for the current Windows session.
//!
//! The guard is a named mutex in the per-session `Local\` namespace. The
//! mutex's existence signals that an instance is already running.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
};

use crate::error::Result;

/// Owned Win32 event handle that is always closed on drop.
struct EventHandle(HANDLE);

impl Drop for EventHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid event handle owned by this guard and it
        // is closed exactly once here.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Builds the null-terminated `Local\<name>.show` event name.
fn show_event_name(name: &str) -> Vec<u16> {
    format!("Local\\{name}.show")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

/// Signals the running instance named `name` to show its window.
///
/// Opens the per-session `Local\<name>.show` event with `EVENT_MODIFY_STATE`
/// and sets it. Returns `false` when no first instance is listening, or when
/// the event could not be opened or set.
pub fn signal_existing_instance(name: &str) -> bool {
    let wide_name = show_event_name(name);
    // SAFETY: `wide_name` is a null-terminated wide string that stays alive for
    // the duration of the call. The returned handle is owned by `EventHandle`.
    let Ok(handle) = (unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(wide_name.as_ptr())) })
    else {
        return false;
    };
    let handle = EventHandle(handle);

    // SAFETY: `handle.0` is an open event handle with modify access.
    unsafe { SetEvent(handle.0) }.is_ok()
}

/// The first instance's auto-reset "show my window" event.
///
/// Created by the first instance and waited on by a background thread. The
/// handle is closed by `Drop`; ownership can move to the listening thread.
pub struct ShowListener(EventHandle);

impl ShowListener {
    /// Creates the named event that [`signal_existing_instance`] sets.
    pub fn create(name: &str) -> Result<Self> {
        let wide_name = show_event_name(name);
        // SAFETY: `wide_name` is a null-terminated wide string that stays alive
        // for the call. A manual-reset = false event is auto-reset, so each
        // signal wakes one wait. The handle is owned by the listener.
        let handle = unsafe { CreateEventW(None, false, false, PCWSTR(wide_name.as_ptr())) }?;
        Ok(Self(EventHandle(handle)))
    }

    /// Waits up to `timeout_ms` for a signal, returning whether one arrived.
    pub fn wait(&self, timeout_ms: u32) -> bool {
        // SAFETY: `self.0.0` is a valid event handle owned by this listener.
        unsafe { WaitForSingleObject((self.0).0, timeout_ms) == WAIT_OBJECT_0 }
    }
}

// SAFETY: The wrapped event handle has no thread affinity, and moving the
// listener to the background thread transfers its only owner.
unsafe impl Send for ShowListener {}

/// Owns the named mutex handle for the lifetime of the running instance.
pub struct InstanceGuard(HANDLE);

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid mutex handle returned by `CreateMutexW`
        // and owned by this guard; it is closed exactly once here.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Tries to become the single running instance for `name`.
///
/// Returns `Ok(Some(guard))` when this process created the mutex,
/// `Ok(None)` when another instance already holds it, and an error when the
/// mutex could not be created.
pub fn acquire(name: &str) -> Result<Option<InstanceGuard>> {
    let mutex_name = format!("Local\\{name}");
    let wide_name = mutex_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect::<Vec<u16>>();

    // SAFETY: `wide_name` is a null-terminated wide string that stays alive
    // for the duration of the call, and no security attributes are required.
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(wide_name.as_ptr())) }?;

    // SAFETY: `GetLastError` has no preconditions; it is called immediately
    // after `CreateMutexW` so it reports that call's status.
    let already_existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;

    if already_existed {
        // SAFETY: `handle` is a valid mutex handle returned by `CreateMutexW`;
        // this process does not need it when another instance owns the mutex.
        unsafe {
            let _ = CloseHandle(handle);
        }
        Ok(None)
    } else {
        Ok(Some(InstanceGuard(handle)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acquiring_same_name_twice_reports_existing_instance() {
        let name = format!("SoundlaneTest-SingleInstance-{}", std::process::id());

        let first = acquire(&name).expect("first acquire");
        assert!(first.is_some(), "first acquire should create the mutex");

        let second = acquire(&name).expect("second acquire");
        assert!(second.is_none(), "second acquire should detect the mutex");

        drop(first);

        let third = acquire(&name).expect("acquire after drop");
        assert!(
            third.is_some(),
            "acquire should succeed after the first guard is dropped"
        );
    }

    #[test]
    fn show_listener_receives_the_next_signal() {
        let name = format!("SoundlaneTest-Show-{}", std::process::id());
        let listener = ShowListener::create(&name).expect("create show listener");

        assert!(
            !listener.wait(0),
            "a fresh listener should not already be signalled"
        );
        assert!(
            signal_existing_instance(&name),
            "signalling should find the listener"
        );
        assert!(
            listener.wait(1_000),
            "the listener should observe the signal"
        );
        // The event is auto-reset, so one signal wakes exactly one wait.
        assert!(!listener.wait(0), "the signal should have been consumed");
    }

    #[test]
    fn signalling_without_a_listener_returns_false() {
        let name = format!(
            "SoundlaneTest-ShowMissing-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("unnamed")
        );
        assert!(!signal_existing_instance(&name));
    }
}
