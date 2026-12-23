//! How the event loop sleeps until there is work.
//!
//! Every source of work other than timers already lives on a thread: the SDK
//! and bridge readers, catalog jobs, the voice worker, signals, and terminal
//! input (see `input`). Each one either sends its data on this channel
//! (terminal input, which must keep its order) or keeps its own queue and
//! rings the doorbell. The loop blocks in `Wakeups::wait` until a message
//! arrives or its next deadline passes; it never polls on a fixed period.
//!
//! The doorbell coalesces: while a ring is pending, further rings are free,
//! so a fast stream costs one message per loop turn, not one per frame. The
//! loop clears the pending flag (`rearm`) before draining the queues, so data
//! queued after that always rings again and is never left waiting.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel},
    },
    time::{Duration, Instant},
};

/// Below this, the last stretch of a timed wait is waited in one piece.
const SETTLE: Duration = Duration::from_millis(1);

/// Messages that wake the event loop.
#[derive(Debug)]
pub enum Wake {
    /// A terminal event with its read time, before any render/queue delay.
    Input(crossterm::event::Event, Instant),
    /// Terminal input ended: hang-up or EOF (`None`), or a read error.
    InputEnd(Option<std::io::Error>),
    /// Some source has data or state for the loop to collect.
    Ready,
}

/// Room for a burst of terminal input. When full, the input thread blocks
/// and the terminal itself buffers, so nothing is dropped.
const CAPACITY: usize = 1024;

/// Rings the doorbell. Cheap, never blocks, and safe to call from any thread.
#[derive(Clone)]
pub struct Waker {
    tx: Option<SyncSender<Wake>>,
    pending: Arc<AtomicBool>,
}

