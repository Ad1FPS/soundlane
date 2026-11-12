//! Pure conversions between the persistent configuration, engine snapshots,
//! and the rows the Slint window displays.
//!
//! Everything here is deterministic and free of UI or Windows calls, so it can
//! be unit tested without creating a window or starting the engine.

use std::collections::{BTreeMap, BTreeSet};

use mixer_audio::{AudioDevice, AudioSession};
use mixer_core::{Config, GroupId, Theme};
use mixer_engine::{HookState, KeyCombo, StateSnapshot};
use mixer_platform::icons::{fallback_color, fallback_letter};
use mixer_platform::IntegrityLevel;

/// A running application that currently owns an audio session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningApp {
    /// Executable file name, for example `brave.exe`.
    pub exe_name: String,
    /// Full executable path, or empty when it could not be queried.
    pub exe_path: String,
}

/// One selectable output device in the device picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceChoice {
    /// Endpoint id.
    pub id: String,
    /// Friendly device name.
    pub name: String,
    /// Whether Windows reports this as the default render endpoint.
    pub is_default: bool,
}

/// One process or device row in the centre panel.
#[derive(Debug, Clone, PartialEq)]
pub struct AppRow {
    /// Display name: executable name, or the device's friendly name.
    pub name: String,
    /// Letter shown in the fallback badge.
    pub letter: String,
    /// Fallback badge colour as RGB.
    pub badge_color: (u8, u8, u8),
    /// Observed volume as `0.0..=100.0`; `None` when no level is known.
    pub percent: Option<f32>,
    /// Whether this row represents an output device rather than a process.
    pub is_device: bool,
}

/// One group in the left rail.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupRow {
    /// Stable group id.
    pub id: GroupId,
    /// Display name.
    pub name: String,
    /// Level as `0.0..=100.0`.
    pub percent: f32,
    /// Whether the group is muted.
    pub muted: bool,
    /// Process rows followed by device rows.
    pub apps: Vec<AppRow>,
}

/// Converts a level in `0.0..=1.0` to a percentage.
pub fn level_to_percent(level: f32) -> f32 {
    level.clamp(0.0, 1.0) * 100.0
}

/// Converts a percentage to a level in `0.0..=1.0`.
pub fn percent_to_level(percent: f32) -> f32 {
    (percent / 100.0).clamp(0.0, 1.0)
}

/// Lowest supported volume step, in percent.
pub const STEP_MIN: u32 = 1;
/// Highest supported volume step, in percent.
pub const STEP_MAX: u32 = 20;
/// Highest supported revert delay, in seconds.
pub const REVERT_MAX_SECS: u32 = 120;

/// Converts a slider position in `0.0..=100.0` to a whole step in `1..=20`.
pub fn step_from_slider(slider: f32) -> u32 {
    let value = 1.0 + slider.clamp(0.0, 100.0) * (STEP_MAX - STEP_MIN) as f32 / 100.0;
    value.round().clamp(STEP_MIN as f32, STEP_MAX as f32) as u32
}

/// Converts a whole step in `1..=20` to a slider position in `0.0..=100.0`.
pub fn slider_from_step(step: u32) -> f32 {
    let step = step.clamp(STEP_MIN, STEP_MAX);
    (step - STEP_MIN) as f32 * 100.0 / (STEP_MAX - STEP_MIN) as f32
}

/// Converts `settings.step` (a fraction) to a whole step percentage.
pub fn step_percent_from_settings(step: f32) -> u32 {
    (step * 100.0)
        .round()
        .clamp(STEP_MIN as f32, STEP_MAX as f32) as u32
}

/// Converts a whole step percentage to `settings.step`.
pub fn settings_step(step: u32) -> f32 {
    step.clamp(STEP_MIN, STEP_MAX) as f32 / 100.0
}

/// Converts a revert slider position in `0.0..=100.0` to seconds in `0..=120`.
pub fn revert_from_slider(slider: f32) -> u32 {
    (slider.clamp(0.0, 100.0) * REVERT_MAX_SECS as f32 / 100.0).round() as u32
}

/// Converts revert seconds in `0..=120` to a slider position in `0.0..=100.0`.
pub fn slider_from_revert(seconds: u32) -> f32 {
    seconds.min(REVERT_MAX_SECS) as f32 * 100.0 / REVERT_MAX_SECS as f32
}

/// Which chime a mute transition should play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chime {
    /// The group just became muted.
    Mute,
    /// The group just became unmuted.
    Unmute,
}

/// Chooses a chime for a mute-state transition.
///
/// Nothing is played when chimes are disabled, when the change was not caused
/// by the user, or when the mute state did not actually change.
pub fn chime_for_transition(
    prev_muted: bool,
    now_muted: bool,
    chime_enabled: bool,
    user_initiated: bool,
) -> Option<Chime> {
    if !chime_enabled || !user_initiated || prev_muted == now_muted {
        return None;
    }
    Some(if now_muted {
        Chime::Mute
    } else {
        Chime::Unmute
    })
}

