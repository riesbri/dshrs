//! The SDK's single, bounded stdin writer. Queue capacity is not write priority.

use crate::{
    sdk_frame::Frame,
    send::{SendHandle, SendState},
    wake::Waker,
};
use std::{
    collections::VecDeque,
    fmt,
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    process::ChildStdin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Instant,
};

const BUFFER: usize = 64 * 1024;
const LARGE_THRESHOLD: usize = 1024 * 1024;
const LANES_BYTES: usize = 4 * 1024 * 1024;
const LANES_FRAMES: usize = 64;

#[derive(Clone, Copy)]
pub(crate) enum Class {
    Ordinary,
    Settlement,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    Closed,
    Busy,
    TooLarge,
}

impl fmt::Display for Refused {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Closed => "Harness SDK input is closed",
            Self::Busy => "Harness SDK input queue is full",
            Self::TooLarge => "request exceeds the Harness SDK input queue size limit",
        })
    }
}

impl std::error::Error for Refused {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lane {
    Ordinary,
    Large,
    Reply,
    Settlement,
    Shutdown,
}

impl Lane {
    fn max_count(self) -> usize {
        match self {
            Self::Ordinary | Self::Reply => LANES_FRAMES,
            _ => 1,
        }
    }

    fn max_bytes(self) -> usize {
        match self {
            Self::Ordinary | Self::Reply => LANES_BYTES,
            // The one large query's image allocations are bounded independently.
            Self::Large => usize::MAX,
            // Only our tiny, fixed-form wait/shutdown requests use these slots.
            Self::Settlement | Self::Shutdown => LARGE_THRESHOLD,
        }
    }
}

#[derive(Clone, Copy)]
struct Charge {
    lane: Lane,
    bytes: usize,
}

#[derive(Default)]
struct Usage {
    count: usize,
    bytes: usize,
}

struct Entry {
    frame: Frame,
    charge: Charge,
    request: Option<(SendState, Option<Instant>)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Open,
    Draining,
    Stopped,
}

struct Queue {
    frames: VecDeque<Entry>,
    usage: [Usage; 5],
    phase: Phase,
    failure: Option<io::Error>,
}

impl Queue {
    fn reserve(&mut self, charge: Charge) -> Result<(), Refused> {
        let usage = &mut self.usage[charge.lane as usize];
        if charge.bytes > charge.lane.max_bytes() {
            return Err(Refused::TooLarge);
        }
        if usage.count == charge.lane.max_count()
            || charge.bytes > charge.lane.max_bytes() - usage.bytes
        {
            return Err(Refused::Busy);
        }
        usage.count += 1;
        usage.bytes += charge.bytes;
        Ok(())
    }

