//! The system clipboard: what Ctrl-V reads, and the native copy made beside
//! the terminal's own (OSC 52). Desktop tools do the work, off the UI thread.
//! Pictures pass through a private temporary directory that is removed as soon
//! as they are loaded; text never touches the disk.
use crate::{composer, external::Scratch, wake::Waker};
use std::{
    env, fs, io,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{fs::PermissionsExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel},
    },
    thread,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(20);
/// A clipboard owner that never answers must not leave a job behind.
const TIMEOUT: Duration = Duration::from_secs(10);
/// How long quitting waits for a copy that is still being written, and for a
/// tool to end.
const FLUSH: Duration = Duration::from_secs(1);
/// Text the composer could not hold is not read to the end.
const MAX_TEXT: u64 = composer::LIMIT as u64;
/// Well above the largest image that can be attached.
const MAX_IMAGE: u64 = 256 * 1024 * 1024;

/// What the clipboard held.
pub enum Contents {
    Image(Image),
    Text(String),
}

/// An image copied out of the clipboard; the file lives as long as this does.
pub struct Image {
    _scratch: Scratch,
    path: PathBuf,
}

impl Image {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// The commands that read the clipboard; tests supply their own.
struct Reader {
    /// Writes a PNG to the path, or fails when there is no image.
    image: fn(&Path) -> io::Result<Command>,
    /// Prints the text.
    text: fn() -> Command,
    timeout: Duration,
    max_text: u64,
    max_image: u64,
    /// The copies made here before, which the answer must include.
    after: Option<Sent>,
    /// Set when nobody waits for the answer any more: what runs is ended.
    cancelled: Arc<AtomicBool>,
}

impl Reader {
    fn system() -> Self {
        Self {
            image: image_command,
            text: text_command,
            timeout: TIMEOUT,
            max_text: MAX_TEXT,
            max_image: MAX_IMAGE,
            after: None,
            cancelled: Arc::default(),
        }
    }

    fn wanted(&self) -> bool {
        !self.cancelled.load(Ordering::Acquire)
    }

    /// The image if there is one and `images` allows it, else the text. Each
    /// has its own time to answer. Without text, what kept the image is said.
    fn read(&self, images: bool) -> Result<Contents, String> {
        if let Some(sent) = &self.after
            && !sent.settle(Instant::now() + self.timeout, || self.wanted())
        {
            return Err("The last copy is still on its way to the clipboard".into());
        }
        let nothing = if !images {
            "The clipboard has no text, and no more images fit this message".into()
        } else {
            match self.read_image(Instant::now() + self.timeout) {
                Ok(Some(image)) => return Ok(Contents::Image(image)),
                Ok(None) => "The clipboard has no image or text".into(),
                Err(reason) => reason,
            }
        };
        if !self.wanted() {
            return Err(SILENT.into());
        }
        let text = self.read_text(Instant::now() + self.timeout)?;
        if text.is_empty() {
            return Err(nothing);
        }
        Ok(Contents::Text(text))
    }

    /// `None` when the clipboard has no image, or no tool can say.
    fn read_image(&self, deadline: Instant) -> Result<Option<Image>, String> {
        let failed = |error: io::Error| format!("Could not read the clipboard: {error}");
        let scratch = Scratch::new().map_err(failed)?;
        let path = scratch.path().join("clipboard.png");
        let size = || fs::metadata(&path).map_or(0, |file| file.len());
        let mut command = (self.image)(&path).map_err(failed)?;
        let mut tool = match Tool::spawn(command.stdin(Stdio::null())) {
            Ok(tool) => tool,
            // The text reader names the missing tool.
            Err(_) => return Ok(None),
        };
        let within = || self.wanted() && size() <= self.max_image;
        if !tool.finish(deadline, within)? || size() > self.max_image {
            return Err("The clipboard image is too large".into());
        }
        // These tools report "no image" as an error, an empty file or both.
        Ok((size() > 0).then_some(Image {
            _scratch: scratch,
            path,
        }))
    }

