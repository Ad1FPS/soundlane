//! Scheduling policy for periodic update checks.

/// Check for updates once per day.
pub const DAILY: u64 = 86_400;

/// Decide whether an update check is due.
///
/// A missing timestamp is always due. A clock that moved backwards is treated
/// as due rather than suppressing checks until the clock catches up.
pub fn should_check(last_checked_unix: Option<u64>, now_unix: u64, interval_secs: u64) -> bool {
    match last_checked_unix {
        None => true,
        Some(last) => now_unix < last || now_unix.saturating_sub(last) >= interval_secs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_checked_is_due() {
        assert!(should_check(None, 1_000, DAILY));
    }

    #[test]
    fn due_before_interval_does_not_elapse() {
        assert!(!should_check(Some(1_000), 1_000 + DAILY - 1, DAILY));
    }

    #[test]
    fn due_exactly_at_interval() {
        assert!(should_check(Some(1_000), 1_000 + DAILY, DAILY));
    }

    #[test]
    fn due_after_interval() {
        assert!(should_check(Some(1_000), 1_000 + DAILY * 2, DAILY));
    }

    #[test]
    fn clock_going_backwards_is_due() {
        assert!(should_check(Some(10_000), 9_999, DAILY));
    }

    #[test]
    fn zero_interval_is_always_due() {
        assert!(should_check(Some(1_000), 1_000, 0));
    }

    #[test]
    fn daily_is_one_day() {
        assert_eq!(DAILY, 24 * 60 * 60);
    }
}
