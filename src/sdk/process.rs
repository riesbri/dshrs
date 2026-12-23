//! The owned SDK child process: spawning, framing stdout and shutdown.

use crate::{
    attachments::Image,
    phase,
    sdk_frame::Frame,
    sdk_writer::{Class, Outbox, PendingSend},
    wake::Waker,
};
use serde_json::{Value, json};
use std::{
    fs::{File, OpenOptions, Permissions},
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        net::UnixStream,
    },
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::mpsc::{Receiver, TryRecvError, sync_channel},
    thread,
    time::{Duration, Instant},
};

/// Who can observe and end the Harness process.
pub(super) enum Owner {
    /// Launched by this frontend.
    Child(Child),
    /// Booted ahead of time. Its parent, the spare's holder, closes this
    /// connection when Harness exits, and ends Harness when told to or when
    /// this end closes.
    Holder(UnixStream),
}

impl Owner {
    pub(super) fn exited(&mut self) -> bool {
        match self {
            Self::Child(child) => matches!(child.try_wait(), Ok(Some(_))),
            Self::Holder(holder) => {
                let _ = holder.set_nonblocking(true);
                // The holder sends nothing more, so any answer is the end.
                match holder.read_exact(&mut [0]) {
                    Ok(()) => true,
                    Err(error) => !matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ),
                }
            }
        }
    }

    /// Ends Harness at once and waits until it is gone.
    fn kill(&mut self) {
        match self {
            Self::Child(child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
            Self::Holder(holder) => {
                let _ = holder.set_nonblocking(false);
                let _ = holder.set_read_timeout(Some(Duration::from_secs(1)));
                let _ = holder.write_all(b"k");
                let _ = holder.read_exact(&mut [0]);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn pid(&self) -> u32 {
        match self {
            Self::Child(child) => child.id(),
            Self::Holder(_) => panic!("not launched here"),
        }
    }

    #[cfg(test)]
    pub(super) fn wait(&mut self) {
        while !self.exited() {
            thread::sleep(Duration::from_millis(5));
        }
    }
}

/// An owned Harness SDK subprocess speaking newline-delimited JSON-RPC.
pub struct Sdk {
    pub(super) owner: Owner,
    pub(super) writer: Outbox,
    pub(super) output: Receiver<io::Result<Value>>,
    pub(super) next_id: u64,
}

/// The Harness command line for these patch layers.
pub(crate) fn command(
    binary: &str,
    profile: &str,
    home: Option<&Path>,
    patches: &[&Path],
) -> Command {
    let mut command = Command::new(binary);
    command.args(["--profile", profile]);
    for patch in patches {
        command.arg("--patch").arg(patch);
    }
    if let Some(home) = home {
        command.env("DSH_HOME", home);
    }
    command
}

/// Creates or empties a log that only this user can read. The temp folder can be shared
/// between users, so a link or a file that someone else put at `path` is refused.
fn create_log(path: &Path) -> io::Result<File> {
    // Appending, so Harness's stderr and skipped stdout lines interleave
    // whole rather than overwrite each other.
    let log = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = log.metadata()?;
    if !metadata.is_file() || metadata.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} belongs to someone else", path.display()),
        ));
    }
    log.set_permissions(Permissions::from_mode(0o600))?;
    log.set_len(0)?;
    Ok(log)
}

/// Starts Harness on pipes with stderr in `log`, so diagnostics never reach
/// the terminal. The log stays open, as its file may be rotated away.
pub(crate) fn spawn_piped(command: &mut Command, log: &Path) -> io::Result<(Child, File)> {
    let noise = create_log(log)?;
    let child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(noise.try_clone()?)
        .spawn()?;
    Ok((child, noise))
}

impl Sdk {
    pub(super) fn spawn(mut command: Command, log: &Path, waker: Waker) -> io::Result<Self> {
        phase::mark("child_spawn_start", "-");
        let (mut child, noise) = spawn_piped(&mut command, log)?;
        phase::mark("child_spawned", "-");
        let input = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        Self::attach(Owner::Child(child), input, stdout, noise, waker)
    }

