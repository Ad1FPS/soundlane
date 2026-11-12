//! Groups of applications and output devices controlled together.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Stable identifier of a [`Group`].
pub type GroupId = u32;

/// A named set of processes (executable names) and output devices (device ids).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub id: GroupId,
    pub name: String,
    #[serde(default)]
    pub processes: Vec<String>,
    /// Last known full executable path per lowercase executable name.
    #[serde(default)]
    pub process_paths: BTreeMap<String, String>,
    #[serde(default)]
    pub devices: Vec<String>,
    /// Last seen friendly device name per device id.
    #[serde(default)]
    pub device_names: BTreeMap<String, String>,
    #[serde(default)]
    pub select_key: Option<String>,
    /// Last known group level, in `0.0..=1.0`.
    #[serde(default)]
    pub level: f32,
    #[serde(default)]
    pub muted: bool,
}

impl Group {
    /// Creates an empty, unmuted group at level `0.5`.
    pub fn new(id: GroupId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            processes: Vec::new(),
            process_paths: BTreeMap::new(),
            devices: Vec::new(),
            device_names: BTreeMap::new(),
            select_key: None,
            level: 0.5,
            muted: false,
        }
    }

    /// Adds an executable name, returning whether it was added.
    pub fn add_process(&mut self, exe: &str) -> bool {
        let exe = exe.trim();
        if exe.is_empty() || self.processes.iter().any(|p| p.eq_ignore_ascii_case(exe)) {
            return false;
        }
        self.processes.push(exe.to_string());
        true
    }

    /// Adds an executable name together with its last known full path.
    ///
    /// A non-blank path is recorded even when the executable was already a
    /// member, so a repeated add can refresh a stale path. A blank path leaves
    /// any previously known path untouched. Returns whether the name was new.
    pub fn add_process_with_path(&mut self, exe: &str, path: &str) -> bool {
        let added = self.add_process(exe);
        if !path.trim().is_empty() {
            self.set_process_path(exe, path);
        }
        added
    }

    /// Records the last known full path of `exe`, keyed by lowercase name.
    ///
    /// An empty or blank path forgets the stored path again.
    pub fn set_process_path(&mut self, exe: &str, path: &str) {
        let key = exe.trim().to_lowercase();
        if key.is_empty() {
            return;
        }
        let path = path.trim();
        if path.is_empty() {
            self.process_paths.remove(&key);
        } else {
            self.process_paths.insert(key, path.to_string());
        }
    }

    /// Returns the last known full path of `exe`, matched case-insensitively.
    pub fn process_path(&self, exe: &str) -> Option<&str> {
        self.process_paths
            .get(&exe.trim().to_lowercase())
            .map(String::as_str)
    }

    /// Removes an executable name (case-insensitively), returning whether it existed.
    ///
    /// The stored path, if any, is forgotten as well.
    pub fn remove_process(&mut self, exe: &str) -> bool {
        let exe = exe.trim();
        if exe.is_empty() {
            return false;
        }
        self.process_paths.remove(&exe.to_lowercase());
        let before = self.processes.len();
        self.processes.retain(|p| !p.eq_ignore_ascii_case(exe));
        self.processes.len() != before
    }

    /// Adds an output device id, returning whether it was added.
    pub fn add_device(&mut self, id: &str) -> bool {
        // Device ids are matched case-insensitively, mirroring processes.
        let id = id.trim();
        if id.is_empty() || self.devices.iter().any(|d| d.eq_ignore_ascii_case(id)) {
            return false;
        }
        self.devices.push(id.to_string());
        true
    }

    /// Records the last seen friendly name of `id`, keyed by lowercase id.
    pub fn set_device_name(&mut self, id: &str, name: &str) {
        let key = id.trim().to_lowercase();
        if key.is_empty() {
            return;
        }
        let name = name.trim();
        if name.is_empty() {
            self.device_names.remove(&key);
        } else {
            self.device_names.insert(key, name.to_string());
        }
    }

    /// Returns the last seen friendly name of `id`, matched case-insensitively.
    pub fn device_name(&self, id: &str) -> Option<&str> {
        self.device_names
            .get(&id.trim().to_lowercase())
            .map(String::as_str)
    }

    /// Removes an output device id (case-insensitively), returning whether it existed.
    ///
    /// The stored friendly name, if any, is forgotten as well.
    pub fn remove_device(&mut self, id: &str) -> bool {
        let id = id.trim();
        if id.is_empty() {
            return false;
        }
        self.device_names.remove(&id.to_lowercase());
        let before = self.devices.len();
        self.devices.retain(|d| !d.eq_ignore_ascii_case(id));
        self.devices.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_group_has_expected_defaults() {
        let group = Group::new(7, "Games");
        assert_eq!(group.id, 7);
        assert_eq!(group.name, "Games");
        assert!(group.processes.is_empty());
        assert!(group.process_paths.is_empty());
        assert!(group.devices.is_empty());
        assert!(group.device_names.is_empty());
        assert_eq!(group.select_key, None);
        assert!((group.level - 0.5).abs() < 1e-4);
        assert!(!group.muted);
    }

    #[test]
    fn add_process_trims_and_dedupes_case_insensitively() {
        let mut group = Group::new(0, "Test");
        assert!(group.add_process("  chrome.exe  "));
        assert!(!group.add_process("CHROME.EXE"));
        assert!(!group.add_process("   "));
        assert_eq!(group.processes, vec!["chrome.exe".to_string()]);
    }

    #[test]
    fn remove_process_is_case_insensitive_and_trims() {
        let mut group = Group::new(0, "Test");
        assert!(group.add_process("Spotify.exe"));
        assert!(group.remove_process(" spotify.EXE "));
        assert!(!group.remove_process("spotify.exe"));
        assert!(group.processes.is_empty());
    }

    #[test]
    fn add_process_with_path_stores_the_path() {
        let mut group = Group::new(0, "Test");
        assert!(group.add_process_with_path("notepad.exe", r"C:\Windows\System32\notepad.exe"));
        assert_eq!(group.processes, vec!["notepad.exe".to_string()]);
        assert_eq!(
            group.process_path("notepad.exe"),
            Some(r"C:\Windows\System32\notepad.exe")
        );
    }

    #[test]
    fn process_path_lookup_is_case_insensitive() {
        let mut group = Group::new(0, "Test");
        group.add_process_with_path("Notepad.EXE", r"C:\Tools\notepad.exe");
        assert_eq!(
            group.process_path("  NOTEPAD.exe "),
            Some(r"C:\Tools\notepad.exe")
        );
        assert!(group.process_paths.contains_key("notepad.exe"));
    }

    #[test]
    fn repeated_add_updates_the_path_but_reports_false() {
        let mut group = Group::new(0, "Test");
        assert!(group.add_process_with_path("brave.exe", r"C:\Old\brave.exe"));
        assert!(!group.add_process_with_path("BRAVE.EXE", r"C:\New\brave.exe"));
        assert_eq!(group.process_path("brave.exe"), Some(r"C:\New\brave.exe"));
        assert_eq!(group.processes.len(), 1);
    }

    #[test]
    fn removal_clears_the_stored_path() {
        let mut group = Group::new(0, "Test");
        group.add_process_with_path("spotify.exe", r"C:\Apps\spotify.exe");
        assert!(group.remove_process(" Spotify.EXE "));
        assert_eq!(group.process_path("spotify.exe"), None);
        assert!(group.process_paths.is_empty());
    }

    #[test]
    fn blank_path_forgets_the_stored_path() {
        let mut group = Group::new(0, "Test");
        group.add_process_with_path("brave.exe", r"C:\Apps\brave.exe");
        group.set_process_path("brave.exe", "   ");
        assert_eq!(group.process_path("brave.exe"), None);
        group.set_process_path("  ", r"C:\ignored.exe");
        assert!(group.process_paths.is_empty());
    }

    #[test]
    fn add_with_blank_path_keeps_a_known_path() {
        let mut group = Group::new(0, "Test");
        group.add_process_with_path("brave.exe", r"C:\Apps\brave.exe");
        assert!(!group.add_process_with_path("BRAVE.EXE", "  "));
        assert_eq!(group.process_path("brave.exe"), Some(r"C:\Apps\brave.exe"));
    }

    #[test]
    fn device_names_are_stored_and_looked_up_case_insensitively() {
        let mut group = Group::new(0, "Test");
        group.add_device("DEV-1");
        group.set_device_name("DEV-1 ", "Speakers (Realtek)");
        assert_eq!(group.device_name(" dev-1"), Some("Speakers (Realtek)"));
        assert!(group.device_names.contains_key("dev-1"));
    }

    #[test]
    fn device_removal_clears_the_stored_name() {
        let mut group = Group::new(0, "Test");
        group.add_device("dev-1");
        group.set_device_name("dev-1", "Headphones");
        assert!(group.remove_device("DEV-1"));
        assert_eq!(group.device_name("dev-1"), None);
        assert!(group.device_names.is_empty());
    }

    #[test]
    fn add_and_remove_device() {
        let mut group = Group::new(0, "Test");
        assert!(group.add_device("  dev-1  "));
        assert!(!group.add_device("DEV-1"));
        assert!(!group.add_device(""));
        assert_eq!(group.devices, vec!["dev-1".to_string()]);
        assert!(group.remove_device("Dev-1"));
        assert!(!group.remove_device("dev-1"));
        assert!(group.devices.is_empty());
    }
}
