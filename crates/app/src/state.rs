//! Shared application state: the config, the engine handle, and debounced saving.
//!
//! The Slint callbacks all run on the UI thread, so the engine handle is kept in
//! a `RefCell`. Only the config and the latest snapshot are shared with the
//! snapshot-forwarding thread, through `Arc<Mutex<...>>`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mixer_core::{Config, GroupId};
use mixer_engine::{Engine, KeyCombo, StateSnapshot};
use slint::{Timer, TimerMode};

use crate::viewmodel;

/// The minimum time between two engine level commands for the same group.
const LEVEL_THROTTLE: Duration = Duration::from_millis(50);
/// How long a scheduled save waits for more changes.
const SAVE_DEBOUNCE: Duration = Duration::from_millis(400);

/// Which binding the UI is currently capturing a key for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureTarget {
    /// The raise-volume key.
    Raise,
    /// The lower-volume key.
    Lower,
    /// The mute key.
    Mute,
    /// A group's select key.
    GroupSelect(GroupId),
}

impl CaptureTarget {
    /// Index used by the Slint `capture-target` property.
    pub fn ui_index(self) -> i32 {
        match self {
            Self::Raise => 1,
            Self::Lower => 2,
            Self::Mute => 3,
            Self::GroupSelect(_) => 4,
        }
    }
}

/// A capture that has been started; its reply is awaited off the UI thread.
pub struct CaptureRequest {
    /// Identifies this request so late replies from older requests are ignored.
    pub generation: u64,
    /// Yields exactly one capture result.
    pub receiver: Receiver<Option<KeyCombo>>,
}

struct CaptureSession {
    target: CaptureTarget,
    generation: u64,
}

thread_local! {
    static SAVE_TIMER: Timer = Timer::default();
    static SAVE_TARGET: RefCell<Option<SaveTarget>> = const { RefCell::new(None) };
}

struct SaveTarget {
    config: Arc<Mutex<Config>>,
    path: PathBuf,
}

/// Schedules a debounced config save, restarting the 400 ms window.
///
/// Must be called on the UI thread, which is where the timer lives.
pub fn schedule_save(config: Arc<Mutex<Config>>, path: PathBuf) {
    SAVE_TARGET.with(|target| {
        *target.borrow_mut() = Some(SaveTarget { config, path });
    });
    SAVE_TIMER.with(|timer| {
        timer.start(TimerMode::SingleShot, SAVE_DEBOUNCE, flush_save);
    });
}

/// Writes any pending save immediately, cancelling the debounce timer.
pub fn flush_save() {
    SAVE_TIMER.with(Timer::stop);
    let target = SAVE_TARGET.with(|target| target.borrow_mut().take());
    let Some(target) = target else {
        return;
    };
    let config = target
        .config
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    if let Err(error) = config.save(&target.path) {
        crate::log_error!("failed to save config {}: {error}", target.path.display());
        crate::status::push("Could not save settings");
    }
}

/// State shared by every window callback.
pub struct AppState {
    config: Arc<Mutex<Config>>,
    config_path: PathBuf,
    snapshot: Arc<Mutex<Option<StateSnapshot>>>,
    engine: RefCell<Option<Engine>>,
    /// Last time a level command was sent, per group.
    last_sent: RefCell<HashMap<GroupId, Instant>>,
    /// Latest level that was throttled, per group.
    pending_levels: RefCell<HashMap<GroupId, f32>>,
    /// Last local level edit, shared with the snapshot forwarder.
    recent_local: Arc<Mutex<HashMap<GroupId, Instant>>>,
    /// The capture waiting for a key, if any. Only touched on the UI thread.
    capture: RefCell<Option<CaptureSession>>,
    /// Bumped whenever a capture starts or ends, so stale replies are ignored.
    capture_generation: Cell<u64>,
}

impl AppState {
    /// Creates the state around a loaded config and an optional running engine.
    pub fn new(config: Config, config_path: PathBuf, engine: Option<Engine>) -> Rc<Self> {
        Rc::new(Self {
            config: Arc::new(Mutex::new(config)),
            config_path,
            snapshot: Arc::new(Mutex::new(None)),
            engine: RefCell::new(engine),
            last_sent: RefCell::new(HashMap::new()),
            pending_levels: RefCell::new(HashMap::new()),
            recent_local: Arc::new(Mutex::new(HashMap::new())),
            capture: RefCell::new(None),
            capture_generation: Cell::new(0),
        })
    }

