//! Handling hardware volume knob events delivered as `WM_APPCOMMAND`.
//!
//! The low-level keyboard hook normally sees the knob. When our own window is in
//! front Windows may bypass the hook and send the command to the window instead,
//! so the app installs an app-command interceptor on the main and overlay
//! windows. The decision logic in this module is pure and unit tested; only
//! [`install_on`] touches a window handle.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use mixer_core::{Config, KeyBindings};
use mixer_engine::{diagnostics::RateLimiter, Action, EngineHandle};
use mixer_platform::{AppCommand, AppCommandInterceptor};

/// An APPCOMMAND that duplicates a hook-handled action this recently is ignored.
pub(crate) const DEDUPE_WINDOW: Duration = Duration::from_millis(150);

/// Whether the configured binding still has its default volume-key value.
///
/// When the user rebound raise/lower/mute, Windows' own volume key must keep its
/// default behaviour even while our window is in front.
pub(crate) fn should_intercept_appcommand(command: AppCommand, bindings: &KeyBindings) -> bool {
    let (configured, default) = match command {
        AppCommand::VolumeUp => (&bindings.raise, "VolumeUp"),
        AppCommand::VolumeDown => (&bindings.lower, "VolumeDown"),
        AppCommand::VolumeMute => (&bindings.mute, "VolumeMute"),
    };
    configured.trim().eq_ignore_ascii_case(default)
}

/// Remembers the last action the keyboard hook handled.
///
/// If the rare case happens where a hook-handled key also produces a
/// `WM_APPCOMMAND`, the duplicate must not step the volume a second time.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct DedupeGuard {
    last_hook: Option<(Action, Instant)>,
}

impl DedupeGuard {
    /// Records that the hook handled `action` at `at`.
    pub(crate) fn note_hook_action(&mut self, action: Action, at: Instant) {
        self.last_hook = Some((action, at));
    }

    /// Whether `action` is a duplicate of a hook action inside the guard window.
    pub(crate) fn is_duplicate(&self, action: Action, at: Instant) -> bool {
        self.last_hook.is_some_and(|(last, last_at)| {
            last == action && at.saturating_duration_since(last_at) < DEDUPE_WINDOW
        })
    }
}

/// Extracts the action from an engine event-log line such as
/// `event=Raise controlled=Main swallow=true`.
pub(crate) fn hook_action_from_log_line(line: &str) -> Option<Action> {
    match line.split_whitespace().next()? {
        "event=Raise" => Some(Action::Raise),
        "event=Lower" => Some(Action::Lower),
        "event=Mute" => Some(Action::Mute),
        _ => None,
    }
}

/// Maps a window app command to the engine action used by the hook path.
fn action_for(command: AppCommand) -> Action {
    match command {
        AppCommand::VolumeUp => Action::Raise,
        AppCommand::VolumeDown => Action::Lower,
        AppCommand::VolumeMute => Action::Mute,
    }
}

/// A shareable callback installed on each of our windows.
pub(crate) type AppCommandHandler = Arc<dyn Fn(AppCommand) -> bool + Send + Sync>;

/// Which of our windows an interceptor is being installed on, for logging.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppCommandWindow {
    Main,
    Overlay,
}

impl AppCommandWindow {
    fn label(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Overlay => "overlay",
        }
    }
}

/// How many 250 ms retry ticks to allow while waiting for the native handle.
pub(crate) const INSTALL_ATTEMPTS: u32 = 40;

/// What the main-window install retry should do after an attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InstallStep {
    Continue,
    Stop,
    GiveUp,
}

/// Decides whether the retry timer should keep running.
///
/// A successful install always wins, even on the last allowed attempt.
pub(crate) fn next_install_step(attempts: u32, installed: bool) -> InstallStep {
    if installed {
        InstallStep::Stop
    } else if attempts >= INSTALL_ATTEMPTS {
        InstallStep::GiveUp
    } else {
        InstallStep::Continue
    }
}

