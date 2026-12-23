//! Terminal input on its own thread, so the event loop can sleep on one
//! channel for input, Harness data and deadlines alike.
//!
//! Why not poll Crossterm from the loop: in crossterm 0.28 a timed
//! `event::poll` rounds its remaining time down to whole milliseconds, so it
//! ends every wait by spinning on zero-timeout `ppoll` calls for up to a
//! millisecond. At the old 20 ms period that spin was ~5% of a core while
//! idle, measured with `strace` (see also docs/event-loop.md). This thread uses
//! long polls instead, so the spin happens at most once a second.
//!
//! It still polls with a timeout rather than blocking forever because a
//! hung-up PTY never yields an event: on Linux the slave stops being a
//! terminal at all, while on macOS `isatty` stays true and Crossterm's tty
//! reader spins on the readable-but-EOF descriptor until its whole timeout
//! elapses without producing anything. The timeout lets the thread notice
//! the terminal is gone either way, as the loop did before.
use crate::wake::Wake;
use crossterm::event;
use std::{
    io::{self, IsTerminal},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// How often the thread checks for a hung-up terminal while nothing arrives.
const HANGUP_CHECK: Duration = Duration::from_secs(1);
/// How long `Drop` waits for the thread to notice it should stop.
const STOP_WAIT: Duration = Duration::from_millis(250);

pub struct Input {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

pub fn spawn(tx: SyncSender<Wake>) -> io::Result<Input> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let thread = thread::Builder::new()
        .name("terminal-input".into())
        .spawn(move || forward(&tx, &flag, terminal_next))?;
    Ok(Input {
        stop,
        thread: Some(thread),
    })
}

/// What the terminal produced.
enum Next {
    Event(event::Event),
    /// Nothing within the hang-up check interval; the terminal is still there.
    Idle,
    /// EOF or hang-up (`None`), or a read error.
    End(Option<io::Error>),
}

fn terminal_next() -> Next {
    match event::poll(HANGUP_CHECK) {
        Ok(true) => match event::read() {
            Ok(event) => Next::Event(event),
            Err(error) => Next::End(Some(error)),
        },
        Ok(false) if io::stdin().is_terminal() => {
            // On Linux a hung-up master leaves stdin non-terminal, so the
            // guard above already failed there. On macOS the slave stays a
            // terminal; ask the descriptor whether it reached end-of-file.
            if tty_hung_up() {
                Next::End(None)
            } else {
                Next::Idle
            }
        }
        Ok(false) => Next::End(None),
        Err(error) => Next::End(Some(error)),
    }
}

/// Whether stdin's terminal reported hang-up, without consuming any input.
///
/// macOS never reports `POLLHUP` on a PTY slave until something reads its
/// end-of-file, and a probe read could swallow a key that Crossterm has not
/// seen yet. The kernel's read filter instead latches `EV_EOF` on the
/// hung-up descriptor, which `kevent` reports without reading. On Linux the
/// filter is not needed (the `is_terminal` guard above already fails) and
/// the zero-timeout `poll` check answers directly.
#[cfg(target_os = "macos")]
pub(crate) fn tty_hung_up() -> bool {
    // Minimal kevent FFI: a persistent queue on stdin's read filter.
    // Layout per `<sys/event.h>`: uintptr_t ident, int16_t filter,
    // u_int16_t flags, u_int32_t fflags, intptr_t data, void *udata.
    #[repr(C)]
    struct Kevent {
        ident: usize,
        filter: i16,
        flags: u16,
        fflags: u32,
        data: isize,
        udata: *mut libc::c_void,
    }
    #[repr(C)]
    struct Timespec {
        tv_sec: isize,
        tv_nsec: isize,
    }
    const EV_ADD: u16 = 0x0001;
    const EV_EOF: u16 = 0x8000;
    const EVFILT_READ: i16 = -1;
    unsafe extern "C" {
        fn kqueue() -> i32;
        fn kevent(
            kq: i32,
            changelist: *const Kevent,
            nchanges: i32,
            eventlist: *mut Kevent,
            nevents: i32,
            timeout: *const Timespec,
        ) -> i32;
    }
    thread_local! {
        // One queue per thread; `kevent` reports the current state on each call.
        static QUEUE: libc::c_int = unsafe { kqueue() };
    }
    QUEUE.with(|queue| {
        if *queue < 0 {
            return false;
        }
        let change = Kevent {
            ident: 0,
            filter: EVFILT_READ,
            flags: EV_ADD,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let mut event = Kevent {
            ident: 0,
            filter: 0,
            flags: 0,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let timeout = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let reported = unsafe { kevent(*queue, &change, 1, &mut event, 1, &timeout) };
        reported > 0 && event.flags & EV_EOF != 0
    })
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn tty_hung_up() -> bool {
    let mut fds = [libc::pollfd {
        fd: 0,
        events: 0,
        revents: 0,
    }];
    // Hang-up and error conditions are always reported in `revents`; a
    // negative return means the poll itself failed, which the idle state
    // already handles on its next regular check.
    if unsafe { libc::poll(fds.as_mut_ptr(), 1, 0) } < 0 {
        return false;
    }
    fds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
}

/// Forwards events from `next` until stopped, the loop goes away, or input
/// ends. `stop` is checked before every read and again after it, so once
/// `Input` is dropped no further terminal input is taken; a send that blocks
/// on a full channel reads nothing, and ends when the loop drops its end.
fn forward(tx: &SyncSender<Wake>, stop: &AtomicBool, mut next: impl FnMut() -> Next) {
    while !stop.load(Ordering::Acquire) {
        let wake = match next() {
            Next::Event(event) => Wake::Input(event, Instant::now()),
            Next::Idle => continue,
            Next::End(error) => Wake::InputEnd(error),
        };
        if stop.load(Ordering::Acquire) {
            return;
        }
        let end = matches!(wake, Wake::InputEnd(_));
        // Blocks while the loop is behind: backpressure, never a drop.
        if tx.send(wake).is_err() || end {
            return;
        }
    }
}

impl Input {
    /// Stops reading and says whether the thread is really gone, for callers
    /// about to let another program read the terminal.
    pub fn stop(mut self) -> bool {
        self.end();
        self.thread.is_none()
    }

    fn end(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Crossterm wakes its poll for SIGWINCH (it then reports a resize,
        // which the thread drops because it is stopping).
        let _ = signal_hook::low_level::raise(signal_hook::consts::SIGWINCH);
        let deadline = Instant::now() + STOP_WAIT;
        loop {
            if let Some(thread) = self.thread.take_if(|thread| thread.is_finished()) {
                let _ = thread.join();
            }
            if self.thread.is_none() || Instant::now() >= deadline {
                return;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }
}

impl Drop for Input {
    /// Stops reading before the terminal is handed back, so keys typed at
    /// the shell are not consumed by a thread that is about to exit.
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.end();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{Event, KeyCode, KeyEvent};
    use std::sync::{
        atomic::AtomicUsize,
        mpsc::{self, sync_channel},
    };

    fn key(c: char) -> Event {
        Event::Key(KeyEvent::from(KeyCode::Char(c)))
    }

    #[test]
    fn events_are_forwarded_in_order_and_input_end_stops_the_reader() {
        let (tx, rx) = sync_channel(8);
        let stop = AtomicBool::new(false);
        let mut script = vec![
            Next::Event(key('a')),
            Next::Idle,
            Next::Event(key('b')),
            Next::End(None),
        ]
        .into_iter();
        forward(&tx, &stop, || script.next().unwrap_or(Next::Idle));
        let got: Vec<_> = rx.try_iter().collect();
        assert!(matches!(
            got.as_slice(),
            [Wake::Input(_, first), Wake::Input(_, second), Wake::InputEnd(None)] if first <= second
        ));
    }

    #[test]
    fn a_stopped_reader_takes_no_more_input() {
        let (tx, _rx) = sync_channel(8);
        let stop = AtomicBool::new(true);
        let reads = AtomicUsize::new(0);
        forward(&tx, &stop, || {
            reads.fetch_add(1, Ordering::SeqCst);
            Next::Event(key('x'))
        });
        assert_eq!(reads.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn stopping_while_blocked_on_a_full_channel_reads_nothing_more() {
        // Capacity one: the first event fills the channel, the second send
        // blocks, as when the loop is far behind at shutdown.
        let (tx, rx) = sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let reads = Arc::new(AtomicUsize::new(0));
        let (done_tx, done) = mpsc::channel();
        let thread = {
            let (stop, reads) = (Arc::clone(&stop), Arc::clone(&reads));
            thread::spawn(move || {
                forward(&tx, &stop, || {
                    reads.fetch_add(1, Ordering::SeqCst);
                    Next::Event(key('x'))
                });
                done_tx.send(()).unwrap();
            })
        };
        while reads.load(Ordering::SeqCst) < 2 {
            thread::sleep(Duration::from_millis(1));
        }
        stop.store(true, Ordering::Release);
        // Blocked in send: no read happens, however long the loop takes.
        thread::sleep(Duration::from_millis(50));
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        assert!(
            done.try_recv().is_err(),
            "still blocked while the loop holds its end"
        );
        // The loop ends and drops its end of the channel: the reader exits
        // without touching the terminal again.
        drop(rx);
        done.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        thread.join().unwrap();
    }

    #[test]
    fn an_event_read_as_the_reader_stops_is_not_forwarded() {
        let (tx, rx) = sync_channel(8);
        let stop = AtomicBool::new(false);
        forward(&tx, &stop, || {
            // The stop lands while this read is in progress.
            stop.store(true, Ordering::Release);
            Next::Event(key('x'))
        });
        assert!(rx.try_recv().is_err());
    }
}
