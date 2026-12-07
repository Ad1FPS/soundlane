//! Pure mixer state machine: turns knob actions into audio effects.

use std::collections::HashMap;

use crate::group::{Group, GroupId};
use crate::settings::Settings;

/// A single audio change the caller must apply.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    SetProcessVolume { exe: String, volume: f32 },
    SetProcessMute { exe: String, muted: bool },
    SetDeviceVolume { id: String, volume: f32 },
    SetDeviceMute { id: String, muted: bool },
}

/// Volumes observed just before an action is applied.
#[derive(Debug, Default, Clone)]
pub struct Observed {
    /// Current process volumes, keyed by lowercase executable name.
    pub process_volumes: HashMap<String, f32>,
    /// Current output device volumes, keyed by device id.
    pub device_volumes: HashMap<String, f32>,
}

/// Direction of a volume adjustment.
#[derive(Debug, Clone, Copy)]
enum Direction {
    Raise,
    Lower,
}

impl Direction {
    fn delta(self, step: f32) -> f32 {
        match self {
            Self::Raise => step,
            Self::Lower => -step,
        }
    }
}

fn clamp01(volume: f32) -> f32 {
    volume.clamp(0.0, 1.0)
}

/// Converts a level in `0.0..=1.0` to a whole percentage, rounding to nearest.
fn level_percent(level: f32) -> u8 {
    (clamp01(level) * 100.0).round() as u8
}

/// Next level one knob tick up on the smart-volume curve.
///
/// Moves by about 11% of the current level per tick, rounded to whole percent
/// with a minimum of one percent. The curve lives in level space, where the
/// cubic per-app taper already happens, so these finer steps match the feel of
/// the reference mixer. Near the top the curve jumps straight to 100.
pub fn next_level_up(level_percent: u8) -> u8 {
    let level = u16::from(level_percent.min(100));
    let step = ((level * 11 + 50) / 100).max(1);
    let next = level + step;
    if next >= 96 {
        100
    } else {
        next as u8
    }
}

/// Next level one knob tick down on the smart-volume curve.
///
/// The inverse of [`next_level_up`]: moves down by about 11% of the current
/// level, rounded to whole percent, and by at least one percent above zero.
pub fn next_level_down(level_percent: u8) -> u8 {
    let level = u16::from(level_percent.min(100));
    level.saturating_sub(1).min((level * 100 + 55) / 111) as u8
}

/// Holds groups and the current selection, and computes effects for knob actions.
pub struct Mixer {
    groups: Vec<Group>,
    settings: Settings,
    selected: Option<GroupId>,
    selected_at_ms: u64,
}

impl Mixer {
    /// Creates a mixer with the given groups and settings, with no explicit selection.
    pub fn new(groups: Vec<Group>, settings: Settings) -> Self {
        Self {
            groups,
            settings,
            selected: None,
            selected_at_ms: 0,
        }
    }

    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn settings_mut(&mut self) -> &mut Settings {
        &mut self.settings
    }

    pub fn group(&self, id: GroupId) -> Option<&Group> {
        self.groups.iter().find(|group| group.id == id)
    }

    pub fn group_mut(&mut self, id: GroupId) -> Option<&mut Group> {
        self.groups.iter_mut().find(|group| group.id == id)
    }

    /// Adds an empty group with the next free id.
    pub fn add_group(&mut self, name: &str) -> GroupId {
        // Next free id means one past the highest id currently in use.
        let id = self
            .groups
            .iter()
            .map(|group| group.id)
            .max()
            .map_or(0, |max_id| max_id.saturating_add(1));
        self.groups.push(Group::new(id, name));
        id
    }

    /// Removes a group, clearing any selection or default that pointed at it.
    pub fn remove_group(&mut self, id: GroupId) -> bool {
        let Some(index) = self.groups.iter().position(|group| group.id == id) else {
            return false;
        };
        self.groups.remove(index);
        if self.selected == Some(id) {
            self.selected = None;
        }
        if self.settings.default_group == Some(id) {
            self.settings.default_group = None;
        }
        true
    }

    /// The group knob actions should control: explicit selection, else default, else none.
    pub fn controlled_group(&self) -> Option<GroupId> {
        if let Some(id) = self.selected {
            if self.group(id).is_some() {
                return Some(id);
            }
        }
        self.settings
            .default_group
            .filter(|id| self.group(*id).is_some())
    }