    /// The shared config, also used by the snapshot-forwarding thread.
    pub fn config_handle(&self) -> Arc<Mutex<Config>> {
        self.config.clone()
    }

    /// The shared latest snapshot, also used by the snapshot-forwarding thread.
    pub fn snapshot_handle(&self) -> Arc<Mutex<Option<StateSnapshot>>> {
        self.snapshot.clone()
    }

    /// The shared recent local level edits, used by the snapshot-forwarder.
    pub fn recent_local_handle(&self) -> Arc<Mutex<HashMap<GroupId, Instant>>> {
        self.recent_local.clone()
    }

    /// Path of the config file this instance reads and writes.
    pub fn config_path(&self) -> &std::path::Path {
        &self.config_path
    }

    /// Runs `f` with mutable access to the config.
    pub fn with_config<R>(&self, f: impl FnOnce(&mut Config) -> R) -> R {
        let mut config = self
            .config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        f(&mut config)
    }

    /// Returns a copy of the current config.
    pub fn config(&self) -> Config {
        self.with_config(|config| config.clone())
    }

    /// Returns a copy of the latest engine snapshot.
    pub fn snapshot(&self) -> Option<StateSnapshot> {
        self.snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Records a config change and restarts the debounced save.
    pub fn config_changed(&self) {
        schedule_save(self.config.clone(), self.config_path.clone());
    }

    /// Writes the config now, including a pending debounced save.
    pub fn save_now(&self) {
        flush_save();
    }

    /// Applies a level change to the local config and sends a throttled command.
    pub fn set_group_level(&self, id: GroupId, percent: f32) {
        let level = viewmodel::percent_to_level(percent);
        self.record_local_edit(id);
        self.with_config(|config| {
            if let Some(group) = config.groups.iter_mut().find(|group| group.id == id) {
                group.level = level;
            }
        });
        self.send_level_throttled(id, level);
        self.config_changed();
    }

    /// Always sends the final level when a drag ends.
    pub fn commit_group_level(&self, id: GroupId, percent: f32) {
        let level = viewmodel::percent_to_level(percent);
        self.record_local_edit(id);
        self.with_config(|config| {
            if let Some(group) = config.groups.iter_mut().find(|group| group.id == id) {
                group.level = level;
            }
        });
        self.pending_levels.borrow_mut().remove(&id);
        self.send_engine_level(id, level);
        self.config_changed();
    }

    /// Notes that the user just changed this group's level locally.
    fn record_local_edit(&self, id: GroupId) {
        self.recent_local
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id, Instant::now());
    }

    /// Sends any level command held back by the throttle.
    pub fn flush_pending_levels(&self) {
        let pending: Vec<(GroupId, f32)> =
            self.pending_levels.borrow_mut().drain().collect::<Vec<_>>();
        for (id, level) in pending {
            self.send_engine_level(id, level);
        }
    }

    /// Sends an absolute group level to the engine, subject to the throttle.
    fn send_level_throttled(&self, id: GroupId, level: f32) {
        let now = Instant::now();
        let due = self
            .last_sent
            .borrow()
            .get(&id)
            .is_none_or(|last| now.duration_since(*last) >= LEVEL_THROTTLE);
        if due {
            self.pending_levels.borrow_mut().remove(&id);
            self.send_engine_level(id, level);
        } else {
            self.pending_levels.borrow_mut().insert(id, level);
        }
    }

    fn send_engine_level(&self, id: GroupId, level: f32) {
        if let Some(engine) = self.engine.borrow().as_ref() {
            engine.set_group_level(id, level);
        }
        self.last_sent.borrow_mut().insert(id, Instant::now());
    }

    /// Selects a group on the engine.
    pub fn select_group(&self, id: GroupId) {
        self.flush_pending_levels();
        if let Some(engine) = self.engine.borrow().as_ref() {
            engine.select_group(id);
        }
    }

