//! Backend-agnostic mixer engine logic.
//!
//! [`EngineCore`] owns the core [`Mixer`] and an [`AudioBackend`]. It is pure
//! with respect to Windows: every knob action is turned into core effects that
//! are then handed to the backend. The worker-thread runner in [`crate::runner`]
//! is a thin wrapper around this type.

use mixer_core::{GroupId, Mixer};
use mixer_input::{HookState, KeyEvent};

use crate::backend::AudioBackend;

/// Result of handling one key event or timer tick.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Whether the hook should swallow the system volume keys.
    pub swallow_volume_keys: bool,
    /// Whether engine or mixer state changed.
    pub changed: bool,
}

/// A UI-friendly view of one group.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupState {
    /// Stable group id.
    pub id: GroupId,
    /// Last known level in `0.0..=1.0`.
    pub level: f32,
    /// Whether the group is muted.
    pub muted: bool,
}

/// The last observed volume of one process member.
#[derive(Debug, Clone, PartialEq)]
pub struct MemberLevel {
    /// Group the process belongs to.
    pub group: GroupId,
    /// Executable name as configured (original casing).
    pub exe: String,
    /// Last observed volume in `0.0..=1.0`.
    pub volume: f32,
}

/// Why a [`StateSnapshot`] was produced.
///
/// The UI uses this to decide whether a change came from the hardware knob (and
/// should therefore show the volume overlay) or from its own controls.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SnapshotCause {
    /// A configured key or group-select key produced the change.
    Key,
    /// A command from the UI produced the change.
    Command,
    /// The engine was reloaded with a new configuration.
    Reload,
    /// The revert timer produced the change.
    Tick,
    /// The initial snapshot sent when the worker starts.
    #[default]
    Startup,
    /// The keyboard hook health changed (probe result or install failure).
    Health,
}

/// A UI-friendly view of the currently controlled group and all known state.
#[derive(Debug, Clone, PartialEq)]
pub struct StateSnapshot {
    /// Explicitly selected group, or the default group.
    pub controlled: Option<GroupId>,
    /// Display name of the controlled group.
    pub group_name: Option<String>,
    /// Last known level in `0.0..=1.0`; `0.0` when no group is controlled.
    pub level: f32,
    /// Whether the controlled group is muted.
    pub muted: bool,
    /// All configured groups with their last known level and mute state.
    pub groups: Vec<GroupState>,
    /// Last observed process member volumes for the group just acted on.
    pub members: Vec<MemberLevel>,
    /// Whether the keyboard hook is known to receive key events.
    pub hook_state: HookState,
    /// What produced this snapshot.
    pub cause: SnapshotCause,
}

/// The state machine that turns key events into audio effects.
pub struct EngineCore<B: AudioBackend> {
    mixer: Mixer,
    backend: B,
    members: Vec<MemberLevel>,
    hook_state: HookState,
}

impl<B: AudioBackend> EngineCore<B> {
    /// Creates an engine core around a mixer and an audio backend.
    pub fn new(mixer: Mixer, backend: B) -> Self {
        Self {
            mixer,
            backend,
            members: Vec::new(),
            hook_state: HookState::Unknown,
        }
    }

    /// Records the current keyboard hook health for future snapshots.
    pub fn set_hook_state(&mut self, state: HookState) {
        self.hook_state = state;
    }

    /// Returns the last recorded keyboard hook health.
    pub fn hook_state(&self) -> HookState {
        self.hook_state
    }

    /// Handles one key event at the given monotonic time in milliseconds.
    pub fn handle_event(&mut self, ev: KeyEvent, now_ms: u64) -> Outcome {
        let changed = match ev {
            KeyEvent::Raise => self.adjust(true),
            KeyEvent::Lower => self.adjust(false),
            KeyEvent::Mute => {
                let Some(id) = self.mixer.controlled_group() else {
                    return self.outcome(false);
                };
                self.observe_group(id);
                let effects = self.mixer.toggle_mute();
                let changed = !effects.is_empty();
                self.backend.apply(&effects);
                changed
            }
            KeyEvent::SelectGroup(id) => {
                let changed = self.mixer.select(id, now_ms);
                if changed {
                    self.observe_group(id);
                }
                changed
            }
            KeyEvent::Captured(_) => false,
        };

        self.outcome(changed)
    }

