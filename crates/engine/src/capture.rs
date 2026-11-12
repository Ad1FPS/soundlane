//! Pending key-capture state machine.
//!
//! This is deliberately free of Windows calls: the worker loop feeds it a
//! monotonic millisecond clock and the sender of the UI's reply channel. The
//! state machine guarantees that every accepted capture request receives
//! exactly one reply: `Some(combo)` on a key press and `None` on cancellation,
//! timeout, replacement by a newer request, or worker shutdown.

use std::sync::mpsc::Sender;

use mixer_input::KeyCombo;

/// How long a capture stays pending without a key press, in milliseconds.
pub(crate) const CAPTURE_TIMEOUT_MS: u64 = 10_000;

struct PendingCapture {
    sender: Sender<Option<KeyCombo>>,
    /// Absolute worker clock value at which the capture times out.
    deadline_ms: u64,
}

/// The worker's pending-capture state.
#[derive(Default)]
pub(crate) struct CaptureState {
    pending: Option<PendingCapture>,
}

impl CaptureState {
    /// Starts a capture, cancelling any request that was already pending.
    ///
    /// A second request therefore always wins: the first sender receives
    /// `None` before the new deadline is recorded.
    pub(crate) fn begin(&mut self, sender: Sender<Option<KeyCombo>>, now_ms: u64) {
        self.cancel();
        self.pending = Some(PendingCapture {
            sender,
            deadline_ms: now_ms.saturating_add(CAPTURE_TIMEOUT_MS),
        });
    }

    /// Whether a capture is currently waiting for a key.
    pub(crate) fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Completes the pending capture with the key that was pressed.
    ///
    /// Returns whether a request was pending.
    pub(crate) fn complete(&mut self, combo: KeyCombo) -> bool {
        self.finish(Some(combo))
    }

    /// Cancels the pending capture with `None`.
    ///
    /// Returns whether a request was pending.
    pub(crate) fn cancel(&mut self) -> bool {
        self.finish(None)
    }

    /// Cancels the pending capture when the fake clock reached its deadline.
    ///
    /// Returns whether this call ended a capture.
    pub(crate) fn expire(&mut self, now_ms: u64) -> bool {
        let due = self
            .pending
            .as_ref()
            .is_some_and(|pending| now_ms >= pending.deadline_ms);
        due && self.cancel()
    }

    fn finish(&mut self, reply: Option<KeyCombo>) -> bool {
        match self.pending.take() {
            Some(pending) => {
                // The UI thread may already be gone; a failed send is fine.
                let _ = pending.sender.send(reply);
                true
            }
            None => false,
        }
    }
}

impl Drop for CaptureState {
    fn drop(&mut self) {
        // A stopping worker must not leave a UI thread waiting forever.
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver};

    use super::*;

    fn request() -> (Sender<Option<KeyCombo>>, Receiver<Option<KeyCombo>>) {
        mpsc::channel()
    }

    fn combo(text: &str) -> KeyCombo {
        KeyCombo::parse(text).unwrap_or_else(|| panic!("{text} should parse"))
    }

    #[test]
    fn capture_completes_with_the_pressed_key() {
        let mut state = CaptureState::default();
        let (sender, receiver) = request();

        state.begin(sender, 0);
        assert!(state.is_pending());
        assert!(state.complete(combo("Ctrl+Alt+G")));

        assert!(!state.is_pending());
        assert_eq!(receiver.try_recv(), Ok(Some(combo("Ctrl+Alt+G"))));
        assert_eq!(receiver.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn cancel_sends_none() {
        let mut state = CaptureState::default();
        let (sender, receiver) = request();

        state.begin(sender, 100);
        assert!(state.cancel());

        assert!(!state.is_pending());
        assert_eq!(receiver.try_recv(), Ok(None));
        assert!(!state.cancel(), "a second cancel has nothing to send");
    }

    #[test]
    fn capture_times_out_after_ten_seconds() {
        let mut state = CaptureState::default();
        let (sender, receiver) = request();

        state.begin(sender, 5_000);
        assert!(!state.expire(14_999), "one millisecond before the deadline");
        assert!(state.is_pending());

        assert!(state.expire(15_000));
        assert!(!state.is_pending());
        assert_eq!(receiver.try_recv(), Ok(None));
    }

    #[test]
    fn a_second_begin_cancels_the_first() {
        let mut state = CaptureState::default();
        let (first_sender, first_receiver) = request();
        let (second_sender, second_receiver) = request();

        state.begin(first_sender, 0);
        state.begin(second_sender, 10);

        assert_eq!(first_receiver.try_recv(), Ok(None));
        assert!(state.is_pending());

        assert!(state.complete(combo("F13")));
        assert_eq!(second_receiver.try_recv(), Ok(Some(combo("F13"))));
    }

    #[test]
    fn expiry_fires_only_once() {
        let mut state = CaptureState::default();
        let (sender, receiver) = request();

        state.begin(sender, 0);
        assert!(state.expire(CAPTURE_TIMEOUT_MS));
        assert!(!state.expire(CAPTURE_TIMEOUT_MS + 1));

        assert_eq!(receiver.try_recv(), Ok(None));
        assert_eq!(receiver.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn completing_without_a_pending_capture_does_nothing() {
        let mut state = CaptureState::default();

        assert!(!state.complete(combo("F13")));
        assert!(!state.is_pending());
        assert!(!state.expire(CAPTURE_TIMEOUT_MS));
    }

    #[test]
    fn dropping_a_pending_capture_sends_none() {
        let (sender, receiver) = request();

        {
            let mut state = CaptureState::default();
            state.begin(sender, 0);
        }

        assert_eq!(receiver.try_recv(), Ok(None));
    }
}