    fn release(&mut self, charge: Charge) {
        let usage = &mut self.usage[charge.lane as usize];
        usage.count -= 1;
        usage.bytes -= charge.bytes;
    }
}

struct Shared {
    queue: Mutex<Queue>,
    control: UnixStream,
    forced: AtomicBool,
    #[cfg(test)]
    backpressured: AtomicBool,
    #[cfg(test)]
    polling_idle: AtomicBool,
}

impl Shared {
    fn signal(&self) {
        loop {
            match (&self.control).write(b".") {
                // A full control socket already has a pending wake. If the
                // receiver is gone, the queue is already closed.
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                _ => return,
            }
        }
    }
}

/// Owns one queued request. Dropping it withdraws only an unstarted frame.
pub(crate) struct PendingSend {
    shared: Arc<Shared>,
    handle: SendHandle,
}

impl PendingSend {
    /// `true` means no byte reached the pipe and the request never will.
    pub(crate) fn cancel(&self) -> bool {
        let withdrawn = {
            // Keep the check indivisible from the writer's first positive write.
            let _gate = self.shared.queue.lock().unwrap();
            self.handle.cancel()
        };
        if withdrawn {
            self.shared.signal();
        }
        withdrawn
    }
}

impl Drop for PendingSend {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub(crate) struct Outbox(Arc<Shared>);

impl Outbox {
    pub(crate) fn spawn(input: ChildStdin, waker: Waker) -> io::Result<Self> {
        set_nonblocking(&input)?;
        let (control, rx) = UnixStream::pair()?;
        control.set_nonblocking(true)?;
        rx.set_nonblocking(true)?;
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue {
                // 64 ordinary, 64 replies, and one each large, wait, shutdown.
                frames: VecDeque::with_capacity(2 * LANES_FRAMES + 3),
                usage: Default::default(),
                phase: Phase::Open,
                failure: None,
            }),
            control,
            forced: AtomicBool::new(false),
            #[cfg(test)]
            backpressured: AtomicBool::new(false),
            #[cfg(test)]
            polling_idle: AtomicBool::new(false),
        });
        let worker = Arc::clone(&shared);
        thread::Builder::new()
            .name("sdk-writer".into())
            .spawn(move || {
                let mut pipe = Pipe {
                    shared: &worker,
                    input,
                    control: rx,
                };
                let outcome = pipe.run();
                // Close stdin before publishing loss. The reader may still be alive.
                drop(pipe);
                let (discard, lost) = {
                    let mut queue = worker.queue.lock().unwrap();
                    queue.phase = Phase::Stopped;
                    if !worker.forced.load(Ordering::Acquire) {
                        queue.failure = outcome.err();
                    }
                    (std::mem::take(&mut queue.frames), queue.failure.is_some())
                };
                if lost {
                    waker.ring();
                }
                drop(discard);
            })?;
        Ok(Self(shared))
    }

    pub(crate) fn enqueue(
        &self,
        frame: Frame,
        class: Class,
        deadline: Option<Instant>,
    ) -> Result<PendingSend, Refused> {
        let lane = match class {
            Class::Settlement => Lane::Settlement,
            Class::Ordinary if frame.retained_bytes() <= LARGE_THRESHOLD => Lane::Ordinary,
            Class::Ordinary if frame.is_query() => Lane::Large,
            Class::Ordinary => return Err(Refused::TooLarge),
        };
        let (state, handle) = SendState::queued();
        self.push(frame, lane, Some((state, deadline)))?;
        Ok(PendingSend {
            shared: Arc::clone(&self.0),
            handle,
        })
    }

    pub(crate) fn respond(&self, frame: Frame) -> Result<(), Refused> {
        self.push(frame, Lane::Reply, None)
    }

    fn push(
        &self,
        frame: Frame,
        lane: Lane,
        request: Option<(SendState, Option<Instant>)>,
    ) -> Result<(), Refused> {
        let charge = Charge {
            lane,
            bytes: frame.retained_bytes(),
        };
        {
            let mut queue = self.0.queue.lock().unwrap();
            if queue.phase != Phase::Open {
                return Err(Refused::Closed);
            }
            queue.reserve(charge)?;
            queue.frames.push_back(Entry {
                frame,
                charge,
                request,
            });
            if lane == Lane::Shutdown {
                // The gate prevents any queued request from starting once
                // draining begins, including the writer's current head.
                queue.phase = Phase::Draining;
            }
        }
        self.0.signal();
        Ok(())
    }

    /// Drain committed responses and a started frame, then write shutdown and EOF.
    /// The caller must pass the fixed-form shutdown frame.
    pub(crate) fn shutdown(&self, frame: Frame) {
        let result = self.push(frame, Lane::Shutdown, None);
        debug_assert!(matches!(result, Ok(()) | Err(Refused::Closed)));
    }

    /// Stop independently of the child or anyone else holding its read end.
    pub(crate) fn force(&self) {
        {
            let mut queue = self.0.queue.lock().unwrap();
            queue.phase = Phase::Stopped;
            self.0.forced.store(true, Ordering::Release);
        }
        self.0.signal();
    }

    pub(crate) fn take_failure(&self) -> Option<io::Error> {
        self.0.queue.lock().unwrap().failure.take()
    }
}

impl Drop for Outbox {
    fn drop(&mut self) {
        self.force();
    }
}

fn set_nonblocking(fd: &impl AsRawFd) -> io::Result<()> {
    let fd = fd.as_raw_fd();
    // SAFETY: fd is borrowed and valid; fcntl does not retain it.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct Pipe<'a> {
    shared: &'a Shared,
    input: ChildStdin,
    control: UnixStream,
}

