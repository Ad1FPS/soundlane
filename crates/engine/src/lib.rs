//! Reusable mixer engine that wires keyboard input, core mixer logic, and
//! Windows audio together.

pub mod backend;
mod capture;
pub mod diagnostics;
pub mod engine;
pub mod runner;

pub use backend::{AudioBackend, FakeAudio, WindowsAudio};
pub use engine::{EngineCore, GroupState, MemberLevel, Outcome, SnapshotCause, StateSnapshot};
pub use mixer_input::{max_lag_ms, HookState, KeyCombo};
pub use runner::{Action, Engine, EngineError, EngineHandle, EngineOptions};

/// Returns the name of this crate.
pub fn crate_name() -> &'static str {
    "mixer-engine"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_name_is_mixer_engine() {
        assert_eq!(crate_name(), "mixer-engine");
    }
}
