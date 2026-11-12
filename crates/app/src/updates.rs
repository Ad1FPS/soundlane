//! Update checking, installer orchestration, and the pure update view.
//!
//! [`UpdateState`], its transitions, and [`view`] are deterministic and free of
//! I/O, so they can be unit tested without a window or a network. Everything
//! named `spawn_*` runs the updater off the UI thread and posts the results back
//! with [`slint::Weak::upgrade_in_event_loop`].
//!
//! # Testing against a local manifest
//!
//! [`mixer_updater::check_latest`] honours `RSM_UPDATE_URL`. To try the whole
//! flow without touching GitHub, serve a Tauri-style `latest.json` from a
//! loopback HTTP server (plain HTTP is accepted only for `127.0.0.1` and
//! `localhost`) and launch the app with that variable set, for example:
//!
//! ```text
//! set RSM_UPDATE_URL=http://127.0.0.1:8080/latest.json
//! cargo run -p soundlane
//! ```
//!
//! The manifest's installer URL must also point at the loopback server and its
//! signature must verify against [`mixer_updater::UPDATER_PUBKEY_BASE64`].
//! Installs are only attempted after the user presses Install.

use std::cell::RefCell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mixer_updater::{
    check_latest, cleanup_old_downloads, default_update_dir, download_and_verify, launch_installer,
    should_check, UpdateInfo, DAILY, UPDATER_PUBKEY_BASE64,
};
use slint::{ComponentHandle, Timer, TimerMode};

use crate::state::{self, AppState};
use crate::{log_error, log_info, log_warn, MainWindow};

/// Label of the About section's check button.
pub const CHECK_BUTTON_LABEL: &str = "Check for updates";
/// Muted text shown for every failed check, download, or launch.
pub const ERROR_STATUS_TEXT: &str = "Could not check for updates";
/// Delay before the single automatic check at startup.
const STARTUP_CHECK_DELAY: Duration = Duration::from_secs(10);
/// Minimum time between two download-progress updates.
const DOWNLOAD_PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// The update UI state machine.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateState {
    /// No check has run yet, or the available bar was dismissed with Later.
    #[default]
    Idle,
    /// A check is running.
    Checking,
    /// The latest check found no newer release.
    UpToDate,
    /// A newer release is waiting for the user to install it.
    Available {
        /// Version offered by the manifest.
        version: String,
        /// Optional release notes from the manifest.
        notes: Option<String>,
    },
    /// The installer is being downloaded.
    Downloading {
        /// Percent complete, or `None` when the response has no length.
        percent: Option<u8>,
    },
    /// The installer was downloaded and launched.
    Installing,
    /// A check or install step failed. The UI shows only the muted text.
    Error,
}

impl UpdateState {
    /// Whether a check or install currently owns the updater.
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Downloading { .. } | Self::Installing
        )
    }

    /// Starts a check unless one is already running or installing.
    pub fn begin_check(&mut self) -> bool {
        if self.is_busy() {
            return false;
        }
        *self = Self::Checking;
        true
    }

    /// Completes a check with an optional newer release.
    pub fn checked(&mut self, info: Option<UpdateInfo>) -> bool {
        if !matches!(self, Self::Checking) {
            return false;
        }
        *self = match info {
            Some(info) => Self::Available {
                version: info.version,
                notes: info.notes,
            },
            None => Self::UpToDate,
        };
        true
    }

    /// Marks a failed check, allowing a later manual retry.
    pub fn check_failed(&mut self) -> bool {
        if !matches!(self, Self::Checking) {
            return false;
        }
        *self = Self::Error;
        true
    }

    /// Starts downloading an available update.
    pub fn begin_download(&mut self) -> bool {
        if !matches!(self, Self::Available { .. }) {
            return false;
        }
        *self = Self::Downloading { percent: Some(0) };
        true
    }

    /// Records download progress while a download is active.
    pub fn set_download_progress(&mut self, percent: Option<u8>) -> bool {
        if let Self::Downloading { percent: current } = self {
            *current = percent.map(|value| value.min(100));
            return true;
        }
        false
    }

    /// Marks the verified installer as launched.
    pub fn begin_install(&mut self) -> bool {
        if !matches!(self, Self::Downloading { .. }) {
            return false;
        }
        *self = Self::Installing;
        true
    }

    /// Marks a failed download or installer launch.
    pub fn install_failed(&mut self) -> bool {
        if matches!(self, Self::Downloading { .. } | Self::Installing) {
            *self = Self::Error;
            return true;
        }
        false
    }

    /// Hides the update bar until the next check, as the Later button does.
    pub fn later(&mut self) -> bool {
        if !matches!(self, Self::Available { .. }) {
            return false;
        }
        *self = Self::Idle;
        true
    }
}

