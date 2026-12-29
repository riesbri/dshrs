//! Private channel to the `dshrs-bridge` Harness plugin (see
//! `bridge/dshrs-bridge.mjs`), which adds interrupt and history to the SDK.
//!
//! Frames from the plugin are read on one thread; frames to it are written
//! on another, from a bounded queue, so a plugin that stops reading can never
//! block the event loop. Every queued request carries a [`SendHandle`]
//! whose single compare-and-swap decides whether it is ever sent.
use crate::send::{SendHandle, SendState};
use serde_json::{Value, json};
use std::{
    fmt, fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const COMPATIBILITY_ID: &str = "harness-0.3.0-rc.5-bridge-v6";
/// Protocol version embedded in `bridge/ready`; additive Work methods are v2,
/// subagent conversations v4, lazy session titles and what a subagent runs on v5,
/// and plugin commands v6.
pub const PROTOCOL_VERSION: u64 = 6;

const PLUGIN: &str = include_str!("bridge/dshrs-bridge.mjs");

/// File name of the listening socket inside the bridge's private directory.
/// The listener binds it and `shutdown` connects to it to wake the reader, so
/// both must name the same file.
pub(crate) const SOCKET_FILE: &str = "bridge.sock";

fn socket_path(dir: &Path) -> PathBuf {
    dir.join(SOCKET_FILE)
}

/// Requests waiting for the writer, besides the one it is writing. Far more
/// than an interactive session keeps in flight; a full queue means the plugin
/// has stopped reading, and later requests are refused unsent.
const QUEUED_FRAMES: usize = 64;
/// Bytes waiting for the writer, including the frame being written. A maximal
/// composer draft is 128 MiB, which can grow to roughly six bytes per input
/// byte when JSON escapes it; leave room for that frame and queued requests.
#[cfg(not(test))]
const QUEUED_BYTES: usize = 1024 * 1024 * 1024;
/// Unit tests use the old bound so they can fill it without allocating a
/// gigabyte; the admission and refusal paths are identical.
#[cfg(test)]
const QUEUED_BYTES: usize = 1024 * 1024;

/// The longest line the plugin can send, newline included. It writes
/// each frame as one JavaScript string, `JSON.stringify(frame) + '\n'`, and
/// V8 caps a string at 2^29 - 24 UTF-16 units (Node 24 and later, 64-bit);
/// a unit encodes to at most three UTF-8 bytes. History pages are bounded by
/// event count, not bytes, and echo prompts of up to 128 MiB, so no lower
/// bound is safe: anything longer cannot be a frame, and the bridge is
/// retired instead of buffering it.
#[cfg(not(test))]
pub(crate) const MAX_LINE: usize = 3 * ((1 << 29) - 24);
/// Unit tests exceed a small bound; the reading path is identical.
#[cfg(test)]
pub(crate) const MAX_LINE: usize = 64 * 1024;

/// Line buffer capacity the reader keeps between frames. Stream deltas are
/// under 200 bytes and ordinary replies a few KiB, so they reuse one buffer;
/// only history-sized pages exceed this, and they already allocate their
/// parsed copy, so re-allocating for the next large page costs little.
#[cfg(not(test))]
const RETAINED_LINE: usize = 1024 * 1024;
/// Small enough that a test frame well under `MAX_LINE` exceeds it.
#[cfg(test)]
const RETAINED_LINE: usize = 4 * 1024;

/// Frames read from the plugin but not yet taken by the event loop, as for
/// SDK stdout. Beyond this the reader blocks and the backlog stays in
/// the plugin's socket buffer as raw JSON: a stream frame is under 200
/// bytes there, but queued here it measured about 1.8 KiB once parsed.
/// The loop only ever polls, so a full queue never blocks it; dropping the
/// bridge drops the receiver and releases a blocked reader or writer.
const INBOUND_FRAMES: usize = 256;

/// How the writer paces a blocked socket. It wakes every `poll` to check for
/// progress and gives up after `stall_limit` without writing a byte.
#[derive(Clone, Copy)]
struct Pacing {
    poll: Duration,
    stall_limit: Duration,
}

/// A plugin can pause reading for a garbage collection or a synchronous
/// read; one that drains nothing for this long is not running. It is the
/// longest generic bridge backstop, so every call has already timed out.
const PACING: Pacing = Pacing {
    poll: Duration::from_secs(1),
    stall_limit: Duration::from_secs(30),
};

/// Parallel tests in one process can request bridges at the same clock tick;
/// the sequence keeps their private directories distinct.
static NEXT_BRIDGE_DIR: AtomicU64 = AtomicU64::new(0);

/// The private 0700 directory one Harness loads the plugin from and connects
/// back to. Removed on drop.
pub(crate) struct Endpoint {
    dir: PathBuf,
    patch: PathBuf,
}

pub struct Bridge {
    /// Absent when the connection was taken over from a spare, whose holder
    /// keeps the directory (see `spare`).
    endpoint: Option<Endpoint>,
    frames: Receiver<Connection>,
    writer: Option<Outbox>,
    next_id: u64,
    /// The accept/reader thread. Never joined: before a connection it may sit
    /// in `accept` indefinitely; after `shutdown` it reads EOF and exits.
    #[cfg_attr(not(test), allow(dead_code))]
    reader: thread::JoinHandle<()>,
    /// The writer thread, once connected. Never joined either: after
    /// `shutdown` every write fails at once and its queue ends.
    #[cfg_attr(not(test), allow(dead_code))]
    writer_thread: Option<thread::JoinHandle<()>>,
    /// Shared with the reader thread so a shutdown and a connection being
    /// published cannot miss each other.
    link: Arc<Mutex<Link>>,
}

/// Who may close the accepted socket. The reader and `shutdown` both decide
/// under this lock, so exactly one of them sees the other: either the reader
/// finds `Closed` and closes the socket itself without publishing it, or it
/// left a handle here first and `shutdown` closes it. Both hold the lock only
/// for non-blocking work, never across I/O that can wait.
enum Link {
    Waiting,
    Open(UnixStream),
    Closed,
}

fn lock(link: &Mutex<Link>) -> std::sync::MutexGuard<'_, Link> {
    link.lock().unwrap_or_else(PoisonError::into_inner)
}