    /// Selects a group explicitly and records when it happened.
    pub fn select(&mut self, id: GroupId, now_ms: u64) -> bool {
        if self.group(id).is_none() {
            return false;
        }
        self.selected = Some(id);
        self.selected_at_ms = now_ms;
        true
    }

    /// Reverts an explicit selection to the default group once enough time has passed.
    pub fn tick(&mut self, now_ms: u64) -> bool {
        let Some(default) = self.settings.default_group else {
            return false;
        };
        let Some(selected) = self.selected else {
            return false;
        };
        if self.settings.revert_secs == 0 || selected == default || self.group(default).is_none() {
            return false;
        }
        let elapsed_ms = now_ms.saturating_sub(self.selected_at_ms);
        let revert_ms = u64::from(self.settings.revert_secs) * 1000;
        if elapsed_ms >= revert_ms {
            self.selected = Some(default);
            true
        } else {
            false
        }
    }

    /// Raises the controlled group by one step.
    pub fn raise(&mut self, observed: &Observed) -> Vec<Effect> {
        self.adjust(observed, Direction::Raise)
    }

    /// Lowers the controlled group by one step.
    pub fn lower(&mut self, observed: &Observed) -> Vec<Effect> {
        self.adjust(observed, Direction::Lower)
    }

    /// Toggles mute on the controlled group.
    pub fn toggle_mute(&mut self) -> Vec<Effect> {
        let Some(id) = self.controlled_group() else {
            return Vec::new();
        };
        let muted = self.group(id).is_some_and(|group| !group.muted);
        self.set_muted(id, muted)
    }

    /// Sets the absolute level of any group, returning the effects to apply.
    ///
    /// With keep-balance on, observed members keep their relative balance around
    /// the new target; with it off they are all equalised to the target. A muted
    /// group is unmuted first. Unknown ids produce no effects.
    pub fn set_level(&mut self, id: GroupId, target: f32, observed: &Observed) -> Vec<Effect> {
        let target = clamp01(target);
        let Some(group) = self.group(id) else {
            return Vec::new();
        };
        let avg = average_level(group, observed);
        let keep_balance = self.settings.keep_balance;
        // An explicit level change is not a knob rotation, so it always unmutes.
        self.apply_level(id, target, avg, keep_balance, observed, true)
    }

    /// Sets the mute state of any group, returning the effects to apply.
    pub fn set_muted(&mut self, id: GroupId, muted: bool) -> Vec<Effect> {
        let Some(group) = self.groups.iter_mut().find(|group| group.id == id) else {
            return Vec::new();
        };
        group.muted = muted;

        let mut effects = Vec::with_capacity(group.processes.len() + group.devices.len());
        for process in &group.processes {
            effects.push(Effect::SetProcessMute {
                exe: process.clone(),
                muted,
            });
        }
        for device in &group.devices {
            effects.push(Effect::SetDeviceMute {
                id: device.clone(),
                muted,
            });
        }
        effects
    }

    fn adjust(&mut self, observed: &Observed, direction: Direction) -> Vec<Effect> {
        let Some(id) = self.controlled_group() else {
            return Vec::new();
        };
        let Some(group) = self.group(id) else {
            return Vec::new();
        };
        let avg = average_level(group, observed);
        let new_level = if self.settings.smart_volume {
            let percent = level_percent(avg);
            let next = match direction {
                Direction::Raise => next_level_up(percent),
                Direction::Lower => next_level_down(percent),
            };
            f32::from(next) / 100.0
        } else {
            clamp01(avg + direction.delta(self.settings.step))
        };
        let keep_balance = self.settings.keep_balance;
        // A knob rotation unmutes only when the rotate-unmutes setting is on;
        // with it off the group keeps its mute state while the level changes.
        self.apply_level(
            id,
            new_level,
            avg,
            keep_balance,
            observed,
            self.settings.rotate_unmutes,
        )
    }