/// Everything the About section and the update bar display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateView {
    /// Status line under the version.
    pub status_text: String,
    /// Check button label.
    pub button_label: String,
    /// Whether the check button accepts clicks.
    pub button_enabled: bool,
    /// Whether the bottom update bar is shown.
    pub bar_visible: bool,
    /// Text in the bottom update bar.
    pub bar_text: String,
    /// Whether the bar's Install and restart button accepts clicks.
    pub install_enabled: bool,
}

/// Thin progress line under the update bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateProgress {
    /// No progress line.
    Hidden,
    /// A known percentage.
    Determinate(u8),
    /// A moving segment because the download size is unknown.
    Indeterminate,
}

/// Builds the display model for one update state.
pub fn view(state: &UpdateState) -> UpdateView {
    let check_button = || UpdateView {
        status_text: String::new(),
        button_label: CHECK_BUTTON_LABEL.to_string(),
        button_enabled: true,
        bar_visible: false,
        bar_text: String::new(),
        install_enabled: false,
    };

    match state {
        UpdateState::Idle => check_button(),
        UpdateState::Checking => UpdateView {
            status_text: "Checking...".to_string(),
            button_enabled: false,
            ..check_button()
        },
        UpdateState::UpToDate => UpdateView {
            status_text: "You're up to date".to_string(),
            ..check_button()
        },
        UpdateState::Available { version, .. } => {
            let text = format!("Version {version} is available");
            UpdateView {
                status_text: text.clone(),
                bar_visible: true,
                bar_text: text,
                install_enabled: true,
                ..check_button()
            }
        }
        UpdateState::Downloading { percent } => {
            let text = download_text(*percent);
            UpdateView {
                status_text: text.clone(),
                button_enabled: false,
                bar_visible: true,
                bar_text: text,
                install_enabled: false,
                ..check_button()
            }
        }
        UpdateState::Installing => UpdateView {
            status_text: "Installing...".to_string(),
            button_enabled: false,
            bar_visible: true,
            bar_text: "Installing...".to_string(),
            install_enabled: false,
            ..check_button()
        },
        UpdateState::Error => UpdateView {
            status_text: ERROR_STATUS_TEXT.to_string(),
            ..check_button()
        },
    }
}

fn download_text(percent: Option<u8>) -> String {
    match percent {
        Some(percent) => format!("Downloading {percent}%"),
        None => "Downloading...".to_string(),
    }
}

/// Reports the progress line for one update state.
pub fn progress(state: &UpdateState) -> UpdateProgress {
    match state {
        UpdateState::Downloading {
            percent: Some(percent),
        } => UpdateProgress::Determinate(*percent),
        UpdateState::Downloading { percent: None } => UpdateProgress::Indeterminate,
        _ => UpdateProgress::Hidden,
    }
}

/// Sample states used by the offscreen `--demo-update` screenshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateDemo {
    /// A check in progress.
    Checking,
    /// No newer release.
    UpToDate,
    /// A newer release is available.
    Available,
    /// Downloading at the sample percentage.
    Downloading,
    /// A failed check.
    Error,
}

