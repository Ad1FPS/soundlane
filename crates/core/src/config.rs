//! Persistent configuration: settings, key bindings, UI options, and groups.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::group::Group;
use crate::settings::Settings;

/// Version of the configuration format written by this build.
pub const CONFIG_VERSION: u32 = 1;

const DEFAULT_STEP: f32 = 0.05;
const DEFAULT_LEVEL: f32 = 0.5;
const DEFAULT_GROUP_ID: u32 = 1;
const DEFAULT_GROUP_NAME: &str = "Main";

/// Keyboard shortcuts that raise, lower, and mute the controlled group.
///
/// Key names are plain strings here; parsing them is the input layer's job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyBindings {
    pub raise: String,
    pub lower: String,
    pub mute: String,
}

impl Default for KeyBindings {
    fn default() -> Self {
        Self {
            raise: "VolumeUp".to_string(),
            lower: "VolumeDown".to_string(),
            mute: "VolumeMute".to_string(),
        }
    }
}

/// Colour theme of the application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Dark,
    Light,
    System,
}

/// Appearance and startup behaviour.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiSettings {
    pub theme: Theme,
    pub overlay: bool,
    /// Whether a short chime plays when a group is muted or unmuted.
    #[serde(default = "default_true")]
    pub chime: bool,
    /// Chime volume in percent; 0 silences the chime.
    #[serde(default = "default_chime_volume")]
    pub chime_volume: u8,
    pub start_in_tray: bool,
    pub launch_on_startup: bool,
    /// Whether the window close button hides the window instead of quitting.
    #[serde(default = "default_true")]
    pub close_to_tray: bool,
    /// Whether the app checks for updates automatically once per day.
    #[serde(default = "default_true")]
    pub auto_update_check: bool,
    /// Unix timestamp of the last update check, successful or not.
    #[serde(default)]
    pub last_update_check_unix: Option<u64>,
}

/// Serde default for boolean options that are enabled unless configured off.
fn default_true() -> bool {
    true
}

/// Serde default for the chime volume; 55 is roughly the old quiet level.
fn default_chime_volume() -> u8 {
    55
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            theme: Theme::Dark,
            overlay: true,
            chime: true,
            chime_volume: default_chime_volume(),
            start_in_tray: true,
            launch_on_startup: false,
            close_to_tray: true,
            auto_update_check: true,
            last_update_check_unix: None,
        }
    }
}

/// The complete persisted configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    pub settings: Settings,
    pub keys: KeyBindings,
    pub ui: UiSettings,
    pub groups: Vec<Group>,
}

impl Default for Config {
    fn default() -> Self {
        let settings = Settings {
            default_group: Some(DEFAULT_GROUP_ID),
            ..Settings::default()
        };
        Self {
            version: CONFIG_VERSION,
            settings,
            keys: KeyBindings::default(),
            ui: UiSettings::default(),
            groups: vec![Group::new(DEFAULT_GROUP_ID, DEFAULT_GROUP_NAME)],
        }
    }
}

impl Config {
    /// Serializes the configuration to pretty TOML.
    pub fn to_toml(&self) -> Result<String, ConfigError> {
        toml::to_string_pretty(self).map_err(ConfigError::Serialize)
    }

    /// Parses TOML and repairs values that are outside the supported ranges.
    pub fn from_toml(s: &str) -> Result<Config, ConfigError> {
        let mut config: Config = toml::from_str(s)?;
        config.normalize();
        Ok(config)
    }

    /// Writes atomically through a sibling `.tmp` file and then renames it into place.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let contents = self.to_toml()?;
        let tmp = suffixed(path, ".tmp");
        if let Err(error) = std::fs::write(&tmp, contents.as_bytes()) {
            let _ = std::fs::remove_file(&tmp);
            return Err(ConfigError::Io(error));
        }

        let renamed = match std::fs::rename(&tmp, path) {
            Ok(()) => Ok(()),
            Err(first_error) => {
                // Windows can refuse to rename over an existing file; remove the
                // target once and retry, exactly once.
                match std::fs::remove_file(path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => {}
                }
                std::fs::rename(&tmp, path).map_err(|_| first_error)
            }
        };