    /// Speaks to a running Harness over its pipes, ending it on failure.
    /// Nothing has been sent to it when this returns.
    pub(super) fn attach(
        mut owner: Owner,
        input: ChildStdin,
        stdout: ChildStdout,
        mut noise: File,
        waker: Waker,
    ) -> io::Result<Self> {
        let writer = Outbox::spawn(input, waker.clone()).inspect_err(|_| owner.kill())?;
        let (send, output) = sync_channel(256);
        if let Err(error) = thread::Builder::new()
            .name("sdk-reader".into())
            .spawn(move || {
                let mut stdout = BufReader::new(stdout);
                let mut line = Vec::new();
                // After a malformed frame the session is closed; keep draining so
                // Harness never blocks on, or fails writing to, its stdout.
                let mut closed = false;
                loop {
                    line.clear();
                    let frame = match stdout.read_until(b'\n', &mut line) {
                        Ok(0) => break,
                        Ok(_) if closed => continue,
                        Ok(_) => match stdout_line(&line) {
                            StdoutLine::Frame(frame) => Ok(frame),
                            StdoutLine::Noise => {
                                // Only the size: stdout may carry private text.
                                let size = line.trim_ascii().len();
                                if size > 0 {
                                    let _ = writeln!(
                                        noise,
                                        "dshrs: ignored {size} bytes of non-protocol SDK stdout"
                                    );
                                }
                                continue;
                            }
                            StdoutLine::Malformed(error) => Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("Harness sent a malformed protocol frame ({error})"),
                            )),
                        },
                        Err(error) => {
                            let _ = send.send(Err(error));
                            break;
                        }
                    };
                    closed = frame.is_err();
                    if send.send(frame).is_err() {
                        break;
                    }
                    waker.ring();
                }
                // The output closed: let the loop see the disconnection now.
                drop(send);
                waker.ring();
            })
        {
            writer.force();
            owner.kill();
            return Err(error);
        }
        phase::mark("sdk_threads_ready", "-");
        Ok(Self {
            owner,
            writer,
            output,
            next_id: 0,
        })
    }

    pub(super) fn request(
        &mut self,
        method: &'static str,
        params: Value,
        timeout: Duration,
    ) -> io::Result<PendingRequest> {
        self.next_id += 1;
        let frame = Frame::request(self.next_id, method, params)?;
        self.enqueue_request(frame, timeout)
    }

    pub(super) fn query(
        &mut self,
        session: &str,
        text: &str,
        images: &[Image],
        timeout: Duration,
    ) -> io::Result<PendingRequest> {
        self.next_id += 1;
        let frame = Frame::query(self.next_id, session.to_owned(), text.to_owned(), images)?;
        self.enqueue_request(frame, timeout)
    }

    fn enqueue_request(&self, frame: Frame, timeout: Duration) -> io::Result<PendingRequest> {
        let deadline = Instant::now() + timeout;
        let send = self
            .writer
            .enqueue(frame, Class::Ordinary, Some(deadline))
            .map_err(io::Error::other)?;
        Ok(PendingRequest {
            id: self.next_id,
            deadline,
            send: Some(send),
        })
    }

    pub(super) fn wait(&mut self, session: &str) -> io::Result<PendingWait> {
        self.next_id += 1;
        let frame = Frame::request(self.next_id, "session/wait", json!({"sessionId": session}))?;
        let send = self
            .writer
            .enqueue(frame, Class::Settlement, None)
            .map_err(io::Error::other)?;
        Ok(PendingWait {
            id: self.next_id,
            _send: Some(send),
        })
    }

    pub(super) fn respond(&self, id: Value, result: Value) -> io::Result<()> {
        self.writer
            .respond(Frame::response(id, result)?)
            .map_err(io::Error::other)
    }

    pub(super) fn respond_error(&self, id: Value, error: Value) -> io::Result<()> {
        self.writer
            .respond(Frame::error(id, error)?)
            .map_err(io::Error::other)
    }

    pub fn next(&mut self) -> io::Result<Option<Value>> {
        match self.output.try_recv() {
            Ok(frame) => frame.map(Some),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                Err(io::Error::other("Harness closed its SDK output"))
            }
        }
    }
}

/// Names the usual reason an npm-installed Harness dies before its first frame.
pub(super) fn node_failure(log: &Path) -> &'static str {
    let mut head = String::new();
    let read = File::open(log).and_then(|file| file.take(8192).read_to_string(&mut head));
    if read.is_ok()
        && (head.contains("env: node: No such file")
            || head.contains("env: \u{2018}node\u{2019}: No such file")
            || (head.contains("Library not loaded") && head.contains("/bin/node")))
    {
        "Node.js is missing or broken: check `node --version`, then `dshrs doctor`. "
    } else {
        ""
    }
}