impl UpdateDemo {
    /// Parses the value accepted by `--demo-update`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "checking" => Some(Self::Checking),
            "uptodate" => Some(Self::UpToDate),
            "available" => Some(Self::Available),
            "downloading" => Some(Self::Downloading),
            "error" => Some(Self::Error),
            _ => None,
        }
    }

    /// Stable file-name suffix for this demo state.
    pub fn name(self) -> &'static str {
        match self {
            Self::Checking => "checking",
            Self::UpToDate => "uptodate",
            Self::Available => "available",
            Self::Downloading => "downloading",
            Self::Error => "error",
        }
    }

    /// Default screenshot path used when `--screenshot` is not given.
    pub fn screenshot_path(self) -> PathBuf {
        PathBuf::from(format!("target/screenshots/ui-update-{}.png", self.name()))
    }
}

/// UI-thread state shared with the worker threads' event-loop callbacks.
#[derive(Default)]
struct UpdateRuntime {
    state: UpdateState,
    info: Option<UpdateInfo>,
    app: Option<Rc<AppState>>,
}

thread_local! {
    static UPDATE: RefCell<UpdateRuntime> = RefCell::new(UpdateRuntime::default());
    static AUTO_CHECK_TIMER: Timer = Timer::default();
}

/// Initializes the updater for the running app and starts a cleanup pass.
pub fn init(ui: &MainWindow, app: Rc<AppState>) {
    UPDATE.with(|slot| {
        let mut runtime = slot.borrow_mut();
        runtime.app = Some(app);
        publish(ui, &runtime.state);
    });
    spawn_cleanup();
}

/// Starts the one automatic check shortly after startup.
///
/// [`spawn_check`] still re-checks `auto_update_check` and the daily schedule
/// when the timer fires, so changing the switch before then is honoured.
pub fn schedule_startup_check(ui: slint::Weak<MainWindow>) {
    AUTO_CHECK_TIMER.with(|timer| {
        timer.start(TimerMode::SingleShot, STARTUP_CHECK_DELAY, move || {
            if let Some(ui) = ui.upgrade() {
                spawn_check(false, &ui);
            }
        });
    });
}

/// Runs a check on a background thread and posts the result to the UI.
///
/// Manual checks always run. Automatic checks require the setting to be on and
/// [`should_check`] to report the daily interval as elapsed. The check time is
/// recorded on both success and failure so a broken endpoint is not retried on
/// every startup.
pub fn spawn_check(manual: bool, ui: &MainWindow) {
    let Some((config, path)) =
        with_app(|app| (app.config_handle(), app.config_path().to_path_buf()))
    else {
        return;
    };

    if !manual {
        let now = unix_now();
        let allowed = UPDATE.with(|slot| {
            slot.borrow().app.as_ref().is_some_and(|app| {
                app.with_config(|config| {
                    config.ui.auto_update_check
                        && should_check(config.ui.last_update_check_unix, now, DAILY)
                })
            })
        });
        if !allowed {
            return;
        }
    }

    let started = UPDATE.with(|slot| {
        let mut runtime = slot.borrow_mut();
        if runtime.state.begin_check() {
            publish(ui, &runtime.state);
            true
        } else {
            false
        }
    });
    if !started {
        return;
    }

    let weak = ui.as_weak();
    let worker_config = config.clone();
    let worker_path = path.clone();
    let spawned = std::thread::Builder::new()
        .name("mixer-update-check".to_string())
        .spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| {
                check_latest(env!("CARGO_PKG_VERSION")).map_err(|error| error.to_string())
            }))
            .unwrap_or_else(|_| Err("update check worker panicked".to_string()));
            let _ = weak.upgrade_in_event_loop(move |ui| {
                finish_check(&ui, result, worker_config, worker_path);
            });
        });
    if let Err(error) = spawned {
        log_error!("failed to start the update check: {error}");
        let message = format!("could not start the update check thread: {error}");
        finish_check(ui, Err(message), config, path);
    }
}