    fn read_text(&self, deadline: Instant) -> Result<String, String> {
        let mut command = (self.text)();
        let name = command.get_program().to_string_lossy().into_owned();
        let mut tool =
            Tool::spawn(command.stdin(Stdio::null()).stdout(Stdio::piped())).map_err(|error| {
                match error.kind() {
                    io::ErrorKind::NotFound => {
                        format!("Ctrl+V needs {name} · paste text with your terminal's own key")
                    }
                    _ => format!("Could not run {name}: {error}"),
                }
            })?;
        let stdout = tool.0.stdout.take().expect("stdout is piped");
        let (tx, rx) = channel();
        let limit = self.max_text;
        // Ends when the tool does: dropping `tool` closes the pipe.
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let read = stdout.take(limit + 1).read_to_end(&mut bytes);
            let _ = tx.send(read.map(|_| bytes));
        });
        let bytes = loop {
            match rx.recv_timeout(POLL) {
                Ok(Ok(bytes)) => break bytes,
                Ok(Err(error)) => return Err(format!("Could not read the clipboard: {error}")),
                Err(RecvTimeoutError::Timeout) if self.wanted() && Instant::now() < deadline => {}
                Err(_) => return Err(SILENT.into()),
            }
        };
        if bytes.len() as u64 > limit {
            return Err("The clipboard text exceeds the composer limit".into());
        }
        // A failed tool means "no text"; there is then no output either.
        String::from_utf8(bytes).map_err(|_| "The clipboard text is not UTF-8".into())
    }
}

const SILENT: &str = "The clipboard did not answer";

/// A clipboard tool in its own process group. Dropped while it still runs, it
/// is killed with everything it started, and always reaped.
struct Tool(Child);

impl Tool {
    fn spawn(command: &mut Command) -> io::Result<Self> {
        command
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map(Self)
    }

    /// Writes all of `text` to the tool. False when it exited, `wanted` stopped
    /// holding or the time was up first. Never blocks on the pipe: a server
    /// the tool left behind can hold it open without reading.
    fn feed(
        &mut self,
        stdin: &mut ChildStdin,
        mut text: &[u8],
        deadline: Instant,
        wanted: impl Fn() -> bool,
    ) -> bool {
        let pipe = stdin.as_raw_fd();
        // SAFETY: plain calls on a descriptor that `stdin` keeps open.
        let ready = unsafe {
            let flags = libc::fcntl(pipe, libc::F_GETFL);
            flags >= 0 && libc::fcntl(pipe, libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0
        };
        if !ready {
            return false;
        }
        while !text.is_empty() {
            if !matches!(self.0.try_wait(), Ok(None)) || !wanted() || Instant::now() >= deadline {
                return false;
            }
            let mut room = libc::pollfd {
                fd: pipe,
                events: libc::POLLOUT,
                revents: 0,
            };
            // SAFETY: one valid pollfd, for the length of the call.
            unsafe { libc::poll(&mut room, 1, POLL.as_millis() as libc::c_int) };
            match stdin.write(text) {
                Ok(written) => text = &text[written..],
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => return false,
            }
        }
        true
    }

    /// Waits for the tool to exit. False when `within` stopped holding first.
    fn finish(&mut self, deadline: Instant, within: impl Fn() -> bool) -> Result<bool, String> {
        loop {
            match self.0.try_wait() {
                Ok(Some(_)) => return Ok(true),
                Ok(None) if !within() => return Ok(false),
                Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
                _ => return Err(SILENT.into()),
            }
        }
    }
}

impl Drop for Tool {
    fn drop(&mut self) {
        // Once it exited, a server it left behind (`wl-copy`, `xclip`) owns
        // the clipboard and must live on.
        if matches!(self.0.try_wait(), Ok(None)) {
            // SAFETY: the child is not reaped yet, so its group is still ours.
            unsafe { libc::kill(-(self.0.id() as libc::pid_t), libc::SIGKILL) };
            let _ = self.0.wait();
        }
    }
}

/// Reading the clipboard on its own thread: the owner of a selection can be
/// slow, or gone. Dropped before it is done, it ends the tool that runs and
/// removes what that wrote, so quitting leaves nothing behind.
pub struct ClipboardJob {
    contents: Receiver<Result<Contents, String>>,
    cancelled: Arc<AtomicBool>,
}

impl ClipboardJob {
    fn start(reader: Reader, images: bool, waker: Waker) -> io::Result<Self> {
        let cancelled = reader.cancelled.clone();
        let (tx, contents) = channel();
        thread::Builder::new()
            .name("clipboard".into())
            .spawn(move || {
                let _ = tx.send(reader.read(images));
                waker.ring();
            })?;
        Ok(Self {
            contents,
            cancelled,
        })
    }

    pub fn poll(&self) -> Option<Result<Contents, String>> {
        match self.contents.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("The clipboard reader failed".into())),
        }
    }
}

impl Drop for ClipboardJob {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        // The reader answers once its tool is gone, a poll interval from now.
        let _ = self.contents.recv_timeout(FLUSH);
    }
}

