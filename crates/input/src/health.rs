//! Pure hook-health state machine.
//!
//! The engine cannot tell a working hook from one whose callback never runs by
//! watching real key events alone: silence is ambiguous. Instead it injects a
//! harmless probe key and waits for the hook callback to acknowledge it. This
//! module contains only that decision logic, with time passed in explicitly, so
//! every transition is unit tested without touching Windows.

/// How long the hook has to acknowledge a probe before it is considered dead.
pub const PROBE_TIMEOUT_MS: u64 = 1_000;

/// How often a healthy (or unhealthy) hook is probed again.
pub const PROBE_INTERVAL_MS: u64 = 60_000;

/// Maximum age of a hook thread before it is proactively reinstalled.
pub const HOOK_MAX_AGE_MS: u64 = 6 * 60 * 60 * 1_000;

/// Why a hook should be uninstalled and installed again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReinstallReason {
    /// The health probe timed out because the callback is not receiving.
    NotReceiving,
    /// The hook thread has been alive for longer than [`HOOK_MAX_AGE_MS`].
    Age,
}

impl ReinstallReason {
    /// Short, stable label used in the `hook reinstalled (reason)` log line.
    pub fn label(self) -> &'static str {
        match self {
            Self::NotReceiving => "not receiving",
            Self::Age => "age",
        }
    }
}

/// Decides whether the hook should be reinstalled at `age_ms` after installation.
///
/// A failed install is never reinstalled here: there is no hook to replace, and
/// the host keeps running without one. `Unknown` and `Active` are healthy, and a
/// young hook is left alone even when a probe is still pending.
pub fn reinstall_reason(state: HookState, age_ms: u64) -> Option<ReinstallReason> {
    if state == HookState::InstallFailed {
        // There is no hook to replace; the host keeps running without one.
        return None;
    }
    if state == HookState::NotReceiving {
        Some(ReinstallReason::NotReceiving)
    } else if age_ms > HOOK_MAX_AGE_MS {
        Some(ReinstallReason::Age)
    } else {
        None
    }
}

/// Minimum gap between probes started by a snapshot request.
///
/// A snapshot is a cheap additional trigger, so it must not turn a busy UI into
/// a probe flood; half an interval still catches a hook that died just after a
/// regular probe.
const SNAPSHOT_PROBE_MIN_GAP_MS: u64 = PROBE_INTERVAL_MS / 2;

/// Whether the keyboard hook is known to receive key events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HookState {
    /// No probe has completed yet, or the probe itself could not be injected.
    #[default]
    Unknown,
    /// A probe was received by the hook callback, so capture is working.
    Active,
    /// A probe was injected but the hook callback never saw it.
    NotReceiving,
    /// The low-level hook could not be installed at all.
    InstallFailed,
}

impl HookState {
    /// Human-readable label used in logs and diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Active => "active",
            Self::NotReceiving => "not receiving",
            Self::InstallFailed => "install failed",
        }
    }
}

/// Tracks probe timing and decides when to probe and what the result means.
#[derive(Debug, Clone)]
pub struct HookHealth {
    state: HookState,
    /// Start time of the probe currently waiting for an acknowledgement.
    pending_since: Option<u64>,
    /// Start time of the most recent probe, successful or not.
    last_probe_at: Option<u64>,
    /// Most recent real (non-probe) key event seen by the hook.
    last_real_key_at: Option<u64>,
    /// A snapshot was requested while the hook had been quiet for a while.
    snapshot_probe_requested: bool,
}

impl HookHealth {
    /// Creates the state after the hook was installed successfully.
    pub fn installed() -> Self {
        Self::with_state(HookState::Unknown)
    }

    /// Creates the state for a hook that could not be installed.
    pub fn install_failed() -> Self {
        Self::with_state(HookState::InstallFailed)
    }

    fn with_state(state: HookState) -> Self {
        Self {
            state,
            pending_since: None,
            last_probe_at: None,
            last_real_key_at: None,
            snapshot_probe_requested: false,
        }
    }

    /// Current hook state.
    pub fn state(&self) -> HookState {
        self.state
    }

    /// Whether a probe is currently waiting for its one-second timeout.
    pub fn probe_pending(&self) -> bool {
        self.pending_since.is_some()
    }

    /// Whether the hook has been quiet long enough for a snapshot to justify a
    /// probe.
    fn quiet_for(&self, now: u64) -> bool {
        self.last_real_key_at
            .is_none_or(|at| now.saturating_sub(at) > PROBE_INTERVAL_MS)
    }

