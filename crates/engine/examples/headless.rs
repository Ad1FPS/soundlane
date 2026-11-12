//! Headless engine runner used for manual and smoke testing.
//!
//! Usage:
//!   headless [--config <path>] [--seconds N] [--trace-keys]
//!
//! Without `--seconds` the process runs until Ctrl+C is pressed. With
//! `--seconds N` it stops cleanly after N seconds.
//!
//! Every line printed by this example is also appended to
//! `mixer-headless.log` next to the executable, timestamped with seconds since
//! startup. That file is the first place to look when the console window
//! disappears on another machine.

use std::fs::{File, OpenOptions};
use std::io::{IsTerminal, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use mixer_core::config::load_or_default;
use mixer_core::{default_config_path, Config, LoadOutcome};
use mixer_engine::{Engine, EngineOptions, StateSnapshot};
use windows::core::BOOL;
use windows::Win32::System::Console::{
    SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_C_EVENT, CTRL_LOGOFF_EVENT,
    CTRL_SHUTDOWN_EVENT,
};

const USAGE: &str = "usage: headless [--config <path>] [--seconds N] [--trace-keys]";

static START: OnceLock<Instant> = OnceLock::new();
static LOG: OnceLock<Mutex<Option<File>>> = OnceLock::new();
static STOP: AtomicBool = AtomicBool::new(false);

struct Args {
    config: Option<PathBuf>,
    seconds: Option<u64>,
    trace_keys: bool,
}

fn main() {
    init_output();
    install_panic_hook();

    let seconds_requested = std::env::args().skip(1).any(|arg| arg == "--seconds");

    let args = match parse_args() {
        Ok(args) => args,
        Err(error) => {
            say(&error);
            say(USAGE);
            if !seconds_requested {
                pause_if_interactive();
            }
            std::process::exit(2);
        }
    };

    let seconds = args.seconds;
    let result = panic::catch_unwind(AssertUnwindSafe(|| run(args)));

    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            say(&format!("headless: {error}"));
            if seconds.is_none() {
                pause_if_interactive();
            }
            std::process::exit(1);
        }
        Err(payload) => {
            say(&format!(
                "headless: fatal panic: {}",
                panic_message(payload.as_ref())
            ));
            if seconds.is_none() {
                pause_if_interactive();
            }
            std::process::exit(1);
        }
    }
}

fn parse_args() -> Result<Args, String> {
    let mut config = None;
    let mut seconds = None;
    let mut trace_keys = false;
    let mut args = std::env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--config requires a path".to_string())?;
                config = Some(PathBuf::from(value));
            }
            "--seconds" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--seconds requires a number".to_string())?;
                let parsed = value
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --seconds value: {value}"))?;
                seconds = Some(parsed);
            }
            "--trace-keys" => trace_keys = true,
            "--help" | "-h" => {
                say(USAGE);
                std::process::exit(0);
            }
            other => return Err(format!("unexpected argument: {other}")),
        }
    }

    Ok(Args {
        config,
        seconds,
        trace_keys,
    })
}

fn run(args: Args) -> Result<(), String> {
    let Args {
        config,
        seconds,
        trace_keys,
    } = args;
    let no_config_given = config.is_none();

    let path = match config {
        Some(path) => path,
        None => default_config_path().ok_or_else(|| {
            "cannot determine the default config path (APPDATA is not set)".to_string()
        })?,
    };

    let outcome = load_or_default(&path);
    // The file now exists even when defaults were created, so this gives the
    // real absolute path that the process is using.
    let config_path = absolute_path(&path);
    print_banner(&config_path);
    let config = match outcome {
        LoadOutcome::Loaded(config) => {
            say("config: loaded existing file");
            config
        }
        LoadOutcome::CreatedDefault(config) => {
            say("config: file missing, created defaults");
            config
        }
        LoadOutcome::RecoveredFromCorrupt { config, backup } => {
            say(&format!(
                "config: file unreadable, moved it to {} and using defaults",
                backup.display()
            ));
            config
        }
    };
    print_config(&config);

    if no_config_given && has_only_empty_group(&config) {
        say(
            "WARNING: no apps configured; run with --config <file> (see test-config.toml). Volume keys are not swallowed.",
        );
    }
    if trace_keys {
        say("key tracing: enabled");
    }

    install_ctrl_c_handler();
    let options = EngineOptions { trace_keys };
    let engine = Engine::start_with(config, options)
        .map_err(|error| format!("engine failed to start: {error}"))?;
    say("engine started");

    let loop_result = run_event_loop(&engine, seconds);
    drain_events(&engine);
    let stop_result = engine
        .stop()
        .map_err(|error| format!("failed to stop the engine: {error}"));

    loop_result?;
    stop_result?;
    say("engine stopped");
    Ok(())
}

/// Whether the config contains only one group with nothing to control.
fn has_only_empty_group(config: &Config) -> bool {
    config.groups.len() == 1
        && config.groups[0].processes.is_empty()
        && config.groups[0].devices.is_empty()
}

fn print_banner(config_path: &Path) {
    say(&format!("mixer-headless {}", env!("CARGO_PKG_VERSION")));
    say(&format!("exe: {}", exe_path().display()));
    match std::env::current_dir() {
        Ok(dir) => say(&format!("working directory: {}", dir.display())),
        Err(error) => say(&format!("working directory: <unavailable: {error}>")),
    }
    say(&format!("config: {}", config_path.display()));
}

