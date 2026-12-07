#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! The real Soundlane console window.
//!
//! This module loads the configuration, starts the engine, binds the Slint
//! window to real config and snapshot data, and saves every user change. The
//! offscreen `--screenshot` mode renders the same bindings without starting the
//! engine or creating an OS window.

mod appcommand;
mod icons;
mod log;
mod meters;
mod overlay;
mod state;
mod status;
mod tray;
mod updates;
mod viewmodel;

slint::include_modules!();

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fs::File;
use std::io::BufWriter;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mixer_audio::ComGuard;
use mixer_core::config::load_or_default;
use mixer_core::{
    default_config_path, Config, Group as CoreGroup, GroupId, KeyBindings, LoadOutcome, Theme,
};
use mixer_engine::{Engine, EngineOptions, HookState, KeyCombo, SnapshotCause, StateSnapshot};
use mixer_platform::autostart::{
    is_autostart_enabled, migrate_legacy_autostart, remove_autostart, set_autostart,
    LegacyMigration, APP_NAME as AUTOSTART_NAME,
};
use mixer_platform::icons::fallback_letter;
use mixer_platform::single_instance;
use mixer_platform::{
    attach_parent_console, disable_power_throttling, integrity_level, pick_exe_file,
    raise_process_priority, IntegrityLevel,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{
    CloseRequestResponse, Color, LogicalSize, Model, ModelRc, PhysicalSize, Rgb8Pixel,
    SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel,
};

use crate::icons::IconService;
use overlay::OverlayDemo;
use state::{AppState, CaptureTarget};
use viewmodel::{DeviceChoice, GroupRow, KeyBindingSlot, RunningApp};

/// The screenshot mode never asks the winit backend for an OS window. It installs
/// this tiny platform instead and renders into an in-memory RGB buffer.
struct ScreenshotPlatform;

thread_local! {
    static SCREENSHOT_WINDOW: Rc<MinimalSoftwareWindow> =
        MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
}

impl Platform for ScreenshotPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(SCREENSHOT_WINDOW.with(|window| window.clone()))
    }
}

/// Which picker modal the offscreen demo mode should show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerDemo {
    Apps,
    Devices,
}

struct Options {
    config: Option<PathBuf>,
    screenshot_output: Option<PathBuf>,
    demo_picker: Option<PickerDemo>,
    demo_capture: bool,
    demo_update: Option<updates::UpdateDemo>,
    demo_overlay: Option<OverlayDemo>,
    demo_hook_warning: bool,
    demo_hook_warning_low: bool,
    diagnose: bool,
    minimized: bool,
    theme: Option<Theme>,
    width: u32,
    height: u32,
}

fn main() -> Result<(), Box<dyn Error>> {
    // Leave renderer selection to Slint: FemtoVG is the winit default now that
    // it is compiled in. An explicit SLINT_BACKEND still wins, so
    // `SLINT_BACKEND=winit-software` remains a manual escape hatch.
    //
    // Release builds have no console of their own; attach to the launching
    // terminal before any CLI flag prints. Failure (a double-click) is normal.
    attach_parent_console();

    // Opt out of EcoQoS power throttling and raise the process priority before
    // any engine or hook thread starts. A throttled, mostly idle hook thread
    // can be scheduled past the low-level hook timeout, which lets the volume
    // key fall through to the system.
    let power_throttling = disable_power_throttling();
    let process_priority = raise_process_priority();

    let args: Vec<String> = std::env::args().collect();

    if args.iter().any(|arg| arg == "--version") {
        emit_cli(&format!("Soundlane v{}\n", env!("CARGO_PKG_VERSION")));
        return Ok(());
    }
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print_help();
        return Ok(());
    }
    if args.iter().any(|arg| arg == "--log-path") {
        emit_cli(&format!("{}\n", log::path().display()));
        return Ok(());
    }

    log::init();
    log::install_panic_hook();
    log_info!(
        "startup: Soundlane v{} on {} {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let renderer = std::env::var_os("SLINT_BACKEND").map_or_else(
        || "default (femtovg preferred)".to_string(),
        |value| value.to_string_lossy().into_owned(),
    );
    log_info!("renderer: {renderer}");
    log_power_outcome("power throttling disabled", power_throttling);
    log_power_outcome("process priority raised", process_priority);

    let options = parse_options(&args)?;
    if options.diagnose {
        return run_diagnose(&options);
    }
    if let Some(output) = options.screenshot_output.as_ref() {
        return render_screenshot(output, &options);
    }
    if options.demo_picker.is_some()
        || options.demo_update.is_some()
        || options.demo_overlay.is_some()
    {
        return Err(
            "--demo-picker, --demo-update, and --demo-overlay can only be used with --screenshot"
                .into(),
        );
    }

    run_app(options.config.as_deref(), options.minimized)
}

/// Prints the small command-line synopsis used by `--help`.
fn print_help() {
    use std::fmt::Write;
    let mut text = String::new();
    let _ = writeln!(text, "Soundlane v{}", env!("CARGO_PKG_VERSION"));
    text.push('\n');
    text.push_str("Usage: soundlane [OPTIONS]\n");
    text.push('\n');
    text.push_str("Options:\n");
    text.push_str("  --config <path>      Use a specific configuration file\n");
    text.push_str(
        "  --minimized          Start hidden in the tray (only when \"Start in tray\" is on); used by launch on startup\n",
    );
    text.push_str("  --log-path           Print the log file path and exit\n");
    text.push_str("  --version            Print the version and exit\n");
    text.push_str("  --help               Show this help and exit\n");
    text.push_str("  --screenshot <path>  Render an offscreen window screenshot\n");
    text.push_str("  --demo-picker <apps|devices>\n");
    text.push_str("  --demo-update <checking|uptodate|available|downloading|error>\n");
    text.push_str("  --demo-overlay [normal|muted]\n");
    text.push_str("  --demo-capture       Render the key-capture state\n");
    text.push_str("  --demo-hook-warning  Render the dead-hook warning banner\n");
    text.push_str("  --demo-hook-warning-low  Render the low-integrity warning banner\n");
    text.push_str("  --diagnose           Print integrity, paths, and hook state, then exit\n");
    text.push_str("  --theme <dark|light>\n");
    text.push_str("  --size <WxH>\n");
    emit_cli(&text);
}

/// Writes CLI text to stdout, falling back to a log-directory file.
///
/// A GUI-subsystem release build only has stdout when it inherited one. If the
/// inherited handle is unusable, `last-cli-output.txt` next to `app.log` keeps
/// the flags observable.
fn emit_cli(text: &str) {
    use std::io::Write;
    let stdout = std::io::stdout();
    let mut handle = stdout.lock();
    let written = handle
        .write_all(text.as_bytes())
        .and_then(|()| handle.flush())
        .is_ok();
    drop(handle);
    if !written {
        let path = log::path().with_file_name("last-cli-output.txt");
        if let Some(directory) = path.parent() {
            let _ = std::fs::create_dir_all(directory);
        }
        let _ = std::fs::write(path, text);
    }
}

fn parse_options(args: &[String]) -> Result<Options, Box<dyn Error>> {
    let mut config = None;
    let mut screenshot_output = None;
    let mut demo_picker = None;
    let mut demo_capture = false;
    let mut demo_update = None;
    let mut demo_overlay = None;
    let mut demo_hook_warning = false;
    let mut demo_hook_warning_low = false;
    let mut diagnose = false;
    let mut minimized = false;
    let mut theme = None;
    let mut width = 1040;
    let mut height = 880;

    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--config" => {
                let value = args.get(index + 1).ok_or("--config needs a path")?;
                config = Some(PathBuf::from(value));
                index += 2;
            }
            "--screenshot" => {
                let value = args
                    .get(index + 1)
                    .ok_or("--screenshot needs an output path")?;
                screenshot_output = Some(PathBuf::from(value));
                index += 2;
            }
            "--demo-picker" => {
                let value = args
                    .get(index + 1)
                    .ok_or("--demo-picker needs apps or devices")?;
                demo_picker = Some(match value.as_str() {
                    "apps" => PickerDemo::Apps,
                    "devices" => PickerDemo::Devices,
                    other => return Err(format!("unknown picker demo: {other}").into()),
                });
                index += 2;
            }
            "--demo-capture" => {
                demo_capture = true;
                index += 1;
            }
            "--demo-hook-warning" => {
                demo_hook_warning = true;
                index += 1;
            }
            "--demo-hook-warning-low" => {
                demo_hook_warning_low = true;
                index += 1;
            }
            "--diagnose" => {
                diagnose = true;
                index += 1;
            }
            "--demo-overlay" => {
                // The variant is optional, so only consume the next argument
                // when it is one of the known values.
                let value = args.get(index + 1).map(String::as_str);
                match value {
                    Some("muted") | Some("normal") => {
                        demo_overlay = OverlayDemo::parse(value);
                        index += 2;
                    }
                    Some(other) if !other.starts_with('-') => {
                        return Err(format!("unknown overlay demo: {other}; expected muted").into());
                    }
                    _ => {
                        demo_overlay = Some(OverlayDemo::Normal);
                        index += 1;
                    }
                }
            }
            "--demo-update" => {
                let value = args.get(index + 1).ok_or(
                    "--demo-update needs checking, uptodate, available, downloading, or error",
                )?;
                demo_update = Some(updates::UpdateDemo::parse(value).ok_or_else(|| {
                    format!(
                        "unknown update demo: {value}; expected checking, uptodate, available, downloading, or error"
                    )
                })?);
                index += 2;
            }
            "--minimized" => {
                minimized = true;
                index += 1;
            }
            "--theme" => {
                let value = args.get(index + 1).ok_or("--theme needs dark or light")?;
                theme = Some(match value.as_str() {
                    "dark" => Theme::Dark,
                    "light" => Theme::Light,
                    other => return Err(format!("unknown theme: {other}").into()),
                });
                index += 2;
            }
            "--size" => {
                let value = args.get(index + 1).ok_or("--size needs WxH")?;
                let (w, h) = value
                    .split_once('x')
                    .ok_or_else(|| format!("invalid size: {value}"))?;
                width = w.parse().map_err(|_| format!("invalid width: {w}"))?;
                height = h.parse().map_err(|_| format!("invalid height: {h}"))?;
                if width == 0 || height == 0 {
                    return Err("screenshot size must be at least 1x1".into());
                }
                index += 2;
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }

    // The capture demo is offscreen by default and always writes the same file.
    if demo_capture && screenshot_output.is_none() {
        screenshot_output = Some(PathBuf::from("target/screenshots/ui-capture.png"));
    }
    // Update demos default to their own screenshot. The default 1040x880
    // window leaves room for the About section and the bottom bar.
    if let Some(demo) = demo_update {
        if screenshot_output.is_none() {
            screenshot_output = Some(demo.screenshot_path());
        }
    }
    // Both hook-warning demos render the same review image (dark theme).
    if (demo_hook_warning || demo_hook_warning_low) && screenshot_output.is_none() {
        screenshot_output = Some(PathBuf::from("target/screenshots/ui-hook-warning.png"));
    }
    // Overlay demos render their own fixed-size canvas.
    if let Some(demo) = demo_overlay {
        if screenshot_output.is_none() {
            screenshot_output = Some(
                if demo == OverlayDemo::Normal && theme == Some(Theme::Light) {
                    PathBuf::from("target/screenshots/ui-overlay-light.png")
                } else {
                    demo.screenshot_path()
                },
            );
        }
    }

    Ok(Options {
        config,
        screenshot_output,
        demo_picker,
        demo_capture,
        demo_update,
        demo_overlay,
        demo_hook_warning,
        demo_hook_warning_low,
        diagnose,
        minimized,
        theme,
        width,
        height,
    })
}