/// Returns the configured default group's index, or `0` when it is unset.
pub fn default_group_index(config: &Config) -> i32 {
    config
        .settings
        .default_group
        .and_then(|id| config.groups.iter().position(|group| group.id == id))
        .map_or(0, |index| index as i32)
}

/// Returns the group id at `index`, or `None` when the index is out of range.
pub fn group_id_for_index(config: &Config, index: i32) -> Option<GroupId> {
    usize::try_from(index)
        .ok()
        .and_then(|index| config.groups.get(index))
        .map(|group| group.id)
}

/// Maps a theme to the segmented control's index (Dark, Light, Auto).
pub fn theme_mode(theme: Theme) -> i32 {
    match theme {
        Theme::Dark => 0,
        Theme::Light => 1,
        Theme::System => 2,
    }
}

/// Maps a segmented control index back to a theme.
pub fn theme_from_mode(mode: i32) -> Theme {
    match mode {
        1 => Theme::Light,
        2 => Theme::System,
        _ => Theme::Dark,
    }
}

/// Whether the UI should use the dark palette.
///
/// Auto follows the Windows app theme; `system_uses_light` should be sampled by
/// the caller so this stays pure.
pub fn effective_dark(theme: Theme, system_uses_light: bool) -> bool {
    match theme {
        Theme::Dark => true,
        Theme::Light => false,
        Theme::System => !system_uses_light,
    }
}

/// A binding slot that can own one key combination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyBindingSlot {
    /// The raise-volume key.
    Raise,
    /// The lower-volume key.
    Lower,
    /// The mute key.
    Mute,
    /// A group's select key.
    GroupSelect(GroupId),
}

/// Returns a description of a different binding that already uses `combo`.
///
/// `target` is excluded, so replacing a binding with the same combination is
/// always allowed. Invalid configured key strings are ignored. The returned
/// description is suitable for `That key is already used for <what>`.
pub fn key_conflict(config: &Config, combo: KeyCombo, target: KeyBindingSlot) -> Option<String> {
    let matches = |text: &str| KeyCombo::parse(text) == Some(combo);

    if target != KeyBindingSlot::Raise && matches(&config.keys.raise) {
        return Some("Raise".to_string());
    }
    if target != KeyBindingSlot::Lower && matches(&config.keys.lower) {
        return Some("Lower".to_string());
    }
    if target != KeyBindingSlot::Mute && matches(&config.keys.mute) {
        return Some("Mute".to_string());
    }

    for group in &config.groups {
        if target == KeyBindingSlot::GroupSelect(group.id) {
            continue;
        }
        if group.select_key.as_deref().is_some_and(matches) {
            return Some(format!("the \"{}\" group", group.name));
        }
    }

    None
}

/// Turns a configured key name into a friendlier chip label.
///
/// `VolumeUp` becomes `Volume Up`, `VolumeMute` becomes `Mute`,
/// `MediaPlayPause` becomes `Play/Pause`, and chords keep a spaced `+`.
pub fn prettify_key(key: &str) -> String {
    let parts: Vec<String> = key
        .split('+')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(prettify_key_part)
        .collect();
    parts.join(" + ")
}

fn prettify_key_part(part: &str) -> String {
    // Special labels that cannot be produced by splitting CamelCase.
    if part.eq_ignore_ascii_case("VolumeUp") {
        return "Volume Up".to_string();
    }
    if part.eq_ignore_ascii_case("VolumeDown") {
        return "Volume Down".to_string();
    }
    if part.eq_ignore_ascii_case("VolumeMute") {
        return "Mute".to_string();
    }
    if part.eq_ignore_ascii_case("MediaPlayPause") {
        return "Play/Pause".to_string();
    }
    if part.eq_ignore_ascii_case("PageUp") {
        return "Page Up".to_string();
    }
    if part.eq_ignore_ascii_case("PageDown") {
        return "Page Down".to_string();
    }

    let mut text = String::with_capacity(part.len() + 4);
    let mut previous: Option<char> = None;
    for character in part.chars() {
        if character.is_uppercase()
            && previous.is_some_and(|previous| previous.is_lowercase() || previous.is_ascii_digit())
        {
            text.push(' ');
        }
        text.push(character);
        previous = Some(character);
    }
    text
}

/// Display label for a group's configured select key: prettified, or `none`.
pub fn select_key_label(select_key: Option<&str>) -> String {
    let Some(text) = select_key.map(str::trim).filter(|text| !text.is_empty()) else {
        return "none".to_string();
    };
    match KeyCombo::parse(text) {
        // The parsed form is canonical, so configs with odd casing still show
        // the same pretty label as freshly captured combos.
        Some(combo) => prettify_key(&combo.to_string()),
        None => prettify_key(text),
    }
}

