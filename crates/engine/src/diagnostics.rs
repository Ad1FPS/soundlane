//! Rate-limited key-event diagnostics for the engine thread.
//!
//! The keyboard hook reports every media/volume or bound key-down and key-up as
//! a [`KeyDiagnostic`] because it cannot safely look at other windows. The
//! engine thread enriches those events with the foreground process name and
//! writes at most [`MAX_LINES`] lines per [`WINDOW_MS`] so a stuck key cannot
//! flood the log.

use std::sync::mpsc::{Receiver, Sender};

use mixer_input::{KeyAction, KeyDiagnostic};
use mixer_platform::foreground_process_name;

/// Maximum number of diagnostic lines allowed per window.
pub const MAX_LINES: u32 = 20;

/// Length of the rate-limit window.
pub const WINDOW_MS: u64 = 10_000;

/// Lag above this many milliseconds is worth a log line.
pub const LAG_REPORT_THRESHOLD_MS: u32 = 100;

/// Minimum spacing between two hook-lag report lines.
pub const LAG_REPORT_INTERVAL_MS: u64 = 10_000;

/// Rate limiter for hook-lag report lines.
///
/// A lag spike is interesting, but the hook can produce one on every key while
/// the machine is overloaded, so at most one line is written per interval.
#[derive(Debug, Clone, Default)]
pub struct LagReporter {
    last_report_ms: Option<u64>,
}

impl LagReporter {
    /// Returns the report line for `max_ms`/`events`, or `None` when the lag is
    /// below the threshold or the previous line is too recent.
    pub fn report(&mut self, max_ms: u32, events: u64, now_ms: u64) -> Option<String> {
        if max_ms <= LAG_REPORT_THRESHOLD_MS {
            return None;
        }
        if let Some(last) = self.last_report_ms {
            if now_ms.saturating_sub(last) < LAG_REPORT_INTERVAL_MS {
                return None;
            }
        }
        self.last_report_ms = Some(now_ms);
        Some(format!(
            "hook lag: max {max_ms} ms over last {events} events"
        ))
    }
}

/// Fixed-window rate limiter for diagnostic lines.
#[derive(Debug, Clone, Default)]
pub struct RateLimiter {
    window_start_ms: u64,
    lines: u32,
}

impl RateLimiter {
    /// Returns whether one more line may be written at `now_ms`.
    pub fn allow(&mut self, now_ms: u64) -> bool {
        if now_ms.saturating_sub(self.window_start_ms) >= WINDOW_MS {
            self.window_start_ms = now_ms;
            self.lines = 0;
        }
        if self.lines >= MAX_LINES {
            return false;
        }
        self.lines += 1;
        true
    }
}

/// Formats the single info line for one diagnostic event.
pub fn format_key_line(diagnostic: &KeyDiagnostic, foreground: &str) -> String {
    format!(
        "key: vk=0x{:02X} {} injected={} mods={} fg={} -> {}",
        diagnostic.vk,
        if diagnostic.down { "down" } else { "up" },
        diagnostic.injected,
        diagnostic.mods.letters(),
        foreground,
        action_label(diagnostic.action),
    )
}

fn action_label(action: KeyAction) -> &'static str {
    match action {
        KeyAction::Swallowed => "swallowed",
        KeyAction::Passed => "passed",
        KeyAction::PassedLockBusy => "passed (lock busy)",
        KeyAction::Ignored => "ignored",
    }
}