/// Whether this launch should stay in the tray instead of showing the window.
///
/// Only the autostart entry passes `--minimized`; a manual launch (double-click,
/// Start Menu, or command line without the flag) always shows the window. Even
/// a startup launch is shown when the user turned off "Start in tray" or when
/// the tray could not be created.
fn should_start_hidden(
    minimized_flag: bool,
    start_in_tray_setting: bool,
    tray_installed: bool,
) -> bool {
    minimized_flag && start_in_tray_setting && tray_installed
}

/// Implements `--diagnose`: prints the facts that explain a dead keyboard hook
/// and exits without creating a window.
///
/// The engine is started only long enough for the first health probe to
/// resolve, which takes about one second.
fn run_diagnose(options: &Options) -> Result<(), Box<dyn Error>> {
    let integrity = integrity_level();
    let exe = std::env::current_exe()?;
    let config_path = options.config.clone().or_else(default_config_path);

    println!("integrity level: {}", integrity.label());
    println!("exe path: {}", exe.display());
    match config_path.as_deref() {
        Some(path) => println!("config path: {}", path.display()),
        None => println!("config path: <unavailable>"),
    }

    let config = match config_path.as_deref() {
        Some(path) => match load_config_for_diagnose(path) {
            Ok(config) => config,
            Err(error) => {
                println!("config error: {error}");
                Config::default()
            }
        },
        None => Config::default(),
    };

    let mut hook_state = HookState::Unknown;
    match Engine::start_with(config, EngineOptions::default()) {
        Ok(mut engine) => {
            if let Some(receiver) = engine.take_snapshot_receiver() {
                let deadline = Instant::now() + Duration::from_secs(2);
                loop {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    match receiver.recv_timeout(remaining) {
                        Ok(snapshot) => {
                            hook_state = snapshot.hook_state;
                            if matches!(
                                hook_state,
                                HookState::Active
                                    | HookState::NotReceiving
                                    | HookState::InstallFailed
                            ) {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
            let _ = engine.stop();
        }
        Err(error) => {
            println!("engine error: {error}");
        }
    }

    println!("hook state: {}", hook_state.label());
    println!("hook max lag: {} ms", mixer_engine::max_lag_ms());
    Ok(())
}

/// Logs the result of one best-effort startup tweak with its Win32 error code.
fn log_power_outcome(what: &str, result: mixer_platform::PowerResult) {
    match result {
        Ok(()) => log_info!("{what}: ok"),
        Err(code) => log_info!("{what}: failed (code {code})"),
    }
}

/// Loads the configured file for `--diagnose`, without creating a new one.
fn load_config_for_diagnose(path: &Path) -> Result<Config, Box<dyn Error>> {
    match std::fs::read_to_string(path) {
        Ok(contents) => Ok(Config::from_toml(&contents)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(error) => Err(error.into()),
    }
}

fn run_app(config_argument: Option<&Path>, minimized: bool) -> Result<(), Box<dyn Error>> {
    let integrity = integrity_level();
    log_info!("startup: process integrity level: {}", integrity.label());

    let config_path = match config_argument {
        Some(path) => path.to_path_buf(),
        None => default_config_path()
            .ok_or("cannot determine the default config path (APPDATA is not set)")?,
    };

    // One-time migration from the pre-rename settings folder. The old folder is
    // left untouched so the user can roll back to an older build.
    if config_argument.is_none() {
        match mixer_core::config::migrate_legacy_config() {
            Ok(true) => log_info!("migrated settings from the old RustSoundMixer folder"),
            Ok(false) => {}
            Err(error) => {
                log_warn!("could not migrate settings from the old RustSoundMixer folder: {error}")
            }
        }
    }

    log_info!("startup: config path {}", config_path.display());
    let (config, recovered_status) = match load_or_default(&config_path) {
        LoadOutcome::Loaded(config) => {
            log_info!("config loaded from {}", config_path.display());
            (config, None)
        }
        LoadOutcome::CreatedDefault(config) => {
            log_info!(
                "config file missing; created defaults at {}",
                config_path.display()
            );
            (config, None)
        }
        LoadOutcome::RecoveredFromCorrupt { config, backup } => {
            log_warn!(
                "config was unreadable; moved it to {} and using defaults",
                backup.display()
            );
            let name = backup
                .file_name()
                .and_then(|name| name.to_str())
                .map_or_else(|| backup.display().to_string(), str::to_owned);
            let status = format!("Your settings file was damaged. A backup was saved as {name}.");
            (config, Some(status))
        }
    };

    // The first instance owns the show-window event. A second launch signals it
    // and exits without starting another engine.
    let _instance_guard = match single_instance::acquire("Soundlane") {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            if !single_instance::signal_existing_instance("Soundlane") {
                log_warn!("the running instance did not accept the show signal");
            }
            println!("Soundlane is already running.");
            return Ok(());
        }
        Err(error) => {
            log_error!("failed to acquire the single-instance guard: {error}");
            return Ok(());
        }
    };
    let show_listener = match single_instance::ShowListener::create("Soundlane") {
        Ok(listener) => Some(listener),
        Err(error) => {
            log_error!("failed to create the show-window listener: {error}");
            None
        }
    };

    let (mut engine, engine_error) = match Engine::start(config.clone()) {
        Ok(engine) => {
            log_info!("engine started");
            (Some(engine), None)
        }
        Err(error) => {
            log_error!("engine failed to start: {error}");
            (None, Some(format!("Engine failed to start: {error}")))
        }
    };
    let snapshot_receiver = engine.as_mut().and_then(Engine::take_snapshot_receiver);
    let engine_event_log = engine.as_mut().and_then(Engine::take_event_log_receiver);
    let engine_handle = engine.as_ref().map(Engine::handle);

    // Slint's winit backend already probes OpenGL before creating a window and
    // falls back to the compiled-in software renderer when FemtoVG cannot
    // initialize (for example without OpenGL 2.0 in a VM or remote session), so
    // no retry is needed here. An explicit SLINT_BACKEND still overrides it.
    let ui = MainWindow::new()?;
    ui.window().set_size(LogicalSize::new(1040.0, 880.0));

    let system_light = mixer_platform::system_uses_light_theme();
    let icons = Rc::new(IconService::new());
    let state = AppState::new(config.clone(), config_path, engine);
    let appcommand_dedupe = Arc::new(Mutex::new(appcommand::DedupeGuard::default()));
    appcommand::set_handler(appcommand::make_handler(
        state.config_handle(),
        engine_handle,
        appcommand_dedupe.clone(),
    ));
    let dark = viewmodel::effective_dark(config.ui.theme, system_light);
    if let Err(error) = overlay::install(dark) {
        log_error!("volume overlay unavailable: {error}");
        ui.set_status_text(format!("Volume overlay unavailable: {error}").into());
    }
    ui.set_app_version(env!("CARGO_PKG_VERSION").into());
    apply_config(&ui, &config, None, system_light, &icons);
    updates::init(&ui, state.clone());

    // Move the old registry Run value to the new product name. This runs before
    // the switch state is read, so the UI reflects the migrated registration.
    match std::env::current_exe()
        .map_err(|error| error.to_string())
        .and_then(|exe| {
            migrate_legacy_autostart(&exe, "--minimized").map_err(|error| error.to_string())
        }) {
        Ok(LegacyMigration::None) => {}
        Ok(LegacyMigration::Move) => {
            log_info!("migrated the autostart entry from RustSoundMixer to Soundlane")
        }
        Ok(LegacyMigration::DropLegacy) => {
            log_info!("removed the redundant old RustSoundMixer autostart entry")
        }
        Err(error) => log_warn!("could not migrate the old autostart entry: {error}"),
    }

    // The registry is the source of truth for the startup switch.
    let autostart = is_autostart_enabled(AUTOSTART_NAME).unwrap_or(config.ui.launch_on_startup);
    ui.set_launch_on_startup(autostart);
    if autostart != config.ui.launch_on_startup {
        state.with_config(|config| config.ui.launch_on_startup = autostart);
        state.config_changed();
    }

    if let Some(message) = engine_error {
        ui.set_status_text(message.into());
        ui.set_capture_state_text("Key capture: not working".into());
        ui.set_capture_state_ok(false);
    }
    if let Some(message) = recovered_status {
        status::push(message);
    }

    request_config_icons(&state.config(), &icons);

    let runtime = SharedRuntime {
        picker: Rc::new(RefCell::new(PickerRuntime::default())),
        paths: Rc::new(RefCell::new(PathResolutionRuntime::default())),
        background: Arc::new(Mutex::new(Vec::new())),
    };
    let hook_warning = Arc::new(Mutex::new(viewmodel::HookWarningState::default()));
    install_callbacks(
        &ui,
        state.clone(),
        system_light,
        icons.clone(),
        runtime.clone(),
        hook_warning.clone(),
    );
    spawn_event_pump(
        ui.as_weak(),
        state.clone(),
        icons.clone(),
        runtime.clone(),
        system_light,
    );
    spawn_path_resolution(&state, &runtime.background, &runtime.paths);
    updates::schedule_startup_check(ui.as_weak());

    if let Some(receiver) = snapshot_receiver {
        spawn_snapshot_forwarder(
            ui.as_weak(),
            state.config_handle(),
            state.snapshot_handle(),
            state.recent_local_handle(),
            state.config_path().to_path_buf(),
            receiver,
            hook_warning,
            integrity,
        );
    }
    if let Some(receiver) = engine_event_log {
        spawn_engine_log_forwarder(receiver, appcommand_dedupe);
    }

    // task 073: live level meters for the group cards and the app rows.
    meters::install(&ui, state.clone());

    // The tray must be created on the UI thread before the event loop starts.
    if let Err(error) = tray::install(state.clone()) {
        log_error!("system tray unavailable: {error}");
        ui.set_status_text(format!("System tray unavailable: {error}").into());
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.window().on_close_requested(move || {
            let Some(ui) = weak.upgrade() else {
                return CloseRequestResponse::HideWindow;
            };
            let close_to_tray = state.with_config(|config| config.ui.close_to_tray);
            if close_to_tray && tray::is_active() {
                if let Err(error) = ui.hide() {
                    log_error!("failed to hide the window: {error}");
                }
                crate::meters::stop();
                CloseRequestResponse::KeepWindowShown
            } else {
                state.stop_engine();
                state.save_now();
                if let Err(error) = slint::quit_event_loop() {
                    log_error!("failed to quit the event loop: {error}");
                }
                CloseRequestResponse::HideWindow
            }
        });
    }

    if tray::is_active() {
        tray::start_timer(ui.as_weak());
    }
    if let Some(listener) = show_listener {
        spawn_show_listener(listener, ui.as_weak());
    }

    let tray_installed = tray::is_active();
    let start_hidden = should_start_hidden(minimized, config.ui.start_in_tray, tray_installed);
    if start_hidden {
        println!("Soundlane started in the tray.");
    } else {
        ui.show()?;
        ensure_main_window_ready(&ui);
        meters::start();
        tray::refresh_environment();
    }

    let event_loop = slint::run_event_loop_until_quit();

    meters::stop();
    overlay::shutdown();
    tray::shutdown();
    state.stop_engine();
    state.save_now();
    event_loop?;
    Ok(())
}

/// How often the main-window interceptor install is retried while the native
/// handle is not available yet.
const INSTALL_RETRY_INTERVAL: Duration = Duration::from_millis(250);

/// Retry bookkeeping for the main-window interceptor install.
struct InstallRetry {
    attempts: u32,
}

/// Maximum number of raw-input removal results logged per run.
const RAW_INPUT_LOG_LIMIT: usize = 5;
/// Delay before the second raw-input removal pass.
const RAW_INPUT_SECOND_PASS_DELAY: Duration = Duration::from_secs(2);

thread_local! {
    static INSTALL_RETRY_TIMER: Timer = Timer::default();
    static INSTALL_RETRY: RefCell<Option<InstallRetry>> = const { RefCell::new(None) };
    static RAW_INPUT_FIRST_TIMER: Timer = Timer::default();
    static RAW_INPUT_SECOND_TIMER: Timer = Timer::default();
    static RAW_INPUT_FIRST_SCHEDULED: Cell<bool> = const { Cell::new(false) };
    static RAW_INPUT_LOG_LINES: Cell<usize> = const { Cell::new(0) };
}

fn stop_install_retry() {
    INSTALL_RETRY_TIMER.with(Timer::stop);
    INSTALL_RETRY.with(|slot| *slot.borrow_mut() = None);
}

/// Makes sure the interceptor and icon reach the main window once it exists.
///
/// Winit may not expose the native handle immediately after `show`, so retry
/// every 250 ms until it does. The timer stops on the first successful install
/// or after [`appcommand::INSTALL_ATTEMPTS`] tries.
pub(crate) fn ensure_main_window_ready(ui: &MainWindow) {
    schedule_startup_raw_input_removal();
    if apply_window_icon(ui) {
        stop_install_retry();
        return;
    }
    if INSTALL_RETRY.with(|slot| slot.borrow().is_some()) {
        return;
    }

    let weak = ui.as_weak();
    INSTALL_RETRY.with(|slot| {
        *slot.borrow_mut() = Some(InstallRetry { attempts: 0 });
    });
    INSTALL_RETRY_TIMER.with(|timer| {
        timer.start(TimerMode::Repeated, INSTALL_RETRY_INTERVAL, move || {
            let Some(ui) = weak.upgrade() else {
                stop_install_retry();
                return;
            };
            let attempts = INSTALL_RETRY.with(|slot| {
                slot.borrow_mut().as_mut().map(|retry| {
                    retry.attempts += 1;
                    retry.attempts
                })
            });
            let Some(attempts) = attempts else {
                INSTALL_RETRY_TIMER.with(Timer::stop);
                return;
            };

            let installed = apply_window_icon(&ui);
            match appcommand::next_install_step(attempts, installed) {
                appcommand::InstallStep::Continue => {}
                appcommand::InstallStep::Stop => stop_install_retry(),
                appcommand::InstallStep::GiveUp => {
                    stop_install_retry();
                    log_warn!(
                        "appcommand: interceptor could not be installed on main window \
                         after {attempts} attempts"
                    );
                }
            }
        });
    });
}

/// Schedules the startup raw-input removal for the first UI timer tick after
/// the window exists, then one more pass two seconds later.
///
/// The window backend creates its event loop and registers raw input while the
/// window is being shown, so the first pass must not run synchronously here.
fn schedule_startup_raw_input_removal() {
    let already_scheduled = RAW_INPUT_FIRST_SCHEDULED.with(|scheduled| scheduled.replace(true));
    if already_scheduled {
        return;
    }
    RAW_INPUT_FIRST_TIMER.with(|timer| {
        timer.start(TimerMode::SingleShot, INSTALL_RETRY_INTERVAL, || {
            remove_raw_input_registrations();
            RAW_INPUT_SECOND_TIMER.with(|timer| {
                timer.start(
                    TimerMode::SingleShot,
                    RAW_INPUT_SECOND_PASS_DELAY,
                    remove_raw_input_registrations,
                );
            });
        });
    });
}

/// Removes the window backend's raw-input registrations and logs the outcome.
///
/// Logging is capped at [`RAW_INPUT_LOG_LIMIT`] lines per run; the removal
/// itself still runs on every call.
pub(crate) fn remove_raw_input_registrations() {
    let removal = mixer_platform::remove_raw_input_registrations();
    let should_log = RAW_INPUT_LOG_LINES.with(|lines| {
        let used = lines.get();
        if used >= RAW_INPUT_LOG_LIMIT {
            false
        } else {
            lines.set(used + 1);
            true
        }
    });
    if !should_log {
        return;
    }
    if removal.ok && removal.after == 0 {
        log_info!(
            "raw input registrations removed: {} -> {}",
            removal.before,
            removal.after
        );
    } else {
        log_warn!(
            "raw input registrations removed: {} -> {}",
            removal.before,
            removal.after
        );
    }
}

/// Assigns the embedded exe icon to the native window when the backend exposes
/// a Win32 handle. The Slint `icon` property is the primary path; this is the
/// fallback for winit/software-renderer setups that ignore it.
///
/// Returns whether the app-command interceptor is installed on the main window.
pub(crate) fn apply_window_icon(ui: &MainWindow) -> bool {
    let handle = ui.window().window_handle();
    let Ok(handle) = handle.window_handle() else {
        return false;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return false;
    };
    let hwnd = win32.hwnd.get();
    // Installed here because this is where the app first knows the native
    // window handle exists.
    let installed = appcommand::install_on(hwnd, appcommand::AppCommandWindow::Main);
    match mixer_platform::set_window_icon(hwnd) {
        Ok(true) => {}
        Ok(false) => log_info!(
            "native window icon resource 1 is unavailable; keeping the window's default icon"
        ),
        Err(error) => log_info!("native window icon could not be set: {error}"),
    }
    installed
}

/// Waits for a second launch to signal this instance, then shows the window.
fn spawn_show_listener(listener: single_instance::ShowListener, ui: slint::Weak<MainWindow>) {
    let spawned = std::thread::Builder::new()
        .name("mixer-show-listener".to_string())
        .spawn(move || loop {
            if !listener.wait(500) {
                continue;
            }
            let step = catch_unwind(AssertUnwindSafe(|| {
                let weak = ui.clone();
                let invoked = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        tray::show_window_and_refresh(&ui);
                    }
                });
                invoked.is_err()
            }));
            match step {
                Ok(true) => break,
                Ok(false) => {}
                Err(_) => log_error!("show-window listener caught a panic; continuing"),
            }
        });
    if let Err(error) = spawned {
        log_error!("failed to start the show-window listener: {error}");
    }
}

/// Forwards engine diagnostics (panics, invalid bindings, capture state) into
/// the application log so support can see why the worker misbehaved.
///
/// Hook-sourced actions are also recorded in the dedupe guard, so a rare
/// simultaneous `WM_APPCOMMAND` cannot step the volume twice.
fn spawn_engine_log_forwarder(
    receiver: Receiver<String>,
    appcommand_dedupe: Arc<Mutex<appcommand::DedupeGuard>>,
) {
    let spawned = std::thread::Builder::new()
        .name("mixer-engine-log".to_string())
        .spawn(move || {
            while let Ok(line) = receiver.recv() {
                if let Some(action) = appcommand::hook_action_from_log_line(&line) {
                    appcommand_dedupe
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .note_hook_action(action, Instant::now());
                }
                let lowered = line.to_ascii_lowercase();
                if lowered.contains("panic")
                    || lowered.contains("failed")
                    || lowered.contains("invalid")
                {
                    log_warn!("engine: {line}");
                } else {
                    log_info!("engine: {line}");
                }
            }
        });
    if let Err(error) = spawned {
        log_error!("failed to start the engine log forwarder: {error}");
    }
}

fn render_screenshot(output: &Path, options: &Options) -> Result<(), Box<dyn Error>> {
    slint::platform::set_platform(Box::new(ScreenshotPlatform))?;

    if let Some(demo) = options.demo_overlay {
        return render_overlay_screenshot(output, options, demo);
    }

    let theme = options.theme.unwrap_or(Theme::Dark);
    let config = load_config_for_screenshot(options.config.as_deref())?;
    let ui = MainWindow::new()?;
    let window = SCREENSHOT_WINDOW.with(|window| window.clone());
    window.set_size(PhysicalSize::new(options.width, options.height));

    let system_light = mixer_platform::system_uses_light_theme();
    // Screenshot mode is the one place icons are extracted synchronously, so
    // the very first drawn frame already contains the real images.
    let icons = Rc::new(IconService::new());
    preload_config_icons(&config, &icons);
    ui.set_app_version(env!("CARGO_PKG_VERSION").into());
    apply_config(&ui, &config, None, system_light, &icons);
    ui.set_theme_mode(viewmodel::theme_mode(theme));
    ui.set_dark_theme(viewmodel::effective_dark(theme, system_light));
    ui.set_selected_index(0);
    if let Some(demo) = options.demo_picker {
        apply_picker_demo(&ui, &icons, demo);
    }
    if options.demo_capture {
        // Show the Raise chip in its waiting state, including the accent
        // outline, exactly as it looks while a real capture is pending.
        ui.set_capture_target(CaptureTarget::Raise.ui_index());
    }
    if let Some(demo) = options.demo_update {
        updates::apply_demo(&ui, demo);
    }
    if options.demo_hook_warning || options.demo_hook_warning_low {
        let integrity = if options.demo_hook_warning_low {
            IntegrityLevel::Low
        } else {
            IntegrityLevel::Medium
        };
        let state = HookState::NotReceiving;
        ui.set_warning_text(
            viewmodel::hook_warning_text(state, integrity)
                .unwrap_or_default()
                .into(),
        );
        ui.set_capture_state_text(viewmodel::hook_capture_label(state).into());
        ui.set_capture_state_ok(false);
    }
    ui.show()?;

    let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(options.width, options.height);
    window.request_redraw();
    let mut rendered = false;
    window.draw_if_needed(|renderer| {
        renderer.render(buffer.make_mut_slice(), options.width as usize);
        rendered = true;
    });
    if !rendered {
        return Err("the software renderer did not draw the window".into());
    }

    write_png(output, &buffer)?;
    println!(
        "wrote {} ({}x{}, {} theme)",
        output.display(),
        options.width,
        options.height,
        if viewmodel::effective_dark(theme, system_light) {
            "dark"
        } else {
            "light"
        }
    );
    Ok(())
}

/// Renders the overlay window alone with per-pixel alpha and composites it over
/// a wallpaper-like strip, so the pill's transparency and position can be
/// judged in the PNG.
fn render_overlay_screenshot(
    output: &Path,
    options: &Options,
    demo: OverlayDemo,
) -> Result<(), Box<dyn Error>> {
    let theme = options.theme.unwrap_or(Theme::Dark);
    let dark = viewmodel::effective_dark(theme, mixer_platform::system_uses_light_theme());
    let overlay_width = overlay::OVERLAY_WIDTH;
    let overlay_height = overlay::OVERLAY_HEIGHT;

    let window = SCREENSHOT_WINDOW.with(|window| window.clone());
    window.set_size(PhysicalSize::new(overlay_width, overlay_height));

    let overlay = OverlayWindow::new()?;
    overlay::apply_demo(&overlay, demo, dark);
    overlay.show()?;

    let mut pixels =
        vec![PremultipliedRgbaColor::default(); (overlay_width * overlay_height) as usize];
    window.request_redraw();
    let mut rendered = false;
    window.draw_if_needed(|renderer| {
        renderer.render(pixels.as_mut_slice(), overlay_width as usize);
        rendered = true;
    });
    if !rendered {
        return Err("the software renderer did not draw the overlay window".into());
    }

    // A neutral, wallpaper-like canvas with soft glows and a gradient. It is
    // deliberately not flat so any incorrect transparency would be obvious.
    let canvas_width = 720u32;
    let canvas_height = 220u32;
    let mut canvas = wallpaper_strip(canvas_width, canvas_height, dark);
    let (x, y) = overlay::position_for_work_area(
        (0, 0, canvas_width as i32, canvas_height as i32),
        (overlay_width, overlay_height),
        overlay::BOTTOM_OFFSET,
    );
    composite_overlay(&mut canvas, &pixels, overlay_width, overlay_height, x, y);
    write_png(output, &canvas)?;
    println!(
        "wrote {} ({}x{}, {} overlay demo: {:?})",
        output.display(),
        canvas_width,
        canvas_height,
        if dark { "dark" } else { "light" },
        demo
    );
    Ok(())
}

/// Builds a neutral wallpaper-like background with soft colour glows.
fn wallpaper_strip(width: u32, height: u32, dark: bool) -> SharedPixelBuffer<Rgb8Pixel> {
    let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(width, height);
    let pixels = buffer.make_mut_slice();
    let w = width.max(1) as f32;
    let h = height.max(1) as f32;
    for y in 0..height {
        let v = y as f32 / h;
        for x in 0..width {
            let u = x as f32 / w;
            let glow_a = soft_disc(u, v, 0.16, 0.38, 0.50);
            let glow_b = soft_disc(u, v, 0.84, 0.70, 0.62);
            let band = ((u * 9.0 + v * 4.0).sin() * 0.5 + 0.5) * 3.0;
            let (r, g, b) = if dark {
                (
                    13.0 + 24.0 * v + glow_a * 26.0 + band,
                    19.0 + 30.0 * v + glow_a * 42.0 + glow_b * 22.0 + band,
                    34.0 + 42.0 * v + glow_a * 78.0 + glow_b * 48.0 + band,
                )
            } else {
                (
                    214.0 - 22.0 * v + glow_a * 24.0 + glow_b * 12.0 + band,
                    226.0 - 18.0 * v + glow_a * 16.0 + glow_b * 10.0 + band,
                    242.0 - 20.0 * v + glow_a * 8.0 + glow_b * 4.0 + band,
                )
            };
            pixels[(y * width + x) as usize] = Rgb8Pixel {
                r: to_byte(r),
                g: to_byte(g),
                b: to_byte(b),
            };
        }
    }
    buffer
}

/// Soft circular falloff in `0.0..=1.0`, used by the demo wallpaper.
fn soft_disc(u: f32, v: f32, cx: f32, cy: f32, radius: f32) -> f32 {
    let dx = u - cx;
    let dy = v - cy;
    let distance = (dx * dx + dy * dy).sqrt();
    (1.0 - distance / radius).clamp(0.0, 1.0).powi(2)
}

fn to_byte(value: f32) -> u8 {
    value.round().clamp(0.0, 255.0) as u8
}

/// Alpha-composites a premultiplied RGBA overlay onto an RGB canvas.
fn composite_overlay(
    canvas: &mut SharedPixelBuffer<Rgb8Pixel>,
    overlay: &[PremultipliedRgbaColor],
    overlay_width: u32,
    overlay_height: u32,
    x: i32,
    y: i32,
) {
    let canvas_width = canvas.width() as i32;
    let canvas_height = canvas.height() as i32;
    let pixels = canvas.make_mut_slice();
    for row in 0..overlay_height {
        let target_y = y + row as i32;
        if target_y < 0 || target_y >= canvas_height {
            continue;
        }
        for column in 0..overlay_width {
            let target_x = x + column as i32;
            if target_x < 0 || target_x >= canvas_width {
                continue;
            }
            let source = overlay[(row * overlay_width + column) as usize];
            if source.alpha == 0 {
                continue;
            }
            let target = &mut pixels[(target_y * canvas_width + target_x) as usize];
            let inverse = 255 - source.alpha as u32;
            target.r = (source.red as u32 + target.r as u32 * inverse / 255) as u8;
            target.g = (source.green as u32 + target.g as u32 * inverse / 255) as u8;
            target.b = (source.blue as u32 + target.b as u32 * inverse / 255) as u8;
        }
    }
}

fn load_config_for_screenshot(path: Option<&Path>) -> Result<Config, Box<dyn Error>> {
    let Some(path) = path else {
        return Ok(Config::default());
    };
    let contents = std::fs::read_to_string(path)?;
    Ok(Config::from_toml(&contents)?)
}

fn write_png(path: &Path, buffer: &SharedPixelBuffer<Rgb8Pixel>) -> Result<(), Box<dyn Error>> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let file = BufWriter::new(File::create(path)?);
    let mut encoder = png::Encoder::new(file, buffer.width(), buffer.height());
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(buffer.as_bytes())?;
    Ok(())
}

/// Picker data gathered on background threads and delivered to the UI pump.
enum BgMessage {
    PickerApps {
        generation: u64,
        apps: Vec<RunningApp>,
    },
    PickerDevices {
        generation: u64,
        devices: Vec<DeviceChoice>,
    },
    BrowseResult {
        generation: u64,
        path: Option<PathBuf>,
    },
    /// Paths found for processes that were missing one, plus the names that
    /// could not be resolved during this attempt.
    PathResolution {
        found: Vec<(String, String)>,
        unresolved: Vec<String>,
    },
    /// One finished key capture, delivered back to the UI thread.
    KeyCaptured {
        generation: u64,
        target: CaptureTarget,
        combo: Option<KeyCombo>,
    },
}

type BackgroundQueue = Arc<Mutex<Vec<BgMessage>>>;

/// UI-thread state of the picker modal.
#[derive(Default)]
struct PickerRuntime {
    mode: i32,
    generation: u64,
    target_group: Option<GroupId>,
    apps: Vec<RunningApp>,
    devices: Vec<DeviceChoice>,
}

/// Session state of the background executable-path resolver.
#[derive(Default)]
struct PathResolutionRuntime {
    /// Names already searched without success; never searched again this run.
    negative: HashSet<String>,
    /// Names currently owned by a resolver thread.
    in_flight: HashSet<String>,
}

/// UI-thread state shared by the callbacks and the event pump.
#[derive(Clone)]
struct SharedRuntime {
    picker: Rc<RefCell<PickerRuntime>>,
    paths: Rc<RefCell<PathResolutionRuntime>>,
    background: BackgroundQueue,
}

thread_local! {
    static EVENT_PUMP_TIMER: Timer = Timer::default();
}

/// Lists apps that currently own an audio session, on a background thread.
fn list_running_audio_apps() -> Vec<RunningApp> {
    let Ok(_com) = ComGuard::new() else {
        return Vec::new();
    };
    match mixer_audio::list_sessions() {
        Ok(sessions) => viewmodel::running_audio_apps(&sessions),
        Err(error) => {
            log_warn!("failed to list audio sessions: {error}");
            Vec::new()
        }
    }
}

/// Lists active output devices, on a background thread.
fn list_output_devices() -> Vec<DeviceChoice> {
    let Ok(_com) = ComGuard::new() else {
        return Vec::new();
    };
    match mixer_audio::list_devices() {
        Ok(devices) => viewmodel::device_choices(&devices),
        Err(error) => {
            log_warn!("failed to list output devices: {error}");
            Vec::new()
        }
    }
}

/// Queues icon requests for every process that already has a stored path.
fn request_config_icons(config: &Config, icons: &IconService) {
    for group in &config.groups {
        for process in &group.processes {
            if let Some(path) = group.process_path(process) {
                icons.request(process, path);
            }
        }
    }
}

/// Extracts icons synchronously. Only used by the offscreen screenshot mode.
fn preload_config_icons(config: &Config, icons: &IconService) {
    for group in &config.groups {
        for process in &group.processes {
            if let Some(path) = group.process_path(process) {
                icons.preload_blocking(process, path);
            }
        }
    }
}

/// Sample applications for the offscreen picker demo (no COM, no scanning).
fn demo_running_apps() -> Vec<RunningApp> {
    [
        ("notepad.exe", r"C:\Windows\System32\notepad.exe"),
        ("charmap.exe", r"C:\Windows\System32\charmap.exe"),
        ("calc.exe", r"C:\Windows\System32\calc.exe"),
        ("missing-sample.exe", ""),
    ]
    .into_iter()
    .map(|(exe_name, exe_path)| RunningApp {
        exe_name: exe_name.to_string(),
        exe_path: exe_path.to_string(),
    })
    .collect()
}

/// Sample output devices for the offscreen picker demo.
fn demo_devices() -> Vec<DeviceChoice> {
    vec![
        DeviceChoice {
            id: "demo-speakers".to_string(),
            name: "Speakers (Realtek High Definition Audio)".to_string(),
            is_default: true,
        },
        DeviceChoice {
            id: "demo-headphones".to_string(),
            name: "Headphones (USB Audio)".to_string(),
            is_default: false,
        },
        DeviceChoice {
            id: "demo-hdmi".to_string(),
            name: "LG Ultra HD (NVIDIA High Definition Audio)".to_string(),
            is_default: false,
        },
    ]
}

/// Fills the picker UI with sample data for `--screenshot --demo-picker`.
fn apply_picker_demo(ui: &MainWindow, icons: &IconService, demo: PickerDemo) {
    ui.set_picker_loading(false);
    ui.set_picker_exe_input("".into());
    match demo {
        PickerDemo::Apps => {
            let apps = demo_running_apps();
            for app in &apps {
                icons.preload_blocking(&app.exe_name, &app.exe_path);
            }
            let entries: Vec<PickerApp> = apps
                .iter()
                .enumerate()
                .map(|(index, app)| {
                    let image = icons.image(&app.exe_name);
                    PickerApp {
                        name: app.exe_name.as_str().into(),
                        letter: fallback_letter(&app.exe_name).to_string().into(),
                        badge_color: badge_color(&app.exe_name),
                        icon: image.clone().unwrap_or_default(),
                        has_icon: image.is_some(),
                        added: index == 0,
                    }
                })
                .collect();
            ui.set_picker_apps(ModelRc::new(VecModel::from(entries)));
            ui.set_picker_devices(ModelRc::new(VecModel::from(Vec::<PickerDevice>::new())));
            ui.set_picker_mode(1);
        }
        PickerDemo::Devices => {
            let entries: Vec<PickerDevice> = demo_devices()
                .iter()
                .enumerate()
                .map(|(index, device)| PickerDevice {
                    name: device.name.as_str().into(),
                    detail: "Audio output".into(),
                    is_default: device.is_default,
                    added: index == 0,
                })
                .collect();
            ui.set_picker_devices(ModelRc::new(VecModel::from(entries)));
            ui.set_picker_apps(ModelRc::new(VecModel::from(Vec::<PickerApp>::new())));
            ui.set_picker_mode(2);
        }
    }
}

fn badge_color(exe_name: &str) -> Color {
    let (red, green, blue) = mixer_platform::icons::fallback_color(exe_name);
    Color::from_rgb_u8(red, green, blue)
}

/// Builds the picker models from the runtime's cached sample or real data.
fn set_picker_models(
    ui: &MainWindow,
    runtime: &PickerRuntime,
    config: &Config,
    icons: &IconService,
) {
    let target = runtime
        .target_group
        .and_then(|id| config.groups.iter().find(|group| group.id == id));

    let apps: Vec<PickerApp> = runtime
        .apps
        .iter()
        .map(|app| {
            let image = icons.image(&app.exe_name);
            let added = target.is_some_and(|group| {
                group
                    .processes
                    .iter()
                    .any(|process| process.eq_ignore_ascii_case(&app.exe_name))
            });
            PickerApp {
                name: app.exe_name.as_str().into(),
                letter: fallback_letter(&app.exe_name).to_string().into(),
                badge_color: badge_color(&app.exe_name),
                icon: image.clone().unwrap_or_default(),
                has_icon: image.is_some(),
                added,
            }
        })
        .collect();
    ui.set_picker_apps(ModelRc::new(VecModel::from(apps)));

    let devices: Vec<PickerDevice> = runtime
        .devices
        .iter()
        .map(|device| PickerDevice {
            name: device.name.as_str().into(),
            detail: "Audio output".into(),
            is_default: device.is_default,
            added: target.is_some_and(|group| {
                group
                    .devices
                    .iter()
                    .any(|id| id.eq_ignore_ascii_case(&device.id))
            }),
        })
        .collect();
    ui.set_picker_devices(ModelRc::new(VecModel::from(devices)));
}

/// Rebuilds only the data models, leaving settings and the current selection alone.
fn refresh_models(
    ui: &MainWindow,
    state: &AppState,
    icons: &IconService,
    picker: &Rc<RefCell<PickerRuntime>>,
) {
    let config = state.config();
    let snapshot = state.snapshot();
    let rows = viewmodel::build_rows(&config, snapshot.as_ref());
    set_group_models(ui, &rows, icons);

    let runtime = picker.borrow();
    if runtime.mode != 0 {
        set_picker_models(ui, &runtime, &config, icons);
    }
}

fn push_message(queue: &BackgroundQueue, message: BgMessage) {
    queue
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(message);
}

fn close_picker(ui: &MainWindow, picker: &Rc<RefCell<PickerRuntime>>) {
    {
        let mut runtime = picker.borrow_mut();
        runtime.mode = 0;
        runtime.target_group = None;
    }
    ui.set_picker_mode(0);
}

/// Applies the launch-on-startup choice through the registry.
fn set_launch_on_startup(enabled: bool) -> Result<(), String> {
    if enabled {
        let exe = std::env::current_exe().map_err(|error| error.to_string())?;
        set_autostart(AUTOSTART_NAME, &exe, "--minimized").map_err(|error| error.to_string())
    } else {
        remove_autostart(AUTOSTART_NAME).map_err(|error| error.to_string())
    }
}

fn open_app_picker(
    ui: &MainWindow,
    state: &AppState,
    picker: &Rc<RefCell<PickerRuntime>>,
    background: &BackgroundQueue,
) {
    let config = state.config();
    let Some(target) = viewmodel::group_id_for_index(&config, ui.get_selected_index()) else {
        return;
    };
    let generation = {
        let mut runtime = picker.borrow_mut();
        runtime.mode = 1;
        runtime.generation = runtime.generation.wrapping_add(1);
        runtime.target_group = Some(target);
        runtime.apps.clear();
        runtime.devices.clear();
        runtime.generation
    };

    ui.set_picker_mode(1);
    ui.set_picker_loading(true);
    ui.set_picker_loading_text("Looking for apps...".into());
    ui.set_picker_exe_input("".into());
    ui.set_picker_apps(ModelRc::new(VecModel::from(Vec::<PickerApp>::new())));
    ui.set_picker_devices(ModelRc::new(VecModel::from(Vec::<PickerDevice>::new())));

    let queue = background.clone();
    let spawned = std::thread::Builder::new()
        .name("mixer-app-picker".to_string())
        .spawn(move || {
            let apps = list_running_audio_apps();
            push_message(&queue, BgMessage::PickerApps { generation, apps });
        });
    if let Err(error) = spawned {
        log_error!("failed to start the app picker: {error}");
        ui.set_picker_loading(false);
    }
}

fn open_device_picker(
    ui: &MainWindow,
    state: &AppState,
    picker: &Rc<RefCell<PickerRuntime>>,
    background: &BackgroundQueue,
) {
    let config = state.config();
    let Some(target) = viewmodel::group_id_for_index(&config, ui.get_selected_index()) else {
        return;
    };
    let generation = {
        let mut runtime = picker.borrow_mut();
        runtime.mode = 2;
        runtime.generation = runtime.generation.wrapping_add(1);
        runtime.target_group = Some(target);
        runtime.apps.clear();
        runtime.devices.clear();
        runtime.generation
    };

    ui.set_picker_mode(2);
    ui.set_picker_loading(true);
    ui.set_picker_loading_text("Looking for devices...".into());
    ui.set_picker_exe_input("".into());
    ui.set_picker_apps(ModelRc::new(VecModel::from(Vec::<PickerApp>::new())));
    ui.set_picker_devices(ModelRc::new(VecModel::from(Vec::<PickerDevice>::new())));

    let queue = background.clone();
    let spawned = std::thread::Builder::new()
        .name("mixer-device-picker".to_string())
        .spawn(move || {
            let devices = list_output_devices();
            push_message(
                &queue,
                BgMessage::PickerDevices {
                    generation,
                    devices,
                },
            );
        });
    if let Err(error) = spawned {
        log_error!("failed to start the device picker: {error}");
        ui.set_picker_loading(false);
    }
}

fn add_app_to_group(
    ui: &MainWindow,
    state: &AppState,
    icons: &IconService,
    picker: &Rc<RefCell<PickerRuntime>>,
    system_light: bool,
    exe_name: &str,
    exe_path: &str,
) {
    let Some(target) = picker.borrow().target_group else {
        return;
    };
    let found = state.with_config(|config| {
        if let Some(group) = config.groups.iter_mut().find(|group| group.id == target) {
            group.add_process_with_path(exe_name, exe_path);
            true
        } else {
            false
        }
    });
    if !found {
        return;
    }
    if !exe_path.is_empty() {
        icons.request(exe_name, exe_path);
    }
    close_picker(ui, picker);
    state.reload_engine();
    state.config_changed();
    let config = state.config();
    let snapshot = state.snapshot();
    apply_config(ui, &config, snapshot.as_ref(), system_light, icons);
}

fn add_device_to_group(
    ui: &MainWindow,
    state: &AppState,
    icons: &IconService,
    picker: &Rc<RefCell<PickerRuntime>>,
    system_light: bool,
    id: &str,
    name: &str,
) {
    let Some(target) = picker.borrow().target_group else {
        return;
    };
    let found = state.with_config(|config| {
        if let Some(group) = config.groups.iter_mut().find(|group| group.id == target) {
            group.add_device(id);
            group.set_device_name(id, name);
            true
        } else {
            false
        }
    });
    if !found {
        return;
    }
    close_picker(ui, picker);
    state.reload_engine();
    state.config_changed();
    let config = state.config();
    let snapshot = state.snapshot();
    apply_config(ui, &config, snapshot.as_ref(), system_light, icons);
}

/// Starts a background resolver for every process that still lacks a path.
///
/// Running audio sessions are checked first, then the platform resolver searches
/// the registry, Start Menu and install directories. Negative results are
/// remembered for the rest of the session, so the disk is not searched again
/// for the same name. Returns whether a worker was started.
fn spawn_path_resolution(
    state: &AppState,
    background: &BackgroundQueue,
    runtime: &Rc<RefCell<PathResolutionRuntime>>,
) -> bool {
    let names = {
        let missing = state.with_config(|config| viewmodel::missing_process_names(config));
        let mut runtime = runtime.borrow_mut();
        let names: Vec<String> = missing
            .into_iter()
            .filter(|name| {
                let key = name.to_lowercase();
                !runtime.negative.contains(&key) && !runtime.in_flight.contains(&key)
            })
            .collect();
        for name in &names {
            runtime.in_flight.insert(name.to_lowercase());
        }
        names
    };
    if names.is_empty() {
        return false;
    }

    let queue = background.clone();
    let pending = names.clone();
    let spawned = std::thread::Builder::new()
        .name("mixer-path-resolver".to_string())
        .spawn(move || {
            let running: HashMap<String, String> = list_running_audio_apps()
                .into_iter()
                .filter(|app| !app.exe_path.trim().is_empty())
                .map(|app| (app.exe_name.to_lowercase(), app.exe_path.trim().to_string()))
                .collect();

            let mut found = Vec::new();
            let mut unresolved = Vec::new();
            for name in names {
                let running_path = running.get(&name.to_lowercase()).cloned();
                let path = running_path.or_else(|| {
                    mixer_platform::find_exe_path(&name)
                        .map(|path| path.to_string_lossy().into_owned())
                });
                match path {
                    Some(path) => {
                        log_info!("resolved exe path for {name}: {path}");
                        found.push((name, path));
                    }
                    None => {
                        log_info!("could not resolve exe path for {name}");
                        unresolved.push(name);
                    }
                }
            }
            push_message(&queue, BgMessage::PathResolution { found, unresolved });
        });
    if let Err(error) = spawned {
        log_warn!("failed to start the path resolver: {error}");
        let mut runtime = runtime.borrow_mut();
        for name in &pending {
            runtime.in_flight.remove(&name.to_lowercase());
        }
    }
    true
}

/// Polls background results and icon extractions on the UI thread.
fn spawn_event_pump(
    ui: slint::Weak<MainWindow>,
    state: Rc<AppState>,
    icons: Rc<IconService>,
    runtime: SharedRuntime,
    system_light: bool,
) {
    let SharedRuntime {
        picker,
        paths,
        background,
    } = runtime;
    EVENT_PUMP_TIMER.with(|timer| {
        timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            let messages = {
                let mut queue = background
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                std::mem::take(&mut *queue)
            };
            let mut changed = icons.poll();

            for message in messages {
                match message {
                    BgMessage::PathResolution { found, unresolved } => {
                        {
                            let mut runtime = paths.borrow_mut();
                            for (name, _) in &found {
                                runtime.in_flight.remove(&name.to_lowercase());
                            }
                            for name in &unresolved {
                                let key = name.to_lowercase();
                                runtime.in_flight.remove(&key);
                                runtime.negative.insert(key);
                            }
                        }
                        if !found.is_empty() {
                            let paths_changed = state.with_config(|config| {
                                viewmodel::apply_process_paths(config, &found)
                            });
                            if paths_changed {
                                state.config_changed();
                                changed = true;
                            }
                        }
                        for (name, path) in &found {
                            icons.request(name, path);
                        }
                        // An unresolved executable may still have a Start Menu
                        // shortcut with a usable icon.
                        for name in &unresolved {
                            icons.request(name, "");
                        }
                    }
                    BgMessage::PickerApps { generation, apps } => {
                        let mut accepted = false;
                        {
                            let mut runtime = picker.borrow_mut();
                            if runtime.generation == generation && runtime.mode == 1 {
                                runtime.apps = apps;
                                let paths_changed = state.with_config(|config| {
                                    viewmodel::resolve_process_paths(config, &runtime.apps)
                                });
                                for app in
                                    runtime.apps.iter().filter(|app| !app.exe_path.is_empty())
                                {
                                    icons.request(&app.exe_name, &app.exe_path);
                                }
                                if paths_changed {
                                    state.config_changed();
                                }
                                accepted = true;
                            }
                        }
                        if accepted {
                            if let Some(ui) = ui.upgrade() {
                                ui.set_picker_loading(false);
                            }
                            changed = true;
                        }
                    }
                    BgMessage::PickerDevices {
                        generation,
                        devices,
                    } => {
                        let mut accepted = false;
                        {
                            let mut runtime = picker.borrow_mut();
                            if runtime.generation == generation && runtime.mode == 2 {
                                runtime.devices = devices;
                                accepted = true;
                            }
                        }
                        if accepted {
                            if let Some(ui) = ui.upgrade() {
                                ui.set_picker_loading(false);
                            }
                            changed = true;
                        }
                    }
                    BgMessage::BrowseResult { generation, path } => {
                        let matches = {
                            let runtime = picker.borrow();
                            runtime.generation == generation && runtime.mode == 1
                        };
                        if matches {
                            if let Some(path) = path {
                                let exe_name = path
                                    .file_name()
                                    .and_then(|name| name.to_str())
                                    .map(str::to_owned);
                                if let Some(exe_name) = exe_name {
                                    let exe_path = path.to_string_lossy().into_owned();
                                    if let Some(ui) = ui.upgrade() {
                                        add_app_to_group(
                                            &ui,
                                            &state,
                                            &icons,
                                            &picker,
                                            system_light,
                                            &exe_name,
                                            &exe_path,
                                        );
                                        changed = true;
                                    }
                                }
                            }
                        }
                    }
                    BgMessage::KeyCaptured {
                        generation,
                        target,
                        combo,
                    } => {
                        // Ignore replies from a capture the user already
                        // cancelled or replaced.
                        if state.finish_capture(generation) != Some(target) {
                            continue;
                        }
                        let Some(ui) = ui.upgrade() else {
                            continue;
                        };
                        ui.set_capture_target(0);
                        match combo {
                            Some(combo) => apply_captured_key(&ui, &state, target, combo),
                            None => ui.set_status_text("No key pressed".into()),
                        }
                    }
                }
            }

            if changed {
                if let Some(ui) = ui.upgrade() {
                    refresh_models(&ui, &state, &icons, &picker);
                }
            }
            // Whenever a displayed group still has a process without a path,
            // try to learn it in the background. The negative and in-flight
            // caches make this cheap on every pump tick.
            let _ = spawn_path_resolution(&state, &background, &paths);
            if let Some(ui) = ui.upgrade() {
                for message in status::drain() {
                    ui.set_status_text(message.into());
                }
            }
        });
    });
}