    /// Whether a new probe may be started at `now`.
    ///
    /// The first probe is always due. Afterwards one is due every
    /// [`PROBE_INTERVAL_MS`], or after a snapshot request when no real key has
    /// been seen for that long (with a small debounce). No probe is started
    /// while another one is pending, and an uninstalled hook is never probed.
    pub fn probe_due(&self, now: u64) -> bool {
        if self.state == HookState::InstallFailed || self.pending_since.is_some() {
            return false;
        }
        let interval_due = self
            .last_probe_at
            .is_none_or(|at| now.saturating_sub(at) >= PROBE_INTERVAL_MS);
        if interval_due {
            return true;
        }
        self.snapshot_probe_requested
            && self.quiet_for(now)
            && self
                .last_probe_at
                .is_none_or(|at| now.saturating_sub(at) >= SNAPSHOT_PROBE_MIN_GAP_MS)
    }

    /// Starts a probe if [`HookHealth::probe_due`] allows it.
    ///
    /// Returns whether a probe was started; the caller must then inject it.
    pub fn begin_probe(&mut self, now: u64) -> bool {
        if !self.probe_due(now) {
            return false;
        }
        self.pending_since = Some(now);
        self.last_probe_at = Some(now);
        self.snapshot_probe_requested = false;
        true
    }

    /// Records that SendInput refused to inject the probe.
    ///
    /// The hook cannot be judged either way, so the state becomes `Unknown`
    /// (which must not raise a warning) and the next attempt waits a full
    /// interval instead of spinning.
    pub fn probe_send_failed(&mut self, now: u64) {
        self.pending_since = None;
        self.last_probe_at = Some(now);
        self.snapshot_probe_requested = false;
        self.state = HookState::Unknown;
    }

    /// Records that the hook callback saw the injected probe.
    pub fn probe_seen(&mut self) {
        self.pending_since = None;
        if self.state != HookState::InstallFailed {
            self.state = HookState::Active;
        }
    }

    /// Marks a pending probe as `NotReceiving` once its timeout has elapsed.
    pub fn check_timeout(&mut self, now: u64) {
        let Some(started) = self.pending_since else {
            return;
        };
        if now.saturating_sub(started) >= PROBE_TIMEOUT_MS {
            self.pending_since = None;
            self.state = HookState::NotReceiving;
        }
    }

    /// Records a real key event, which proves the hook is receiving.
    pub fn on_real_key(&mut self, now: u64) {
        self.last_real_key_at = Some(now);
        if self.state != HookState::InstallFailed {
            // A real event is stronger evidence than a missed probe.
            self.pending_since = None;
            self.state = HookState::Active;
        }
    }