/// Whether a combo has at least one modifier.
pub fn key_has_modifier(key: &str) -> bool {
    KeyCombo::parse(key).is_some_and(|combo| combo.ctrl || combo.alt || combo.shift || combo.win)
}

/// Turns audio sessions into the sorted, de-duplicated running-app picker list.
///
/// Sessions without an executable name, system-sounds sessions, and sessions
/// owned by PID 0 are skipped. Entries are keyed by lowercase executable name;
/// when several sessions share a name, the first known full path wins. The
/// result is sorted by executable name, case-insensitively.
pub fn running_audio_apps(sessions: &[AudioSession]) -> Vec<RunningApp> {
    let mut apps: BTreeMap<String, RunningApp> = BTreeMap::new();
    for session in sessions {
        let exe_name = session.exe_name.trim();
        if session.is_system_sounds || session.pid == 0 || exe_name.is_empty() {
            continue;
        }
        let key = exe_name.to_lowercase();
        match apps.get_mut(&key) {
            Some(existing) if existing.exe_path.trim().is_empty() => {
                let path = session.exe_path.trim();
                if !path.is_empty() {
                    existing.exe_path = path.to_string();
                }
            }
            Some(_) => {}
            None => {
                apps.insert(
                    key,
                    RunningApp {
                        exe_name: exe_name.to_string(),
                        exe_path: session.exe_path.trim().to_string(),
                    },
                );
            }
        }
    }
    apps.into_values().collect()
}

/// Converts audio devices into picker entries, preserving enumeration order.
pub fn device_choices(devices: &[AudioDevice]) -> Vec<DeviceChoice> {
    devices
        .iter()
        .map(|device| DeviceChoice {
            id: device.id.clone(),
            name: device.name.clone(),
            is_default: device.is_default,
        })
        .collect()
}

/// Fills in missing process paths from the running-app list.
///
/// Matching is by executable name, case-insensitively. Existing stored paths
/// are never overwritten. Returns whether any path was learned.
pub fn resolve_process_paths(config: &mut Config, apps: &[RunningApp]) -> bool {
    let known: BTreeMap<String, &str> = apps
        .iter()
        .filter(|app| !app.exe_path.trim().is_empty())
        .map(|app| (app.exe_name.to_lowercase(), app.exe_path.trim()))
        .collect();

    let mut changed = false;
    for group in &mut config.groups {
        for index in 0..group.processes.len() {
            let process = group.processes[index].clone();
            if group.process_path(&process).is_some() {
                continue;
            }
            if let Some(path) = known.get(&process.to_lowercase()) {
                group.set_process_path(&process, path);
                changed = true;
            }
        }
    }
    changed
}

/// Returns the unique process names that still have no stored executable path.
///
/// Names are trimmed, matched case-insensitively, and returned in config order,
/// which keeps resolver logging deterministic. Blank names are ignored.
pub fn missing_process_names(config: &Config) -> Vec<String> {
    let mut names = Vec::new();
    let mut seen = BTreeSet::new();
    for group in &config.groups {
        for process in &group.processes {
            let process = process.trim();
            if process.is_empty() || group.process_path(process).is_some() {
                continue;
            }
            if seen.insert(process.to_lowercase()) {
                names.push(process.to_string());
            }
        }
    }
    names
}

/// Applies newly found executable paths to every group that still lacks one.
///
/// `found` is a list of `(process name, full path)` pairs. Matching is by
/// executable name, case-insensitively, and an already stored path is never
/// overwritten. Returns whether any path was learned.
pub fn apply_process_paths(config: &mut Config, found: &[(String, String)]) -> bool {
    let mut changed = false;
    for group in &mut config.groups {
        for index in 0..group.processes.len() {
            let process = group.processes[index].clone();
            if group.process_path(&process).is_some() {
                continue;
            }
            let Some((_, path)) = found
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(&process))
            else {
                continue;
            };
            let path = path.trim();
            if !path.is_empty() {
                group.set_process_path(&process, path);
                changed = true;
            }
        }
    }
    changed
}

/// Returns a unique, trimmed name for group `id`, or `None` for a blank input.
///
/// A name already used by another group (case-insensitively) gets ` 2`, then
/// ` 3`, and so on until it is unique.
pub fn unique_group_name(config: &Config, id: GroupId, requested: &str) -> Option<String> {
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        return None;
    }
    let taken = |candidate: &str| {
        config
            .groups
            .iter()
            .any(|group| group.id != id && group.name.eq_ignore_ascii_case(candidate))
    };
    if !taken(trimmed) {
        return Some(trimmed.to_string());
    }

    let mut number = 2u32;
    loop {
        let candidate = format!("{trimmed} {number}");
        if !taken(&candidate) {
            return Some(candidate);
        }
        number = number.saturating_add(1);
        if number == u32::MAX {
            return Some(candidate);
        }
    }
}