fn apply_config(
    ui: &MainWindow,
    config: &Config,
    snapshot: Option<&StateSnapshot>,
    system_light: bool,
    icons: &IconService,
) {
    let rows = viewmodel::build_rows(config, snapshot);
    let selected = clamp_selected(ui.get_selected_index(), rows.len());
    set_group_models(ui, &rows, icons);
    ui.set_selected_index(selected);
    ui.set_muted(rows.get(selected as usize).is_some_and(|row| row.muted));

    let step = viewmodel::step_percent_from_settings(config.settings.step);
    ui.set_volume_step(step as f32);
    ui.set_volume_step_slider(viewmodel::slider_from_step(step));
    ui.set_smart_volume(config.settings.smart_volume);
    ui.set_keep_balance(config.settings.keep_balance);
    ui.set_rotate_unmutes(config.settings.rotate_unmutes);
    ui.set_default_group_index(viewmodel::default_group_index(config));
    ui.set_revert_seconds(config.settings.revert_secs as f32);
    ui.set_revert_slider(viewmodel::slider_from_revert(config.settings.revert_secs));
    ui.set_volume_overlay(config.ui.overlay);
    ui.set_mute_chime(config.ui.chime);
    ui.set_chime_volume(i32::from(config.ui.chime_volume));
    ui.set_chime_volume_slider(f32::from(config.ui.chime_volume));
    ui.set_launch_on_startup(config.ui.launch_on_startup);
    ui.set_start_in_tray(config.ui.start_in_tray);
    ui.set_close_to_tray(config.ui.close_to_tray);
    ui.set_auto_update_check(config.ui.auto_update_check);
    ui.set_theme_mode(viewmodel::theme_mode(config.ui.theme));
    ui.set_dark_theme(viewmodel::effective_dark(config.ui.theme, system_light));
    overlay::set_dark_theme(viewmodel::effective_dark(config.ui.theme, system_light));
    ui.set_key_raise(viewmodel::prettify_key(&config.keys.raise).into());
    ui.set_key_lower(viewmodel::prettify_key(&config.keys.lower).into());
    ui.set_key_mute(viewmodel::prettify_key(&config.keys.mute).into());
    apply_select_key_ui(ui, config, selected);
}