    /// Sets the absolute level of `id`, observing only that group's members.
    pub fn set_group_level(&mut self, id: GroupId, level: f32) -> Outcome {
        let Some(observed) = self.observe_group(id) else {
            return self.outcome(false);
        };
        let effects = self.mixer.set_level(id, level, &observed);
        let changed = !effects.is_empty();
        self.backend.apply(&effects);
        self.outcome(changed)
    }

    /// Sets the mute state of `id`, observing only that group's members.
    pub fn set_group_muted(&mut self, id: GroupId, muted: bool) -> Outcome {
        let Some(_observed) = self.observe_group(id) else {
            return self.outcome(false);
        };
        let effects = self.mixer.set_muted(id, muted);
        let changed = !effects.is_empty();
        self.backend.apply(&effects);
        self.outcome(changed)
    }

    /// Selects `id` as the controlled group and records its member levels.
    pub fn select_group(&mut self, id: GroupId, now_ms: u64) -> Outcome {
        let changed = self.mixer.select(id, now_ms);
        if changed {
            self.observe_group(id);
        }
        self.outcome(changed)
    }

    /// Advances the revert timer and reports whether the selection reverted.
    pub fn tick(&mut self, now_ms: u64) -> Outcome {
        let changed = self.mixer.tick(now_ms);
        if changed {
            if let Some(id) = self.mixer.controlled_group() {
                self.observe_group(id);
            }
        }
        self.outcome(changed)
    }

    /// Whether the hook should swallow the system volume keys.
    ///
    /// Swallowing is only useful when the controlled group has at least one
    /// process or device to act on. An empty group would otherwise make the
    /// knob do nothing at all, so the keys keep controlling system volume.
    pub fn should_swallow_volume_keys(&self) -> bool {
        let Some(id) = self.mixer.controlled_group() else {
            return false;
        };
        self.mixer
            .group(id)
            .is_some_and(|group| !group.processes.is_empty() || !group.devices.is_empty())
    }

    /// Returns a snapshot of the controlled group and all group state.
    ///
    /// The cause is [`SnapshotCause::Startup`]; callers that know why they are
    /// taking the snapshot should use [`EngineCore::snapshot_with`].
    pub fn snapshot(&self) -> StateSnapshot {
        self.snapshot_with(SnapshotCause::Startup)
    }

    /// Returns a snapshot tagged with the event that produced it.
    pub fn snapshot_with(&self, cause: SnapshotCause) -> StateSnapshot {
        let controlled = self.mixer.controlled_group();
        let group = controlled.and_then(|id| self.mixer.group(id));

        StateSnapshot {
            controlled,
            group_name: group.map(|group| group.name.clone()),
            level: group.map_or(0.0, |group| group.level),
            muted: group.is_some_and(|group| group.muted),
            groups: self
                .mixer
                .groups()
                .iter()
                .map(|group| GroupState {
                    id: group.id,
                    level: group.level,
                    muted: group.muted,
                })
                .collect(),
            members: self.members.clone(),
            hook_state: self.hook_state,
            cause,
        }
    }

    /// Returns the backend, for inspection in tests.
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Returns the backend mutably, for test setup and inspection.
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Observes only `id`'s members and remembers their process volumes.
    fn observe_group(&mut self, id: GroupId) -> Option<mixer_core::Observed> {
        let group = self.mixer.group(id)?.clone();
        let observed = self.backend.observe(&[&group]);
        self.members = group
            .processes
            .iter()
            .filter_map(|process| {
                observed
                    .process_volumes
                    .get(&process.to_lowercase())
                    .copied()
                    .map(|volume| MemberLevel {
                        group: id,
                        exe: process.clone(),
                        volume,
                    })
            })
            .collect();
        Some(observed)
    }

    fn outcome(&self, changed: bool) -> Outcome {
        Outcome {
            swallow_volume_keys: self.should_swallow_volume_keys(),
            changed,
        }
    }

    /// Adjusts the controlled group by one step in the given direction.
    fn adjust(&mut self, raise: bool) -> bool {
        let Some(id) = self.mixer.controlled_group() else {
            return false;
        };
        let Some(observed) = self.observe_group(id) else {
            return false;
        };

        let effects = if raise {
            self.mixer.raise(&observed)
        } else {
            self.mixer.lower(&observed)
        };
        let changed = !effects.is_empty();
        self.backend.apply(&effects);
        changed
    }
}

