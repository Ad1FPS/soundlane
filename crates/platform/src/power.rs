//! Best-effort process and thread scheduling tweaks.
//!
//! A mostly idle process that owns a low-level keyboard hook can be throttled
//! by Windows (EcoQoS power throttling) or scheduled too late, letting the
//! roughly 300 ms hook timeout expire so the key reaches the system instead.
//! These helpers opt the process out of power throttling and raise the hook
//! thread's priority. Every function is best-effort: it reports failure with
//! the Win32 error code instead of panicking.

use windows::Win32::Foundation::GetLastError;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, ProcessPowerThrottling, SetPriorityClass,
    SetProcessInformation, SetThreadPriority, ABOVE_NORMAL_PRIORITY_CLASS,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
    THREAD_PRIORITY_TIME_CRITICAL,
};

/// Result of a best-effort scheduling tweak, carrying the Win32 error code on
/// failure.
pub type PowerResult = Result<(), u32>;

/// Reads the calling thread's last Win32 error.
fn last_error() -> u32 {
    // SAFETY: GetLastError has no preconditions; it only reads the calling
    // thread's last-error value.
    unsafe { GetLastError().0 }
}

/// Opts the current process out of Windows power throttling (EcoQoS) and of
/// timer-resolution coalescing.
///
/// Both flags are set with `StateMask: 0`, which means "explicitly do not
/// throttle" for each controlled behaviour. The timer-coalescing opt-out is
/// best effort: if the OS rejects it, the execution-speed opt-out still counts
/// as success.
pub fn disable_power_throttling() -> PowerResult {
    disable_throttling(PROCESS_POWER_THROTTLING_EXECUTION_SPEED)?;
    let _ = disable_throttling(PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION);
    Ok(())
}

/// Sets one `PROCESS_POWER_THROTTLING_STATE` control class with `StateMask: 0`
/// (opt out) for the current process.
fn disable_throttling(control_mask: u32) -> PowerResult {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: control_mask,
        StateMask: 0,
    };

    // SAFETY: GetCurrentProcess returns a valid pseudo-handle for this
    // process. `state` is a fully initialized PROCESS_POWER_THROTTLING_STATE
    // whose size is passed exactly, as SetProcessInformation requires.
    let result = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&state as *const PROCESS_POWER_THROTTLING_STATE).cast(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    result.map_err(|_| last_error())
}

/// Raises the current process to `ABOVE_NORMAL_PRIORITY_CLASS`.
///
/// This keeps the worker and hook threads from being starved while the app is
/// mostly idle. It is deliberately not `HIGH_PRIORITY_CLASS`: audio work should
/// not preempt the foreground application.
pub fn raise_process_priority() -> PowerResult {
    // SAFETY: GetCurrentProcess returns a valid pseudo-handle for this process.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: `process` is the current-process pseudo-handle, which
    // SetPriorityClass accepts.
    let result = unsafe { SetPriorityClass(process, ABOVE_NORMAL_PRIORITY_CLASS) };
    result.map_err(|_| last_error())
}

/// Raises the calling thread to `THREAD_PRIORITY_TIME_CRITICAL`.
///
/// Used only by the dedicated keyboard-hook thread, whose callback must run
/// within the low-level hook timeout.
pub fn boost_current_thread() -> PowerResult {
    // SAFETY: GetCurrentThread returns a valid pseudo-handle for this thread.
    let thread = unsafe { GetCurrentThread() };
    // SAFETY: `thread` is the current-thread pseudo-handle, which
    // SetThreadPriority accepts.
    let result = unsafe { SetThreadPriority(thread, THREAD_PRIORITY_TIME_CRITICAL) };
    result.map_err(|_| last_error())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disable_power_throttling_returns_without_panicking() {
        // A sandboxed or restricted test machine may refuse the call; the
        // contract is only that it reports a result instead of panicking.
        let _ = disable_power_throttling();
    }
}