fn apply_snapshot(ui: &MainWindow, config: &Config, snapshot: Option<&StateSnapshot>) {
    let rows = viewmodel::build_rows(config, snapshot);
    let selected = clamp_selected(ui.get_selected_index(), rows.len());

    // Update levels inside the existing model so member icons, the current
    // drag, and the scroll position are left untouched.
    let groups = ui.get_groups();
    for (index, row) in rows.iter().enumerate() {
        if let Some(mut group) = groups.row_data(index) {
            group.percent = row.percent;
            groups.set_row_data(index, group);
        }
    }
    ui.set_muted(rows.get(selected as usize).is_some_and(|row| row.muted));
}

fn clamp_selected(index: i32, len: usize) -> i32 {
    if len == 0 {
        0
    } else {
        index.clamp(0, (len - 1) as i32)
    }
}

fn set_group_models(ui: &MainWindow, rows: &[GroupRow], icons: &IconService) {
    let groups: Vec<Group> = rows.iter().map(|row| group_model(row, icons)).collect();
    ui.set_groups(ModelRc::new(VecModel::from(groups)));

    let names: Vec<SharedString> = rows
        .iter()
        .map(|row| SharedString::from(row.name.as_str()))
        .collect();
    ui.set_group_names(ModelRc::new(VecModel::from(names)));
}