enum Connection {
    Writer(Outbox, thread::JoinHandle<()>),
    Frame(Value),
    Lost(Lost),
}

/// Why the connection can no longer be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lost {
    /// The plugin closed the socket, or reading from it failed.
    Closed,
    /// A write failed, possibly part-way through a frame.
    WriteFailed,
    /// The plugin read nothing for the stall limit while a frame was pending.
    Stalled,
    /// The plugin sent a line longer than any frame it can write.
    Oversized,
    /// The plugin sent a line that is not UTF-8, which it never writes.
    NotUtf8,
}

/// The event loop's end of the writer queue.
struct Outbox {
    queue: SyncSender<Outgoing>,
    /// Bytes queued or being written; only the writer decreases it.
    queued_bytes: Arc<AtomicUsize>,
}

struct Outgoing {
    frame: Vec<u8>,
    state: SendState,
    /// The owner's own deadline for the request, not a second policy: once
    /// it has passed, the owner treats the request as over, so a frame not
    /// yet begun is withdrawn rather than sent late.
    deadline: Option<Instant>,
}

/// Why a request was not queued. Nothing was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    NotConnected,
    /// The queue is full: the plugin is not reading.
    Busy,
    TooLarge,
}

impl Refused {
    pub fn message(self) -> &'static str {
        match self {
            Self::NotConnected => "the Harness bridge is not connected",
            Self::Busy => "the Harness bridge is not accepting requests; it was not sent",
            Self::TooLarge => "the request is too large for the Harness bridge; it was not sent",
        }
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl Endpoint {
    /// Writes the plugin and its patch and binds the socket. Harness loads the
    /// patch and connects back once it starts.
    pub(crate) fn create() -> io::Result<(Self, UnixListener)> {
        // macOS and Linux both support Unix sockets but cap sockaddr paths at
        // roughly 104 bytes. Prefer the caller's runtime directory, falling back
        // to the conventional short Unix temp path when it is too long.
        let mut base = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_dir())
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let sequence = NEXT_BRIDGE_DIR.fetch_add(1, Ordering::Relaxed);
        let name = format!("dshrs-bridge-{}-{nonce}-{sequence}", std::process::id());
        let mut dir = base.join(&name);
        if socket_path(&dir).as_os_str().as_encoded_bytes().len() >= 100 {
            base = PathBuf::from("/tmp");
            dir = base.join(&name);
        }
        if socket_path(&dir).as_os_str().as_encoded_bytes().len() >= 100 {
            return Err(io::Error::other(
                "Temporary directory is too long for the private Harness bridge socket.",
            ));
        }
        fs::create_dir(&dir)?;
        // From here on a failure removes the directory with the value.
        let endpoint = Self {
            patch: dir.join("bridge.yml"),
            dir,
        };
        fs::set_permissions(&endpoint.dir, fs::Permissions::from_mode(0o700))?;
        let plugin = endpoint.dir.join("dshrs-bridge.mjs");
        fs::write(&plugin, PLUGIN)?;
        let socket = socket_path(&endpoint.dir);
        fs::write(
            &endpoint.patch,
            format!(
                "- insert:\n    - id: dshrs-bridge\n      name: {}\n      config:\n        socket: {}\n",
                yaml_string(&plugin),
                yaml_string(&socket)
            ),
        )?;
        let listener = UnixListener::bind(&socket)?;
        Ok((endpoint, listener))
    }

