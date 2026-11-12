//! Audio backends used by the engine.
//!
//! The engine is written against [`AudioBackend`] so its state machine can be
//! tested without touching Windows audio. [`WindowsAudio`] is the production
//! implementation; [`FakeAudio`] is an in-memory recorder for tests.

use std::collections::{HashMap, HashSet};

use mixer_audio::{
    get_device_volume, list_sessions, set_device_mute, set_device_volume, set_exe_mute,
    set_exe_volume,
};
use mixer_core::{level_to_scalar, scalar_to_level, Effect, Group, Observed};

/// The audio operations the engine needs.
pub trait AudioBackend {
    /// Reads the current volumes relevant to `groups`.
    fn observe(&mut self, groups: &[&Group]) -> Observed;

    /// Applies `effects` to the real (or fake) audio system.
    fn apply(&mut self, effects: &[Effect]);
}

/// Applies effects with the Windows audio crate.
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsAudio;

impl WindowsAudio {
    /// Creates a Windows-backed audio backend.
    pub fn new() -> Self {
        Self
    }
}

/// Converts an effect's level-space volume to the scalar Windows expects.
pub fn session_scalar_for(effect_level: f32) -> f32 {
    level_to_scalar(effect_level)
}

impl AudioBackend for WindowsAudio {
    fn observe(&mut self, groups: &[&Group]) -> Observed {
        let mut observed = Observed::default();

        match list_sessions() {
            Ok(sessions) => {
                for session in sessions {
                    let exe = session.exe_name.trim().to_lowercase();
                    if exe.is_empty() {
                        continue;
                    }
                    // Sessions report a raw scalar; keep Observed in level space.
                    let level = scalar_to_level(session.volume);
                    observed
                        .process_volumes
                        .entry(exe)
                        .and_modify(|volume| *volume = volume.max(level))
                        .or_insert(level);
                }
            }
            Err(error) => {
                eprintln!("mixer-engine: failed to list audio sessions: {error}");
            }
        }

        let mut seen_devices = HashSet::new();
        for group in groups {
            for device in &group.devices {
                if !seen_devices.insert(device.as_str()) {
                    continue;
                }
                match get_device_volume(device) {
                    Ok(Some(volume)) => {
                        observed.device_volumes.insert(device.clone(), volume);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        eprintln!(
                            "mixer-engine: failed to read volume for device {device}: {error}"
                        );
                    }
                }
            }
        }

        observed
    }

    fn apply(&mut self, effects: &[Effect]) {
        for effect in effects {
            let result: mixer_audio::Result<()> = match effect {
                Effect::SetProcessVolume { exe, volume } => {
                    set_exe_volume(exe, session_scalar_for(*volume)).map(drop)
                }
                Effect::SetProcessMute { exe, muted } => set_exe_mute(exe, *muted).map(drop),
                // Endpoint volumes already have Windows' own audio taper; leave them linear.
                Effect::SetDeviceVolume { id, volume } => set_device_volume(id, *volume).map(drop),
                Effect::SetDeviceMute { id, muted } => set_device_mute(id, *muted).map(drop),
            };

            if let Err(error) = result {
                eprintln!("mixer-engine: failed to apply {effect:?}: {error}");
            }
        }
    }
}

/// An [`AudioBackend`] that records effects and returns configured volumes.
///
/// The fake never touches Windows audio. It is public so integration tests and
/// future headless tooling can use it as well.
#[derive(Debug, Default, Clone)]
pub struct FakeAudio {
    process_volumes: HashMap<String, f32>,
    device_volumes: HashMap<String, f32>,
    applied: Vec<Effect>,
    observe_calls: Vec<Vec<u32>>,
}

impl FakeAudio {
    /// Creates a fake backend with no observed volumes.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the volume reported for `exe`; matching is case-insensitive.
    pub fn set_process_volume(&mut self, exe: impl AsRef<str>, volume: f32) {
        self.process_volumes
            .insert(exe.as_ref().trim().to_lowercase(), volume);
    }

    /// Sets the volume reported for a device id.
    pub fn set_device_volume(&mut self, id: impl Into<String>, volume: f32) {
        self.device_volumes.insert(id.into(), volume);
    }

    /// Returns every effect applied so far, in application order.
    pub fn applied(&self) -> &[Effect] {
        &self.applied
    }

    /// Clears the recorded effects.
    pub fn clear_applied(&mut self) {
        self.applied.clear();
    }

    /// Returns the group ids passed to [`AudioBackend::observe`] on each call.
    pub fn observe_calls(&self) -> &[Vec<u32>] {
        &self.observe_calls
    }
}

impl AudioBackend for FakeAudio {
    fn observe(&mut self, groups: &[&Group]) -> Observed {
        self.observe_calls
            .push(groups.iter().map(|group| group.id).collect());
        Observed {
            process_volumes: self.process_volumes.clone(),
            device_volumes: self.device_volumes.clone(),
        }
    }

    fn apply(&mut self, effects: &[Effect]) {
        self.applied.extend_from_slice(effects);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-6,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn session_scalar_for_matches_the_perceptual_curve() {
        assert_eq!(session_scalar_for(0.0), 0.0);
        assert_eq!(session_scalar_for(1.0), 1.0);
        assert_close(session_scalar_for(0.5), 0.125);
        assert_close(session_scalar_for(0.8), 0.512);
    }

    #[test]
    fn session_scalar_for_clamps_and_handles_nan() {
        assert_eq!(session_scalar_for(-0.5), 0.0);
        assert_eq!(session_scalar_for(1.5), 1.0);
        assert_eq!(session_scalar_for(f32::NAN), 0.0);
    }

    #[test]
    fn fake_audio_records_effects_in_level_space() {
        let effects = [
            Effect::SetProcessVolume {
                exe: "brave.exe".to_string(),
                volume: 0.5,
            },
            Effect::SetDeviceVolume {
                id: "device".to_string(),
                volume: 0.8,
            },
        ];
        let mut fake = FakeAudio::new();
        fake.apply(&effects);

        assert_eq!(fake.applied(), effects);
    }
}
