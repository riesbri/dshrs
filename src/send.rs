//! Request send state shared by a caller and the writer that transmits it.
//!
//! One request is queued once and moves once: to **started** at the writer's
//! first-write boundary or to **cancelled** by its owner or deadline. Both
//! moves are compare-and-swaps from *queued*, so exactly one wins. The bridge
//! claims just before writing; the SDK gates the first nonblocking write
//! against cancellation and claims only if it transfers a byte.
//!
//! The caller's [`SendHandle`] cancels on drop; the writer's [`SendState`]
//! claims a request once.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::Instant,
};

const QUEUED: u8 = 0;
const STARTED: u8 = 1;
const CANCELLED: u8 = 2;

/// The writer's end of one queued request.
pub struct SendState(Arc<AtomicU8>);

impl SendState {
    /// Creates the queued state and the caller's handle.
    pub fn queued() -> (Self, SendHandle) {
        let state = Arc::new(AtomicU8::new(QUEUED));
        (Self(Arc::clone(&state)), SendHandle(state))
    }

    /// Used by the SDK writer under its first-write/cancellation gate.
    pub(crate) fn is_queued(&self) -> bool {
        self.0.load(Ordering::Acquire) == QUEUED
    }

    /// Withdraws an unstarted frame without needing its caller's handle.
    pub(crate) fn withdraw(&self) {
        let _ = self
            .0
            .compare_exchange(QUEUED, CANCELLED, Ordering::AcqRel, Ordering::Acquire);
    }

    /// Claims the request at the first-write boundary, withdrawing it instead
    /// if its owner's deadline has passed. `true` means it may now be written
    /// and may reach Harness; `false` that it was cancelled or is overdue,
    /// and must not be written.
    pub fn claim(&self, deadline: Option<Instant>) -> bool {
        let next = if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            CANCELLED
        } else {
            STARTED
        };
        self.0
            .compare_exchange(QUEUED, next, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
            && next == STARTED
    }
}

/// The caller's hold on one queued request. Its state moves once, from
/// queued to started (by the writer, just before the first byte) or to
/// cancelled (by the caller). Whichever compare-and-swap wins decides: a
/// cancelled request is never written, and a started one may have reached
/// Harness. Dropping the handle cancels, so any request whose owner forgets
/// it (expiry, a session change, a superseded read, retirement) can no
/// longer begin transmission.
pub struct SendHandle(Arc<AtomicU8>);

impl SendHandle {
    /// Withdraws the request unless the writer has begun it. `true` means it
    /// was not sent and never will be; `false` that it may have been.
    pub fn cancel(&self) -> bool {
        match self
            .0
            .compare_exchange(QUEUED, CANCELLED, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => true,
            Err(state) => state == CANCELLED,
        }
    }
}

impl Drop for SendHandle {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn cancelling_before_the_writer_claims_never_sends() {
        let (state, handle) = SendState::queued();
        assert!(handle.cancel());
        assert!(!state.claim(None), "a cancelled request cannot begin");
        assert!(
            handle.cancel(),
            "cancelling again is still definitely unsent"
        );
    }

    #[test]
    fn dropping_the_handle_cancels() {
        let (state, handle) = SendState::queued();
        drop(handle);
        assert!(!state.claim(None));
    }

    #[test]
    fn a_claimed_request_may_have_been_sent() {
        let (state, handle) = SendState::queued();
        assert!(state.claim(None));
        assert!(!handle.cancel(), "the writer won the transition");
        assert!(!state.claim(None), "a request is claimed only once");
    }

    #[test]
    fn an_overdue_request_is_withdrawn_unsent() {
        let (state, handle) = SendState::queued();
        assert!(
            !state.claim(Some(Instant::now())),
            "an overdue request cannot begin"
        );
        assert!(handle.cancel(), "the writer withdrew it unsent");
    }

    #[test]
    fn a_future_deadline_still_begins() {
        let (state, handle) = SendState::queued();
        assert!(state.claim(Some(Instant::now() + Duration::from_secs(60))));
        assert!(!handle.cancel());
    }
}