/// Where copied text goes. A plain writer is a terminal, reached with OSC 52;
/// terminals that refuse it ignore it.
pub trait Clipboard {
    fn copy(&mut self, text: &str) -> io::Result<()>;
}

impl<W: Write> Clipboard for W {
    fn copy(&mut self, text: &str) -> io::Result<()> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        write!(self, "\x1b]52;c;{}\x07", STANDARD.encode(text))?;
        self.flush()
    }
}

/// The terminal's clipboard, and the desktop's when it is this machine's.
pub struct Desktop {
    native: Option<Native>,
}

impl Desktop {
    pub fn system() -> Self {
        Self {
            native: copy_command().and_then(|command| Native::start(command, TIMEOUT, FLUSH).ok()),
        }
    }

    /// Reads the clipboard as the copies made so far leave it.
    pub fn read(&self, images: bool, waker: Waker) -> io::Result<ClipboardJob> {
        let reader = Reader {
            after: self.native.as_ref().map(Native::sent),
            ..Reader::system()
        };
        ClipboardJob::start(reader, images, waker)
    }
}

impl Clipboard for Desktop {
    fn copy(&mut self, text: &str) -> io::Result<()> {
        if let Some(native) = &self.native {
            native.send(text);
        }
        io::stdout().copy(text)
    }
}

/// One worker writes the copies in order, so an old one never lands last.
struct Native {
    copies: Arc<Copies>,
    flush: Duration,
}

#[derive(Default)]
struct Copies {
    queue: Mutex<Queue>,
    changed: Condvar,
}

#[derive(Default)]
struct Queue {
    /// Only the newest copy matters: it replaces one not begun yet.
    next: Option<String>,
    /// How many copies were asked for, and how many of them are over with:
    /// written, replaced by a newer one or given up.
    sent: u64,
    settled: u64,
    /// No more copies come: the worker ends after the last one.
    closing: bool,
    /// Nobody waits for the last one either: its tool is ended.
    abandoned: bool,
    ended: bool,
}

impl Copies {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn work(&self, command: impl Fn() -> Command, timeout: Duration) {
        while let Some((text, sent)) = self.next() {
            let wanted = || !self.lock().abandoned;
            write_native(command(), text.as_bytes(), timeout, wanted);
            self.lock().settled = sent;
            self.changed.notify_all();
        }
        self.lock().ended = true;
        self.changed.notify_all();
    }

    /// Waits for a copy to write, and says which it is; `None` once there will
    /// be none.
    fn next(&self) -> Option<(String, u64)> {
        let idle = |queue: &mut Queue| queue.next.is_none() && !queue.closing;
        let mut queue = self
            .changed
            .wait_while(self.lock(), idle)
            .unwrap_or_else(PoisonError::into_inner);
        let text = queue.next.take().filter(|_| !queue.abandoned)?;
        Some((text, queue.sent))
    }

    fn wait_for_end<'a>(
        &self,
        queue: MutexGuard<'a, Queue>,
        within: Duration,
    ) -> MutexGuard<'a, Queue> {
        self.changed
            .wait_timeout_while(queue, within, |queue| !queue.ended)
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }
}

impl Native {
    fn start(
        command: impl Fn() -> Command + Send + 'static,
        timeout: Duration,
        flush: Duration,
    ) -> io::Result<Self> {
        let copies = Arc::<Copies>::default();
        let worker = Arc::clone(&copies);
        thread::Builder::new()
            .name("copy".into())
            .spawn(move || worker.work(command, timeout))?;
        Ok(Self { copies, flush })
    }

    fn send(&self, text: &str) {
        let mut queue = self.copies.lock();
        queue.next = Some(text.to_owned());
        queue.sent += 1;
        self.copies.changed.notify_all();
    }

    fn sent(&self) -> Sent {
        Sent {
            count: self.copies.lock().sent,
            copies: Arc::clone(&self.copies),
        }
    }
}

/// The copies asked for up to some moment.
struct Sent {
    copies: Arc<Copies>,
    count: u64,
}

