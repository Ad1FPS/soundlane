//! Queue of short user-visible status messages.
//!
//! UI code and background helpers can push a message from any thread; the
//! window's event pump drains the queue and writes it into the existing status
//! strip. Identical messages are dropped when they arrive within five seconds
//! of each other, so a repeatedly failing save cannot spam the UI.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Minimum interval before the same message may be shown again.
pub const DEDUPE_WINDOW: Duration = Duration::from_secs(5);

#[derive(Default)]
struct StatusBuffer {
    last: Option<(String, Instant)>,
    pending: Vec<String>,
}

impl StatusBuffer {
    fn push_at(&mut self, message: String, now: Instant) -> bool {
        if let Some((last, at)) = &self.last {
            if last == &message && now.saturating_duration_since(*at) < DEDUPE_WINDOW {
                return false;
            }
        }
        self.last = Some((message.clone(), now));
        self.pending.push(message);
        true
    }

    fn drain(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending)
    }
}

static STATUS: Mutex<StatusBuffer> = Mutex::new(StatusBuffer {
    last: None,
    pending: Vec::new(),
});

/// Queues a short status message for the status strip.
pub fn push(message: impl Into<String>) {
    let message = message.into();
    if message.trim().is_empty() {
        return;
    }
    let mut buffer = STATUS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    buffer.push_at(message, Instant::now());
}

/// Takes every queued message, in arrival order.
pub fn drain() -> Vec<String> {
    let mut buffer = STATUS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    buffer.drain()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_message_is_queued() {
        let mut buffer = StatusBuffer::default();
        assert!(buffer.push_at("hello".to_string(), Instant::now()));
        assert_eq!(buffer.drain(), vec!["hello".to_string()]);
        assert!(buffer.drain().is_empty());
    }

    #[test]
    fn identical_messages_within_five_seconds_are_dropped() {
        let mut buffer = StatusBuffer::default();
        let start = Instant::now();
        assert!(buffer.push_at("same".to_string(), start));
        assert!(!buffer.push_at("same".to_string(), start + Duration::from_secs(4)));
        assert_eq!(buffer.drain(), vec!["same".to_string()]);
    }

    #[test]
    fn identical_message_is_allowed_after_the_window() {
        let mut buffer = StatusBuffer::default();
        let start = Instant::now();
        assert!(buffer.push_at("same".to_string(), start));
        assert!(buffer.push_at("same".to_string(), start + DEDUPE_WINDOW));
        assert_eq!(buffer.drain().len(), 2);
    }

    #[test]
    fn different_messages_are_always_queued() {
        let mut buffer = StatusBuffer::default();
        let start = Instant::now();
        assert!(buffer.push_at("first".to_string(), start));
        assert!(buffer.push_at("second".to_string(), start));
        assert!(buffer.push_at("first".to_string(), start));
        assert_eq!(
            buffer.drain(),
            vec![
                "first".to_string(),
                "second".to_string(),
                "first".to_string()
            ]
        );
    }
}