fn finish_check(
    ui: &MainWindow,
    result: Result<Option<UpdateInfo>, String>,
    config: std::sync::Arc<std::sync::Mutex<mixer_core::Config>>,
    path: PathBuf,
) {
    let checked_at = unix_now();
    {
        let mut config = config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        config.ui.last_update_check_unix = Some(checked_at);
    }
    state::schedule_save(config, path);

    UPDATE.with(|slot| {
        let mut runtime = slot.borrow_mut();
        match result {
            Ok(info) => {
                match info.as_ref() {
                    Some(info) => log_info!("update check found version {}", info.version),
                    None => log_info!("update check found no newer version"),
                }
                runtime.info = info.clone();
                runtime.state.checked(info);
            }
            Err(message) => {
                log_error!("update check failed: {message}");
                runtime.state.check_failed();
            }
        }
        publish(ui, &runtime.state);
    });
}

/// Downloads, verifies, and launches the available installer, then quits.
///
/// The installer only runs after the user presses Install. Progress updates are
/// throttled to roughly ten per second. Any failure lands in
/// [`UpdateState::Error`], whose UI text contains no technical details.
pub fn spawn_install(ui: &MainWindow) {
    let Some(info) = UPDATE.with(|slot| slot.borrow().info.clone()) else {
        return;
    };
    let started = UPDATE.with(|slot| {
        let mut runtime = slot.borrow_mut();
        if runtime.state.begin_download() {
            publish(ui, &runtime.state);
            true
        } else {
            false
        }
    });
    if !started {
        return;
    }

    let Some(dest) = default_update_dir() else {
        fail_install(ui, "LOCALAPPDATA is not set");
        return;
    };

    let weak = ui.as_weak();
    let spawned = std::thread::Builder::new()
        .name("mixer-update-install".to_string())
        .spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                let mut last_post = Instant::now() - DOWNLOAD_PROGRESS_INTERVAL;
                let mut last_percent: Option<Option<u8>> = None;
                let mut progress = |written: u64, total: Option<u64>| {
                    let percent = total.filter(|total| *total > 0).map(|total| {
                        let ratio = written as f64 / total as f64 * 100.0;
                        ratio.round().clamp(0.0, 100.0) as u8
                    });
                    let now = Instant::now();
                    let due = last_percent.is_none()
                        || percent == Some(100)
                        || now.duration_since(last_post) >= DOWNLOAD_PROGRESS_INTERVAL;
                    if due && (last_percent.is_none() || percent != last_percent.flatten()) {
                        last_post = now;
                        last_percent = Some(percent);
                        post_progress(&weak, percent);
                    }
                };

                match download_and_verify(&info, &dest, UPDATER_PUBKEY_BASE64, &mut progress) {
                    Ok(path) => {
                        post_installing(&weak);
                        match launch_installer(&path) {
                            Ok(()) => {
                                let _ = weak.upgrade_in_event_loop(|_ui| finish_install());
                            }
                            Err(error) => post_error(&weak, error.to_string()),
                        }
                    }
                    Err(error) => post_error(&weak, error.to_string()),
                }
            }));
            if outcome.is_err() {
                post_error(&weak, "installer worker panicked".to_string());
            }
        });
    if let Err(error) = spawned {
        fail_install(
            ui,
            &format!("could not start the installer thread: {error}"),
        );
    }
}

fn post_progress(weak: &slint::Weak<MainWindow>, percent: Option<u8>) {
    let weak = weak.clone();
    let _ = weak.upgrade_in_event_loop(move |ui| {
        UPDATE.with(|slot| {
            let mut runtime = slot.borrow_mut();
            if runtime.state.set_download_progress(percent) {
                publish(&ui, &runtime.state);
            }
        });
    });
}

fn post_installing(weak: &slint::Weak<MainWindow>) {
    let weak = weak.clone();
    let _ = weak.upgrade_in_event_loop(move |ui| {
        UPDATE.with(|slot| {
            let mut runtime = slot.borrow_mut();
            if runtime.state.begin_install() {
                publish(&ui, &runtime.state);
            }
        });
    });
}