fn run_event_loop(engine: &Engine, seconds: Option<u64>) -> Result<(), String> {
    let deadline = seconds.map(|seconds| Instant::now() + Duration::from_secs(seconds));
    if deadline.is_none() {
        say("running until Ctrl+C; press Ctrl+C to stop");
    }

    loop {
        if STOP.load(Ordering::SeqCst) {
            say("stop requested");
            break;
        }

        let wait = match deadline {
            Some(deadline) => {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                (deadline - now).min(Duration::from_millis(100))
            }
            None => Duration::from_millis(100),
        };

        match engine.snapshot_receiver().recv_timeout(wait) {
            Ok(snapshot) => {
                print_snapshot(&snapshot);
                drain_events(engine);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => drain_events(engine),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                drain_events(engine);
                return Err("engine stopped unexpectedly".to_string());
            }
        }
    }

    Ok(())
}

/// Prints every queued key-event diagnostic line from the engine.
fn drain_events(engine: &Engine) {
    while let Ok(line) = engine.event_log_receiver().try_recv() {
        say(&line);
    }
}

fn print_config(config: &Config) {
    say(&format!("groups: {}", config.groups.len()));
    for group in &config.groups {
        let default = if config.settings.default_group == Some(group.id) {
            " (default)"
        } else {
            ""
        };
        let processes = if group.processes.is_empty() {
            "<none>".to_string()
        } else {
            group.processes.join(", ")
        };
        let select_key = group.select_key.as_deref().unwrap_or("<none>");
        say(&format!(
            "group id={} name={:?}{} processes=[{}] select_key={}",
            group.id, group.name, default, processes, select_key
        ));
    }

    say(&format!(
        "bindings raise={} lower={} mute={}",
        config.keys.raise, config.keys.lower, config.keys.mute
    ));
    for group in &config.groups {
        if let Some(select_key) = &group.select_key {
            say(&format!(
                "group binding name={:?} key={}",
                group.name, select_key
            ));
        }
    }
}

fn print_snapshot(snapshot: &StateSnapshot) {
    let name = snapshot.group_name.as_deref().unwrap_or("<none>");
    say(&format!(
        "group={} level={:.0}% muted={} cause={:?}",
        name,
        snapshot.level * 100.0,
        snapshot.muted,
        snapshot.cause
    ));
}

/// Initializes the log file next to the executable and the startup clock.
fn init_output() {
    let _ = START.set(Instant::now());

    let path = log_path();
    let file = match OpenOptions::new().create(true).append(true).open(&path) {
        Ok(file) => Some(file),
        Err(error) => {
            eprintln!("headless: cannot open log file {}: {error}", path.display());
            None
        }
    };
    let _ = LOG.set(Mutex::new(file));
}

/// Prints a message and appends the same timestamped line to the log.
fn say(message: &str) {
    let elapsed = START
        .get()
        .map_or(0.0, |start| start.elapsed().as_secs_f64());
    let stamp = format!("[{elapsed:.1}s]");

    let mut wrote_line = false;
    for line in message.lines() {
        emit_line(&stamp, line);
        wrote_line = true;
    }
    if !wrote_line {
        emit_line(&stamp, "");
    }
}

fn emit_line(stamp: &str, line: &str) {
    // Ignore write errors: a closed console must not turn a diagnostic into a
    // panic (which would re-enter the panic hook).
    let _ = writeln!(std::io::stdout(), "{stamp} {line}");

    let Some(log) = LOG.get() else {
        return;
    };
    let mut guard = log.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(file) = guard.as_mut() {
        let _ = writeln!(file, "{stamp} {line}");
        // Flush every line so the log survives an abrupt process death.
        let _ = file.flush();
    }
}

fn install_panic_hook() {
    panic::set_hook(Box::new(|info| {
        let message = panic_message(info.payload());
        let location = info.location().map_or_else(
            || "<unknown>".to_string(),
            |location| {
                format!(
                    "{}:{}:{}",
                    location.file(),
                    location.line(),
                    location.column()
                )
            },
        );
        let backtrace = std::backtrace::Backtrace::force_capture();
        say(&format!(
            "PANIC: {message}\nlocation: {location}\nbacktrace:\n{backtrace}"
        ));
    }));
}

fn install_ctrl_c_handler() {
    // SAFETY: `ctrl_handler` is a valid `extern "system"` handler that only
    // touches an atomic, and the call is made on the main thread.
    if let Err(error) = unsafe { SetConsoleCtrlHandler(Some(ctrl_handler), true) } {
        say(&format!(
            "warning: could not install Ctrl+C handler: {error}"
        ));
    } else {
        say("Ctrl+C handler installed");
    }
}

unsafe extern "system" fn ctrl_handler(ctrl_type: u32) -> BOOL {
    match ctrl_type {
        CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT
        | CTRL_SHUTDOWN_EVENT => {
            STOP.store(true, Ordering::SeqCst);
            BOOL(1)
        }
        _ => BOOL(0),
    }
}

fn pause_if_interactive() {
    if std::io::stdin().is_terminal() {
        say("Press Enter to close");
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "<non-string panic payload>".to_string()
    }
}

fn exe_path() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("headless.exe"))
}

fn log_path() -> PathBuf {
    exe_path()
        .parent()
        .map(|dir| dir.join("mixer-headless.log"))
        .unwrap_or_else(|| PathBuf::from("mixer-headless.log"))
}

fn absolute_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf())
}