/// Fixed-window limiter for the one info line written per handled command.
#[derive(Default)]
struct AppCommandLog {
    started: Option<Instant>,
    limiter: RateLimiter,
}

impl AppCommandLog {
    fn allow(&mut self) -> bool {
        let started = *self.started.get_or_insert_with(Instant::now);
        let now_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.limiter.allow(now_ms)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Builds the callback shared by the main-window and overlay interceptors.
pub(crate) fn make_handler(
    config: Arc<Mutex<Config>>,
    engine: Option<EngineHandle>,
    dedupe: Arc<Mutex<DedupeGuard>>,
) -> AppCommandHandler {
    let log = Arc::new(Mutex::new(AppCommandLog::default()));
    Arc::new(move |command| {
        let bindings = lock(&config).keys.clone();
        if !should_intercept_appcommand(command, &bindings) {
            return false;
        }
        let Some(engine) = engine.as_ref() else {
            return false;
        };

        let now = Instant::now();
        if lock(&dedupe).is_duplicate(action_for(command), now) {
            // The hook already performed this step; swallow the duplicate so
            // Windows does not change the system volume either.
            return true;
        }

        engine.inject_action(action_for(command));
        if lock(&log).allow() {
            crate::log_info!(
                "appcommand: {} handled (own window in front)",
                command.label()
            );
        }
        true
    })
}

thread_local! {
    static HANDLER: RefCell<Option<AppCommandHandler>> = const { RefCell::new(None) };
    static INTERCEPTORS: RefCell<HashMap<isize, AppCommandInterceptor>> =
        RefCell::new(HashMap::new());
    static FAILED_WINDOWS: RefCell<HashSet<isize>> = RefCell::new(HashSet::new());
}

/// Stores the callback that future window installs should use.
pub(crate) fn set_handler(handler: AppCommandHandler) {
    HANDLER.with(|slot| *slot.borrow_mut() = Some(handler));
}

/// Installs the app-command interceptor on `hwnd` once.
///
/// Returns `true` when the interceptor is installed or was already installed,
/// and `false` when the window could not be intercepted. Safe to call
/// repeatedly; a failed window is retried by the caller, but only the first
/// failure is logged so a retry loop stays quiet.
pub(crate) fn install_on(hwnd: isize, window: AppCommandWindow) -> bool {
    if hwnd == 0 {
        return false;
    }
    let handler = HANDLER.with(|slot| slot.borrow().clone());
    let Some(handler) = handler else {
        return false;
    };

    if INTERCEPTORS.with(|slot| slot.borrow().contains_key(&hwnd)) {
        return true;
    }

    match AppCommandInterceptor::install(hwnd, move |command| handler(command)) {
        Ok(interceptor) => {
            INTERCEPTORS.with(|slot| {
                slot.borrow_mut().insert(hwnd, interceptor);
            });
            FAILED_WINDOWS.with(|slot| {
                slot.borrow_mut().remove(&hwnd);
            });
            crate::log_info!(
                "appcommand: interceptor installed on {} window (hwnd {hwnd})",
                window.label()
            );
            true
        }
        Err(error) => {
            let first_failure = FAILED_WINDOWS.with(|slot| slot.borrow_mut().insert(hwnd));
            if first_failure {
                crate::log_warn!(
                    "appcommand: could not intercept {} window {hwnd}: {error}",
                    window.label()
                );
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_bindings() -> KeyBindings {
        KeyBindings::default()
    }

    #[test]
    fn intercepts_the_three_default_volume_keys() {
        let bindings = default_bindings();
        assert!(should_intercept_appcommand(AppCommand::VolumeUp, &bindings));
        assert!(should_intercept_appcommand(
            AppCommand::VolumeDown,
            &bindings
        ));
        assert!(should_intercept_appcommand(
            AppCommand::VolumeMute,
            &bindings
        ));
    }

    #[test]
    fn does_not_intercept_a_rebound_raise_key() {
        let bindings = KeyBindings {
            raise: "Ctrl+F13".to_string(),
            ..default_bindings()
        };
        assert!(!should_intercept_appcommand(
            AppCommand::VolumeUp,
            &bindings
        ));
        assert!(should_intercept_appcommand(
            AppCommand::VolumeDown,
            &bindings
        ));
    }

    #[test]
    fn does_not_intercept_a_rebound_lower_or_mute_key() {
        let bindings = KeyBindings {
            lower: "F14".to_string(),
            mute: "Ctrl+M".to_string(),
            ..default_bindings()
        };
        assert!(!should_intercept_appcommand(
            AppCommand::VolumeDown,
            &bindings
        ));
        assert!(!should_intercept_appcommand(
            AppCommand::VolumeMute,
            &bindings
        ));
        assert!(should_intercept_appcommand(AppCommand::VolumeUp, &bindings));
    }

    #[test]
    fn binding_comparison_is_case_insensitive_and_ignores_whitespace() {
        let bindings = KeyBindings {
            raise: " volumeup ".to_string(),
            ..default_bindings()
        };
        assert!(should_intercept_appcommand(AppCommand::VolumeUp, &bindings));
    }

    #[test]
    fn duplicate_guard_ignores_the_same_action_inside_the_window() {
        let mut guard = DedupeGuard::default();
        let now = Instant::now();
        guard.note_hook_action(Action::Raise, now);

        assert!(guard.is_duplicate(Action::Raise, now));
        assert!(guard.is_duplicate(Action::Raise, now + Duration::from_millis(149)));
        assert!(!guard.is_duplicate(Action::Raise, now + DEDUPE_WINDOW));
    }

    #[test]
    fn duplicate_guard_does_not_ignore_a_different_action() {
        let mut guard = DedupeGuard::default();
        let now = Instant::now();
        guard.note_hook_action(Action::Raise, now);

        assert!(!guard.is_duplicate(Action::Lower, now));
        assert!(!guard.is_duplicate(Action::Mute, now));
    }

    #[test]
    fn duplicate_guard_is_inactive_without_a_hook_action() {
        let guard = DedupeGuard::default();
        assert!(!guard.is_duplicate(Action::Raise, Instant::now()));
    }

    #[test]
    fn retry_continues_while_the_handle_is_missing() {
        assert_eq!(next_install_step(0, false), InstallStep::Continue);
        assert_eq!(next_install_step(1, false), InstallStep::Continue);
        assert_eq!(
            next_install_step(INSTALL_ATTEMPTS - 1, false),
            InstallStep::Continue
        );
    }

    #[test]
    fn retry_stops_on_the_first_successful_install() {
        assert_eq!(next_install_step(0, true), InstallStep::Stop);
    }

    #[test]
    fn retry_stops_when_a_late_install_succeeds() {
        assert_eq!(next_install_step(INSTALL_ATTEMPTS, true), InstallStep::Stop);
    }

    #[test]
    fn retry_gives_up_at_and_after_the_attempt_limit() {
        assert_eq!(
            next_install_step(INSTALL_ATTEMPTS, false),
            InstallStep::GiveUp
        );
        assert_eq!(
            next_install_step(INSTALL_ATTEMPTS + 1, false),
            InstallStep::GiveUp
        );
    }

    #[test]
    fn parses_hook_actions_from_engine_log_lines() {
        assert_eq!(
            hook_action_from_log_line("event=Raise controlled=Main swallow=true"),
            Some(Action::Raise)
        );
        assert_eq!(
            hook_action_from_log_line("event=Lower controlled=Main swallow=true"),
            Some(Action::Lower)
        );
        assert_eq!(
            hook_action_from_log_line("event=Mute controlled=Main swallow=true"),
            Some(Action::Mute)
        );
        assert_eq!(hook_action_from_log_line("hook state: Active"), None);
        assert_eq!(hook_action_from_log_line("event=Captured(F13)"), None);
    }
}