fn group_model(row: &GroupRow, icons: &IconService) -> Group {
    let apps: Vec<AppEntry> = row.apps.iter().map(|app| app_model(app, icons)).collect();
    Group {
        name: row.name.as_str().into(),
        percent: row.percent,
        apps: ModelRc::new(VecModel::from(apps)),
    }
}

fn app_model(row: &viewmodel::AppRow, icons: &IconService) -> AppEntry {
    let icon = if row.is_device {
        None
    } else {
        icons.image(&row.name)
    };
    AppEntry {
        name: row.name.as_str().into(),
        letter: row.letter.as_str().into(),
        badge_color: Color::from_rgb_u8(row.badge_color.0, row.badge_color.1, row.badge_color.2),
        percent: row.percent.unwrap_or(0.0),
        known: row.percent.is_some(),
        icon: icon.clone().unwrap_or_default(),
        has_icon: icon.is_some(),
        is_device: row.is_device,
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_snapshot_forwarder(
    ui: slint::Weak<MainWindow>,
    config: Arc<Mutex<Config>>,
    snapshot: Arc<Mutex<Option<StateSnapshot>>>,
    recent_local: Arc<Mutex<HashMap<GroupId, Instant>>>,
    config_path: PathBuf,
    receiver: Receiver<StateSnapshot>,
    hook_warning: Arc<Mutex<viewmodel::HookWarningState>>,
    integrity: IntegrityLevel,
) {
    let spawned = std::thread::Builder::new()
        .name("mixer-ui-forwarder".to_string())
        .spawn(move || {
            let mut last_hook_state: Option<HookState> = None;
            // Last observed mute state per group, used to detect user-driven
            // transitions without reacting to the first snapshot or group
            // switches.
            let mut last_muted: HashMap<GroupId, bool> = HashMap::new();
            let mut last_controlled: Option<GroupId> = None;
            while let Ok(mut next) = receiver.recv() {
                let (chime, chime_volume) = {
                    let recent = recent_local
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let mut config = config
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    for reported in &mut next.groups {
                        let recently_dragged = recent
                            .get(&reported.id)
                            .is_some_and(|at| at.elapsed() < Duration::from_millis(500));
                        if let Some(group) = config
                            .groups
                            .iter_mut()
                            .find(|group| group.id == reported.id)
                        {
                            if recently_dragged {
                                // Keep the slider under the user's finger while
                                // the engine catches up with the throttled sends.
                                reported.level = group.level;
                            } else {
                                group.level = reported.level;
                                group.muted = reported.muted;
                            }
                        }
                    }

                    let user_initiated =
                        matches!(next.cause, SnapshotCause::Key | SnapshotCause::Command);
                    let controlled_is_stable = last_controlled == next.controlled;
                    let mut chime = None;
                    for reported in &next.groups {
                        if controlled_is_stable && Some(reported.id) == next.controlled {
                            if let Some(previous) = last_muted.get(&reported.id).copied() {
                                chime = viewmodel::chime_for_transition(
                                    previous,
                                    reported.muted,
                                    config.ui.chime,
                                    user_initiated,
                                );
                            }
                        }
                        last_muted.insert(reported.id, reported.muted);
                    }
                    last_controlled = next.controlled;
                    (chime, config.ui.chime_volume)
                };

                if let Some(chime) = chime {
                    match chime {
                        viewmodel::Chime::Mute => {
                            mixer_platform::play_mute_chime(chime_volume);
                        }
                        viewmodel::Chime::Unmute => {
                            mixer_platform::play_unmute_chime(chime_volume);
                        }
                    }
                }

                *snapshot
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(next.clone());

                let hook_state = next.hook_state;
                if last_hook_state != Some(hook_state) {
                    last_hook_state = Some(hook_state);
                    match hook_state {
                        HookState::NotReceiving | HookState::InstallFailed => {
                            log_warn!("engine: hook state: {}", hook_state.label());
                        }
                        HookState::Unknown | HookState::Active => {
                            log_info!("engine: hook state: {}", hook_state.label());
                        }
                    }
                }

                let weak = ui.clone();
                let config_for_ui = config.clone();
                let snapshot_for_ui = snapshot.clone();
                let path_for_ui = config_path.clone();
                let hook_warning_for_ui = hook_warning.clone();
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    let config = config_for_ui
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .clone();
                    let snapshot = snapshot_for_ui
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .clone();
                    apply_snapshot(&ui, &config, snapshot.as_ref());
                    if let Some(snapshot) = snapshot.as_ref() {
                        overlay::handle_snapshot(&ui, &config, snapshot);
                    }

                    // The warning is decided on the UI thread so a dismissal
                    // and the next snapshot cannot race each other.
                    let state = snapshot
                        .as_ref()
                        .map_or(hook_state, |snapshot| snapshot.hook_state);
                    let warning = hook_warning_for_ui
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .observe(state, integrity)
                        .unwrap_or_default()
                        .to_string();
                    ui.set_warning_text(warning.into());
                    ui.set_capture_state_text(viewmodel::hook_capture_label(state).into());
                    ui.set_capture_state_ok(state == HookState::Active);

                    state::schedule_save(config_for_ui.clone(), path_for_ui);
                });
            }
        });

    if let Err(error) = spawned {
        log_error!("failed to start the snapshot forwarder: {error}");
    }
}