fn post_error(weak: &slint::Weak<MainWindow>, message: String) {
    log_error!("update install failed: {message}");
    let weak = weak.clone();
    let _ = weak.upgrade_in_event_loop(move |ui| {
        UPDATE.with(|slot| {
            let mut runtime = slot.borrow_mut();
            if runtime.state.install_failed() {
                publish(&ui, &runtime.state);
            }
        });
    });
}

fn fail_install(ui: &MainWindow, message: &str) {
    log_error!("update install failed: {message}");
    UPDATE.with(|slot| {
        let mut runtime = slot.borrow_mut();
        if runtime.state.install_failed() {
            publish(ui, &runtime.state);
        }
    });
}

/// Clean shutdown path shared with the tray Quit command.
fn finish_install() {
    let app = UPDATE.with(|slot| slot.borrow().app.clone());
    if let Some(app) = app {
        app.stop_engine();
        app.save_now();
    }
    if let Err(error) = slint::quit_event_loop() {
        log_error!("failed to quit after installing: {error}");
    }
}

/// Hides the update bar until the next check.
pub fn later(ui: &MainWindow) {
    UPDATE.with(|slot| {
        let mut runtime = slot.borrow_mut();
        if runtime.state.later() {
            publish(ui, &runtime.state);
        }
    });
}

/// Fills the About section and update bar from a sample state.
pub fn apply_demo(ui: &MainWindow, demo: UpdateDemo) {
    let state = match demo {
        UpdateDemo::Checking => UpdateState::Checking,
        UpdateDemo::UpToDate => UpdateState::UpToDate,
        UpdateDemo::Available => UpdateState::Available {
            version: "0.2.0".to_string(),
            notes: Some("Polish and fixes".to_string()),
        },
        UpdateDemo::Downloading => UpdateState::Downloading { percent: Some(45) },
        UpdateDemo::Error => UpdateState::Error,
    };
    UPDATE.with(|slot| {
        let mut runtime = slot.borrow_mut();
        runtime.state = state;
        runtime.info = None;
        publish(ui, &runtime.state);
    });
}

fn with_app<R>(f: impl FnOnce(&AppState) -> R) -> Option<R> {
    UPDATE.with(|slot| slot.borrow().app.as_ref().map(|app| f(app)))
}

fn spawn_cleanup() {
    let Some(dir) = default_update_dir() else {
        return;
    };
    let spawned = std::thread::Builder::new()
        .name("mixer-update-cleanup".to_string())
        .spawn(move || {
            if catch_unwind(AssertUnwindSafe(|| cleanup_old_downloads(&dir))).is_err() {
                log_error!("update cleanup worker panicked");
            }
        });
    if let Err(error) = spawned {
        log_warn!("failed to start update cleanup: {error}");
    }
}