        if renamed.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        renamed.map_err(ConfigError::Io)
    }

    fn normalize(&mut self) {
        // Migrations from older configuration versions would run here, before
        // the common normalization below.
        self.version = CONFIG_VERSION;

        self.settings.step = if self.settings.step.is_nan() {
            DEFAULT_STEP
        } else {
            self.settings.step.clamp(0.01, 0.20)
        };

        self.ui.chime_volume = self.ui.chime_volume.min(100);

        for group in &mut self.groups {
            group.level = if group.level.is_nan() {
                DEFAULT_LEVEL
            } else {
                group.level.clamp(0.0, 1.0)
            };
        }

        if let Some(id) = self.settings.default_group {
            if !self.groups.iter().any(|group| group.id == id) {
                self.settings.default_group = None;
            }
        }

        // Keep the first occurrence of each id and move duplicates past every id
        // that already exists, so no group steals an original id.
        let reserved: HashSet<u32> = self.groups.iter().map(|group| group.id).collect();
        let next_after_max = reserved
            .iter()
            .copied()
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .unwrap_or(0);
        let mut next_id = next_after_max;
        let mut seen = HashSet::with_capacity(self.groups.len());
        for group in &mut self.groups {
            if seen.insert(group.id) {
                continue;
            }
            while reserved.contains(&next_id) || seen.contains(&next_id) {
                next_id = next_id.checked_add(1).unwrap_or(0);
            }
            group.id = next_id;
            seen.insert(next_id);
        }
    }
}

/// Name of the per-user application data folder.
pub const APP_DIR_NAME: &str = "Soundlane";

/// Name of the per-user application data folder used before the rename.
pub const LEGACY_APP_DIR_NAME: &str = "RustSoundMixer";

/// What to do with a pre-rename settings file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Migration {
    /// The old file exists and the new one does not: copy it forward.
    Copy,
    /// Nothing to copy, or the new file already wins.
    Skip,
}

/// Decides whether a legacy settings file should be copied.
///
/// Pure so the startup policy can be tested without touching `%APPDATA%`.
pub fn migration_plan(old_exists: bool, new_exists: bool) -> Migration {
    if old_exists && !new_exists {
        Migration::Copy
    } else {
        Migration::Skip
    }
}

/// The platform default directory for this application's configuration.
pub fn default_config_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|base| PathBuf::from(base).join(APP_DIR_NAME))
}

/// The platform default configuration file path.
pub fn default_config_path() -> Option<PathBuf> {
    default_config_dir().map(|dir| dir.join("config.toml"))
}

/// The configuration file path used before the product rename.
pub fn legacy_config_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|base| {
        PathBuf::from(base)
            .join(LEGACY_APP_DIR_NAME)
            .join("config.toml")
    })
}

/// Copies `old` to `new` when the plan says so, never overwriting `new`.
pub fn migrate_config(old: &Path, new: &Path) -> std::io::Result<Migration> {
    let plan = migration_plan(old.is_file(), new.exists());
    if plan == Migration::Copy {
        if let Some(parent) = new.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(old, new)?;
    }
    Ok(plan)
}

/// Best-effort copy of the pre-rename `config.toml` into `%APPDATA%\Soundlane`.
///
/// The old folder is intentionally left in place. Returns whether a copy
/// happened, so startup can log the migration.
pub fn migrate_legacy_config() -> std::io::Result<bool> {
    let (Some(old), Some(new)) = (legacy_config_path(), default_config_path()) else {
        return Ok(false);
    };
    Ok(migrate_config(&old, &new)? == Migration::Copy)
}

/// How [`load_or_default`] obtained its configuration.
#[derive(Debug, Clone, PartialEq)]
pub enum LoadOutcome {
    /// An existing configuration was read successfully.
    Loaded(Config),
    /// The file was missing, so defaults were returned (and written if possible).
    CreatedDefault(Config),
    /// The file was unreadable or invalid, so it was moved aside and defaults returned.
    RecoveredFromCorrupt { config: Config, backup: PathBuf },
}

/// Loads the configuration, falling back to defaults for missing or corrupt files.
///
/// This function never panics. A corrupt or unreadable file is best-effort moved
/// aside next to the original, using the first free `.bak`, `.bak1`, `.bak2`, ...
/// name. Missing files produce defaults and a best-effort write of those defaults.
pub fn load_or_default(path: &Path) -> LoadOutcome {
    match std::fs::read_to_string(path) {
        Ok(contents) => match Config::from_toml(&contents) {
            Ok(config) => LoadOutcome::Loaded(config),
            Err(_) => recover_corrupt(path),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let config = Config::default();
            // Startup should not fail just because defaults cannot be written.
            let _ = config.save(path);
            LoadOutcome::CreatedDefault(config)
        }
        Err(_) => recover_corrupt(path),
    }
}