impl Drop for Sdk {
    fn drop(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(2);
        self.next_id += 1;
        if let Ok(frame) = Frame::request(self.next_id, "shutdown", Value::Null) {
            self.writer.shutdown(frame);
        }
        while Instant::now() < deadline {
            if self.owner.exited() {
                self.writer.force();
                return;
            }
            // A noisy child must not starve the shutdown deadline.
            for _ in 0..256 {
                if self.output.try_recv().is_err() {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        self.writer.force();
        self.owner.kill();
    }
}

/// One line of SDK stdout. Harness reserves stdout for JSON-RPC 2.0 frames,
/// but a composed plugin can still print to it.
pub(super) enum StdoutLine {
    Frame(Value),
    /// Cannot be a frame (text, a JSON log record): logged and skipped.
    Noise,
    /// Claims to be JSON-RPC but cannot be decoded. It may have been a reply,
    /// so it must not be skipped as if nothing were lost.
    Malformed(String),
}

pub(super) fn stdout_line(line: &[u8]) -> StdoutLine {
    // Error texts name a position, never the content, which may be private.
    match serde_json::from_slice::<Value>(line) {
        Ok(frame) if frame["jsonrpc"] == "2.0" => {
            // A request or notification names its method; a reply carries an
            // id and exactly one of result and error. Anything else could be
            // a reply that can no longer be matched.
            if frame["method"].is_string()
                || (frame.get("id").is_some()
                    && frame.get("result").is_some() != frame.get("error").is_some())
            {
                StdoutLine::Frame(frame)
            } else {
                StdoutLine::Malformed("a JSON-RPC frame without a method or a reply".into())
            }
        }
        Ok(value) if protocol_like(&value) => {
            StdoutLine::Malformed("not a JSON-RPC 2.0 frame".into())
        }
        Ok(_) => StdoutLine::Noise,
        Err(error) if protocol_text(line) => StdoutLine::Malformed(error.to_string()),
        Err(_) => StdoutLine::Noise,
    }
}

/// A decoded value shaped like a JSON-RPC message, or a batch of them.
fn protocol_like(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            map.contains_key("jsonrpc")
                || (map.contains_key("id")
                    && ["result", "error", "method"]
                        .iter()
                        .any(|key| map.contains_key(*key)))
        }
        Value::Array(items) => items.iter().any(protocol_like),
        _ => false,
    }
}

/// Undecodable text naming JSON-RPC keys: a cut-short or corrupted frame.
fn protocol_text(line: &[u8]) -> bool {
    let has = |key: &[u8]| line.windows(key.len()).any(|window| window == key);
    has(b"\"jsonrpc\"")
        || (has(b"\"id\"") && (has(b"\"result\"") || has(b"\"error\"") || has(b"\"method\"")))
}

/// An SDK request that must answer within its deadline.
pub(super) struct PendingRequest {
    pub(super) id: u64,
    pub(super) deadline: Instant,
    // Absent only in tests which inject replies without enqueuing a frame.
    pub(super) send: Option<PendingSend>,
}

impl PendingRequest {
    pub(super) fn expired(&self, now: Instant) -> bool {
        now >= self.deadline
    }

    pub(super) fn cancel(&self) -> bool {
        self.send.as_ref().is_some_and(PendingSend::cancel)
    }
}

pub(super) struct PendingWait {
    pub(super) id: u64,
    pub(super) _send: Option<PendingSend>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn harness_log_is_private_and_never_follows_a_link() {
        let root = std::env::temp_dir().join(format!("dshrs-private-log-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let log = root.join("harness.log");
        fs::write(&log, "old").unwrap();
        fs::set_permissions(&log, Permissions::from_mode(0o644)).unwrap();
        create_log(&log).unwrap();
        let metadata = fs::metadata(&log).unwrap();
        assert_eq!((metadata.len(), metadata.mode() & 0o777), (0, 0o600));

        let (target, link) = (root.join("target"), root.join("link"));
        fs::write(&target, "keep").unwrap();
        symlink(&target, &link).unwrap();
        assert!(create_log(&link).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
        fs::remove_dir_all(root).unwrap();
    }
}