    /// Applies `target` to `id`, preserving member balance when `keep_balance` is
    /// on and the observed average is loud enough to scale reliably.
    ///
    /// `unmute` decides whether a muted group is unmuted by this change: when
    /// off, the group stays muted but still receives the new level.
    fn apply_level(
        &mut self,
        id: GroupId,
        target: f32,
        avg: f32,
        keep_balance: bool,
        observed: &Observed,
        unmute: bool,
    ) -> Vec<Effect> {
        let Some(group) = self.groups.iter_mut().find(|group| group.id == id) else {
            return Vec::new();
        };

        let was_muted = group.muted;
        let stay_muted = was_muted && !unmute;
        if !stay_muted {
            group.muted = false;
        }

        let process_volumes: Vec<Option<f32>> = group
            .processes
            .iter()
            .map(|process| {
                observed
                    .process_volumes
                    .get(&process.to_lowercase())
                    .copied()
            })
            .collect();
        let device_volumes: Vec<Option<f32>> = group
            .devices
            .iter()
            .map(|device| observed.device_volumes.get(device).copied())
            .collect();

        // In keep-balance mode, scale observed members by the factor that moves
        // their mean to `target`. Near silence there is no meaningful ratio, so
        // every member gets the absolute target instead.
        let factor = (keep_balance && avg >= 0.02).then_some(target / avg);

        let mut effects = Vec::new();
        for (process, observed_volume) in group.processes.iter().zip(process_volumes) {
            if was_muted && !stay_muted {
                effects.push(Effect::SetProcessMute {
                    exe: process.clone(),
                    muted: false,
                });
            }
            let volume = match (factor, observed_volume) {
                (Some(factor), Some(observed_volume)) => clamp01(observed_volume * factor),
                _ => target,
            };
            effects.push(Effect::SetProcessVolume {
                exe: process.clone(),
                volume,
            });
        }

        for (device, observed_volume) in group.devices.iter().zip(device_volumes) {
            // Unobserved devices are skipped, but a muted group that is being
            // unmuted still needs unmuting.
            if was_muted && !stay_muted {
                effects.push(Effect::SetDeviceMute {
                    id: device.clone(),
                    muted: false,
                });
            }
            let Some(observed_volume) = observed_volume else {
                continue;
            };
            let volume = match factor {
                Some(factor) => clamp01(observed_volume * factor),
                None => target,
            };
            effects.push(Effect::SetDeviceVolume {
                id: device.clone(),
                volume,
            });
        }

        group.level = target;
        effects
    }
}