    /// Notes that the engine produced a snapshot; a later quiet snapshot may
    /// trigger a probe even between the regular interval ticks.
    pub fn note_snapshot_request(&mut self, now: u64) {
        if self.quiet_for(now) {
            self.snapshot_probe_requested = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_hook_starts_unknown_and_needs_a_probe() {
        let health = HookHealth::installed();
        assert_eq!(health.state(), HookState::Unknown);
        assert!(health.probe_due(0));
        assert!(!health.probe_pending());
    }

    #[test]
    fn probe_seen_marks_the_hook_active() {
        let mut health = HookHealth::installed();
        assert!(health.begin_probe(0));
        assert!(health.probe_pending());
        assert!(!health.probe_due(0), "a pending probe is not restarted");

        health.probe_seen();

        assert_eq!(health.state(), HookState::Active);
        assert!(!health.probe_pending());
        assert!(!health.probe_due(1_000), "no new probe before the interval");
    }

    #[test]
    fn missing_probe_times_out_to_not_receiving() {
        let mut health = HookHealth::installed();
        assert!(health.begin_probe(0));

        health.check_timeout(999);
        assert_eq!(health.state(), HookState::Unknown);
        assert!(health.probe_pending());

        health.check_timeout(PROBE_TIMEOUT_MS);
        assert_eq!(health.state(), HookState::NotReceiving);
        assert!(!health.probe_pending());
    }

    #[test]
    fn a_seen_probe_does_not_time_out_afterwards() {
        let mut health = HookHealth::installed();
        assert!(health.begin_probe(0));
        health.probe_seen();

        health.check_timeout(PROBE_TIMEOUT_MS + 5_000);

        assert_eq!(health.state(), HookState::Active);
    }

    #[test]
    fn install_failure_is_reported_and_never_probed() {
        let mut health = HookHealth::install_failed();
        assert_eq!(health.state(), HookState::InstallFailed);
        assert!(!health.probe_due(0));
        assert!(!health.begin_probe(0));
        health.probe_seen();
        assert_eq!(
            health.state(),
            HookState::InstallFailed,
            "a probe acknowledgement cannot revive a hook that was never installed"
        );
    }

    #[test]
    fn not_receiving_recovers_when_a_later_probe_is_seen() {
        let mut health = HookHealth::installed();
        assert!(health.begin_probe(0));
        health.check_timeout(PROBE_TIMEOUT_MS);
        assert_eq!(health.state(), HookState::NotReceiving);

        // The next regular probe is due one interval after the failed one.
        assert!(!health.probe_due(PROBE_INTERVAL_MS - 1));
        assert!(health.begin_probe(PROBE_INTERVAL_MS));
        health.probe_seen();

        assert_eq!(health.state(), HookState::Active);
    }

    #[test]
    fn a_real_key_event_proves_the_hook_is_active() {
        let mut health = HookHealth::installed();
        assert!(health.begin_probe(0));
        health.on_real_key(10);
        assert_eq!(health.state(), HookState::Active);
        assert!(!health.probe_pending());
        assert!(!health.probe_due(10));
    }

    #[test]
    fn refused_send_input_stays_unknown_without_warning_then_retries() {
        let mut health = HookHealth::installed();
        assert!(health.begin_probe(0));
        health.probe_send_failed(5);

        assert_eq!(health.state(), HookState::Unknown);
        assert!(!health.probe_pending());
        assert!(!health.probe_due(PROBE_INTERVAL_MS - 1));
        assert!(health.probe_due(PROBE_INTERVAL_MS + 5));
    }

    #[test]
    fn snapshot_requests_probe_again_after_a_quiet_minute() {
        let mut health = HookHealth::installed();
        assert!(health.begin_probe(0));
        health.probe_seen();
        assert_eq!(health.state(), HookState::Active);

        // No real key for a while, but the regular interval is not due yet; a
        // snapshot request after half an interval may still probe.
        assert!(!health.probe_due(1_000));
        health.note_snapshot_request(SNAPSHOT_PROBE_MIN_GAP_MS);
        assert!(health.probe_due(SNAPSHOT_PROBE_MIN_GAP_MS));

        // A real key resets the quiet period, so a later snapshot is ignored.
        health.on_real_key(40_000);
        health.note_snapshot_request(45_000);
        assert!(!health.probe_due(45_000));
    }

    #[test]
    fn reinstall_is_requested_when_the_probe_is_not_receiving() {
        assert_eq!(
            reinstall_reason(HookState::NotReceiving, 0),
            Some(ReinstallReason::NotReceiving)
        );
        assert_eq!(
            reinstall_reason(HookState::NotReceiving, HOOK_MAX_AGE_MS - 1)
                .map(ReinstallReason::label),
            Some("not receiving"),
            "a dead hook wins over the age rule"
        );
    }

    #[test]
    fn reinstall_is_requested_after_six_hours() {
        assert_eq!(
            reinstall_reason(HookState::Active, HOOK_MAX_AGE_MS),
            None,
            "the age must be strictly greater than six hours"
        );
        assert_eq!(
            reinstall_reason(HookState::Active, HOOK_MAX_AGE_MS + 1),
            Some(ReinstallReason::Age)
        );
        assert_eq!(
            reinstall_reason(HookState::Unknown, HOOK_MAX_AGE_MS + 1),
            Some(ReinstallReason::Age)
        );
    }

    #[test]
    fn healthy_or_uninstalled_hooks_are_not_reinstalled() {
        for state in [
            HookState::Active,
            HookState::Unknown,
            HookState::InstallFailed,
        ] {
            assert_eq!(reinstall_reason(state, 0), None);
            assert_eq!(reinstall_reason(state, HOOK_MAX_AGE_MS), None);
            assert_eq!(
                reinstall_reason(state, HOOK_MAX_AGE_MS + 1),
                (state != HookState::InstallFailed).then_some(ReinstallReason::Age)
            );
        }
    }

    #[test]
    fn reinstall_reason_labels_are_stable() {
        assert_eq!(ReinstallReason::NotReceiving.label(), "not receiving");
        assert_eq!(ReinstallReason::Age.label(), "age");
    }
}