impl Sent {
    /// Waits until they are over with. False when `wanted` stopped holding or
    /// the time was up first.
    fn settle(&self, deadline: Instant, wanted: impl Fn() -> bool) -> bool {
        let mut queue = self.copies.lock();
        while queue.settled < self.count {
            if !wanted() || Instant::now() >= deadline {
                return false;
            }
            queue = self
                .copies
                .changed
                .wait_timeout(queue, POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }
}

impl Drop for Native {
    /// A copy just made still gets there; a tool that hangs is not left behind.
    fn drop(&mut self) {
        let mut queue = self.copies.lock();
        queue.closing = true;
        self.copies.changed.notify_all();
        let mut queue = self.copies.wait_for_end(queue, self.flush);
        if !queue.ended {
            queue.abandoned = true;
            drop(self.copies.wait_for_end(queue, self.flush));
        }
    }
}

/// Failure is silent: the terminal was asked as well, and the toast only says
/// that the copy was sent.
fn write_native(mut command: Command, text: &[u8], timeout: Duration, wanted: impl Fn() -> bool) {
    let deadline = Instant::now() + timeout;
    let Ok(mut tool) = Tool::spawn(command.stdin(Stdio::piped()).stdout(Stdio::null())) else {
        return;
    };
    let mut stdin = tool.0.stdin.take().expect("stdin is piped");
    if tool.feed(&mut stdin, text, deadline, &wanted) {
        drop(stdin);
        let _ = tool.finish(deadline, wanted);
    } else {
        // Before its input ends: it must not take a part for the whole copy.
        drop(tool);
    }
}

/// Whether the desktop, and so its clipboard, is on another machine.
fn remote() -> bool {
    ["SSH_CONNECTION", "SSH_TTY"]
        .iter()
        .any(|name| env::var_os(name).is_some())
}

/// Which of the Wayland tool `native` and `xclip` can reach the clipboard here.
/// Without the Wayland one, X11 programs still share it through XWayland. When
/// neither is installed, the one to install is named. `None` without a display.
fn linux_tool(
    native: &'static str,
    set: impl Fn(&str) -> bool,
    installed: impl Fn(&str) -> bool,
) -> Option<&'static str> {
    let x11 = set("DISPLAY");
    if set("WAYLAND_DISPLAY") && (installed(native) || !x11 || !installed("xclip")) {
        Some(native)
    } else {
        x11.then_some("xclip")
    }
}

fn wayland(native: &'static str) -> Option<bool> {
    let set = |name: &str| env::var_os(name).is_some_and(|value| !value.is_empty());
    linux_tool(native, set, on_path).map(|tool| tool == native)
}

/// Whether running `name` would find a program.
fn on_path(name: &str) -> bool {
    env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path).any(|directory| {
            fs::metadata(directory.join(name))
                .is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
        })
    })
}

/// The tool that sets this machine's clipboard, if its user is here.
fn copy_command() -> Option<fn() -> Command> {
    if remote() {
        None
    } else if cfg!(target_os = "macos") {
        Some(|| utf8("pbcopy", &[]))
    } else if wayland("wl-copy")? {
        Some(|| utf8("wl-copy", &["--type", "text/plain;charset=utf-8"]))
    } else {
        Some(|| utf8("xclip", &["-selection", "clipboard", "-in"]))
    }
}

fn text_command() -> Command {
    if cfg!(target_os = "macos") {
        utf8("pbpaste", &["-Prefer", "txt"])
    } else if wayland("wl-paste") == Some(true) {
        utf8("wl-paste", &["--no-newline", "--type", "text"])
    } else {
        utf8(
            "xclip",
            &["-selection", "clipboard", "-t", "UTF8_STRING", "-o"],
        )
    }
}

/// `pbcopy` and `pbpaste` follow the locale, and would garble text without one.
fn utf8(program: &str, args: &[&str]) -> Command {
    let mut command = Command::new(program);
    command.args(args);
    if cfg!(target_os = "macos") {
        command.env("LC_ALL", "en_US.UTF-8");
    }
    command
}

#[cfg(target_os = "macos")]
fn image_command(path: &Path) -> io::Result<Command> {
    let mut command = Command::new("osascript");
    command
        .args([
            "-e",
            "on run argv",
            "-e",
            "set picture to the clipboard as «class PNGf»",
            "-e",
            "set out to open for access (POSIX file (item 1 of argv)) with write permission",
            "-e",
            "write picture to out",
            "-e",
            "close access out",
            "-e",
            "end run",
        ])
        .arg(path)
        .stdout(Stdio::null());
    Ok(command)
}

#[cfg(not(target_os = "macos"))]
fn image_command(path: &Path) -> io::Result<Command> {
    let mut command = if wayland("wl-paste") == Some(true) {
        let mut command = Command::new("wl-paste");
        command.args(["--type", "image/png"]);
        command
    } else {
        let mut command = Command::new("xclip");
        command.args(["-selection", "clipboard", "-t", "image/png", "-o"]);
        command
    };
    command.stdout(fs::File::create(path)?);
    Ok(command)
}

#[cfg(test)]
mod tests;