/// Starts (or cancels) a capture for one binding.
///
/// The engine command is sent immediately; only the wait for the result runs
/// on a background thread. The result comes back through the event pump, which
/// runs on the UI thread.
fn request_key_capture(
    ui: &MainWindow,
    state: &Rc<AppState>,
    background: &BackgroundQueue,
    target: CaptureTarget,
) {
    // Clicking the chip that is already capturing cancels it.
    if state.capture_target() == Some(target) {
        state.cancel_capture();
        ui.set_capture_target(0);
        return;
    }

    let Some(request) = state.begin_capture(target) else {
        ui.set_status_text("Engine is not running".into());
        return;
    };
    ui.set_capture_target(target.ui_index());

    let queue = background.clone();
    let spawned = std::thread::Builder::new()
        .name("mixer-key-capture".to_string())
        .spawn(move || {
            // `None` covers Escape, cancel, timeout, and a stopped worker.
            let combo = request.receiver.recv().unwrap_or(None);
            push_message(
                &queue,
                BgMessage::KeyCaptured {
                    generation: request.generation,
                    target,
                    combo,
                },
            );
        });
    if let Err(error) = spawned {
        log_error!("failed to start the key capture: {error}");
        status::push("Could not start key capture");
        state.cancel_capture();
        ui.set_capture_target(0);
    }
}

