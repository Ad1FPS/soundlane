//! Minimal, dependency-free file logger for the application.
//!
//! Messages go to `%APPDATA%\Soundlane\logs\app.log`. The file is rotated
//! to `app.log.1` once it would grow past 512 KiB, so at most two files are
//! kept. Logging is best-effort: a missing directory, a locked file, or a
//! poisoned mutex silently drops the message instead of disturbing the UI.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Rotate once the active log would grow past this size.
pub const MAX_LOG_BYTES: u64 = 512 * 1024;

/// Severity written into each log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Normal lifecycle information.
    Info,
    /// Recoverable problems.
    Warn,
    /// Failed operations and panics.
    Error,
}

impl Level {
    fn as_str(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

/// Absolute path of the active log file.
///
/// `%APPDATA%` is used when available; the per-user temporary directory is the
/// fallback so `--log-path` can always print something useful.
pub fn path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("Soundlane").join("logs").join("app.log")
}

/// Initializes the file logger, creating its directory if necessary.
///
/// Safe to call more than once. Failure leaves the logger disabled.
pub fn init() {
    let target = path();
    let logger = target
        .parent()
        .and_then(|dir| fs::create_dir_all(dir).ok().map(|()| dir.to_path_buf()))
        .map(|_| FileLogger::new(target, MAX_LOG_BYTES));
    let mut slot = lock_logger();
    *slot = logger;
}

/// Writes one formatted line, dropping it if the logger is unavailable.
pub fn write(level: Level, args: fmt::Arguments<'_>) {
    let message = args.to_string();
    let line = format_line(SystemTime::now(), level, &message);
    let mut slot = lock_logger();
    if let Some(logger) = slot.as_mut() {
        logger.write_line(&line);
    }
}

fn lock_logger() -> std::sync::MutexGuard<'static, Option<FileLogger>> {
    LOGGER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

static LOGGER: Mutex<Option<FileLogger>> = Mutex::new(None);

/// Builds the exact text of one log line.
pub fn format_line(time: SystemTime, level: Level, message: &str) -> String {
    format!(
        "[{} {}] {}\n",
        format_timestamp(time),
        level.as_str(),
        message
    )
}

/// Formats `time` as an ISO-8601 UTC timestamp ending in `Z`.
pub fn format_timestamp(time: SystemTime) -> String {
    let elapsed = time.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
    let seconds = elapsed.as_secs();
    let days = (seconds / 86_400) as i64;
    let seconds_of_day = seconds % 86_400;
    let hour = seconds_of_day / 3_600;
    let minute = (seconds_of_day % 3_600) / 60;
    let second = seconds_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Converts days since 1970-01-01 to a civil `(year, month, day)`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    // Howard Hinnant's `civil_from_days`, with the epoch shifted to 0000-03-01.
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = (shifted - era * 146_097) as u64;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era as i64 + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// One open log file plus its rotation policy.
struct FileLogger {
    path: PathBuf,
    max_bytes: u64,
    file: Option<File>,
}

impl FileLogger {
    fn new(path: PathBuf, max_bytes: u64) -> Self {
        Self {
            path,
            max_bytes,
            file: None,
        }
    }

    fn write_line(&mut self, line: &str) {
        if self.file.is_none() {
            self.file = open_append(&self.path);
        }

        let current_len = self
            .file
            .as_ref()
            .and_then(|file| file.metadata().ok())
            .map_or(0, |metadata| metadata.len());
        if current_len > 0 && current_len.saturating_add(line.len() as u64) > self.max_bytes {
            self.rotate();
        }

        if let Some(file) = self.file.as_mut() {
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
    }

    /// Moves `app.log` to `app.log.1`, replacing any older rotation.
    fn rotate(&mut self) {
        // Drop the handle first: Windows refuses to rename an open file.
        self.file = None;
        let rotated = rotated_path(&self.path);
        let _ = fs::remove_file(&rotated);
        let _ = fs::rename(&self.path, &rotated);
        self.file = open_append(&self.path);
    }
}

fn open_append(path: &Path) -> Option<File> {
    OpenOptions::new().create(true).append(true).open(path).ok()
}

fn rotated_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".1");
    PathBuf::from(name)
}

/// Logs at [`Level::Info`].
#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => {
        $crate::log::write($crate::log::Level::Info, format_args!($($arg)*))
    };
}