/// Drains queued diagnostics and sends the rate-limited lines to the engine log.
///
/// The foreground lookup runs on the caller's (engine) thread, never in the
/// hook callback, and a missing name is reported as `<unknown>`.
pub fn drain(
    diagnostics: &Receiver<KeyDiagnostic>,
    event_log: &Sender<String>,
    limiter: &mut RateLimiter,
    now_ms: u64,
) {
    while let Ok(diagnostic) = diagnostics.try_recv() {
        if !limiter.allow(now_ms) {
            continue;
        }
        let foreground = foreground_process_name().unwrap_or_else(|| "<unknown>".to_string());
        let _ = event_log.send(format_key_line(&diagnostic, &foreground));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mixer_input::HeldModifiers;

    fn diagnostic(
        vk: u32,
        down: bool,
        injected: bool,
        mods: HeldModifiers,
        action: KeyAction,
    ) -> KeyDiagnostic {
        KeyDiagnostic {
            vk,
            down,
            injected,
            mods,
            action,
        }
    }

    const NO_MODS: HeldModifiers = HeldModifiers {
        ctrl: false,
        alt: false,
        shift: false,
        win: false,
    };

    #[test]
    fn rate_limiter_allows_twenty_lines_per_window() {
        let mut limiter = RateLimiter::default();
        for index in 0..MAX_LINES {
            assert!(limiter.allow(u64::from(index)), "line {index} should pass");
        }
        for now in [20u64, 5_000, WINDOW_MS - 1] {
            assert!(!limiter.allow(now), "line {now} exceeds the window");
        }
    }

    #[test]
    fn rate_limiter_resets_at_the_next_window() {
        let mut limiter = RateLimiter::default();
        for _ in 0..MAX_LINES {
            assert!(limiter.allow(0));
        }
        assert!(!limiter.allow(WINDOW_MS - 1));
        assert!(
            limiter.allow(WINDOW_MS),
            "a new window starts a fresh count"
        );
        for _ in 1..MAX_LINES {
            assert!(limiter.allow(WINDOW_MS));
        }
        assert!(!limiter.allow(WINDOW_MS));
    }

    #[test]
    fn formats_a_swallowed_key_down() {
        let line = format_key_line(
            &diagnostic(0xAF, true, false, NO_MODS, KeyAction::Swallowed),
            "chrome.exe",
        );
        assert_eq!(
            line,
            "key: vk=0xAF down injected=false mods=- fg=chrome.exe -> swallowed"
        );
    }

    #[test]
    fn formats_a_passed_key_up() {
        let line = format_key_line(
            &diagnostic(0xAE, false, true, NO_MODS, KeyAction::Passed),
            "game.exe",
        );
        assert_eq!(
            line,
            "key: vk=0xAE up injected=true mods=- fg=game.exe -> passed"
        );
    }

    #[test]
    fn formats_held_modifiers() {
        let mods = HeldModifiers {
            ctrl: false,
            alt: false,
            shift: true,
            win: false,
        };
        let line = format_key_line(
            &diagnostic(0xAF, true, true, mods, KeyAction::Swallowed),
            "game.exe",
        );
        assert_eq!(
            line,
            "key: vk=0xAF down injected=true mods=s fg=game.exe -> swallowed"
        );
    }

    #[test]
    fn formats_a_lock_busy_pass() {
        let line = format_key_line(
            &diagnostic(0xAF, true, false, NO_MODS, KeyAction::PassedLockBusy),
            "game.exe",
        );
        assert_eq!(
            line,
            "key: vk=0xAF down injected=false mods=- fg=game.exe -> passed (lock busy)"
        );
    }

    #[test]
    fn lag_reporter_ignores_lag_at_or_below_the_threshold() {
        let mut reporter = LagReporter::default();
        assert_eq!(reporter.report(0, 1, 0), None);
        assert_eq!(
            reporter.report(LAG_REPORT_THRESHOLD_MS, 1, 0),
            None,
            "exactly 100 ms is not above the threshold"
        );
        assert_eq!(
            reporter.report(LAG_REPORT_THRESHOLD_MS + 1, 1, 0),
            Some("hook lag: max 101 ms over last 1 events".to_string())
        );
    }

    #[test]
    fn lag_reporter_reports_the_maximum_over_the_event_count() {
        let mut reporter = LagReporter::default();
        assert_eq!(
            reporter.report(250, 17, 1_000),
            Some("hook lag: max 250 ms over last 17 events".to_string())
        );
    }

    #[test]
    fn lag_reporter_rate_limits_to_one_line_per_ten_seconds() {
        let mut reporter = LagReporter::default();
        assert!(reporter.report(500, 3, 1_000).is_some());

        assert_eq!(reporter.report(900, 4, 5_000), None);
        assert_eq!(
            reporter.report(900, 4, LAG_REPORT_INTERVAL_MS + 999),
            None,
            "9.999 s after the previous report is still inside the window"
        );
        assert!(
            reporter
                .report(900, 4, 1_000 + LAG_REPORT_INTERVAL_MS)
                .is_some(),
            "the next window allows a new line"
        );
    }

    #[test]
    fn lag_reporter_does_not_consume_the_interval_for_a_low_sample() {
        let mut reporter = LagReporter::default();
        assert_eq!(reporter.report(10, 2, 0), None);
        assert!(
            reporter.report(200, 2, 1).is_some(),
            "a low sample must not start the rate-limit window"
        );
    }

    #[test]
    fn formats_an_ignored_event_and_unknown_foreground() {
        let line = format_key_line(
            &diagnostic(0x7C, true, true, NO_MODS, KeyAction::Ignored),
            "<unknown>",
        );
        assert_eq!(
            line,
            "key: vk=0x7C down injected=true mods=- fg=<unknown> -> ignored"
        );
    }
}