/// Builds the group rail and centre app rows from config and the latest snapshot.
///
/// Snapshot levels win over config levels for groups the engine has reported,
/// and member rows show `None` until an observation exists. Devices are shown
/// by their last known friendly name, falling back to the device id.
pub fn build_rows(config: &Config, snapshot: Option<&StateSnapshot>) -> Vec<GroupRow> {
    config
        .groups
        .iter()
        .map(|group| {
            let reported = snapshot.and_then(|snapshot| {
                snapshot
                    .groups
                    .iter()
                    .find(|reported| reported.id == group.id)
            });
            let level = reported.map_or(group.level, |reported| reported.level);
            let muted = reported.map_or(group.muted, |reported| reported.muted);

            let mut apps: Vec<AppRow> = group
                .processes
                .iter()
                .map(|process| {
                    let observed = snapshot.and_then(|snapshot| {
                        snapshot
                            .members
                            .iter()
                            .find(|member| {
                                member.group == group.id && member.exe.eq_ignore_ascii_case(process)
                            })
                            .map(|member| level_to_percent(member.volume))
                    });
                    AppRow {
                        name: process.clone(),
                        letter: fallback_letter(process).to_string(),
                        badge_color: fallback_color(process),
                        percent: observed,
                        is_device: false,
                    }
                })
                .collect();

            apps.extend(group.devices.iter().map(|device| {
                AppRow {
                    name: group
                        .device_name(device)
                        .map_or_else(|| device.clone(), str::to_owned),
                    letter: "D".to_string(),
                    badge_color: (100, 116, 139),
                    percent: None,
                    is_device: true,
                }
            }));

            GroupRow {
                id: group.id,
                name: group.name.clone(),
                percent: level_to_percent(level),
                muted,
                apps,
            }
        })
        .collect()
}

/// Warning shown when the hook is dead and the process is sandboxed.
pub const HOOK_WARNING_LOW_INTEGRITY: &str = "The app runs with restricted permissions, so the volume keys cannot be intercepted. Start it from a normal folder (for example your Documents folder or the installed Program Files copy).";

/// Warning shown when the hook is dead for any other reason.
pub const HOOK_WARNING_BLOCKED: &str = "Keyboard capture is not working. Another program may be blocking it. Try restarting the app; see the log for details.";

/// Returns the persistent warning text for a hook state, if one is needed.
///
/// A low-integrity process needs the more specific explanation, because
/// Windows withholds low-level hook events across integrity boundaries. The
/// `Unknown` state is deliberately silent: no probe has completed yet, or the
/// probe itself could not be injected, so there is nothing to warn about.
pub fn hook_warning_text(state: HookState, integrity: IntegrityLevel) -> Option<&'static str> {
    match state {
        HookState::NotReceiving | HookState::InstallFailed => {
            if integrity == IntegrityLevel::Low {
                Some(HOOK_WARNING_LOW_INTEGRITY)
            } else {
                Some(HOOK_WARNING_BLOCKED)
            }
        }
        HookState::Unknown | HookState::Active => None,
    }
}

/// Short status line shown in the About area.
pub fn hook_capture_label(state: HookState) -> &'static str {
    match state {
        HookState::Active => "Key capture: active",
        HookState::NotReceiving | HookState::InstallFailed => "Key capture: not working",
        HookState::Unknown => "Key capture: checking",
    }
}

/// Remembers which warning the user dismissed so it is not shown again until
/// the hook recovers or a different warning appears.
#[derive(Debug, Default)]
pub struct HookWarningState {
    current: Option<&'static str>,
    dismissed: Option<&'static str>,
}

impl HookWarningState {
    /// Returns the warning that should currently be visible.
    ///
    /// A recovered hook clears the dismissed flag, so a later failure warns
    /// again.
    pub fn observe(&mut self, state: HookState, integrity: IntegrityLevel) -> Option<&'static str> {
        let text = hook_warning_text(state, integrity);
        self.current = text;
        match text {
            None => {
                self.dismissed = None;
                None
            }
            Some(text) if self.dismissed == Some(text) => None,
            Some(text) => Some(text),
        }
    }

    /// Hides the warning currently on screen until it changes or clears.
    pub fn dismiss(&mut self) {
        self.dismissed = self.current;
    }
}

#[cfg(test)]
mod tests {
    use mixer_core::{Group, Settings};
    use mixer_engine::{GroupState, MemberLevel};

    use super::*;

    fn group(id: GroupId, name: &str, processes: &[&str]) -> Group {
        let mut group = Group::new(id, name);
        for process in processes {
            assert!(group.add_process(process));
        }
        group
    }