    /// Sets the mute state of a group on the engine.
    pub fn set_group_muted(&self, id: GroupId, muted: bool) {
        if let Some(engine) = self.engine.borrow().as_ref() {
            engine.set_group_muted(id, muted);
        }
    }

    /// The binding currently waiting for a key, if any.
    pub fn capture_target(&self) -> Option<CaptureTarget> {
        self.capture.borrow().as_ref().map(|session| session.target)
    }

    /// Starts a capture on the engine and returns the reply channel to await.
    ///
    /// The engine call only sends a command; the caller must wait on the
    /// returned receiver off the UI thread. Replaces any previous capture.
    /// Returns `None` when no engine is running.
    pub fn begin_capture(&self, target: CaptureTarget) -> Option<CaptureRequest> {
        let receiver = self.engine.borrow().as_ref()?.capture_key();
        let generation = self.capture_generation.get().wrapping_add(1);
        self.capture_generation.set(generation);
        *self.capture.borrow_mut() = Some(CaptureSession { target, generation });
        Some(CaptureRequest {
            generation,
            receiver,
        })
    }

    /// Cancels the pending capture, returning the binding it was for.
    pub fn cancel_capture(&self) -> Option<CaptureTarget> {
        let session = self.capture.borrow_mut().take();
        self.capture_generation
            .set(self.capture_generation.get().wrapping_add(1));
        if let Some(engine) = self.engine.borrow().as_ref() {
            engine.cancel_capture();
        }
        session.map(|session| session.target)
    }

    /// Accepts a capture reply only when it belongs to the active request.
    pub fn finish_capture(&self, generation: u64) -> Option<CaptureTarget> {
        let current = self
            .capture
            .borrow()
            .as_ref()
            .is_some_and(|session| session.generation == generation);
        if !current {
            return None;
        }
        self.capture
            .borrow_mut()
            .take()
            .map(|session| session.target)
    }

    /// Reloads the engine with the current config.
    pub fn reload_engine(&self) {
        let config = self.config();
        if let Some(engine) = self.engine.borrow().as_ref() {
            engine.reload(config);
        }
    }

    /// Stops the engine, if it was started.
    pub fn stop_engine(&self) {
        if let Some(engine) = self.engine.borrow_mut().take() {
            match engine.stop() {
                Ok(()) => crate::log_info!("engine stopped"),
                Err(error) => crate::log_error!("failed to stop the engine: {error}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_changes_are_visible_through_the_shared_handle() {
        let state = AppState::new(Config::default(), PathBuf::from("unused.toml"), None);
        state.with_config(|config| config.settings.step = 0.1);
        assert!((state.config().settings.step - 0.1).abs() < 1e-4);
    }

    #[test]
    fn level_changes_update_the_local_config_without_an_engine() {
        let state = AppState::new(Config::default(), PathBuf::from("unused.toml"), None);
        state.set_group_level(1, 49.0);
        state.commit_group_level(1, 49.0);
        assert!((state.config().groups[0].level - 0.49).abs() < 1e-4);
    }

    #[test]
    fn pending_levels_flush_without_an_engine() {
        let state = AppState::new(Config::default(), PathBuf::from("unused.toml"), None);
        state.set_group_level(1, 10.0);
        state.set_group_level(1, 20.0);
        state.flush_pending_levels();
        assert!(state.pending_levels.borrow().is_empty());
    }

    #[test]
    fn capture_targets_map_to_ui_indices() {
        assert_eq!(CaptureTarget::Raise.ui_index(), 1);
        assert_eq!(CaptureTarget::Lower.ui_index(), 2);
        assert_eq!(CaptureTarget::Mute.ui_index(), 3);
        assert_eq!(CaptureTarget::GroupSelect(7).ui_index(), 4);
    }

    #[test]
    fn capture_cannot_start_without_an_engine() {
        let state = AppState::new(Config::default(), PathBuf::from("unused.toml"), None);

        assert!(state.begin_capture(CaptureTarget::Raise).is_none());
        assert_eq!(state.capture_target(), None);
        assert_eq!(state.finish_capture(0), None);
        assert_eq!(state.cancel_capture(), None);
    }
}
