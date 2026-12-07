//! WASAPI audio wrapper.
//!
//! This crate provides audio-session enumeration and per-application volume
//! and mute control across all active render endpoints, plus enumeration and
//! volume/mute control of the render devices themselves. All Windows API usage
//! is contained in the `com`, `devices`, `error`, `meters`, and `sessions`
//! modules.

mod com;
mod devices;
mod error;
mod meters;
mod sessions;

pub use com::ComGuard;
pub use devices::{
    get_device_mute, get_device_volume, list_devices, set_device_mute, set_device_volume,
    AudioDevice,
};
pub use error::{AudioError, Result};
pub use meters::{PeakMeter, PeakReading};
pub use sessions::{
    get_exe_mute, get_exe_volume, list_sessions, set_exe_mute, set_exe_volume, AudioSession,
};

/// Returns the name of this crate.
pub fn crate_name() -> &'static str {
    "mixer-audio"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_name_is_mixer_audio() {
        assert_eq!(crate_name(), "mixer-audio");
    }
}