/// Logs at [`Level::Warn`].
#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => {
        $crate::log::write($crate::log::Level::Warn, format_args!($($arg)*))
    };
}

/// Logs at [`Level::Error`].
#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => {
        $crate::log::write($crate::log::Level::Error, format_args!($($arg)*))
    };
}

/// Installs a panic hook that writes the message, location, and a backtrace.
///
/// The previous hook still runs, so the normal stderr output is unchanged.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = panic_message(info.payload());
        let location = info
            .location()
            .map(|location| {
                format!(
                    "{}:{}:{}",
                    location.file(),
                    location.line(),
                    location.column()
                )
            })
            .unwrap_or_else(|| "<unknown>".to_string());
        let backtrace = std::backtrace::Backtrace::force_capture();
        write(
            Level::Error,
            format_args!("panic at {location}: {message}\n{backtrace}"),
        );
        previous(info);
    }));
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

#[cfg(test)]
mod tests {
    use super::*;

    fn test_tmp_root() -> PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-tmp");
        fs::create_dir_all(&root).expect("create test temporary root");
        root
    }

    fn temp_log(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_nanos();
        let dir = test_tmp_root().join(format!("{name}-{}-{unique}", std::process::id()));
        fs::create_dir_all(&dir).expect("create log test directory");
        dir.join("app.log")
    }

    #[test]
    fn timestamp_formatting_is_stable_utc() {
        assert_eq!(format_timestamp(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_timestamp(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            "2023-11-14T22:13:20Z"
        );
        assert_eq!(
            format_timestamp(UNIX_EPOCH + Duration::from_secs(951_782_400)),
            "2000-02-29T00:00:00Z"
        );
    }

    #[test]
    fn line_format_includes_level_and_newline() {
        let info = format_line(UNIX_EPOCH, Level::Info, "started");
        let warn = format_line(UNIX_EPOCH, Level::Warn, "odd but okay");
        let error = format_line(UNIX_EPOCH, Level::Error, "failed");

        assert_eq!(info, "[1970-01-01T00:00:00Z INFO] started\n");
        assert_eq!(warn, "[1970-01-01T00:00:00Z WARN] odd but okay\n");
        assert_eq!(error, "[1970-01-01T00:00:00Z ERROR] failed\n");
    }

    #[test]
    fn logger_rotates_and_keeps_the_previous_file() {
        let path = temp_log("log-rotate");
        let mut logger = FileLogger::new(path.clone(), 80);

        for index in 0..20 {
            logger.write_line(&format!("line {index:02} ................\n"));
        }

        let rotated = rotated_path(&path);
        assert!(path.exists(), "active log should exist");
        assert!(rotated.exists(), "rotated log should exist");
        assert!(
            fs::metadata(&path).expect("active log metadata").len() <= 80,
            "active log should stay within the limit"
        );
        let previous = fs::read_to_string(&rotated).expect("read rotated log");
        assert!(previous.starts_with("line "));
    }

    #[test]
    fn empty_log_path_is_not_rotated() {
        let path = temp_log("log-single");
        let mut logger = FileLogger::new(path.clone(), 1024);
        logger.write_line("[1970-01-01T00:00:00Z INFO] hello\n");

        assert!(path.exists());
        assert!(!rotated_path(&path).exists());
        assert_eq!(
            fs::read_to_string(&path).expect("read log"),
            "[1970-01-01T00:00:00Z INFO] hello\n"
        );
    }

    #[test]
    fn default_path_ends_with_the_expected_location() {
        assert!(path().ends_with(Path::new("Soundlane").join("logs").join("app.log")));
    }
}