    fn config_with_groups() -> Config {
        Config {
            groups: vec![
                group(1, "Main", &["brave.exe", "Feishin.exe"]),
                group(2, "Games", &["steam.exe"]),
            ],
            settings: Settings {
                default_group: Some(2),
                ..Settings::default()
            },
            ..Config::default()
        }
    }

    #[test]
    fn percent_and_level_round_trip_and_clamp() {
        assert!((level_to_percent(0.49) - 49.0).abs() < 1e-4);
        assert!((percent_to_level(49.0) - 0.49).abs() < 1e-4);
        assert_eq!(percent_to_level(-5.0), 0.0);
        assert_eq!(percent_to_level(150.0), 1.0);
        assert_eq!(level_to_percent(2.0), 100.0);
    }

    #[test]
    fn step_slider_maps_between_one_and_twenty() {
        assert_eq!(step_from_slider(0.0), 1);
        assert_eq!(step_from_slider(100.0), 20);
        assert_eq!(step_from_slider(21.052_63), 5);

        assert_eq!(slider_from_step(1), 0.0);
        assert_eq!(slider_from_step(20), 100.0);
        assert!((slider_from_step(5) - 21.052_63).abs() < 1e-4);

        assert_eq!(step_percent_from_settings(0.05), 5);
        assert_eq!(step_percent_from_settings(0.0), 1);
        assert_eq!(step_percent_from_settings(0.9), 20);
        assert!((settings_step(5) - 0.05).abs() < 1e-4);
    }

    #[test]
    fn revert_slider_maps_between_zero_and_one_hundred_twenty_seconds() {
        assert_eq!(revert_from_slider(0.0), 0);
        assert_eq!(revert_from_slider(100.0), 120);
        assert_eq!(revert_from_slider(50.0), 60);
        assert_eq!(slider_from_revert(0), 0.0);
        assert!((slider_from_revert(60) - 50.0).abs() < 1e-4);
        assert_eq!(slider_from_revert(400), 100.0);
    }

    #[test]
    fn chime_transitions_need_a_user_change_and_chimes_enabled() {
        assert_eq!(
            chime_for_transition(false, true, true, true),
            Some(Chime::Mute)
        );
        assert_eq!(
            chime_for_transition(true, false, true, true),
            Some(Chime::Unmute)
        );
        assert_eq!(chime_for_transition(false, true, false, true), None);
        assert_eq!(chime_for_transition(false, true, true, false), None);
        assert_eq!(chime_for_transition(true, true, true, true), None);
        assert_eq!(chime_for_transition(false, false, true, true), None);
    }

    #[test]
    fn default_group_index_and_id_map_both_ways() {
        let config = config_with_groups();
        assert_eq!(default_group_index(&config), 1);
        assert_eq!(group_id_for_index(&config, 1), Some(2));
        assert_eq!(group_id_for_index(&config, 9), None);
        assert_eq!(default_group_index(&Config::default()), 0);
        assert_eq!(group_id_for_index(&Config::default(), 0), Some(1));
    }

    #[test]
    fn theme_mode_and_effective_dark_follow_choice() {
        assert_eq!(theme_mode(Theme::Dark), 0);
        assert_eq!(theme_mode(Theme::Light), 1);
        assert_eq!(theme_mode(Theme::System), 2);
        assert_eq!(theme_from_mode(0), Theme::Dark);
        assert_eq!(theme_from_mode(1), Theme::Light);
        assert_eq!(theme_from_mode(2), Theme::System);
        assert!(effective_dark(Theme::Dark, true));
        assert!(!effective_dark(Theme::Light, false));
        assert!(!effective_dark(Theme::System, true));
        assert!(effective_dark(Theme::System, false));
    }

    #[test]
    fn key_names_are_prettified() {
        assert_eq!(prettify_key("VolumeUp"), "Volume Up");
        assert_eq!(prettify_key("VolumeDown"), "Volume Down");
        assert_eq!(prettify_key("VolumeMute"), "Mute");
        assert_eq!(prettify_key("MediaPlayPause"), "Play/Pause");
        assert_eq!(prettify_key("Ctrl+Alt+G"), "Ctrl + Alt + G");
        assert_eq!(prettify_key("PageUp"), "Page Up");
        assert_eq!(prettify_key("PageDown"), "Page Down");
        assert_eq!(prettify_key("F13"), "F13");
        assert_eq!(prettify_key("Numpad1"), "Numpad1");
        assert_eq!(prettify_key("Ctrl+VolumeUp"), "Ctrl + Volume Up");
        assert_eq!(prettify_key("Shift+MediaPlayPause"), "Shift + Play/Pause");
        assert_eq!(
            prettify_key("Ctrl+Alt+Shift+Win+F1"),
            "Ctrl + Alt + Shift + Win + F1"
        );
    }