    pub(crate) fn patch(&self) -> &Path {
        &self.patch
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Bridge {
    /// Listens for the plugin of a Harness about to be launched.
    pub fn prepare(waker: crate::wake::Waker) -> io::Result<Self> {
        Self::prepare_with(waker, PACING, || {})
    }

    /// `after_accept` runs on the reader thread between accepting the plugin
    /// and publishing the connection; tests use it to pin that interleaving.
    fn prepare_with(
        waker: crate::wake::Waker,
        pacing: Pacing,
        after_accept: impl FnOnce() + Send + 'static,
    ) -> io::Result<Self> {
        let (endpoint, listener) = Endpoint::create()?;
        let accept = move || listener.accept().map(|(stream, _)| stream);
        Ok(Self::start(
            Some(endpoint),
            accept,
            Vec::new(),
            waker,
            pacing,
            after_accept,
        ))
    }

    /// Takes over a connection whose plugin already said `received`, which is
    /// read again here before anything new.
    pub(crate) fn adopt(stream: UnixStream, received: Vec<u8>, waker: crate::wake::Waker) -> Self {
        Self::start(None, move || Ok(stream), received, waker, PACING, || {})
    }

    fn start(
        endpoint: Option<Endpoint>,
        accept: impl FnOnce() -> io::Result<UnixStream> + Send + 'static,
        received: Vec<u8>,
        waker: crate::wake::Waker,
        pacing: Pacing,
        after_accept: impl FnOnce() + Send + 'static,
    ) -> Self {
        let (send, frames) = sync_channel(INBOUND_FRAMES);
        let link = Arc::new(Mutex::new(Link::Waiting));
        let shared = Arc::clone(&link);
        let reader = thread::spawn(move || {
            let Ok(stream) = accept() else {
                return;
            };
            after_accept();
            let (Ok(handle), Ok(writer)) = (stream.try_clone(), stream.try_clone()) else {
                return;
            };
            {
                let mut link = lock(&shared);
                if matches!(*link, Link::Closed) {
                    // Retired before publication: nobody else will close it.
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    return;
                }
                *link = Link::Open(handle);
            }
            // A shutdown from here on closes the socket under the writer too,
            // so its writes fail at once and its queue ends.
            let (outbox, writer) = spawn_writer(writer, send.clone(), waker.clone(), pacing);
            if send.send(Connection::Writer(outbox, writer)).is_err() {
                return;
            }
            waker.ring();
            let inbound = BufReader::new(io::Cursor::new(received).chain(stream));
            let lost = read_frames(inbound, |frame| {
                // Publish, then ring.
                let sent = send.send(Connection::Frame(frame)).is_ok();
                if sent {
                    waker.ring();
                }
                sent
            });
            if let Some(lost) = lost {
                let _ = send.send(Connection::Lost(lost));
                waker.ring();
            }
        });
        Self {
            endpoint,
            frames,
            writer: None,
            next_id: 0,
            reader,
            writer_thread: None,
            link,
        }
    }

    /// The patch that loads the plugin; none once Harness is already running.
    pub fn patch(&self) -> Option<&Path> {
        self.endpoint.as_ref().map(Endpoint::patch)
    }

    pub fn connected(&self) -> bool {
        self.writer.is_some()
    }

    /// Queues one request without blocking. The handle decides whether it is
    /// ever sent: keep it while the request is outstanding. `deadline` is
    /// when the caller stops waiting; a frame still queued then never begins,
    /// even before the caller gets round to expiring it.
    pub fn request(
        &mut self,
        method: &str,
        params: Value,
        deadline: Option<Instant>,
    ) -> Result<(u64, SendHandle), Refused> {
        let outbox = self.writer.as_ref().ok_or(Refused::NotConnected)?;
        let id = self.next_id + 1;
        // One write per frame: an unbuffered serializer issues a syscall per
        // token, and Linux charges each tiny socket write a full buffer slot.
        let mut frame = serde_json::to_vec(
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        )
        .expect("a JSON value always serializes");
        frame.push(b'\n');
        let size = frame.len();
        if size > QUEUED_BYTES {
            return Err(Refused::TooLarge);
        }
        // Only this thread adds, so the check cannot be overtaken.
        if outbox.queued_bytes.load(Ordering::Acquire) + size > QUEUED_BYTES {
            return Err(Refused::Busy);
        }
        outbox.queued_bytes.fetch_add(size, Ordering::AcqRel);
        let (state, send) = SendState::queued();
        let outgoing = Outgoing {
            frame,
            state,
            deadline,
        };
        match outbox.queue.try_send(outgoing) {
            Ok(()) => {
                self.next_id = id;
                Ok((id, send))
            }
            Err(error) => {
                outbox.queued_bytes.fetch_sub(size, Ordering::AcqRel);
                Err(match error {
                    TrySendError::Full(_) => Refused::Busy,
                    // The writer has stopped; its failure is on the way.
                    TrySendError::Disconnected(_) => Refused::NotConnected,
                })
            }
        }
    }

    /// Closes the connection in both directions, for good. Nothing more is
    /// written, the reader thread sees EOF and exits, and the plugin sees the
    /// socket close. Dropping only our handle would not: the reader's clone
    /// keeps the socket open. Covers a connection at any stage: not yet
    /// accepted, accepted but unpublished, published but not yet taken, or in
    /// use. Idempotent; never waits on the reader or the writer. A writer
    /// blocked mid-frame fails at once; queued frames are skipped if their
    /// handles are cancelled, and otherwise fail against the closed socket.
    ///
    /// A reader still blocked in `accept` is woken by a connection of our
    /// own: it finds `Closed`, closes that connection unpublished, and
    /// exits, releasing the listener. A plugin connecting later is refused.
    /// Only a plugin already racing retirement is still accepted and closed
    /// unpublished (`shutdown_racing_connection_publication_still_closes_it`).
    pub fn shutdown(&mut self) {
        self.writer = None;
        let previous = std::mem::replace(&mut *lock(&self.link), Link::Closed);
        match previous {
            Link::Open(socket) => {
                let _ = socket.shutdown(std::net::Shutdown::Both);
            }
            // Best effort, outside the lock: the reader takes it after
            // accepting. The listener queues the connection without waiting
            // for `accept`. If the connect fails (for example the directory
            // is already gone), the reader merely lingers in `accept`;
            // nothing else depends on it.
            Link::Waiting => {
                if let Some(endpoint) = &self.endpoint {
                    drop(UnixStream::connect(socket_path(&endpoint.dir)));
                }
            }
            Link::Closed => {}
        }
    }

    #[cfg(test)]
    pub fn reader_finished(&self) -> bool {
        self.reader.is_finished()
    }

    #[cfg(test)]
    pub fn writer_finished(&self) -> bool {
        self.writer_thread
            .as_ref()
            .is_some_and(thread::JoinHandle::is_finished)
    }

    /// Shrinks the kernel send buffer, so a frame of a few KiB can never be
    /// written in full while the plugin reads nothing: a deterministic stall
    /// on every platform (macOS already uses 8 KiB; Linux about 208 KiB).
    #[cfg(test)]
    pub fn shrink_send_buffer(&self) {
        use std::os::fd::AsRawFd;
        if let Link::Open(socket) = &*lock(&self.link) {
            let size: libc::c_int = 4096;
            // SAFETY: a valid socket descriptor and a correctly sized option.
            let result = unsafe {
                libc::setsockopt(
                    socket.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_SNDBUF,
                    std::ptr::from_ref(&size).cast(),
                    std::mem::size_of_val(&size) as libc::socklen_t,
                )
            };
            assert_eq!(result, 0, "{}", io::Error::last_os_error());
        }
    }

    /// Makes every later write fail, as a dead socket does before its
    /// disconnection is read.
    #[cfg(test)]
    pub fn break_writes(&self) {
        if let Link::Open(socket) = &*lock(&self.link) {
            socket.shutdown(std::net::Shutdown::Write).unwrap();
        }
    }

    /// Preload the same receiver `next` uses, without racing a reader thread.
    #[cfg(test)]
    pub(crate) fn test_inbound(&mut self) -> impl Fn(Value) + use<> {
        let (send, frames) = std::sync::mpsc::channel();
        self.frames = frames;
        move |frame| send.send(Connection::Frame(frame)).unwrap()
    }

    /// Next frame from the plugin; `Err` once the connection is lost.
    pub fn next(&mut self) -> Result<Option<Value>, Lost> {
        if matches!(*lock(&self.link), Link::Closed) {
            // A connection published before shutdown must not revive it.
            self.writer = None;
            return Err(Lost::Closed);
        }
        loop {
            match self.frames.try_recv() {
                Ok(Connection::Writer(outbox, thread)) => {
                    self.writer = Some(outbox);
                    self.writer_thread = Some(thread);
                }
                Ok(Connection::Frame(frame)) => return Ok(Some(frame)),
                Ok(Connection::Lost(lost)) => {
                    self.writer = None;
                    return Err(lost);
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return Ok(None),
            }
        }
    }
}

/// Invariant: `shutdown` runs before the endpoint removes its directory. Its wake-up
/// connection needs the socket file; removing the directory first would
/// leave an unconnected reader blocked in `accept` again.
impl Drop for Bridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Reads frames until the connection ends, handing each to `publish`, which
/// returns false once nobody is listening (then `None`). A line that is not
/// JSON is skipped, as before. A line over [`MAX_LINE`] or not UTF-8 cannot
/// come from the plugin, so reading stops there with a protocol violation;
/// only one byte past the bound is ever buffered.
fn read_frames(mut stream: impl BufRead, mut publish: impl FnMut(Value) -> bool) -> Option<Lost> {
    let mut line = Vec::new();
    loop {
        let tracking = crate::phase::enabled();
        let read_started = tracking.then(Instant::now);
        if let Err(lost) = read_line(&mut stream, &mut line) {
            return Some(lost);
        }
        let wait_us = read_started.map_or(0, |start| start.elapsed().as_micros());
        let bytes = line.len();
        let Ok(line) = std::str::from_utf8(&line) else {
            return Some(Lost::NotUtf8);
        };
        let parse_started = tracking.then(Instant::now);
        if let Ok(frame) = serde_json::from_str::<Value>(line) {
            let parse_us = parse_started.map_or(0, |start| start.elapsed().as_micros());
            if tracking {
                // `wait_us` covers waiting for a complete line from the plugin;
                // it excludes JSON parsing, which `parse_us` measures here.
                let method = frame["method"].as_str().unwrap_or("");
                if method != "session/stream" {
                    let id = frame["id"]
                        .as_u64()
                        .map_or_else(|| "-".to_owned(), |id| id.to_string());
                    let kind = if method.is_empty() { "reply" } else { method };
                    crate::phase::mark(
                        "bridge_inbound",
                        format_args!(
                            "kind={kind} id={id} bytes={bytes} wait_us={wait_us} parse_us={parse_us}"
                        ),
                    );
                }
            }
            if !publish(frame) {
                return None;
            }
        }
    }
}

/// Reads the next line into `line`, reusing its allocation for ordinary
/// frames. A buffer grown past [`RETAINED_LINE`] by a large reply is freed
/// first, so it is not kept through later small frames and idle waits.
fn read_line(stream: &mut impl BufRead, line: &mut Vec<u8>) -> Result<(), Lost> {
    if line.capacity() > RETAINED_LINE {
        *line = Vec::new();
    }
    line.clear();
    let read = stream.take(MAX_LINE as u64 + 1).read_until(b'\n', line);
    if matches!(read, Ok(0) | Err(_)) {
        return Err(Lost::Closed);
    }
    if line.len() > MAX_LINE {
        return Err(Lost::Oversized);
    }
    Ok(())
}

fn spawn_writer(
    stream: UnixStream,
    lost: SyncSender<Connection>,
    waker: crate::wake::Waker,
    pacing: Pacing,
) -> (Outbox, thread::JoinHandle<()>) {
    let (queue, frames) = sync_channel(QUEUED_FRAMES);
    let queued_bytes = Arc::new(AtomicUsize::new(0));
    let shared = Arc::clone(&queued_bytes);
    let thread = thread::spawn(move || {
        // The send timeout only bounds each wait so progress can be checked;
        // the reader never writes, so it does not affect reading.
        let failure = match stream.set_write_timeout(Some(pacing.poll)) {
            Ok(()) => write_frames(stream, &frames, &shared, pacing.stall_limit),
            Err(_) => Some(Lost::WriteFailed),
        };
        if let Some(failure) = failure {
            // Publish, then ring. The receiver may already be gone (retired).
            let _ = lost.send(Connection::Lost(failure));
            waker.ring();
        }
    });
    (
        Outbox {
            queue,
            queued_bytes,
        },
        thread,
    )
}

/// Writes queued frames in order until the queue ends (`None`) or a write
/// fails. A frame whose handle was cancelled first, or whose deadline passed
/// while it waited, is skipped unwritten.
fn write_frames(
    mut stream: UnixStream,
    frames: &Receiver<Outgoing>,
    queued_bytes: &AtomicUsize,
    stall_limit: Duration,
) -> Option<Lost> {
    for outgoing in frames {
        // Claim before the first byte, or withdraw an overdue request exactly
        // as the owner would. Losing this swap to the owner's own cancel is
        // the same outcome.
        let claimed = outgoing.state.claim(outgoing.deadline);
        let written = if claimed {
            write_frame(&mut stream, &outgoing.frame, stall_limit)
        } else {
            Ok(())
        };
        queued_bytes.fetch_sub(outgoing.frame.len(), Ordering::AcqRel);
        if let Err(lost) = written {
            return Some(lost);
        }
    }
    None
}

/// Writes one whole frame, tolerating a socket that drains slowly or pauses,
/// but not one that accepts nothing for `stall_limit`.
fn write_frame(
    stream: &mut UnixStream,
    mut rest: &[u8],
    stall_limit: Duration,
) -> Result<(), Lost> {
    let mut progress = Instant::now();
    while !rest.is_empty() {
        match stream.write(rest) {
            Ok(0) => return Err(Lost::WriteFailed),
            Ok(written) => {
                rest = &rest[written..];
                progress = Instant::now();
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                if progress.elapsed() >= stall_limit {
                    return Err(Lost::Stalled);
                }
            }
            Err(_) => return Err(Lost::WriteFailed),
        }
    }
    Ok(())
}

/// Single-quoted YAML scalar.
fn yaml_string(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "''"))
}

#[cfg(test)]
mod tests;