fn recover_corrupt(path: &Path) -> LoadOutcome {
    let backup = next_backup_path(path);
    // Best effort: if the rename fails there is nothing safe to overwrite.
    let _ = std::fs::rename(path, &backup);
    LoadOutcome::RecoveredFromCorrupt {
        config: Config::default(),
        backup,
    }
}

fn next_backup_path(path: &Path) -> PathBuf {
    let first = suffixed(path, ".bak");
    if !first.exists() {
        return first;
    }
    let mut index = 1u32;
    loop {
        let candidate = suffixed(path, &format!(".bak{index}"));
        if !candidate.exists() {
            return candidate;
        }
        index = index.saturating_add(1);
    }
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Errors returned while reading, writing, or converting configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to access configuration file: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse configuration: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("failed to serialize configuration: {0}")]
    Serialize(#[from] toml::ser::Error),
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use tempfile::tempdir_in;

    use super::*;

    fn test_tmp_root() -> PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-tmp");
        std::fs::create_dir_all(&root).expect("create test temporary root");
        root
    }

    fn temp_config_path() -> (tempfile::TempDir, PathBuf) {
        let dir = tempdir_in(test_tmp_root()).expect("temporary directory");
        let path = dir.path().join("config.toml");
        (dir, path)
    }

    #[test]
    fn default_round_trips() {
        let config = Config::default();
        let toml = config.to_toml().expect("serialize config");
        let parsed = Config::from_toml(&toml).expect("parse config");

        assert_eq!(parsed, config);
        assert!(toml.contains("version = 1"));
        assert_eq!(config.groups[0].name, "Main");
        assert_eq!(config.settings.default_group, Some(1));
    }

    #[test]
    fn old_smart_volume_key_loads_as_the_curve_flag() {
        let old_true =
            Config::from_toml("[settings]\nsmart_volume = true\n").expect("old config should load");
        assert!(old_true.settings.smart_volume);
        assert!(!old_true.settings.keep_balance);

        let old_false = Config::from_toml("[settings]\nsmart_volume = false\n")
            .expect("old config should load");
        assert!(!old_false.settings.smart_volume);
        assert!(!old_false.settings.keep_balance);
    }

    #[test]
    fn rotate_unmutes_defaults_to_true_and_round_trips_when_false() {
        // An old config without the field loads with the default of true.
        let missing =
            Config::from_toml("[settings]\nstep = 0.1\n").expect("old config should load");
        assert!(missing.settings.rotate_unmutes);

        let disabled =
            Config::from_toml("[settings]\nrotate_unmutes = false\n").expect("parse settings");
        assert!(!disabled.settings.rotate_unmutes);

        let serialized = disabled.to_toml().expect("serialize config");
        assert!(serialized.contains("rotate_unmutes = false"));
        assert_eq!(
            Config::from_toml(&serialized).expect("reparse config"),
            disabled
        );
    }

    #[test]
    fn keep_balance_round_trips() {
        let mut config = Config::default();
        config.settings.keep_balance = true;

        let serialized = config.to_toml().expect("serialize keep_balance");
        assert!(serialized.contains("keep_balance = true"));
        assert_eq!(
            Config::from_toml(&serialized).expect("reparse keep_balance"),
            config
        );
    }

    #[test]
    fn partial_file_with_only_ui_loads_defaults() {
        let config =
            Config::from_toml("[ui]\ntheme = \"light\"\n").expect("partial config should load");

        let mut expected = Config::default();
        expected.ui.theme = Theme::Light;

        assert_eq!(config, expected);
        assert!(config.ui.overlay);
        assert!(config.ui.chime, "chime defaults to true");
        assert_eq!(config.ui.chime_volume, 55, "chime volume defaults to 55");
        assert!(config.ui.start_in_tray);
        assert!(!config.ui.launch_on_startup);
        assert!(config.ui.close_to_tray, "close_to_tray defaults to true");
        assert!(
            config.ui.auto_update_check,
            "auto_update_check defaults to true"
        );
        assert_eq!(config.ui.last_update_check_unix, None);
        assert_eq!(config.keys, KeyBindings::default());
        assert_eq!(config.settings.default_group, Some(1));
    }

    #[test]
    fn old_import_offered_key_is_ignored() {
        let toml = "\
[ui]
theme = \"dark\"
import_offered = true
future_ui = \"ignored\"
";
        let config = Config::from_toml(toml).expect("config with import_offered should load");

        assert_eq!(config.ui.theme, Theme::Dark);
        assert_eq!(config, Config::default());
    }

    #[test]
    fn old_configs_without_update_settings_get_defaults() {
        let old = "\
[ui]
theme = \"system\"
overlay = false
start_in_tray = false
launch_on_startup = true
close_to_tray = false
";
        let config = Config::from_toml(old).expect("old config should load");

        assert!(config.ui.auto_update_check);
        assert_eq!(config.ui.last_update_check_unix, None);
        assert_eq!(config.ui.theme, Theme::System);
        assert!(!config.ui.overlay);
    }

    #[test]
    fn update_settings_round_trip() {
        let mut config = Config::default();
        config.ui.auto_update_check = false;
        config.ui.last_update_check_unix = Some(1_700_000_000);

        let serialized = config.to_toml().expect("serialize update settings");
        assert!(serialized.contains("auto_update_check = false"));
        assert!(serialized.contains("last_update_check_unix = 1700000000"));
        assert_eq!(
            Config::from_toml(&serialized).expect("reparse update settings"),
            config
        );
    }

    #[test]
    fn chime_defaults_to_true_and_round_trips_when_false() {
        let missing = Config::from_toml("[ui]\ntheme = \"dark\"\n").expect("partial config");
        assert!(missing.ui.chime);

        let disabled = Config::from_toml("[ui]\nchime = false\n").expect("parse ui");
        assert!(!disabled.ui.chime);

        let serialized = disabled.to_toml().expect("serialize config");
        assert!(serialized.contains("chime = false"));
        assert_eq!(
            Config::from_toml(&serialized).expect("reparse config"),
            disabled
        );
    }

    #[test]
    fn chime_volume_defaults_round_trips_and_clamps() {
        assert_eq!(Config::default().ui.chime_volume, 55);

        let missing = Config::from_toml("[ui]\nchime = true\n").expect("partial config");
        assert_eq!(missing.ui.chime_volume, 55);

        let mut config = Config::default();
        config.ui.chime_volume = 35;
        let serialized = config.to_toml().expect("serialize chime volume");
        assert!(serialized.contains("chime_volume = 35"));
        assert_eq!(
            Config::from_toml(&serialized).expect("reparse chime volume"),
            config
        );

        let high = Config::from_toml("[ui]\nchime_volume = 255\n").expect("parse high volume");
        assert_eq!(high.ui.chime_volume, 100);
        let at_limit = Config::from_toml("[ui]\nchime_volume = 100\n").expect("parse limit volume");
        assert_eq!(at_limit.ui.chime_volume, 100);
        let silent = Config::from_toml("[ui]\nchime_volume = 0\n").expect("parse silent volume");
        assert_eq!(silent.ui.chime_volume, 0);
    }

    #[test]
    fn close_to_tray_defaults_to_true_and_round_trips_when_false() {
        let missing = Config::from_toml("[ui]\ntheme = \"dark\"\n").expect("partial config");
        assert!(missing.ui.close_to_tray);

        let disabled = Config::from_toml("[ui]\nclose_to_tray = false\n").expect("parse ui");
        assert!(!disabled.ui.close_to_tray);

        let serialized = disabled.to_toml().expect("serialize config");
        assert!(serialized.contains("close_to_tray = false"));
        assert_eq!(
            Config::from_toml(&serialized).expect("reparse config"),
            disabled
        );
    }

    #[test]
    fn unknown_extra_keys_are_ignored() {
        let toml = "\
unknown_top_level = true
[settings]
step = 0.1
future_option = 42
[ui]
theme = \"system\"
future_ui = \"ignored\"
[[groups]]
id = 1
name = \"Main\"
future_group = [1, 2, 3]
";
        let config = Config::from_toml(toml).expect("unknown keys should be ignored");

        assert!((config.settings.step - 0.1).abs() < 1e-4);
        assert_eq!(config.ui.theme, Theme::System);
        assert_eq!(config.groups.len(), 1);
    }

    #[test]
    fn step_is_clamped_to_supported_range() {
        let high = Config::from_toml("[settings]\nstep = 0.9\n").expect("parse high step");
        assert!((high.settings.step - 0.20).abs() < 1e-4);

        let low = Config::from_toml("[settings]\nstep = -3.0\n").expect("parse low step");
        assert!((low.settings.step - 0.01).abs() < 1e-4);

        let in_range = Config::from_toml("[settings]\nstep = 0.1\n").expect("parse valid step");
        assert!((in_range.settings.step - 0.1).abs() < 1e-4);
    }

    #[test]
    fn group_levels_are_clamped() {
        let toml = "\
[[groups]]
id = 1
name = \"Loud\"
level = 4.0
[[groups]]
id = 2
name = \"Quiet\"
level = -1.0
";
        let config = Config::from_toml(toml).expect("parse levels");

        assert!((config.groups[0].level - 1.0).abs() < 1e-4);
        assert!((config.groups[1].level - 0.0).abs() < 1e-4);
    }

    #[test]
    fn dangling_default_group_is_dropped() {
        let config =
            Config::from_toml("[settings]\ndefault_group = 99\n").expect("parse dangling default");

        assert_eq!(config.settings.default_group, None);
        assert_eq!(config.groups.len(), 1);
        assert_eq!(config.groups[0].id, 1);
    }

    #[test]
    fn duplicate_group_ids_are_reassigned() {
        let toml = "\
[settings]
default_group = 1
[[groups]]
id = 1
name = \"First\"
[[groups]]
id = 1
name = \"Duplicate\"
[[groups]]
id = 2
name = \"Third\"
";
        let config = Config::from_toml(toml).expect("parse duplicate ids");
        let ids: HashSet<u32> = config.groups.iter().map(|group| group.id).collect();

        assert_eq!(ids.len(), 3);
        assert_eq!(config.groups[0].id, 1);
        assert_eq!(config.groups[2].id, 2);
    }

    #[test]
    fn save_leaves_no_temporary_file() {
        let (dir, path) = temp_config_path();
        Config::default().save(&path).expect("save config");

        assert!(path.exists());
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .expect("read directory")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .filter(|name| name.to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temporary files left: {leftovers:?}");
    }

    #[test]
    fn save_then_load_returns_equal_config() {
        let (_dir, path) = temp_config_path();
        let mut config = Config::default();
        config.settings.step = 0.1;
        config.ui.theme = Theme::Light;
        config.keys.raise = "F13".to_string();
        assert!(config.groups[0].add_process("chrome.exe"));
        config.groups[0].add_process_with_path("notepad.exe", r"C:\Windows\System32\notepad.exe");
        config.groups[0].add_device("dev-1");
        config.groups[0].set_device_name("dev-1", "Speakers (Realtek)");

        config.save(&path).expect("save config");
        let outcome = load_or_default(&path);

        assert_eq!(outcome, LoadOutcome::Loaded(config));
    }

    #[test]
    fn process_paths_and_device_names_round_trip_through_toml() {
        let toml = r#"
[[groups]]
id = 1
name = "Main"
processes = ["notepad.exe"]
devices = ["dev-1"]

[groups.process_paths]
"notepad.exe" = "C:\\Windows\\System32\\notepad.exe"

[groups.device_names]
"dev-1" = "Speakers (Realtek)"
"#;
        let mut config = Config::from_toml(toml).expect("parse paths and names");
        assert_eq!(
            config.groups[0].process_path("NOTEPAD.EXE"),
            Some(r"C:\Windows\System32\notepad.exe")
        );
        assert_eq!(
            config.groups[0].device_name("DEV-1"),
            Some("Speakers (Realtek)")
        );

        let serialized = config.to_toml().expect("serialize paths and names");
        let reparsed = Config::from_toml(&serialized).expect("reparse paths and names");
        assert_eq!(reparsed, config);

        // Removing a member drops both its name list entry and its metadata.
        config.groups[0].remove_process("notepad.exe");
        config.groups[0].remove_device("dev-1");
        assert!(config.groups[0].process_paths.is_empty());
        assert!(config.groups[0].device_names.is_empty());
    }

    #[test]
    fn corrupt_file_is_backed_up_and_defaults_returned() {
        let (dir, path) = temp_config_path();
        let corrupt = "this is not valid toml = = =";
        std::fs::write(&path, corrupt).expect("write corrupt config");

        match load_or_default(&path) {
            LoadOutcome::RecoveredFromCorrupt { config, backup } => {
                assert_eq!(config, Config::default());
                assert_eq!(backup, dir.path().join("config.toml.bak"));
                assert!(!path.exists());
                assert_eq!(
                    std::fs::read_to_string(&backup).expect("read backup"),
                    corrupt
                );
            }
            other => panic!("expected recovery, got {other:?}"),
        }
    }

    #[test]
    fn second_corrupt_file_uses_next_backup_name() {
        let (dir, path) = temp_config_path();
        std::fs::write(&path, "broken one").expect("write first corrupt config");
        let _ = load_or_default(&path);

        std::fs::write(&path, "broken two").expect("write second corrupt config");
        match load_or_default(&path) {
            LoadOutcome::RecoveredFromCorrupt { backup, .. } => {
                assert_eq!(backup, dir.path().join("config.toml.bak1"));
                assert_eq!(
                    std::fs::read_to_string(&backup).expect("read second backup"),
                    "broken two"
                );
            }
            other => panic!("expected recovery, got {other:?}"),
        }
        assert!(dir.path().join("config.toml.bak").exists());
    }

    #[test]
    fn missing_file_creates_defaults_file() {
        let (_dir, path) = temp_config_path();
        assert!(!path.exists());

        match load_or_default(&path) {
            LoadOutcome::CreatedDefault(config) => assert_eq!(config, Config::default()),
            other => panic!("expected created defaults, got {other:?}"),
        }

        assert!(path.exists());
        let contents = std::fs::read_to_string(&path).expect("read created config");
        assert!(contents.contains("version = 1"));
        assert_eq!(
            load_or_default(&path),
            LoadOutcome::Loaded(Config::default())
        );
    }

    #[test]
    fn migration_plan_copies_only_when_the_new_file_is_missing() {
        assert_eq!(migration_plan(true, false), Migration::Copy);
        assert_eq!(migration_plan(true, true), Migration::Skip);
        assert_eq!(migration_plan(false, false), Migration::Skip);
        assert_eq!(migration_plan(false, true), Migration::Skip);
    }

    #[test]
    fn migration_copies_the_old_config_and_keeps_the_old_file() {
        let dir = tempfile::tempdir_in(test_tmp_root()).expect("temporary directory");
        let old = dir.path().join("RustSoundMixer").join("config.toml");
        let new = dir.path().join("Soundlane").join("config.toml");
        std::fs::create_dir_all(old.parent().expect("old parent")).expect("create old directory");
        std::fs::write(&old, "version = 1\n").expect("write old config");

        assert_eq!(
            migrate_config(&old, &new).expect("migrate config"),
            Migration::Copy
        );
        assert_eq!(
            std::fs::read_to_string(&new).expect("read new config"),
            "version = 1\n"
        );
        assert!(old.exists(), "the old settings folder must be left alone");
    }

    #[test]
    fn migration_does_not_overwrite_an_existing_config() {
        let dir = tempfile::tempdir_in(test_tmp_root()).expect("temporary directory");
        let old = dir.path().join("RustSoundMixer").join("config.toml");
        let new = dir.path().join("Soundlane").join("config.toml");
        std::fs::create_dir_all(old.parent().expect("old parent")).expect("create old directory");
        std::fs::create_dir_all(new.parent().expect("new parent")).expect("create new directory");
        std::fs::write(&old, "version = 1\n# old\n").expect("write old config");
        std::fs::write(&new, "version = 1\n# new\n").expect("write new config");

        assert_eq!(
            migrate_config(&old, &new).expect("migrate config"),
            Migration::Skip
        );
        assert_eq!(
            std::fs::read_to_string(&new).expect("read new config"),
            "version = 1\n# new\n"
        );
    }

    #[test]
    fn migration_skips_a_missing_old_config() {
        let dir = tempfile::tempdir_in(test_tmp_root()).expect("temporary directory");
        let old = dir.path().join("RustSoundMixer").join("config.toml");
        let new = dir.path().join("Soundlane").join("config.toml");

        assert_eq!(
            migrate_config(&old, &new).expect("migrate config"),
            Migration::Skip
        );
        assert!(!new.exists());
    }

    #[test]
    fn default_config_directory_uses_the_new_product_name() {
        if let Some(dir) = default_config_dir() {
            assert!(dir.ends_with(APP_DIR_NAME));
        }
        if let Some(path) = legacy_config_path() {
            assert!(path.ends_with(Path::new(LEGACY_APP_DIR_NAME).join("config.toml")));
        }
    }
}