impl Waker {
    /// A waker that wakes nothing, for tests without an event loop.
    #[cfg(test)]
    pub fn detached() -> Self {
        Self {
            tx: None,
            pending: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn ring(&self) {
        let Some(tx) = &self.tx else { return };
        if !self.pending.swap(true, Ordering::AcqRel) {
            // A full channel already guarantees a wakeup, and the loop drains
            // every queue on each turn, so a dropped ring loses nothing.
            if let Err(TrySendError::Disconnected(_)) = tx.try_send(Wake::Ready) {
                self.pending.store(false, Ordering::Release);
            }
        }
    }
}

/// The event loop's end.
pub struct Wakeups {
    rx: Receiver<Wake>,
    pending: Arc<AtomicBool>,
}

/// The loop's receiver, a doorbell for background producers, and a sender
/// for terminal input (which must not be coalesced or dropped).
pub fn channel() -> (Wakeups, Waker, SyncSender<Wake>) {
    let (tx, rx) = sync_channel(CAPACITY);
    let pending = Arc::new(AtomicBool::new(false));
    (
        Wakeups {
            rx,
            pending: Arc::clone(&pending),
        },
        Waker {
            tx: Some(tx.clone()),
            pending,
        },
        tx,
    )
}

impl Wakeups {
    /// Blocks until a message arrives or `deadline` passes (`None` waits for
    /// a message only). `None` on timeout.
    pub fn wait(&self, deadline: Option<Instant>) -> Option<Wake> {
        match deadline {
            None => self.rx.recv().ok(),
            Some(deadline) => {
                let timeout = deadline.saturating_duration_since(Instant::now());
                self.rx.recv_timeout(timeout).ok()
            }
        }
    }

    /// Like `wait`, but a timeout ends within a fraction of a millisecond of
    /// `deadline`, never before it. For animation frames only. As with
    /// `wait`, a deadline that has passed, before or between the steps,
    /// still delivers a message that is already queued.
    ///
    /// The OS may stretch a timed wait: macOS adds a quarter of its length,
    /// up to about 5 ms, so a 16 ms frame arrived 3–4 ms late and a glide's
    /// frames landed unevenly. Waiting three quarters of what remains, then
    /// the rest, costs two or three extra wakeups per frame; a message ends
    /// any step at once.
    pub fn wait_precisely(&self, deadline: Instant) -> Option<Wake> {
        loop {
            let rest = deadline.saturating_duration_since(Instant::now());
            if rest.is_zero() {
                return self.rx.try_recv().ok();
            }
            let step = if rest > SETTLE {
                rest.mul_f64(0.75)
            } else {
                rest
            };
            match self.rx.recv_timeout(step) {
                Ok(wake) => return Some(wake),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    /// The next message, if one is already waiting.
    #[cfg(test)]
    pub fn try_next(&self) -> Option<Wake> {
        self.rx.try_recv().ok()
    }

    /// Call before draining the queues the doorbell stands for: anything
    /// queued from now on rings again.
    pub fn rearm(&self) {
        self.pending.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{thread, time::Duration};

    #[test]
    fn rings_coalesce_until_rearmed() {
        let (wakeups, waker, _input) = channel();
        for _ in 0..100 {
            waker.ring();
        }
        assert!(matches!(wakeups.try_next(), Some(Wake::Ready)));
        assert!(wakeups.try_next().is_none(), "one message for many rings");
        // Not rearmed: still coalesced.
        waker.ring();
        assert!(wakeups.try_next().is_none());
        wakeups.rearm();
        waker.ring();
        assert!(matches!(wakeups.try_next(), Some(Wake::Ready)));
    }

    #[test]
    fn a_ring_from_another_thread_ends_an_unbounded_wait() {
        let (wakeups, waker, _input) = channel();
        let ringer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            waker.ring();
        });
        let started = Instant::now();
        assert!(matches!(wakeups.wait(None), Some(Wake::Ready)));
        assert!(started.elapsed() >= Duration::from_millis(25));
        ringer.join().unwrap();
    }

    #[test]
    fn deadlines_end_a_wait_without_a_message() {
        let (wakeups, _waker, _input) = channel();
        let deadline = Instant::now() + Duration::from_millis(20);
        assert!(wakeups.wait(Some(deadline)).is_none());
        assert!(Instant::now() >= deadline);
        // A deadline in the past returns at once.
        assert!(
            wakeups
                .wait(Some(Instant::now() - Duration::from_secs(1)))
                .is_none()
        );
    }

    #[test]
    fn a_ring_ends_a_precise_wait_at_once() {
        let (wakeups, waker, _input) = channel();
        let ringer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            waker.ring();
        });
        let start = Instant::now();
        let woke = wakeups.wait_precisely(start + Duration::from_secs(5));
        assert!(matches!(woke, Some(Wake::Ready)));
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "{:?}",
            start.elapsed()
        );
        ringer.join().unwrap();
    }

    #[test]
    fn an_expired_deadline_still_delivers_queued_input_and_rings() {
        use crossterm::event::{Event, KeyCode, KeyEvent};
        let (wakeups, waker, input) = channel();
        let past = Instant::now() - Duration::from_millis(5);
        let key = Event::Key(KeyEvent::from(KeyCode::Char('a')));
        input.send(Wake::Input(key.clone(), past)).unwrap();
        for wait in [
            Wakeups::wait as fn(&Wakeups, Option<Instant>) -> Option<Wake>,
            |wakeups, deadline| wakeups.wait_precisely(deadline.unwrap()),
        ] {
            assert!(
                matches!(wait(&wakeups, Some(past)), Some(Wake::Input(event, _)) if event == key)
            );
            input.send(Wake::Input(key.clone(), past)).unwrap();
        }
        assert!(matches!(
            wakeups.wait_precisely(Instant::now()),
            Some(Wake::Input(..))
        ));
        waker.ring();
        assert!(matches!(wakeups.wait_precisely(past), Some(Wake::Ready)));
        // Nothing queued: an expired deadline returns at once.
        assert!(wakeups.wait_precisely(past).is_none());
    }

    #[test]
    fn precise_waits_never_end_before_their_deadline() {
        let (wakeups, _waker, _input) = channel();
        for millis in [1, 3, 9] {
            let deadline = Instant::now() + Duration::from_millis(millis);
            assert!(wakeups.wait_precisely(deadline).is_none());
            assert!(Instant::now() >= deadline);
        }
    }

    /// A measurement, not a guarantee: host load can delay any wakeup, so it
    /// is not part of the regular suite. Run with
    /// `cargo test --release -- --ignored precise_waits_end_close`. macOS
    /// stretches a plain 40 ms timed wait by about 5 ms.
    #[test]
    #[ignore]
    fn precise_waits_end_close_to_their_deadline() {
        let (wakeups, _waker, _input) = channel();
        let mut late = Vec::new();
        for _ in 0..10 {
            let deadline = Instant::now() + Duration::from_millis(40);
            assert!(wakeups.wait_precisely(deadline).is_none());
            late.push(Instant::now().duration_since(deadline));
        }
        late.sort();
        assert!(late[5] < Duration::from_millis(3), "{late:?}");
    }

    #[test]
    fn input_keeps_its_order_around_rings() {
        use crossterm::event::{Event, KeyCode, KeyEvent};
        let (wakeups, waker, input) = channel();
        let key = |c| Event::Key(KeyEvent::from(KeyCode::Char(c)));
        let at = Instant::now();
        input.send(Wake::Input(key('a'), at)).unwrap();
        waker.ring();
        input.send(Wake::Input(key('b'), at)).unwrap();
        let order: Vec<_> = std::iter::from_fn(|| wakeups.try_next())
            .map(|wake| match wake {
                Wake::Input(Event::Key(key), read_at) => {
                    assert_eq!(read_at, at);
                    format!("{:?}", key.code)
                }
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(order, ["Char('a')", "Ready", "Char('b')"]);
    }

    #[test]
    fn a_detached_waker_is_inert() {
        Waker::detached().ring();
    }
}