/// Averages the observed volumes of a group's members.
///
/// Falls back to the group's stored level when no member could be observed.
fn average_level(group: &Group, observed: &Observed) -> f32 {
    let observed_volumes: Vec<f32> = group
        .processes
        .iter()
        .filter_map(|process| {
            observed
                .process_volumes
                .get(&process.to_lowercase())
                .copied()
        })
        .chain(
            group
                .devices
                .iter()
                .filter_map(|device| observed.device_volumes.get(device).copied()),
        )
        .collect();

    if observed_volumes.is_empty() {
        group.level
    } else {
        observed_volumes.iter().sum::<f32>() / observed_volumes.len() as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::group::Group;
    use crate::settings::Settings;

    fn group_with_members(id: GroupId, processes: &[&str], devices: &[&str]) -> Group {
        let mut group = Group::new(id, format!("Group {id}"));
        for process in processes {
            assert!(group.add_process(process));
        }
        for device in devices {
            assert!(group.add_device(device));
        }
        group
    }

    fn observed(processes: &[(&str, f32)], devices: &[(&str, f32)]) -> Observed {
        let mut observed = Observed::default();
        for (exe, volume) in processes {
            observed
                .process_volumes
                .insert((*exe).to_lowercase(), *volume);
        }
        for (id, volume) in devices {
            observed.device_volumes.insert((*id).to_string(), *volume);
        }
        observed
    }

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-4,
            "expected {expected}, got {actual}"
        );
    }

    fn process_volume(effects: &[Effect], exe: &str) -> f32 {
        effects
            .iter()
            .find_map(|effect| match effect {
                Effect::SetProcessVolume { exe: name, volume } if name == exe => Some(*volume),
                _ => None,
            })
            .expect("missing process volume effect")
    }

    fn device_volume(effects: &[Effect], id: &str) -> f32 {
        effects
            .iter()
            .find_map(|effect| match effect {
                Effect::SetDeviceVolume {
                    id: device_id,
                    volume,
                } if device_id == id => Some(*volume),
                _ => None,
            })
            .expect("missing device volume effect")
    }

    #[test]
    fn add_group_assigns_next_free_id() {
        let mut mixer = Mixer::new(Vec::new(), Settings::default());
        let first = mixer.add_group("First");
        let second = mixer.add_group("Second");

        assert_eq!(first, 0);
        assert_eq!(second, 1);
        assert_eq!(mixer.groups().len(), 2);
        assert_eq!(
            mixer.group(first).map(|group| group.name.as_str()),
            Some("First")
        );
        assert!(mixer.group_mut(second).is_some());
    }

    #[test]
    fn remove_group_clears_selection_and_default() {
        let groups = vec![Group::new(0, "First"), Group::new(1, "Second")];
        let mut mixer = Mixer::new(groups, Settings::default());
        assert!(mixer.select(1, 0));
        mixer.settings_mut().default_group = Some(1);

        assert!(mixer.remove_group(1));
        assert_eq!(mixer.controlled_group(), None);
        assert_eq!(mixer.settings().default_group, None);
        assert!(!mixer.remove_group(99));
    }

    #[test]
    fn controlled_group_prefers_selection_then_default() {
        let groups = vec![Group::new(0, "Default"), Group::new(1, "Other")];
        let settings = Settings {
            default_group: Some(0),
            ..Settings::default()
        };
        let mut mixer = Mixer::new(groups, settings);

        assert_eq!(mixer.controlled_group(), Some(0));
        assert!(mixer.select(1, 0));
        assert_eq!(mixer.controlled_group(), Some(1));
    }

    #[test]
    fn select_unknown_group_fails() {
        let mut mixer = Mixer::new(vec![Group::new(0, "First")], Settings::default());
        assert!(mixer.select(0, 10));
        assert!(!mixer.select(42, 20));
        assert_eq!(mixer.controlled_group(), Some(0));
    }

    #[test]
    fn tick_reverts_exactly_at_boundary_and_not_before() {
        let groups = vec![Group::new(0, "Default"), Group::new(1, "Other")];
        let settings = Settings {
            default_group: Some(0),
            revert_secs: 2,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(groups, settings);
        assert!(mixer.select(1, 1000));

        assert!(!mixer.tick(2999));
        assert_eq!(mixer.controlled_group(), Some(1));

        assert!(mixer.tick(3000));
        assert_eq!(mixer.controlled_group(), Some(0));
        assert!(!mixer.tick(3000));
    }

    #[test]
    fn tick_with_zero_revert_secs_never_reverts() {
        let groups = vec![Group::new(0, "Default"), Group::new(1, "Other")];
        let settings = Settings {
            default_group: Some(0),
            revert_secs: 0,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(groups, settings);
        assert!(mixer.select(1, 0));

        assert!(!mixer.tick(u64::MAX));
        assert_eq!(mixer.controlled_group(), Some(1));
    }

    #[test]
    fn raise_and_lower_clamp_to_valid_range() {
        let groups = vec![group_with_members(0, &["a.exe"], &[])];
        let settings = Settings {
            smart_volume: false,
            step: 0.2,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(groups, settings);
        assert!(mixer.select(0, 0));

        let effects = mixer.raise(&observed(&[("a.exe", 0.95)], &[]));
        assert_close(process_volume(&effects, "a.exe"), 1.0);

        let effects = mixer.lower(&observed(&[("a.exe", 0.05)], &[]));
        assert_close(process_volume(&effects, "a.exe"), 0.0);
    }

    #[test]
    fn curve_up_matches_reference_ladder() {
        // While 11% of the level rounds to zero, the step is clamped to 1%.
        let low_ladder = [
            1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 16, 18, 20, 22, 24, 27,
        ];
        for pair in low_ladder.windows(2) {
            assert_eq!(
                next_level_up(pair[0]),
                pair[1],
                "up from {} should be {}",
                pair[0],
                pair[1]
            );
        }

        for (from, to) in [
            (44, 49),
            (49, 54),
            (54, 60),
            (60, 67),
            (67, 74),
            (74, 82),
            (82, 91),
            (91, 100),
            (100, 100),
        ] {
            assert_eq!(next_level_up(from), to, "up from {from} should be {to}");
        }
    }

    #[test]
    fn curve_down_matches_reference_ladder() {
        for (from, to) in [
            (100, 90),
            (90, 81),
            (81, 73),
            (73, 66),
            (66, 59),
            (59, 53),
            (53, 48),
            (48, 43),
            (43, 39),
            (1, 0),
            (0, 0),
        ] {
            assert_eq!(next_level_down(from), to, "down from {from} should be {to}");
        }
    }

    #[test]
    fn curve_is_strictly_monotonic_until_the_ends() {
        for level in 0..100 {
            assert!(
                next_level_up(level) > level,
                "up from {level} must increase"
            );
        }
        assert_eq!(next_level_up(100), 100, "up from 100 stays at 100");

        for level in 1..=100 {
            assert!(
                next_level_down(level) < level,
                "down from {level} must decrease"
            );
        }
        assert_eq!(next_level_down(0), 0, "down from 0 stays at 0");
    }

    #[test]
    fn curves_are_monotonic_non_decreasing_in_the_level() {
        for level in 0..100 {
            assert!(
                next_level_up(level) <= next_level_up(level + 1),
                "up curve must not decrease from {level} to {}",
                level + 1
            );
            assert!(
                next_level_down(level) <= next_level_down(level + 1),
                "down curve must not decrease from {level} to {}",
                level + 1
            );
        }
    }

    #[test]
    fn full_ladder_from_zero_has_a_reasonable_number_of_steps() {
        let mut level = 0u8;
        let mut steps = 0;
        while level < 100 {
            let next = next_level_up(level);
            assert!(next > level, "ladder must climb from {level}");
            level = next;
            steps += 1;
        }
        assert!(
            (20..=45).contains(&steps),
            "full ladder from 0 to 100 takes {steps} steps, expected 20..=45"
        );
    }

    #[test]
    fn smart_volume_curve_ignores_the_configured_step() {
        let groups = vec![group_with_members(0, &["a.exe"], &[])];
        let settings = Settings {
            smart_volume: true,
            keep_balance: false,
            step: 0.20,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(groups, settings);
        assert!(mixer.select(0, 0));

        // 50% -> 56% up, 50% -> 45% down; a linear 20% step would give 70/30.
        let effects = mixer.raise(&observed(&[("a.exe", 0.5)], &[]));
        assert_close(process_volume(&effects, "a.exe"), 0.56);
        assert_close(mixer.group(0).expect("group exists").level, 0.56);

        let effects = mixer.lower(&observed(&[("a.exe", 0.5)], &[]));
        assert_close(process_volume(&effects, "a.exe"), 0.45);
        assert_close(mixer.group(0).expect("group exists").level, 0.45);
    }

    #[test]
    fn smart_volume_curve_rounds_the_observed_level_to_whole_percent() {
        let groups = vec![group_with_members(0, &["a.exe"], &[])];
        let settings = Settings {
            smart_volume: true,
            keep_balance: false,
            step: 0.05,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(groups, settings);
        assert!(mixer.select(0, 0));

        // 0.505 rounds to 51%, whose next step up is 57%.
        let effects = mixer.raise(&observed(&[("a.exe", 0.505)], &[]));
        assert_close(process_volume(&effects, "a.exe"), 0.57);
    }

    #[test]
    fn keep_balance_keeps_relative_ratio() {
        let groups = vec![group_with_members(0, &["a.exe", "b.exe"], &[])];
        let settings = Settings {
            smart_volume: false,
            keep_balance: true,
            step: 0.05,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(groups, settings);
        assert!(mixer.select(0, 0));

        let effects = mixer.raise(&observed(&[("a.exe", 0.4), ("b.exe", 0.2)], &[]));
        let a = process_volume(&effects, "a.exe");
        let b = process_volume(&effects, "b.exe");

        assert_close(a, 0.35 * (4.0 / 3.0));
        assert_close(b, 0.35 * (2.0 / 3.0));
        assert_close(a / b, 2.0);
        assert_close(mixer.group(0).expect("group exists").level, 0.35);
    }

    #[test]
    fn keep_balance_off_equalises_members() {
        let groups = vec![group_with_members(0, &["a.exe", "b.exe"], &[])];
        let settings = Settings {
            smart_volume: false,
            keep_balance: false,
            step: 0.05,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(groups, settings);
        assert!(mixer.select(0, 0));

        let effects = mixer.raise(&observed(&[("a.exe", 0.4), ("b.exe", 0.2)], &[]));
        assert_close(process_volume(&effects, "a.exe"), 0.35);
        assert_close(process_volume(&effects, "b.exe"), 0.35);
        assert_close(mixer.group(0).expect("group exists").level, 0.35);
    }

    #[test]
    fn keep_balance_climbs_from_silence() {
        let groups = vec![group_with_members(0, &["a.exe", "b.exe", "c.exe"], &[])];
        let settings = Settings {
            smart_volume: false,
            keep_balance: true,
            step: 0.05,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(groups, settings);
        assert!(mixer.select(0, 0));

        let effects = mixer.raise(&observed(&[("a.exe", 0.0), ("b.exe", 0.0)], &[]));
        assert_close(process_volume(&effects, "a.exe"), 0.05);
        assert_close(process_volume(&effects, "b.exe"), 0.05);
        assert_close(process_volume(&effects, "c.exe"), 0.05);
        assert_close(mixer.group(0).expect("group exists").level, 0.05);
    }

    #[test]
    fn unobserved_process_gets_new_level_and_unobserved_device_is_skipped() {
        let groups = vec![group_with_members(0, &["a.exe", "b.exe"], &["dev-1"])];
        let settings = Settings {
            smart_volume: false,
            keep_balance: true,
            step: 0.05,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(groups, settings);
        assert!(mixer.select(0, 0));

        let effects = mixer.raise(&observed(&[("a.exe", 0.4)], &[]));
        assert_close(process_volume(&effects, "a.exe"), 0.45);
        assert_close(process_volume(&effects, "b.exe"), 0.45);
        assert!(!effects.iter().any(|effect| matches!(
            effect,
            Effect::SetDeviceVolume { id, .. } | Effect::SetDeviceMute { id, .. } if id == "dev-1"
        )));
    }

    #[test]
    fn toggle_mute_emits_effects_in_member_order() {
        let groups = vec![group_with_members(
            0,
            &["p1.exe", "p2.exe"],
            &["dev-1", "dev-2"],
        )];
        let mut mixer = Mixer::new(groups, Settings::default());
        assert!(mixer.select(0, 0));

        let effects = mixer.toggle_mute();
        assert_eq!(
            effects,
            vec![
                Effect::SetProcessMute {
                    exe: "p1.exe".to_string(),
                    muted: true,
                },
                Effect::SetProcessMute {
                    exe: "p2.exe".to_string(),
                    muted: true,
                },
                Effect::SetDeviceMute {
                    id: "dev-1".to_string(),
                    muted: true,
                },
                Effect::SetDeviceMute {
                    id: "dev-2".to_string(),
                    muted: true,
                },
            ]
        );
        assert!(mixer.group(0).expect("group exists").muted);

        let effects = mixer.toggle_mute();
        assert!(effects.iter().all(|effect| match effect {
            Effect::SetProcessMute { muted, .. } | Effect::SetDeviceMute { muted, .. } => !muted,
            _ => false,
        }));
        assert!(!mixer.group(0).expect("group exists").muted);
    }

    #[test]
    fn raise_while_muted_unmutes_all_members() {
        let mut group = group_with_members(0, &["p.exe"], &["dev-1"]);
        group.muted = true;
        let settings = Settings {
            smart_volume: false,
            step: 0.05,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(vec![group], settings);
        assert!(mixer.select(0, 0));

        let effects = mixer.raise(&observed(&[("p.exe", 0.5)], &[("dev-1", 0.5)]));
        assert_eq!(
            effects,
            vec![
                Effect::SetProcessMute {
                    exe: "p.exe".to_string(),
                    muted: false,
                },
                Effect::SetProcessVolume {
                    exe: "p.exe".to_string(),
                    volume: 0.55,
                },
                Effect::SetDeviceMute {
                    id: "dev-1".to_string(),
                    muted: false,
                },
                Effect::SetDeviceVolume {
                    id: "dev-1".to_string(),
                    volume: 0.55,
                },
            ]
        );
        assert!(!mixer.group(0).expect("group exists").muted);
    }

    #[test]
    fn rotate_unmutes_on_rotating_a_muted_group_unmutes_it() {
        let mut group = group_with_members(0, &["p.exe"], &["dev-1"]);
        group.muted = true;
        let settings = Settings {
            smart_volume: false,
            step: 0.05,
            rotate_unmutes: true,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(vec![group], settings);
        assert!(mixer.select(0, 0));

        let effects = mixer.raise(&observed(&[("p.exe", 0.5)], &[("dev-1", 0.5)]));
        assert_eq!(
            effects,
            vec![
                Effect::SetProcessMute {
                    exe: "p.exe".to_string(),
                    muted: false,
                },
                Effect::SetProcessVolume {
                    exe: "p.exe".to_string(),
                    volume: 0.55,
                },
                Effect::SetDeviceMute {
                    id: "dev-1".to_string(),
                    muted: false,
                },
                Effect::SetDeviceVolume {
                    id: "dev-1".to_string(),
                    volume: 0.55,
                },
            ]
        );
        assert!(!mixer.group(0).expect("group exists").muted);
    }

    #[test]
    fn rotate_unmutes_off_rotating_changes_level_but_stays_muted() {
        let mut group = group_with_members(0, &["p.exe"], &["dev-1"]);
        group.muted = true;
        let settings = Settings {
            smart_volume: false,
            step: 0.05,
            rotate_unmutes: false,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(vec![group], settings);
        assert!(mixer.select(0, 0));

        // Raising changes the level but emits no mute effects and stays muted.
        let effects = mixer.raise(&observed(&[("p.exe", 0.5)], &[("dev-1", 0.5)]));
        assert_eq!(
            effects,
            vec![
                Effect::SetProcessVolume {
                    exe: "p.exe".to_string(),
                    volume: 0.55,
                },
                Effect::SetDeviceVolume {
                    id: "dev-1".to_string(),
                    volume: 0.55,
                },
            ]
        );
        let group = mixer.group(0).expect("group exists");
        assert!(group.muted);
        assert_close(group.level, 0.55);

        // Lowering behaves the same way.
        let effects = mixer.lower(&observed(&[("p.exe", 0.55)], &[("dev-1", 0.55)]));
        assert_close(process_volume(&effects, "p.exe"), 0.5);
        let group = mixer.group(0).expect("group exists");
        assert!(group.muted);
        assert_close(group.level, 0.5);

        // Only the mute toggle unmutes.
        let effects = mixer.toggle_mute();
        assert!(effects.iter().all(|effect| match effect {
            Effect::SetProcessMute { muted, .. } | Effect::SetDeviceMute { muted, .. } => !muted,
            _ => false,
        }));
        assert!(!mixer.group(0).expect("group exists").muted);
    }

    #[test]
    fn rotate_unmutes_off_set_level_still_unmutes() {
        let mut group = group_with_members(0, &["p.exe"], &["dev-1"]);
        group.muted = true;
        let settings = Settings {
            keep_balance: false,
            rotate_unmutes: false,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(vec![group], settings);

        let effects = mixer.set_level(0, 0.4, &observed(&[("p.exe", 0.5)], &[("dev-1", 0.5)]));
        assert!(effects
            .iter()
            .any(|effect| matches!(effect, Effect::SetProcessMute { muted: false, .. })));
        assert!(!mixer.group(0).expect("group exists").muted);
    }

    #[test]
    fn no_controlled_group_returns_empty_effects() {
        let mut mixer = Mixer::new(Vec::new(), Settings::default());
        assert!(mixer.raise(&Observed::default()).is_empty());
        assert!(mixer.lower(&Observed::default()).is_empty());
        assert!(mixer.toggle_mute().is_empty());
    }

    #[test]
    fn effects_are_processes_first_then_devices() {
        let groups = vec![group_with_members(0, &["p.exe"], &["dev-1"])];
        let settings = Settings {
            smart_volume: false,
            step: 0.05,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(groups, settings);
        assert!(mixer.select(0, 0));

        let effects = mixer.raise(&observed(&[("p.exe", 0.5)], &[("dev-1", 0.6)]));
        assert_eq!(effects.len(), 2);
        assert!(matches!(
            effects[0],
            Effect::SetProcessVolume { ref exe, .. } if exe == "p.exe"
        ));
        assert!(matches!(
            effects[1],
            Effect::SetDeviceVolume { ref id, .. } if id == "dev-1"
        ));
        assert_close(device_volume(&effects, "dev-1"), 0.6);
    }

    #[test]
    fn set_level_keep_balance_on_keeps_relative_balance() {
        let groups = vec![group_with_members(0, &["a.exe", "b.exe"], &[])];
        let settings = Settings {
            keep_balance: true,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(groups, settings);

        let effects = mixer.set_level(0, 0.6, &observed(&[("a.exe", 0.4), ("b.exe", 0.2)], &[]));

        let a = process_volume(&effects, "a.exe");
        let b = process_volume(&effects, "b.exe");
        assert_close(a / b, 2.0);
        assert_close((a + b) / 2.0, 0.6);
        assert_close(mixer.group(0).expect("group exists").level, 0.6);
    }

    #[test]
    fn set_level_keep_balance_off_equalises_members() {
        let groups = vec![group_with_members(0, &["a.exe", "b.exe"], &[])];
        let settings = Settings {
            keep_balance: false,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(groups, settings);

        let effects = mixer.set_level(0, 0.3, &observed(&[("a.exe", 0.9), ("b.exe", 0.1)], &[]));

        assert_close(process_volume(&effects, "a.exe"), 0.3);
        assert_close(process_volume(&effects, "b.exe"), 0.3);
    }

    #[test]
    fn set_level_from_silence_gives_every_member_the_target() {
        let groups = vec![group_with_members(0, &["a.exe", "b.exe", "c.exe"], &[])];
        let settings = Settings {
            keep_balance: true,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(groups, settings);

        let effects = mixer.set_level(0, 0.25, &observed(&[("a.exe", 0.0), ("b.exe", 0.0)], &[]));

        assert_close(process_volume(&effects, "a.exe"), 0.25);
        assert_close(process_volume(&effects, "b.exe"), 0.25);
        assert_close(process_volume(&effects, "c.exe"), 0.25);
    }

    #[test]
    fn set_level_clamps_the_target() {
        let groups = vec![group_with_members(0, &["a.exe"], &[])];
        let settings = Settings {
            keep_balance: false,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(groups, settings);

        let effects = mixer.set_level(0, 4.0, &observed(&[("a.exe", 0.5)], &[]));
        assert_close(process_volume(&effects, "a.exe"), 1.0);
        assert_close(mixer.group(0).expect("group exists").level, 1.0);

        let effects = mixer.set_level(0, -2.0, &observed(&[("a.exe", 0.5)], &[]));
        assert_close(process_volume(&effects, "a.exe"), 0.0);
        assert_close(mixer.group(0).expect("group exists").level, 0.0);
    }

    #[test]
    fn set_level_returns_no_effects_for_unknown_group() {
        let groups = vec![group_with_members(0, &["a.exe"], &[])];
        let mut mixer = Mixer::new(groups, Settings::default());

        assert!(mixer.set_level(99, 0.5, &Observed::default()).is_empty());
    }

    #[test]
    fn set_level_works_on_any_group_not_only_the_controlled_one() {
        let groups = vec![
            group_with_members(0, &["a.exe"], &[]),
            group_with_members(1, &["b.exe"], &[]),
        ];
        let settings = Settings {
            keep_balance: false,
            default_group: Some(0),
            ..Settings::default()
        };
        let mut mixer = Mixer::new(groups, settings);
        assert_eq!(mixer.controlled_group(), Some(0));

        let effects = mixer.set_level(1, 0.7, &observed(&[("a.exe", 0.5), ("b.exe", 0.5)], &[]));

        assert_close(process_volume(&effects, "b.exe"), 0.7);
        assert!(!effects.iter().any(
            |effect| matches!(effect, Effect::SetProcessVolume { exe, .. } if exe == "a.exe")
        ));
        assert_close(mixer.group(1).expect("group exists").level, 0.7);
    }

    #[test]
    fn set_muted_sets_state_and_emits_effects_for_any_group() {
        let groups = vec![group_with_members(0, &["p1.exe", "p2.exe"], &["dev-1"])];
        let mut mixer = Mixer::new(groups, Settings::default());

        let effects = mixer.set_muted(0, true);

        assert_eq!(
            effects,
            vec![
                Effect::SetProcessMute {
                    exe: "p1.exe".to_string(),
                    muted: true,
                },
                Effect::SetProcessMute {
                    exe: "p2.exe".to_string(),
                    muted: true,
                },
                Effect::SetDeviceMute {
                    id: "dev-1".to_string(),
                    muted: true,
                },
            ]
        );
        assert!(mixer.group(0).expect("group exists").muted);
        assert!(mixer.set_muted(99, true).is_empty());
    }

    #[test]
    fn set_level_unmutes_a_muted_group_first() {
        let mut group = group_with_members(0, &["p.exe"], &["dev-1"]);
        group.muted = true;
        let settings = Settings {
            keep_balance: false,
            ..Settings::default()
        };
        let mut mixer = Mixer::new(vec![group], settings);

        let effects = mixer.set_level(0, 0.4, &observed(&[("p.exe", 0.5)], &[("dev-1", 0.5)]));

        assert_eq!(
            effects,
            vec![
                Effect::SetProcessMute {
                    exe: "p.exe".to_string(),
                    muted: false,
                },
                Effect::SetProcessVolume {
                    exe: "p.exe".to_string(),
                    volume: 0.4,
                },
                Effect::SetDeviceMute {
                    id: "dev-1".to_string(),
                    muted: false,
                },
                Effect::SetDeviceVolume {
                    id: "dev-1".to_string(),
                    volume: 0.4,
                },
            ]
        );
        assert!(!mixer.group(0).expect("group exists").muted);
    }
}