    #[test]
    fn select_key_labels_prefer_the_canonical_form() {
        assert_eq!(select_key_label(None), "none");
        assert_eq!(select_key_label(Some("   ")), "none");
        assert_eq!(select_key_label(Some("VolumeMute")), "Mute");
        assert_eq!(select_key_label(Some("ctrl+f13")), "Ctrl + F13");
        assert_eq!(select_key_label(Some("PageUp")), "Page Up");
        assert_eq!(select_key_label(Some("NotAKey")), "Not AKey");
    }

    #[test]
    fn modifier_detection_matches_parsed_combos() {
        assert!(!key_has_modifier("VolumeUp"));
        assert!(!key_has_modifier("PageUp"));
        assert!(key_has_modifier("Ctrl+Alt+G"));
        assert!(key_has_modifier("Shift+F13"));
        assert!(key_has_modifier("Win+Space"));
        assert!(!key_has_modifier("NotAKey"));
    }

    #[test]
    fn key_conflicts_find_other_bindings() {
        let mut config = config_with_groups();
        config.keys.raise = "VolumeUp".to_string();
        config.keys.lower = "VolumeDown".to_string();
        config.keys.mute = "VolumeMute".to_string();
        config.groups[1].select_key = Some("Ctrl+F13".to_string());

        assert_eq!(
            key_conflict(
                &config,
                KeyCombo::parse("VolumeUp").expect("VolumeUp parses"),
                KeyBindingSlot::Lower
            )
            .as_deref(),
            Some("Raise")
        );
        assert_eq!(
            key_conflict(
                &config,
                KeyCombo::parse("VolumeMute").expect("VolumeMute parses"),
                KeyBindingSlot::GroupSelect(1)
            )
            .as_deref(),
            Some("Mute")
        );
        assert_eq!(
            key_conflict(
                &config,
                KeyCombo::parse("Ctrl+F13").expect("Ctrl+F13 parses"),
                KeyBindingSlot::Raise
            )
            .as_deref(),
            Some("the \"Games\" group")
        );
    }

    #[test]
    fn a_binding_may_keep_or_reuse_its_own_combination() {
        let mut config = config_with_groups();
        config.keys.raise = "VolumeUp".to_string();
        config.groups[0].select_key = Some("Ctrl+F13".to_string());

        assert_eq!(
            key_conflict(
                &config,
                KeyCombo::parse("VolumeUp").expect("VolumeUp parses"),
                KeyBindingSlot::Raise
            ),
            None
        );
        assert_eq!(
            key_conflict(
                &config,
                KeyCombo::parse("Ctrl+F13").expect("Ctrl+F13 parses"),
                KeyBindingSlot::GroupSelect(1)
            ),
            None
        );
        assert_eq!(
            key_conflict(
                &config,
                KeyCombo::parse("F20").expect("F20 parses"),
                KeyBindingSlot::Mute
            ),
            None
        );
    }

    #[test]
    fn conflict_matching_parses_instead_of_comparing_strings() {
        let mut config = Config::default();
        config.keys.lower = "volumeup".to_string();

        assert_eq!(
            key_conflict(
                &config,
                KeyCombo::parse("VolumeUp").expect("VolumeUp parses"),
                KeyBindingSlot::Raise
            )
            .as_deref(),
            Some("Lower")
        );
        assert_eq!(
            key_conflict(
                &config,
                KeyCombo::parse("F13").expect("F13 parses"),
                KeyBindingSlot::Raise
            ),
            None
        );
    }

    fn session(pid: u32, exe_name: &str, exe_path: &str, is_system_sounds: bool) -> AudioSession {
        AudioSession {
            device_id: "device".to_string(),
            pid,
            exe_name: exe_name.to_string(),
            exe_path: exe_path.to_string(),
            volume: 0.5,
            muted: false,
            is_system_sounds,
        }
    }

    fn device(id: &str, name: &str, is_default: bool) -> AudioDevice {
        AudioDevice {
            id: id.to_string(),
            name: name.to_string(),
            volume: 0.5,
            muted: false,
            is_default,
        }
    }