impl Pipe<'_> {
    fn run(&mut self) -> io::Result<()> {
        let mut buffer = Vec::with_capacity(BUFFER);
        loop {
            let entry = {
                let mut queue = self.shared.queue.lock().unwrap();
                if queue.phase == Phase::Stopped {
                    return Ok(());
                }
                queue.frames.pop_front()
            };
            let Some(entry) = entry else {
                self.wait(false, None)?;
                continue;
            };
            let charge = entry.charge;
            let written = self.send(&entry, &mut buffer);
            // Keep the reservation until the frame is actually destroyed,
            // including frames that were cancelled while queued or in flight.
            drop(entry);
            self.shared.queue.lock().unwrap().release(charge);
            written?;
            if charge.lane == Lane::Shutdown {
                return Ok(());
            }
        }
    }

    fn send(&mut self, entry: &Entry, buffer: &mut Vec<u8>) -> io::Result<()> {
        let mut sink = Sink {
            pipe: self,
            entry,
            buffer,
            started: false,
            skipped: false,
        };
        let written = entry.frame.write(&mut sink).and_then(|()| sink.flush());
        sink.buffer.clear();
        if sink.skipped { Ok(()) } else { written }
    }

    fn wait(&mut self, writable: bool, deadline: Option<Instant>) -> io::Result<()> {
        let mut poll = [
            libc::pollfd {
                fd: self.control.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                // A zero event mask still reports pipe hangup/errors on
                // Linux. With no pending write, let stdout deliver final
                // receipts and protocol errors before it reports EOF.
                fd: if writable { self.input.as_raw_fd() } else { -1 },
                events: libc::POLLOUT,
                revents: 0,
            },
        ];
        loop {
            let timeout = deadline.map_or(-1, |deadline| {
                let left = deadline.saturating_duration_since(Instant::now());
                let ms = left.as_nanos().div_ceil(1_000_000);
                ms.min(libc::c_int::MAX as u128) as libc::c_int
            });
            #[cfg(test)]
            if !writable {
                self.shared.polling_idle.store(true, Ordering::Release);
            }
            // SAFETY: poll is a writable array valid for the duration of this call.
            let result =
                unsafe { libc::poll(poll.as_mut_ptr(), poll.len() as libc::nfds_t, timeout) };
            #[cfg(test)]
            if !writable {
                self.shared.polling_idle.store(false, Ordering::Release);
            }
            if result == -1 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if poll[0].revents & libc::POLLIN != 0 {
                // One read is enough: any remaining notification leaves the FD
                // readable. Don't let a flood of notifications delay progress.
                let _ = self.control.read(&mut [0; 512]);
            }
            if poll[1].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "Harness closed SDK stdin",
                ));
            }
            return Ok(());
        }
    }
}

/// One frame at a time, using a single reusable 64 KiB buffer. Large borrowed
/// spans bypass the buffer. No destructor flushes after a failure or withdrawal.
struct Sink<'a, 'b> {
    pipe: &'a mut Pipe<'b>,
    entry: &'a Entry,
    buffer: &'a mut Vec<u8>,
    started: bool,
    skipped: bool,
}

impl Sink<'_, '_> {
    fn skipped(&mut self) -> io::Error {
        self.skipped = true;
        io::Error::other("SDK frame withdrawn")
    }

    fn write_pipe(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            if self.pipe.shared.forced.load(Ordering::Acquire) {
                return Err(self.skipped());
            }
            let attempt = &bytes[..bytes.len().min(BUFFER)];
            let result = if self.started {
                self.pipe.input.write(attempt)
            } else {
                let shared = self.pipe.shared;
                let gate = shared.queue.lock().unwrap();
                let request = self.entry.request.as_ref();
                let cancelled = request.is_some_and(|(state, deadline)| {
                    if gate.phase != Phase::Open
                        || deadline.is_some_and(|deadline| Instant::now() >= deadline)
                    {
                        state.withdraw();
                    }
                    !state.is_queued()
                });
                if gate.phase == Phase::Stopped || cancelled {
                    drop(gate);
                    return Err(self.skipped());
                }
                // Only one bounded O_NONBLOCK syscall is made under this gate.
                // Cancellation and force cannot cross a successful first byte.
                let result = self.pipe.input.write(attempt);
                let claimed = if matches!(result, Ok(n) if n != 0) {
                    self.started = true;
                    request.is_none_or(|(state, _)| state.claim(None))
                } else {
                    true
                };
                drop(gate);
                debug_assert!(claimed);
                result
            };
            match result {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => bytes = &bytes[n..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    let deadline = if self.started {
                        None
                    } else {
                        self.entry
                            .request
                            .as_ref()
                            .and_then(|(_, deadline)| *deadline)
                    };
                    #[cfg(test)]
                    self.pipe
                        .shared
                        .backpressured
                        .store(true, Ordering::Release);
                    let waited = self.pipe.wait(true, deadline);
                    #[cfg(test)]
                    self.pipe
                        .shared
                        .backpressured
                        .store(false, Ordering::Release);
                    waited?;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

impl Write for Sink<'_, '_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.pipe.shared.forced.load(Ordering::Acquire) {
            return Err(self.skipped());
        }
        if bytes.len() > BUFFER - self.buffer.len() {
            self.flush()?;
        }
        if bytes.len() >= BUFFER {
            self.write_pipe(bytes)?;
        } else {
            self.buffer.extend_from_slice(bytes);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        // Take the scratch temporarily to call into the pipe with a borrowed
        // slice and keep the allocation on both success and failure.
        let mut buffer = std::mem::take(self.buffer);
        let result = self.write_pipe(&buffer);
        buffer.clear();
        *self.buffer = buffer;
        result
    }
}

#[cfg(test)]
mod tests;
