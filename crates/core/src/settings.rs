//! Persistent mixer settings.

use serde::{Deserialize, Serialize};

use crate::group::GroupId;

/// User-configurable mixer behaviour.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Volume change per knob step, clamped to `0.01..=0.20`.
    pub step: f32,
    /// Whether to preserve relative loudness between members of a group.
    ///
    /// When off, every member is set to the group's level instead.
    pub keep_balance: bool,
    /// Whether knob steps follow the non-linear volume curve.
    ///
    /// When on, [`step`](Self::step) is ignored and levels follow
    /// [`crate::mixer::next_level_up`] / [`crate::mixer::next_level_down`].
    pub smart_volume: bool,
    /// Whether turning the knob unmutes a muted group.
    ///
    /// When on, a knob step unmutes the group before changing its level. When
    /// off, a knob step changes the level while the group stays muted, and
    /// only the mute-toggle action unmutes.
    #[serde(default = "default_true")]
    pub rotate_unmutes: bool,
    /// Group used when nothing is explicitly selected.
    pub default_group: Option<GroupId>,
    /// Seconds before an explicit selection reverts to the default group; `0` disables reverting.
    pub revert_secs: u32,
}

/// Serde default for boolean options that are enabled unless configured off.
fn default_true() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            step: 0.05,
            keep_balance: false,
            smart_volume: true,
            rotate_unmutes: true,
            default_group: None,
            revert_secs: 60,
        }
    }
}

impl Settings {
    /// Sets the knob step, clamping it to the supported range.
    pub fn set_step(&mut self, step: f32) {
        self.step = step.clamp(0.01, 0.20);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_specification() {
        let settings = Settings::default();
        assert!((settings.step - 0.05).abs() < 1e-4);
        assert!(!settings.keep_balance);
        assert!(settings.smart_volume);
        assert!(settings.rotate_unmutes);
        assert_eq!(settings.default_group, None);
        assert_eq!(settings.revert_secs, 60);
    }

    #[test]
    fn set_step_clamps_to_supported_range() {
        let mut settings = Settings::default();

        settings.set_step(0.001);
        assert!((settings.step - 0.01).abs() < 1e-4);

        settings.set_step(0.9);
        assert!((settings.step - 0.20).abs() < 1e-4);

        settings.set_step(0.1);
        assert!((settings.step - 0.1).abs() < 1e-4);
    }
}