    #[test]
    fn running_apps_are_filtered_deduped_and_sorted() {
        let sessions = vec![
            session(10, "Spotify.exe", r"C:\Apps\Spotify.exe", false),
            session(20, "Brave.exe", "", false),
            session(21, "BRAVE.EXE", r"C:\Apps\brave.exe", false),
            session(0, "System Sounds", "", true),
            session(0, "orphan.exe", r"C:\orphan.exe", false),
            session(30, "  ", r"C:\blank.exe", false),
        ];

        let apps = running_audio_apps(&sessions);
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].exe_name, "Brave.exe");
        assert_eq!(apps[0].exe_path, r"C:\Apps\brave.exe");
        assert_eq!(apps[1].exe_name, "Spotify.exe");
    }

    #[test]
    fn running_apps_keep_a_later_path_when_the_first_is_empty() {
        let sessions = vec![
            session(1, "game.exe", "", false),
            session(2, "game.exe", r"C:\Games\game.exe", false),
            session(3, "game.exe", r"C:\Other\game.exe", false),
        ];
        let apps = running_audio_apps(&sessions);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].exe_path, r"C:\Games\game.exe");
    }

    #[test]
    fn device_choices_preserve_names_and_default_flag() {
        let devices = vec![
            device("id-a", "Speakers", true),
            device("id-b", "Headphones", false),
        ];
        let choices = device_choices(&devices);
        assert_eq!(
            choices,
            vec![
                DeviceChoice {
                    id: "id-a".to_string(),
                    name: "Speakers".to_string(),
                    is_default: true,
                },
                DeviceChoice {
                    id: "id-b".to_string(),
                    name: "Headphones".to_string(),
                    is_default: false,
                },
            ]
        );
    }

    #[test]
    fn resolve_process_paths_fills_only_missing_paths() {
        let mut config = config_with_groups();
        config.groups[0].set_process_path("brave.exe", r"C:\Old\brave.exe");
        let apps = vec![
            RunningApp {
                exe_name: "Brave.exe".to_string(),
                exe_path: r"C:\New\brave.exe".to_string(),
            },
            RunningApp {
                exe_name: "feishin.exe".to_string(),
                exe_path: r"C:\Apps\feishin.exe".to_string(),
            },
            RunningApp {
                exe_name: "typed.exe".to_string(),
                exe_path: String::new(),
            },
        ];

        assert!(resolve_process_paths(&mut config, &apps));
        assert_eq!(
            config.groups[0].process_path("brave.exe"),
            Some(r"C:\Old\brave.exe")
        );
        assert_eq!(
            config.groups[0].process_path("FEISHIN.EXE"),
            Some(r"C:\Apps\feishin.exe")
        );
        assert!(!resolve_process_paths(&mut config, &apps));
    }

    #[test]
    fn missing_process_names_skips_known_and_dedupes_case_insensitively() {
        let mut config = config_with_groups();
        config.groups[0].set_process_path("brave.exe", r"C:\Apps\brave.exe");
        config.groups[1].add_process("Feishin.exe");
        config.groups[1].add_process("steam.exe");

        let missing = missing_process_names(&config);
        assert_eq!(missing, vec!["Feishin.exe", "steam.exe"]);
        assert!(missing_process_names(&Config::default()).is_empty());
    }

    #[test]
    fn applying_found_paths_fills_every_group_without_overwriting() {
        let mut config = config_with_groups();
        config.groups[0].set_process_path("brave.exe", r"C:\Old\brave.exe");
        config.groups[1].add_process("Feishin.exe");
        let found = vec![
            ("BRAVE.EXE".to_string(), r"C:\New\brave.exe".to_string()),
            (
                "feishin.exe".to_string(),
                r"C:\Apps\Feishin.exe".to_string(),
            ),
            (
                "unused.exe".to_string(),
                r"C:\Unused\unused.exe".to_string(),
            ),
        ];

        assert!(apply_process_paths(&mut config, &found));
        assert_eq!(
            config.groups[0].process_path("brave.exe"),
            Some(r"C:\Old\brave.exe")
        );
        assert_eq!(
            config.groups[0].process_path("feishin.exe"),
            Some(r"C:\Apps\Feishin.exe")
        );
        assert_eq!(
            config.groups[1].process_path("feishin.exe"),
            Some(r"C:\Apps\Feishin.exe")
        );
        assert!(!apply_process_paths(&mut config, &found));
    }

    #[test]
    fn unique_group_names_trim_and_append_a_suffix() {
        let config = Config {
            groups: vec![
                Group::new(1, "Main"),
                Group::new(2, "Games"),
                Group::new(3, "Games 2"),
            ],
            ..Config::default()
        };
        assert_eq!(
            unique_group_name(&config, 1, "  Music  ").as_deref(),
            Some("Music")
        );
        assert_eq!(
            unique_group_name(&config, 2, "Games").as_deref(),
            Some("Games")
        );
        assert_eq!(
            unique_group_name(&config, 1, " games ").as_deref(),
            Some("games 3")
        );
        assert_eq!(unique_group_name(&config, 1, "   "), None);
    }

    #[test]
    fn build_rows_uses_config_without_a_snapshot() {
        let rows = build_rows(&config_with_groups(), None);
        assert_eq!(rows.len(), 2);
        assert!((rows[0].percent - 50.0).abs() < 1e-4);
        assert_eq!(rows[0].apps.len(), 2);
        assert_eq!(rows[0].apps[0].name, "brave.exe");
        assert_eq!(rows[0].apps[0].letter, "B");
        assert_eq!(rows[0].apps[0].badge_color, fallback_color("brave.exe"));
        assert_eq!(rows[0].apps[0].percent, None);
    }

    #[test]
    fn build_rows_prefers_snapshot_levels_and_member_volumes() {
        let mut config = config_with_groups();
        config.groups[0].level = 0.5;
        config.groups[1].level = 0.7;
        config.groups[1].devices.push("dev-1".to_string());
        config.groups[1].set_device_name("dev-1", "Speakers (Realtek)");
        let snapshot = StateSnapshot {
            controlled: Some(1),
            group_name: Some("Main".to_string()),
            level: 0.42,
            muted: true,
            groups: vec![
                GroupState {
                    id: 1,
                    level: 0.42,
                    muted: true,
                },
                GroupState {
                    id: 2,
                    level: 0.7,
                    muted: false,
                },
            ],
            members: vec![
                MemberLevel {
                    group: 1,
                    exe: "brave.exe".to_string(),
                    volume: 0.64,
                },
                MemberLevel {
                    group: 1,
                    exe: "Feishin.exe".to_string(),
                    volume: 0.38,
                },
            ],
            hook_state: mixer_engine::HookState::Active,
            cause: mixer_engine::SnapshotCause::Startup,
        };

        let rows = build_rows(&config, Some(&snapshot));
        assert!((rows[0].percent - 42.0).abs() < 1e-4);
        assert!(rows[0].muted);
        assert!((rows[0].apps[0].percent.expect("known level") - 64.0).abs() < 1e-4);
        assert!((rows[0].apps[1].percent.expect("known level") - 38.0).abs() < 1e-4);
        assert_eq!(rows[1].apps[1].name, "Speakers (Realtek)");
        assert!(rows[1].apps[1].is_device);
        assert_eq!(rows[1].apps[1].letter, "D");
        assert_eq!(rows[1].apps[1].percent, None);
    }

    #[test]
    fn settings_step_is_honoured() {
        let settings = Settings::default();
        assert_eq!(step_percent_from_settings(settings.step), 5);
        assert_eq!(
            revert_from_slider(slider_from_revert(settings.revert_secs)),
            60
        );
    }

    #[test]
    fn low_integrity_failure_uses_the_restricted_permissions_text() {
        for state in [HookState::NotReceiving, HookState::InstallFailed] {
            assert_eq!(
                hook_warning_text(state, IntegrityLevel::Low),
                Some(HOOK_WARNING_LOW_INTEGRITY)
            );
        }
    }

    #[test]
    fn other_failures_use_the_generic_keyboard_capture_text() {
        for integrity in [
            IntegrityLevel::Medium,
            IntegrityLevel::High,
            IntegrityLevel::System,
            IntegrityLevel::Unknown,
        ] {
            assert_eq!(
                hook_warning_text(HookState::NotReceiving, integrity),
                Some(HOOK_WARNING_BLOCKED)
            );
        }
    }

    #[test]
    fn active_and_unknown_hooks_do_not_warn() {
        for integrity in [IntegrityLevel::Low, IntegrityLevel::Medium] {
            for state in [HookState::Active, HookState::Unknown] {
                assert_eq!(hook_warning_text(state, integrity), None);
            }
        }
    }

    #[test]
    fn capture_label_matches_the_hook_state() {
        assert_eq!(hook_capture_label(HookState::Active), "Key capture: active");
        assert_eq!(
            hook_capture_label(HookState::NotReceiving),
            "Key capture: not working"
        );
        assert_eq!(
            hook_capture_label(HookState::InstallFailed),
            "Key capture: not working"
        );
        assert_eq!(
            hook_capture_label(HookState::Unknown),
            "Key capture: checking"
        );
    }

    #[test]
    fn a_dismissed_warning_stays_hidden_until_the_state_changes() {
        let mut warnings = HookWarningState::default();

        assert_eq!(
            warnings.observe(HookState::NotReceiving, IntegrityLevel::Medium),
            Some(HOOK_WARNING_BLOCKED)
        );
        warnings.dismiss();
        assert_eq!(
            warnings.observe(HookState::NotReceiving, IntegrityLevel::Medium),
            None,
            "the same persistent warning must stay dismissed"
        );

        assert_eq!(
            warnings.observe(HookState::Active, IntegrityLevel::Medium),
            None
        );
        assert_eq!(
            warnings.observe(HookState::NotReceiving, IntegrityLevel::Medium),
            Some(HOOK_WARNING_BLOCKED),
            "a recovery followed by a new failure warns again"
        );
    }

    #[test]
    fn switching_between_warning_kinds_shows_the_new_text() {
        let mut warnings = HookWarningState::default();

        assert_eq!(
            warnings.observe(HookState::NotReceiving, IntegrityLevel::Medium),
            Some(HOOK_WARNING_BLOCKED)
        );
        warnings.dismiss();
        assert_eq!(
            warnings.observe(HookState::NotReceiving, IntegrityLevel::Low),
            Some(HOOK_WARNING_LOW_INTEGRITY)
        );
    }
}