/// Maps a capture target to the binding slot used for duplicate detection.
fn binding_slot(target: CaptureTarget) -> KeyBindingSlot {
    match target {
        CaptureTarget::Raise => KeyBindingSlot::Raise,
        CaptureTarget::Lower => KeyBindingSlot::Lower,
        CaptureTarget::Mute => KeyBindingSlot::Mute,
        CaptureTarget::GroupSelect(id) => KeyBindingSlot::GroupSelect(id),
    }
}

/// Stores a freshly captured combination, unless another binding already uses it.
fn apply_captured_key(ui: &MainWindow, state: &AppState, target: CaptureTarget, combo: KeyCombo) {
    let config = state.config();
    if let Some(owner) = viewmodel::key_conflict(&config, combo, binding_slot(target)) {
        ui.set_status_text(format!("That key is already used for {owner}").into());
        return;
    }

    let canonical = combo.to_string();
    match target {
        CaptureTarget::Raise => {
            state.with_config(|config| config.keys.raise = canonical.clone());
            ui.set_key_raise(viewmodel::prettify_key(&canonical).into());
        }
        CaptureTarget::Lower => {
            state.with_config(|config| config.keys.lower = canonical.clone());
            ui.set_key_lower(viewmodel::prettify_key(&canonical).into());
        }
        CaptureTarget::Mute => {
            state.with_config(|config| config.keys.mute = canonical.clone());
            ui.set_key_mute(viewmodel::prettify_key(&canonical).into());
        }
        CaptureTarget::GroupSelect(id) => {
            let updated = state.with_config(|config| {
                let Some(group) = config.groups.iter_mut().find(|group| group.id == id) else {
                    return false;
                };
                group.select_key = Some(canonical);
                true
            });
            if !updated {
                return;
            }
            let config = state.config();
            apply_select_key_ui(ui, &config, ui.get_selected_index());
        }
    }

    state.reload_engine();
    state.config_changed();
}

/// Refreshes the centre-panel select-key label, x button, and plain-key hint.
fn apply_select_key_ui(ui: &MainWindow, config: &Config, selected_index: i32) {
    let group = usize::try_from(selected_index)
        .ok()
        .and_then(|index| config.groups.get(index));
    let select_key = group.and_then(|group| group.select_key.as_deref());
    let is_set = select_key.is_some_and(|text| !text.trim().is_empty());

    ui.set_select_key(viewmodel::select_key_label(select_key).into());
    ui.set_select_key_set(is_set);
    ui.set_select_key_plain(
        select_key.is_some_and(|text| !viewmodel::key_has_modifier(text.trim())),
    );
}