#[cfg(test)]
mod tests {
    use mixer_core::{Effect, Group, Settings};
    use mixer_input::KeyCombo;

    use super::*;
    use crate::backend::FakeAudio;

    fn group(id: GroupId, name: &str, processes: &[&str]) -> Group {
        let mut group = Group::new(id, name);
        for process in processes {
            assert!(group.add_process(process), "duplicate process {process}");
        }
        group
    }

    fn settings_for(default_group: Option<GroupId>) -> Settings {
        Settings {
            default_group,
            step: 0.05,
            keep_balance: false,
            smart_volume: false,
            rotate_unmutes: true,
            revert_secs: 20,
        }
    }

    fn core_with(groups: Vec<Group>, settings: Settings, fake: FakeAudio) -> EngineCore<FakeAudio> {
        EngineCore::new(Mixer::new(groups, settings), fake)
    }

    fn fake_with(volumes: &[(&str, f32)]) -> FakeAudio {
        let mut fake = FakeAudio::new();
        for (exe, volume) in volumes {
            fake.set_process_volume(exe, *volume);
        }
        fake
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
                Effect::SetProcessVolume { exe: name, volume }
                    if name.eq_ignore_ascii_case(exe) =>
                {
                    Some(*volume)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing volume effect for {exe}"))
    }

    fn touches_exe(effects: &[Effect], exe: &str) -> bool {
        effects.iter().any(|effect| match effect {
            Effect::SetProcessVolume { exe: name, .. }
            | Effect::SetProcessMute { exe: name, .. } => name.eq_ignore_ascii_case(exe),
            Effect::SetDeviceVolume { .. } | Effect::SetDeviceMute { .. } => false,
        })
    }

    #[test]
    fn raise_only_affects_controlled_group_members() {
        let groups = vec![
            group(1, "Main", &["brave.exe", "Feishin.exe"]),
            group(2, "Games", &["steam.exe"]),
        ];
        let fake = fake_with(&[("brave.exe", 0.5), ("Feishin.exe", 0.5), ("steam.exe", 0.5)]);
        let mut core = core_with(groups, settings_for(Some(1)), fake);

        let outcome = core.handle_event(KeyEvent::Raise, 0);

        assert!(outcome.changed);
        assert!(outcome.swallow_volume_keys);
        assert_eq!(core.backend().observe_calls(), &[vec![1]]);
        assert_eq!(core.backend().applied().len(), 2);
        assert_close(process_volume(core.backend().applied(), "brave.exe"), 0.55);
        assert_close(
            process_volume(core.backend().applied(), "Feishin.exe"),
            0.55,
        );
        assert!(!touches_exe(core.backend().applied(), "steam.exe"));
    }

    #[test]
    fn lower_only_affects_controlled_group_members() {
        let groups = vec![
            group(1, "Main", &["brave.exe"]),
            group(2, "Games", &["steam.exe"]),
        ];
        let fake = fake_with(&[("brave.exe", 0.5), ("steam.exe", 0.5)]);
        let mut core = core_with(groups, settings_for(Some(1)), fake);

        let outcome = core.handle_event(KeyEvent::Lower, 0);

        assert!(outcome.changed);
        assert_eq!(core.backend().observe_calls(), &[vec![1]]);
        assert_eq!(core.backend().applied().len(), 1);
        assert_close(process_volume(core.backend().applied(), "brave.exe"), 0.45);
        assert!(!touches_exe(core.backend().applied(), "steam.exe"));
    }

    #[test]
    fn mute_toggles_group_state() {
        let groups = vec![group(1, "Main", &["brave.exe", "Feishin.exe"])];
        let mut core = core_with(
            groups,
            settings_for(Some(1)),
            fake_with(&[("brave.exe", 0.5), ("Feishin.exe", 0.5)]),
        );

        let outcome = core.handle_event(KeyEvent::Mute, 0);

        assert!(outcome.changed);
        assert_eq!(
            core.backend().applied().to_vec(),
            vec![
                Effect::SetProcessMute {
                    exe: "brave.exe".to_string(),
                    muted: true,
                },
                Effect::SetProcessMute {
                    exe: "Feishin.exe".to_string(),
                    muted: true,
                },
            ]
        );
        assert!(core.snapshot().muted);

        core.backend_mut().clear_applied();
        let outcome = core.handle_event(KeyEvent::Mute, 1);

        assert!(outcome.changed);
        assert_eq!(
            core.backend().applied().to_vec(),
            vec![
                Effect::SetProcessMute {
                    exe: "brave.exe".to_string(),
                    muted: false,
                },
                Effect::SetProcessMute {
                    exe: "Feishin.exe".to_string(),
                    muted: false,
                },
            ]
        );
        assert!(!core.snapshot().muted);
    }

    #[test]
    fn no_controlled_group_does_nothing_and_does_not_swallow() {
        let groups = vec![group(1, "Main", &["brave.exe"])];
        let fake = fake_with(&[("brave.exe", 0.5)]);
        let mut core = core_with(groups, settings_for(None), fake);

        for event in [KeyEvent::Raise, KeyEvent::Lower, KeyEvent::Mute] {
            let outcome = core.handle_event(event, 0);
            assert!(!outcome.changed);
            assert!(!outcome.swallow_volume_keys);
        }

        assert!(core.backend().applied().is_empty());
        assert!(core.backend().observe_calls().is_empty());

        let snapshot = core.snapshot();
        assert_eq!(snapshot.controlled, None);
        assert_eq!(snapshot.group_name, None);
        assert_eq!(snapshot.level, 0.0);
        assert!(!snapshot.muted);
    }

    #[test]
    fn empty_controlled_group_does_not_swallow_volume_keys() {
        let groups = vec![Group::new(1, "Main")];
        let mut core = core_with(groups, settings_for(Some(1)), FakeAudio::new());

        assert!(!core.should_swallow_volume_keys());
        for event in [KeyEvent::Raise, KeyEvent::Lower, KeyEvent::Mute] {
            let outcome = core.handle_event(event, 0);
            assert!(!outcome.swallow_volume_keys);
        }
        assert!(!core.tick(1).swallow_volume_keys);
    }

    #[test]
    fn controlled_group_with_a_process_swallows_volume_keys() {
        let mut main = Group::new(1, "Main");
        assert!(main.add_process("brave.exe"));
        let mut core = core_with(vec![main], settings_for(Some(1)), FakeAudio::new());

        assert!(core.should_swallow_volume_keys());
        assert!(core.handle_event(KeyEvent::Raise, 0).swallow_volume_keys);
        assert!(core.tick(1).swallow_volume_keys);
    }

    #[test]
    fn selecting_a_group_then_raising_acts_on_it() {
        let groups = vec![
            group(1, "Main", &["brave.exe"]),
            group(2, "Games", &["steam.exe"]),
        ];
        let fake = fake_with(&[("brave.exe", 0.5), ("steam.exe", 0.5)]);
        let mut core = core_with(groups, settings_for(Some(1)), fake);

        let selected = core.handle_event(KeyEvent::SelectGroup(2), 1_000);
        assert!(selected.changed);
        assert!(selected.swallow_volume_keys);
        assert!(core.backend().applied().is_empty());

        let outcome = core.handle_event(KeyEvent::Raise, 1_010);

        assert!(outcome.changed);
        // Selecting observed the new group; raising observed it again.
        assert_eq!(core.backend().observe_calls(), &[vec![2], vec![2]]);
        assert_eq!(core.backend().applied().len(), 1);
        assert_close(process_volume(core.backend().applied(), "steam.exe"), 0.55);
        assert!(!touches_exe(core.backend().applied(), "brave.exe"));

        let snapshot = core.snapshot();
        assert_eq!(snapshot.controlled, Some(2));
        assert_eq!(snapshot.group_name.as_deref(), Some("Games"));
        assert_close(snapshot.level, 0.55);
    }

    #[test]
    fn tick_reverts_selection_to_default_group() {
        let groups = vec![
            group(1, "Main", &["brave.exe"]),
            group(2, "Games", &["steam.exe"]),
        ];
        let mut settings = settings_for(Some(1));
        settings.revert_secs = 2;
        let mut core = core_with(groups, settings, fake_with(&[("steam.exe", 0.5)]));

        assert!(core.handle_event(KeyEvent::SelectGroup(2), 1_000).changed);

        let before = core.tick(2_999);
        assert!(!before.changed);
        assert!(before.swallow_volume_keys);
        assert_eq!(core.snapshot().controlled, Some(2));

        let reverted = core.tick(3_000);
        assert!(reverted.changed);
        assert!(reverted.swallow_volume_keys);

        let snapshot = core.snapshot();
        assert_eq!(snapshot.controlled, Some(1));
        assert_eq!(snapshot.group_name.as_deref(), Some("Main"));
    }

    #[test]
    fn keep_balance_keeps_ratio_through_engine() {
        let groups = vec![group(1, "Main", &["a.exe", "b.exe"])];
        let fake = fake_with(&[("a.exe", 0.4), ("b.exe", 0.2)]);
        let mut settings = settings_for(Some(1));
        settings.keep_balance = true;
        let mut core = core_with(groups, settings, fake);

        let outcome = core.handle_event(KeyEvent::Raise, 0);

        assert!(outcome.changed);
        let a = process_volume(core.backend().applied(), "a.exe");
        let b = process_volume(core.backend().applied(), "b.exe");
        assert_close(a, 0.466_666_7);
        assert_close(b, 0.233_333_33);
        assert_close(a / b, 2.0);
        assert_close(core.snapshot().level, 0.35);
    }

    #[test]
    fn snapshot_tracks_level_and_mute_state() {
        let groups = vec![group(1, "Main", &["brave.exe"])];
        let mut core = core_with(
            groups,
            settings_for(Some(1)),
            fake_with(&[("brave.exe", 0.5)]),
        );

        let initial = core.snapshot();
        assert_eq!(initial.controlled, Some(1));
        assert_eq!(initial.group_name.as_deref(), Some("Main"));
        assert_close(initial.level, 0.5);
        assert!(!initial.muted);

        core.handle_event(KeyEvent::Raise, 0);
        assert_close(core.snapshot().level, 0.55);

        core.handle_event(KeyEvent::Mute, 1);
        let muted = core.snapshot();
        assert_eq!(muted.controlled, Some(1));
        assert_close(muted.level, 0.55);
        assert!(muted.muted);
    }

    #[test]
    fn captured_events_are_ignored() {
        let groups = vec![group(1, "Main", &["brave.exe"])];
        let mut core = core_with(groups, settings_for(Some(1)), fake_with(&[]));

        let captured = KeyEvent::Captured(KeyCombo::parse("F13").expect("F13 parses"));
        let outcome = core.handle_event(captured, 0);

        assert!(!outcome.changed);
        assert!(outcome.swallow_volume_keys);
        assert!(core.backend().applied().is_empty());
        assert!(core.backend().observe_calls().is_empty());
    }

    #[test]
    fn selecting_unknown_group_changes_nothing_but_keeps_swallowing() {
        let groups = vec![group(1, "Main", &["brave.exe"])];
        let mut core = core_with(groups, settings_for(Some(1)), fake_with(&[]));

        let outcome = core.handle_event(KeyEvent::SelectGroup(99), 0);

        assert!(!outcome.changed);
        assert!(outcome.swallow_volume_keys);
        assert_eq!(core.snapshot().controlled, Some(1));
        assert!(core.backend().applied().is_empty());
    }

    #[test]
    fn set_group_level_observes_and_acts_on_the_requested_group() {
        let groups = vec![
            group(1, "Main", &["brave.exe"]),
            group(2, "Games", &["steam.exe"]),
        ];
        let fake = fake_with(&[("brave.exe", 0.5), ("steam.exe", 0.5)]);
        let mut core = core_with(groups, settings_for(Some(1)), fake);

        let outcome = core.set_group_level(2, 0.7);

        assert!(outcome.changed);
        assert_eq!(core.backend().observe_calls(), &[vec![2]]);
        assert_eq!(core.backend().applied().len(), 1);
        assert_close(process_volume(core.backend().applied(), "steam.exe"), 0.7);
        assert!(!touches_exe(core.backend().applied(), "brave.exe"));

        let snapshot = core.snapshot();
        assert_close(snapshot.level, 0.5);
        assert_eq!(
            snapshot
                .groups
                .iter()
                .find(|group| group.id == 2)
                .map(|group| group.level),
            Some(0.7)
        );
        assert_eq!(
            snapshot.members,
            vec![MemberLevel {
                group: 2,
                exe: "steam.exe".to_string(),
                volume: 0.5,
            }]
        );
    }

    #[test]
    fn set_group_muted_updates_state_and_member_levels() {
        let groups = vec![group(1, "Main", &["brave.exe", "Feishin.exe"])];
        let fake = fake_with(&[("brave.exe", 0.4), ("Feishin.exe", 0.6)]);
        let mut core = core_with(groups, settings_for(Some(1)), fake);

        let outcome = core.set_group_muted(1, true);

        assert!(outcome.changed);
        assert_eq!(core.backend().observe_calls(), &[vec![1]]);
        assert!(core.snapshot().muted);
        assert_eq!(core.snapshot().members.len(), 2);
        assert!(core
            .backend()
            .applied()
            .iter()
            .all(|effect| matches!(effect, Effect::SetProcessMute { muted: true, .. })));

        core.backend_mut().clear_applied();
        core.set_group_muted(1, false);
        assert!(!core.snapshot().muted);
        assert!(core
            .backend()
            .applied()
            .iter()
            .all(|effect| matches!(effect, Effect::SetProcessMute { muted: false, .. })));
    }

    #[test]
    fn select_group_observes_members_and_updates_controlled_group() {
        let groups = vec![
            group(1, "Main", &["brave.exe"]),
            group(2, "Games", &["steam.exe"]),
        ];
        let fake = fake_with(&[("brave.exe", 0.5), ("steam.exe", 0.3)]);
        let mut core = core_with(groups, settings_for(Some(1)), fake);

        let outcome = core.select_group(2, 10);

        assert!(outcome.changed);
        assert_eq!(core.backend().observe_calls(), &[vec![2]]);
        assert!(core.backend().applied().is_empty());
        let snapshot = core.snapshot();
        assert_eq!(snapshot.controlled, Some(2));
        assert_eq!(snapshot.group_name.as_deref(), Some("Games"));
        assert_eq!(
            snapshot.members,
            vec![MemberLevel {
                group: 2,
                exe: "steam.exe".to_string(),
                volume: 0.3,
            }]
        );
    }

    #[test]
    fn set_group_level_with_unknown_id_does_nothing() {
        let groups = vec![group(1, "Main", &["brave.exe"])];
        let mut core = core_with(groups, settings_for(Some(1)), fake_with(&[]));

        let outcome = core.set_group_level(99, 0.5);
        assert!(!outcome.changed);
        assert!(core.backend().observe_calls().is_empty());
        assert!(core.backend().applied().is_empty());
        assert!(core.snapshot().members.is_empty());
    }

    #[test]
    fn snapshot_with_records_the_cause() {
        let groups = vec![group(1, "Main", &["brave.exe"])];
        let core = core_with(groups, settings_for(Some(1)), fake_with(&[]));

        assert_eq!(core.snapshot().cause, SnapshotCause::Startup);
        for cause in [
            SnapshotCause::Key,
            SnapshotCause::Command,
            SnapshotCause::Reload,
            SnapshotCause::Tick,
            SnapshotCause::Health,
        ] {
            assert_eq!(core.snapshot_with(cause).cause, cause);
        }
    }

    #[test]
    fn snapshots_carry_the_recorded_hook_state() {
        let groups = vec![group(1, "Main", &["brave.exe"])];
        let mut core = core_with(groups, settings_for(Some(1)), fake_with(&[]));

        assert_eq!(core.snapshot().hook_state, HookState::Unknown);

        for state in [
            HookState::Active,
            HookState::NotReceiving,
            HookState::InstallFailed,
        ] {
            core.set_hook_state(state);
            assert_eq!(core.hook_state(), state);
            assert_eq!(core.snapshot().hook_state, state);
        }
    }

    #[test]
    fn snapshot_lists_all_groups_and_clears_members_when_unknown() {
        let groups = vec![
            group(1, "Main", &["brave.exe"]),
            group(2, "Games", &["steam.exe"]),
        ];
        let core = core_with(groups, settings_for(Some(1)), fake_with(&[]));

        let snapshot = core.snapshot();
        assert_eq!(snapshot.groups.len(), 2);
        assert_eq!(snapshot.groups[0].id, 1);
        assert_eq!(snapshot.groups[1].id, 2);
        assert!(snapshot.members.is_empty());
    }
}