fn publish(ui: &MainWindow, state: &UpdateState) {
    let view = view(state);
    ui.set_update_status_text(view.status_text.into());
    ui.set_update_button_label(view.button_label.into());
    ui.set_update_button_enabled(view.button_enabled);
    ui.set_update_bar_visible(view.bar_visible);
    ui.set_update_bar_text(view.bar_text.into());
    ui.set_update_install_enabled(view.install_enabled);

    match progress(state) {
        UpdateProgress::Hidden => {
            ui.set_update_progress_visible(false);
            ui.set_update_progress(0.0);
            ui.set_update_progress_indeterminate(false);
        }
        UpdateProgress::Determinate(percent) => {
            ui.set_update_progress_visible(true);
            ui.set_update_progress(f32::from(percent));
            ui.set_update_progress_indeterminate(false);
        }
        UpdateProgress::Indeterminate => {
            ui.set_update_progress_visible(true);
            ui.set_update_progress(0.0);
            ui.set_update_progress_indeterminate(true);
        }
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(version: &str) -> UpdateInfo {
        UpdateInfo {
            version: version.to_string(),
            notes: Some("notes".to_string()),
            pub_date: None,
            url: "https://example.test/app.msi".to_string(),
            signature: "c2ln".to_string(),
            platform: "windows-x86_64-msi".to_string(),
        }
    }

    fn available(version: &str) -> UpdateState {
        UpdateState::Available {
            version: version.to_string(),
            notes: None,
        }
    }

    #[test]
    fn idle_view_shows_only_the_check_button() {
        let view = view(&UpdateState::Idle);
        assert_eq!(view.status_text, "");
        assert_eq!(view.button_label, CHECK_BUTTON_LABEL);
        assert!(view.button_enabled);
        assert!(!view.bar_visible);
        assert!(!view.install_enabled);
    }

    #[test]
    fn checking_disables_the_button_and_texts_are_exact() {
        let view = view(&UpdateState::Checking);
        assert_eq!(view.status_text, "Checking...");
        assert!(!view.button_enabled);
        assert!(!view.bar_visible);
    }

    #[test]
    fn up_to_date_text_and_button_state() {
        let view = view(&UpdateState::UpToDate);
        assert_eq!(view.status_text, "You're up to date");
        assert!(view.button_enabled);
        assert!(!view.bar_visible);
    }

    #[test]
    fn available_shows_the_version_in_the_about_text_and_bar() {
        let state = available("0.2.0");
        let view = view(&state);
        assert_eq!(view.status_text, "Version 0.2.0 is available");
        assert_eq!(view.bar_text, "Version 0.2.0 is available");
        assert!(view.bar_visible);
        assert!(view.install_enabled);
        assert!(view.button_enabled);
    }

    #[test]
    fn downloading_shows_percentage_and_progress() {
        let state = UpdateState::Downloading { percent: Some(45) };
        let view = view(&state);
        assert_eq!(view.status_text, "Downloading 45%");
        assert_eq!(view.bar_text, "Downloading 45%");
        assert!(view.bar_visible);
        assert!(!view.install_enabled);
        assert!(!view.button_enabled);
        assert_eq!(progress(&state), UpdateProgress::Determinate(45));
    }

    #[test]
    fn downloading_without_a_length_is_indeterminate() {
        let state = UpdateState::Downloading { percent: None };
        assert_eq!(view(&state).status_text, "Downloading...");
        assert_eq!(progress(&state), UpdateProgress::Indeterminate);
    }

    #[test]
    fn installing_texts_and_disabled_buttons() {
        let view = view(&UpdateState::Installing);
        assert_eq!(view.status_text, "Installing...");
        assert!(view.bar_visible);
        assert!(!view.install_enabled);
        assert!(!view.button_enabled);
    }

    #[test]
    fn error_is_muted_and_manual_retry_is_enabled() {
        let view = view(&UpdateState::Error);
        assert_eq!(view.status_text, ERROR_STATUS_TEXT);
        assert!(!view.status_text.contains("http"));
        assert!(view.button_enabled);
        assert!(!view.bar_visible);
        assert!(!view.install_enabled);
    }

    #[test]
    fn check_transitions_to_available_and_keeps_notes() {
        let mut state = UpdateState::Idle;
        assert!(state.begin_check());
        assert_eq!(state, UpdateState::Checking);
        assert!(state.checked(Some(info("0.2.0"))));
        assert_eq!(
            state,
            UpdateState::Available {
                version: "0.2.0".to_string(),
                notes: Some("notes".to_string()),
            }
        );
    }

    #[test]
    fn check_without_an_update_is_up_to_date() {
        let mut state = UpdateState::Idle;
        assert!(state.begin_check());
        assert!(state.checked(None));
        assert_eq!(state, UpdateState::UpToDate);
    }

    #[test]
    fn a_failed_check_ends_in_error() {
        let mut state = UpdateState::Idle;
        assert!(state.begin_check());
        assert!(state.check_failed());
        assert_eq!(state, UpdateState::Error);
    }

    #[test]
    fn checking_cannot_start_while_busy() {
        let mut state = UpdateState::Checking;
        assert!(!state.begin_check());
        assert_eq!(state, UpdateState::Checking);

        let mut downloading = UpdateState::Downloading { percent: Some(5) };
        assert!(!downloading.begin_check());
        assert_eq!(downloading, UpdateState::Downloading { percent: Some(5) });
    }

    #[test]
    fn progress_only_arrives_while_downloading() {
        let mut state = available("0.2.0");
        assert!(!state.set_download_progress(Some(10)));
        assert!(state.begin_download());
        assert_eq!(state, UpdateState::Downloading { percent: Some(0) });
        assert!(state.set_download_progress(Some(45)));
        assert_eq!(state, UpdateState::Downloading { percent: Some(45) });
        assert!(state.set_download_progress(Some(140)));
        assert_eq!(state, UpdateState::Downloading { percent: Some(100) });
        assert!(state.set_download_progress(None));
        assert_eq!(state, UpdateState::Downloading { percent: None });
    }

    #[test]
    fn download_must_start_from_available() {
        let mut state = UpdateState::Idle;
        assert!(!state.begin_download());
        assert_eq!(state, UpdateState::Idle);
    }

    #[test]
    fn install_starts_after_downloading() {
        let mut state = UpdateState::Downloading { percent: Some(100) };
        assert!(state.begin_install());
        assert_eq!(state, UpdateState::Installing);
    }

    #[test]
    fn install_failure_covers_download_and_launch_errors() {
        let mut downloading = UpdateState::Downloading { percent: Some(10) };
        assert!(downloading.install_failed());
        assert_eq!(downloading, UpdateState::Error);

        let mut installing = UpdateState::Installing;
        assert!(installing.install_failed());
        assert_eq!(installing, UpdateState::Error);

        let mut idle = UpdateState::Idle;
        assert!(!idle.install_failed());
        assert_eq!(idle, UpdateState::Idle);
    }

    #[test]
    fn later_hides_an_available_update() {
        let mut state = available("0.2.0");
        assert!(state.later());
        assert_eq!(state, UpdateState::Idle);
        let view = view(&state);
        assert!(!view.bar_visible);
    }

    #[test]
    fn later_does_nothing_while_busy_or_idle() {
        let mut checking = UpdateState::Checking;
        assert!(!checking.later());
        assert_eq!(checking, UpdateState::Checking);

        let mut downloading = UpdateState::Downloading { percent: Some(10) };
        assert!(!downloading.later());
        assert_eq!(downloading, UpdateState::Downloading { percent: Some(10) });
    }

    #[test]
    fn install_enabled_only_when_available() {
        let states = [
            UpdateState::Idle,
            UpdateState::Checking,
            UpdateState::UpToDate,
            available("0.2.0"),
            UpdateState::Downloading { percent: Some(10) },
            UpdateState::Installing,
            UpdateState::Error,
        ];
        let enabled: Vec<bool> = states
            .iter()
            .map(|state| view(state).install_enabled)
            .collect();
        assert_eq!(
            enabled,
            vec![false, false, false, true, false, false, false]
        );
    }

    #[test]
    fn demo_states_cover_the_requested_sample_values() {
        assert_eq!(UpdateDemo::parse("checking"), Some(UpdateDemo::Checking));
        assert_eq!(UpdateDemo::parse("uptodate"), Some(UpdateDemo::UpToDate));
        assert_eq!(UpdateDemo::parse("available"), Some(UpdateDemo::Available));
        assert_eq!(
            UpdateDemo::parse("downloading"),
            Some(UpdateDemo::Downloading)
        );
        assert_eq!(UpdateDemo::parse("error"), Some(UpdateDemo::Error));
        assert_eq!(UpdateDemo::parse("other"), None);
        assert_eq!(
            UpdateDemo::Available.screenshot_path(),
            PathBuf::from("target/screenshots/ui-update-available.png")
        );
    }
}