fn install_callbacks(
    ui: &MainWindow,
    state: Rc<AppState>,
    system_light: bool,
    icons: Rc<IconService>,
    runtime: SharedRuntime,
    hook_warning: Arc<Mutex<viewmodel::HookWarningState>>,
) {
    let SharedRuntime {
        picker, background, ..
    } = runtime;
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_group_volume_changed(move |index, percent| {
            let config = state.config();
            let Some(id) = viewmodel::group_id_for_index(&config, index) else {
                return;
            };
            state.set_group_level(id, percent);

            if let Some(ui) = weak.upgrade() {
                let groups = ui.get_groups();
                let row = index.max(0) as usize;
                if let Some(mut group) = groups.row_data(row) {
                    group.percent = percent.clamp(0.0, 100.0);
                    groups.set_row_data(row, group);
                }
            }
        });
    }

    {
        let state = state.clone();
        ui.on_group_volume_released(move |index, percent| {
            let config = state.config();
            if let Some(id) = viewmodel::group_id_for_index(&config, index) {
                state.commit_group_level(id, percent);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        let icons = icons.clone();
        ui.on_group_selected(move |index| {
            let config = state.config();
            let Some(id) = viewmodel::group_id_for_index(&config, index) else {
                return;
            };
            state.select_group(id);

            if let Some(ui) = weak.upgrade() {
                let config = state.config();
                let snapshot = state.snapshot();
                let rows = viewmodel::build_rows(&config, snapshot.as_ref());
                set_group_models(&ui, &rows, &icons);
                ui.set_selected_index(index);
                ui.set_muted(rows.get(index as usize).is_some_and(|row| row.muted));
                apply_select_key_ui(&ui, &config, index);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_mute_clicked(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let index = ui.get_selected_index();
            let config = state.config();
            let Some(group) = config.groups.get(index.max(0) as usize) else {
                return;
            };
            let id = group.id;
            let muted = !ui.get_muted();
            state.with_config(|config| {
                if let Some(group) = config.groups.iter_mut().find(|group| group.id == id) {
                    group.muted = muted;
                }
            });
            state.set_group_muted(id, muted);
            ui.set_muted(muted);
            state.config_changed();
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        let icons = icons.clone();
        ui.on_group_add_requested(move || {
            let id = state.with_config(|config| {
                let id = config
                    .groups
                    .iter()
                    .map(|group| group.id)
                    .max()
                    .map_or(0, |id| id.saturating_add(1));
                let mut number = 1usize;
                let name = loop {
                    let candidate = format!("Group {number}");
                    if !config
                        .groups
                        .iter()
                        .any(|group| group.name.eq_ignore_ascii_case(&candidate))
                    {
                        break candidate;
                    }
                    number += 1;
                };
                config.groups.push(CoreGroup::new(id, name));
                if config.settings.default_group.is_none() {
                    config.settings.default_group = Some(id);
                }
                id
            });

            state.reload_engine();
            state.select_group(id);
            state.config_changed();

            if let Some(ui) = weak.upgrade() {
                let config = state.config();
                let snapshot = state.snapshot();
                let index = config
                    .groups
                    .iter()
                    .position(|group| group.id == id)
                    .unwrap_or(0);
                ui.set_selected_index(index as i32);
                apply_config(&ui, &config, snapshot.as_ref(), system_light, &icons);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        let icons = icons.clone();
        ui.on_group_delete_requested(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let config = state.config();
            if config.groups.len() <= 1 {
                ui.set_status_text("Cannot delete the last group".into());
                return;
            }
            let index = (ui.get_selected_index().max(0) as usize).min(config.groups.len() - 1);
            let removed_id = config.groups[index].id;

            state.with_config(|config| {
                config.groups.retain(|group| group.id != removed_id);
                if config.settings.default_group == Some(removed_id) {
                    config.settings.default_group = config.groups.first().map(|group| group.id);
                }
            });

            let new_index = index.min(state.with_config(|config| config.groups.len() - 1));
            let new_id = state.with_config(|config| config.groups.get(new_index).map(|g| g.id));
            if let Some(id) = new_id {
                state.reload_engine();
                state.select_group(id);
            }
            state.config_changed();

            let config = state.config();
            let snapshot = state.snapshot();
            ui.set_selected_index(new_index as i32);
            apply_config(&ui, &config, snapshot.as_ref(), system_light, &icons);
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        let icons = icons.clone();
        ui.on_app_removed(move |group_index, app_index| {
            let config = state.config();
            let group_index = group_index.max(0) as usize;
            let Some(group) = config.groups.get(group_index) else {
                return;
            };
            let app_index = app_index.max(0) as usize;
            let process_count = group.processes.len();
            let removed = if app_index < process_count {
                let name = group.processes[app_index].clone();
                state.with_config(|config| {
                    if let Some(group) = config.groups.get_mut(group_index) {
                        group.remove_process(&name);
                    }
                });
                true
            } else {
                let device_index = app_index - process_count;
                match group.devices.get(device_index).cloned() {
                    Some(device) => {
                        state.with_config(|config| {
                            if let Some(group) = config.groups.get_mut(group_index) {
                                group.remove_device(&device);
                            }
                        });
                        true
                    }
                    None => false,
                }
            };
            if !removed {
                return;
            }

            state.reload_engine();
            state.config_changed();

            if let Some(ui) = weak.upgrade() {
                let config = state.config();
                let snapshot = state.snapshot();
                apply_config(&ui, &config, snapshot.as_ref(), system_light, &icons);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_step_slider_changed(move |slider| {
            let step = viewmodel::step_from_slider(slider);
            state.with_config(|config| config.settings.set_step(viewmodel::settings_step(step)));
            state.reload_engine();
            state.config_changed();
            if let Some(ui) = weak.upgrade() {
                ui.set_volume_step(step as f32);
                ui.set_volume_step_slider(viewmodel::slider_from_step(step));
            }
        });
    }

    {
        let state = state.clone();
        ui.on_smart_volume_changed(move |checked| {
            state.with_config(|config| config.settings.smart_volume = checked);
            state.reload_engine();
            state.config_changed();
        });
    }

    {
        let state = state.clone();
        ui.on_keep_balance_changed(move |checked| {
            state.with_config(|config| config.settings.keep_balance = checked);
            state.reload_engine();
            state.config_changed();
        });
    }

    {
        let state = state.clone();
        ui.on_rotate_unmutes_changed(move |checked| {
            state.with_config(|config| config.settings.rotate_unmutes = checked);
            state.reload_engine();
            state.config_changed();
        });
    }

    {
        let state = state.clone();
        ui.on_default_group_changed(move |index| {
            let config = state.config();
            let Some(id) = viewmodel::group_id_for_index(&config, index) else {
                return;
            };
            state.with_config(|config| config.settings.default_group = Some(id));
            state.reload_engine();
            state.config_changed();
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_revert_changed(move |slider| {
            let seconds = viewmodel::revert_from_slider(slider);
            state.with_config(|config| config.settings.revert_secs = seconds);
            state.reload_engine();
            state.config_changed();
            if let Some(ui) = weak.upgrade() {
                ui.set_revert_seconds(seconds as f32);
                ui.set_revert_slider(viewmodel::slider_from_revert(seconds));
            }
        });
    }

    {
        let state = state.clone();
        ui.on_overlay_changed(move |checked| {
            state.with_config(|config| config.ui.overlay = checked);
            state.config_changed();
        });
    }

    {
        let state = state.clone();
        ui.on_chime_changed(move |checked| {
            state.with_config(|config| config.ui.chime = checked);
            state.config_changed();
        });
    }

    {
        let state = state.clone();
        ui.on_chime_volume_changed(move |volume| {
            let volume = volume.clamp(0, 100) as u8;
            state.with_config(|config| config.ui.chime_volume = volume);
            state.config_changed();
            // Audition the new level on release; volume 0 plays nothing.
            mixer_platform::play_unmute_chime(volume);
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_launch_on_startup_changed(move |checked| match set_launch_on_startup(checked) {
            Ok(()) => {
                state.with_config(|config| config.ui.launch_on_startup = checked);
                state.config_changed();
            }
            Err(error) => {
                log_error!("could not update launch on startup: {error}");
                if let Some(ui) = weak.upgrade() {
                    ui.set_launch_on_startup(!checked);
                    status::push("Could not update launch on startup");
                }
            }
        });
    }

    {
        let state = state.clone();
        ui.on_start_in_tray_changed(move |checked| {
            state.with_config(|config| config.ui.start_in_tray = checked);
            state.config_changed();
        });
    }

    {
        let state = state.clone();
        ui.on_close_to_tray_changed(move |checked| {
            state.with_config(|config| config.ui.close_to_tray = checked);
            state.config_changed();
        });
    }

    {
        let state = state.clone();
        ui.on_auto_update_check_changed(move |checked| {
            state.with_config(|config| config.ui.auto_update_check = checked);
            state.config_changed();
        });
    }

    {
        let weak = ui.as_weak();
        ui.on_update_check_requested(move || {
            if let Some(ui) = weak.upgrade() {
                updates::spawn_check(true, &ui);
            }
        });
    }

    {
        let weak = ui.as_weak();
        ui.on_update_install_requested(move || {
            if let Some(ui) = weak.upgrade() {
                updates::spawn_install(&ui);
            }
        });
    }

    {
        let weak = ui.as_weak();
        ui.on_update_later_requested(move || {
            if let Some(ui) = weak.upgrade() {
                updates::later(&ui);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_theme_changed(move |index| {
            let theme = viewmodel::theme_from_mode(index);
            state.with_config(|config| config.ui.theme = theme);
            state.config_changed();
            if let Some(ui) = weak.upgrade() {
                let system_light = mixer_platform::system_uses_light_theme();
                let dark = viewmodel::effective_dark(theme, system_light);
                ui.set_dark_theme(dark);
                overlay::set_dark_theme(dark);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        let picker = picker.clone();
        let background = background.clone();
        ui.on_add_app_requested(move || {
            if let Some(ui) = weak.upgrade() {
                open_app_picker(&ui, &state, &picker, &background);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        let picker = picker.clone();
        let background = background.clone();
        ui.on_add_device_requested(move || {
            if let Some(ui) = weak.upgrade() {
                open_device_picker(&ui, &state, &picker, &background);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let picker = picker.clone();
        ui.on_picker_close_requested(move || {
            if let Some(ui) = weak.upgrade() {
                close_picker(&ui, &picker);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        let icons = icons.clone();
        let picker = picker.clone();
        ui.on_picker_app_picked(move |index| {
            let app = {
                let runtime = picker.borrow();
                runtime.apps.get(index.max(0) as usize).cloned()
            };
            let Some(app) = app else {
                return;
            };
            if let Some(ui) = weak.upgrade() {
                add_app_to_group(
                    &ui,
                    &state,
                    &icons,
                    &picker,
                    system_light,
                    &app.exe_name,
                    &app.exe_path,
                );
            }
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        let icons = icons.clone();
        let picker = picker.clone();
        ui.on_picker_device_picked(move |index| {
            let device = {
                let runtime = picker.borrow();
                runtime.devices.get(index.max(0) as usize).cloned()
            };
            let Some(device) = device else {
                return;
            };
            if let Some(ui) = weak.upgrade() {
                add_device_to_group(
                    &ui,
                    &state,
                    &icons,
                    &picker,
                    system_light,
                    &device.id,
                    &device.name,
                );
            }
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        let icons = icons.clone();
        let picker = picker.clone();
        ui.on_picker_add_typed(move |requested| {
            let exe_name = requested.trim().to_string();
            if exe_name.is_empty() {
                return;
            }
            let exe_path = {
                let runtime = picker.borrow();
                runtime
                    .apps
                    .iter()
                    .find(|app| app.exe_name.eq_ignore_ascii_case(&exe_name))
                    .map(|app| app.exe_path.clone())
                    .unwrap_or_default()
            };
            if let Some(ui) = weak.upgrade() {
                add_app_to_group(
                    &ui,
                    &state,
                    &icons,
                    &picker,
                    system_light,
                    &exe_name,
                    &exe_path,
                );
            }
        });
    }

    {
        let picker = picker.clone();
        let background = background.clone();
        ui.on_picker_browse_requested(move || {
            let generation = picker.borrow().generation;
            let queue = background.clone();
            let spawned = std::thread::Builder::new()
                .name("mixer-exe-dialog".to_string())
                .spawn(move || {
                    let path = pick_exe_file("Select an application");
                    push_message(&queue, BgMessage::BrowseResult { generation, path });
                });
            if let Err(error) = spawned {
                log_error!("failed to start the exe picker: {error}");
            }
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_group_rename_requested(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let config = state.config();
            let index = ui.get_selected_index().max(0) as usize;
            let Some(group) = config.groups.get(index) else {
                return;
            };
            ui.set_rename_text(group.name.as_str().into());
            ui.set_renaming(true);
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        let icons = icons.clone();
        ui.on_group_rename_committed(move |requested| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let config = state.config();
            let index = ui.get_selected_index().max(0) as usize;
            let Some(group) = config.groups.get(index) else {
                ui.set_renaming(false);
                return;
            };
            let id = group.id;
            let Some(name) = viewmodel::unique_group_name(&config, id, requested.as_str()) else {
                ui.set_renaming(false);
                return;
            };
            ui.set_renaming(false);
            state.with_config(|config| {
                if let Some(group) = config.groups.iter_mut().find(|group| group.id == id) {
                    group.name = name;
                }
            });
            state.reload_engine();
            state.config_changed();

            let config = state.config();
            let snapshot = state.snapshot();
            apply_config(&ui, &config, snapshot.as_ref(), system_light, &icons);
        });
    }

    {
        let weak = ui.as_weak();
        ui.on_group_rename_cancelled(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_renaming(false);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        let background = background.clone();
        ui.on_key_chip_clicked(move |index| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let target = match index {
                1 => CaptureTarget::Raise,
                2 => CaptureTarget::Lower,
                3 => CaptureTarget::Mute,
                _ => return,
            };
            request_key_capture(&ui, &state, &background, target);
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        let background = background.clone();
        ui.on_select_key_requested(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let config = state.config();
            let index = ui.get_selected_index().max(0) as usize;
            let Some(group) = config.groups.get(index) else {
                return;
            };
            request_key_capture(
                &ui,
                &state,
                &background,
                CaptureTarget::GroupSelect(group.id),
            );
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_select_key_cleared(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            // A capture for this button would otherwise restore the key.
            if matches!(state.capture_target(), Some(CaptureTarget::GroupSelect(_))) {
                state.cancel_capture();
                ui.set_capture_target(0);
            }

            let config = state.config();
            let index = ui.get_selected_index().max(0) as usize;
            let Some(group) = config.groups.get(index) else {
                return;
            };
            let id = group.id;
            state.with_config(|config| {
                if let Some(group) = config.groups.iter_mut().find(|group| group.id == id) {
                    group.select_key = None;
                }
            });
            state.reload_engine();
            state.config_changed();

            let config = state.config();
            apply_select_key_ui(&ui, &config, ui.get_selected_index());
        });
    }

    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_reset_keys_requested(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            // An in-flight capture could otherwise replace a key again later.
            state.cancel_capture();
            ui.set_capture_target(0);

            state.with_config(|config| {
                config.keys = KeyBindings::default();
            });
            state.reload_engine();
            state.config_changed();

            let config = state.config();
            ui.set_key_raise(viewmodel::prettify_key(&config.keys.raise).into());
            ui.set_key_lower(viewmodel::prettify_key(&config.keys.lower).into());
            ui.set_key_mute(viewmodel::prettify_key(&config.keys.mute).into());
            ui.set_status_text("Keys reset to defaults".into());
        });
    }

    {
        let weak = ui.as_weak();
        let hook_warning = hook_warning.clone();
        ui.on_warning_dismissed(move || {
            hook_warning
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .dismiss();
            if let Some(ui) = weak.upgrade() {
                ui.set_warning_text("".into());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::should_start_hidden;

    #[test]
    fn manual_launch_shows_window_with_tray_setting_and_tray_installed() {
        assert!(!should_start_hidden(false, true, true));
    }

    #[test]
    fn manual_launch_shows_window_with_tray_setting_and_tray_missing() {
        assert!(!should_start_hidden(false, true, false));
    }

    #[test]
    fn manual_launch_shows_window_without_tray_setting_and_tray_installed() {
        assert!(!should_start_hidden(false, false, true));
    }

    #[test]
    fn manual_launch_shows_window_without_tray_setting_and_tray_missing() {
        assert!(!should_start_hidden(false, false, false));
    }

    #[test]
    fn startup_launch_hides_with_tray_setting_and_tray_installed() {
        assert!(should_start_hidden(true, true, true));
    }

    #[test]
    fn startup_launch_shows_window_without_tray_setting() {
        assert!(!should_start_hidden(true, false, true));
    }

    #[test]
    fn startup_launch_shows_window_when_tray_is_missing() {
        assert!(!should_start_hidden(true, true, false));
    }

    #[test]
    fn startup_launch_shows_window_without_tray_setting_or_tray() {
        assert!(!should_start_hidden(true, false, false));
    }
}
