//! Keyboard hook input handling.
//!
//! This crate provides a low-level Windows keyboard hook that reports media
//! and hotkey presses, optionally swallows the volume keys, and can capture a
//! key combination for rebinding in the UI. Key parsing is pure Rust and lives
//! in the [`key`] module.

pub mod health;
pub mod hook;
pub mod key;

pub use health::{
    reinstall_reason, ActivityGate, GateTransition, HookHealth, HookState, ReinstallReason,
    HOOK_MAX_AGE_MS, PROBE_INTERVAL_MS, PROBE_TIMEOUT_MS,
};
pub use hook::{
    current_tick, lag_ms, last_input_tick, max_lag_ms, send_probe, Bindings, HeldModifiers,
    InputError, KeyAction, KeyDiagnostic, KeyEvent, KeyboardHook, LagSample, Result,
};
pub use key::KeyCombo;

/// Returns the name of this crate.
pub fn crate_name() -> &'static str {
    "mixer-input"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_name_is_mixer_input() {
        assert_eq!(crate_name(), "mixer-input");
    }
}
