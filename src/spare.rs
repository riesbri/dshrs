//! One pre-booted Harness kept ready for the next window (docs/adr/0020).
//!
//! A holder, this same binary in a hidden mode, boots Harness exactly as a cold
//! launch would and waits. The next window that would have launched the very
//! same Harness takes over its pipes; anything else launches its own. After the
//! handover the holder only stays as Harness's parent, so that Harness is
//! always reaped and never outlives its window.
use crate::{
    bridge::Endpoint,
    catalog::overlay::Selected,
    cli::Options,
    desktop,
    optimization::{Optimization, PROFILE},
    sdk::{launch_patches, log_path, process},
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    net::{
        AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
        SendAncillaryMessage, SendFlags, SocketAddrUnix, SocketType, connect, recvmsg, sendmsg,
        socket,
    },
    process::{Pid, WaitId, WaitIdOptions, waitid},
};
use serde_json::{Map, Value, json};
use std::{
    env, fs,
    io::{self, IoSlice, IoSliceMut, Read, Write},
    mem::MaybeUninit,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt, MetadataExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime},
};

/// The hidden mode's argument.
pub const COMMAND: &str = "__spare";
const SWITCH: &str = "DSHRS_WARM_START";

/// How long an unclaimed spare may wait.
const MAX_AGE: Duration = Duration::from_secs(4 * 60 * 60);
/// The most a window waits for a spare before launching its own Harness, from
/// connecting to holding its descriptors.
const CLAIM_TIMEOUT: Duration = Duration::from_secs(1);
/// How fast a waiting Harness must answer to be handed over.
const HEALTH_TIMEOUT: Duration = Duration::from_millis(500);
/// Longer than `CLAIM_TIMEOUT`: the window decides first.
const RECEIPT_TIMEOUT: Duration = Duration::from_secs(5);
const BOOT_TIMEOUT: Duration = Duration::from_secs(60);
const EXIT_GRACE: Duration = Duration::from_secs(2);
const MOVED: &str = "the folder was moved or replaced";
/// How often a waiting spare looks whether it still fits. Kept until a window
/// asked, an outdated one would only hold memory and, once a reminder has been
/// added, be a second Harness beside it.
const LOOK: Duration = Duration::from_secs(5);
/// Bounds a message between a window and a holder; mostly the environment.
const MAX_MESSAGE: usize = 4 * 1024 * 1024;
/// Harness's input and output, the plugin's socket and the log.
const DESCRIPTORS: usize = 4;

/// Variables that name a window and nothing else. Any other difference means
/// Harness could behave differently, so the window launches its own. That
/// covers the per-launch identity macOS gives a terminal app, which decides
/// the folders Harness may open.
const WINDOW_VARIABLES: &[&str] = &[
    "_",
    "COLUMNS",
    "GPG_TTY",
    "ITERM_SESSION_ID",
    "KITTY_WINDOW_ID",
    "LINES",
    "OLDPWD",
    "PWD",
    "SHLVL",
    "SSH_CLIENT",
    "SSH_CONNECTION",
    "SSH_TTY",
    "STARSHIP_SESSION_KEY",
    "TERM_SESSION_ID",
    "TMUX",
    "TMUX_PANE",
    "WEZTERM_PANE",
    "WINDOWID",
    "ZELLIJ_PANE_ID",
];
const HERDR_VARIABLES: &str = "HERDR_";

/// A Harness taken over from its holder, not yet initialized.
pub struct Ready {
    pub input: ChildStdin,
    pub output: ChildStdout,
    pub bridge: UnixStream,
    /// What the plugin already said.
    pub received: Vec<u8>,
    pub log: PathBuf,
    /// `log`, open: its file may be gone by now.
    pub noise: fs::File,
    /// Open for as long as the holder may keep Harness running.
    pub holder: UnixStream,
}

impl Ready {
    /// Whether Harness let go of its input or output. The holder may not have
    /// noticed yet, and a request sent now would be lost.
    pub fn hung_up(&self) -> bool {
        // macOS reports a closed other end only if some event is asked for.
        let mut pipes = [
            PollFd::new(&self.input, PollFlags::IN),
            PollFd::new(&self.output, PollFlags::IN),
        ];
        let closed = PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL;
        poll(&mut pipes, Some(&Timespec::default())).is_err()
            || pipes.iter().any(|pipe| pipe.revents().intersects(closed))
    }
}

/// The spare as one window sees it: the exact launch it can stand in for.
pub struct Spare {
    dir: PathBuf,
    /// Everything that decides which Harness is booted.
    launch: Value,
    /// The start model, whose listing the spare reads ahead of time.
    route: Value,
}

impl Spare {
    /// None when this launch must not share: a development runtime, profile or
    /// patch, no bridge, or switched off.
    pub fn new(options: &Options, catalog: Option<&Selected>, cwd: &Path) -> Option<Self> {
        if switched_off() || !options.bridge || !options.patches.is_empty() {
            return None;
        }
        if options.profile != PROFILE {
            return None;
        }
        let home = match &options.home {
            Some(home) => home.clone(),
            None => desktop::default_home().ok()?,
        };
        let catalog = match catalog.map(Selected::paths) {
            Some([anchor, file]) => json!([anchor.to_str()?, file.to_str()?]),
            None => Value::Null,
        };
        Some(Self {
            dir: directory().ok()?,
            launch: json!({
                "dshrs": env::current_exe().ok()?.to_str()?,
                "dsh": options.dsh,
                "home": home.to_str()?,
                // Harness resolves its own default differently from a given home.
                "home option": options.home.is_some(),
                "catalog": catalog,
                "directory": cwd.to_str()?,
                "umask": umask(),
            }),
            route: json!({"provider": options.provider, "model": options.model}),
        })
    }

    /// Takes the waiting Harness if it is the one this window would launch.
    pub fn claim(&self) -> Option<Ready> {
        let claimed = self.try_claim();
        let outcome = match &claimed {
            Ok(_) => "warm".to_owned(),
            Err(reason) => format!("cold: {reason}"),
        };
        crate::phase::mark("spare_claimed", format_args!("ok={}", claimed.is_ok()));
        record(&outcome);
        claimed.ok()
    }

    fn try_claim(&self) -> Result<Ready, String> {
        let deadline = Instant::now() + CLAIM_TIMEOUT;
        let holder =
            connect_now(&self.dir.join("socket")).map_err(|_| {
                match fs::read_to_string(self.dir.join("refused")) {
                    Ok(reason) => format!("no spare was waiting; {reason}"),
                    Err(_) => "no spare was waiting".into(),
                }
            })?;
        self.request(holder, deadline)
            .map_err(|error| match error.kind() {
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => {
                    "the spare did not answer in time".to_owned()
                }
                io::ErrorKind::UnexpectedEof => "another window took the spare".to_owned(),
                _ => error.to_string(),
            })
    }

    fn request(&self, holder: UnixStream, deadline: Instant) -> io::Result<Ready> {
        let env = environment().ok_or_else(|| io::Error::other("the environment is not text"))?;
        let actual = stamp(Path::new("."));
        let claim = json!({"launch": self.launch, "actual directory": actual, "env": env});
        send(&holder, &claim, &[], deadline)?;
        let (offer, descriptors) = receive(&holder, deadline)?;
        if let Some(reason) = offer["refused"].as_str() {
            return Err(io::Error::other(reason.to_owned()));
        }
        let (Ok([input, output, bridge, noise]), Some(received), Some(log)) = (
            <[OwnedFd; DESCRIPTORS]>::try_from(descriptors),
            offer["received"].as_str(),
            offer["log"].as_str(),
        ) else {
            return Err(io::Error::other("the spare sent an incomplete offer"));
        };
        // Once this has gone Harness is this window's.
        send(&holder, &json!("taken"), &[], deadline)?;
        Ok(Ready {
            input: input.into(),
            output: output.into(),
            bridge: bridge.into(),
            received: received.into(),
            log: log.into(),
            noise: noise.into(),
            holder,
        })
    }

    /// Boots a spare for the next window, unless one is already there.
    pub fn prepare(&self) {
        let Ok(program) = env::current_exe() else {
            return;
        };
        let holder = Command::new(program)
            .arg(COMMAND)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut holder) = holder else { return };
        if let (Some(mut input), Some(mut output)) = (holder.stdin.take(), holder.stdout.take()) {
            let order = json!({"launch": self.launch, "route": self.route});
            let _ = input.write_all(order.to_string().as_bytes());
            // Until it has left the terminal, this process exiting could hang
            // it up. That takes a few milliseconds, or the pipe closes.
            let _ = output.read_exact(&mut [0]);
        }
        // It outlives this window or not; reap it if it does not.
        let _ = thread::Builder::new()
            .name("spare-reaper".into())
            .spawn(move || holder.wait());
    }
}

fn switched_off() -> bool {
    env::var(SWITCH).is_ok_and(|value| matches!(value.as_str(), "0" | "off"))
}

/// How this launch went, for `dshrs doctor`.
pub fn record(outcome: &str) {
    if let Ok(dir) = directory() {
        let _ = fs::write(dir.join("last"), outcome);
    }
}

/// One line for `dshrs doctor`.
pub fn status() -> String {
    if switched_off() {
        return format!("off ({SWITCH})");
    }
    let Ok(dir) = directory() else {
        return "unavailable: no private state directory".into();
    };
    let note = |name| fs::read_to_string(dir.join(name)).ok();
    let waiting = match lock(&dir) {
        Ok(None) => "a spare Harness is ready or starting".into(),
        _ => match note("refused") {
            Some(reason) => format!("no spare; {reason}"),
            None => "no spare waiting".into(),
        },
    };
    match note("last") {
        Some(last) => format!("{waiting}; last launch {last}"),
        None => waiting,
    }
}

/// Private to the user: whoever can connect to the socket gets a Harness with
/// the user's credentials.
fn directory() -> io::Result<PathBuf> {
    let dir = crate::managed::state_dir()?.join("spare");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let found = fs::symlink_metadata(&dir)?;
    let user = rustix::process::geteuid().as_raw();
    if !found.is_dir() || found.uid() != user || found.mode() & 0o077 != 0 {
        return Err(io::Error::other("The spare directory is not private."));
    }
    Ok(dir)
}

/// Held by the one holder whose Harness is waiting or booting; None if taken.
fn lock(dir: &Path) -> io::Result<Option<fs::File>> {
    let file = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}

fn umask() -> Value {
    let mask = rustix::process::umask(rustix::fs::Mode::empty());
    rustix::process::umask(mask);
    json!(mask.bits())
}

/// None if a name or value is not UTF-8, which could not be compared.
fn environment() -> Option<Map<String, Value>> {
    env::vars_os()
        .map(|(name, value)| {
            Some((
                name.into_string().ok()?,
                Value::String(value.into_string().ok()?),
            ))
        })
        .collect()
}

/// The window variables to change, or the name of a difference that matters.
fn window_changes(
    held: &Map<String, Value>,
    wanted: &Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let mut changes = Map::new();
    for name in held.keys().chain(wanted.keys()) {
        let value = wanted.get(name);
        if held.get(name) == value {
            continue;
        }
        if !WINDOW_VARIABLES.contains(&name.as_str()) && !name.starts_with(HERDR_VARIABLES) {
            return Err(name.clone());
        }
        changes.insert(name.clone(), value.cloned().unwrap_or(Value::Null));
    }
    Ok(changes)
}

/// Identifies a file's content without reading it. Any write or replacement
/// changes it; a directory only changes by being replaced.
type Stamp = Option<(u64, u64, Option<(i64, i64, u64)>)>;

/// Everything Harness 0.3.0-rc.5 reads once at boot and never again.
/// Credentials are absent because Harness watches that file itself.
fn stamps(launch: &Value) -> Vec<(PathBuf, Stamp)> {
    let path = |key: &str| PathBuf::from(launch[key].as_str().unwrap_or_default());
    let (home, directory) = (path("home"), path("directory"));
    let profile = home.join("profiles").join(PROFILE);
    let mut files = vec![
        path("dshrs"),
        path("dsh"),
        directory.clone(),
        directory.join(".env"),
        home.join(".env"),
        home.join("cordis.patch.yml"),
        home.join("storages/schedule.json"),
        profile.join("cordis.patch.yml"),
        profile.join("package.json"),
        profile.join("compatibility.json"),
    ];
    let catalog = launch["catalog"].as_array().into_iter().flatten();
    files.extend(catalog.filter_map(Value::as_str).map(PathBuf::from));
    files
        .into_iter()
        .map(|file| {
            let stamp = stamp(&file);
            (file, stamp)
        })
        .collect()
}

fn stamp(file: &Path) -> Stamp {
    fs::metadata(file).ok().map(|found| {
        let content = (!found.is_dir()).then(|| (found.ctime(), found.ctime_nsec(), found.size()));
        (found.dev(), found.ino(), content)
    })
}

/// The hidden mode: boots one Harness and waits to hand it over.
pub fn hold() -> io::Result<()> {
    // Leave the window's terminal, or closing it would end this process.
    rustix::process::setsid()?;
    io::stdout().write_all(b"\n")?;
    io::stdout().flush()?;
    let mut order = String::new();
    io::stdin()
        .take(MAX_MESSAGE as u64)
        .read_to_string(&mut order)?;
    let order: Value = serde_json::from_str(&order)?;
    let dir = directory()?;
    let Some(lock) = lock(&dir)? else {
        return Ok(());
    };
    let refused = dir.join("refused");
    let _ = fs::remove_file(&refused);
    let mut held = match Held::prepare(&order) {
        Ok(held) => held,
        Err(reason) => return fs::write(refused, reason.to_string()),
    };
    let socket = dir.join("socket");
    // Holding the lock, so a socket still there was left by a crash.
    let _ = fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)?;
    let claimed = held.wait(&listener);
    if let Err(reason) = &claimed {
        let _ = fs::write(refused, reason.to_string());
    }
    // Before the window is answered: it prepares the next spare, which must
    // find the place free. Others still queued see the socket close and launch
    // their own.
    let _ = fs::remove_file(&socket);
    drop((listener, lock));
    let Some((window, fit)) = claimed? else {
        return Ok(());
    };
    if let Err(reason) = fit {
        let deadline = Instant::now() + CLAIM_TIMEOUT;
        return send(&window, &json!({"refused": reason}), &[], deadline);
    }
    held.hand_over(&window)?;
    let Held {
        pipes,
        plugin,
        harness,
        ..
    } = held;
    // Harness must see its input close when its window goes away, so no copy
    // may stay here.
    drop((pipes, plugin));
    harness.serve(window)
}

/// A Harness process, ended with this value.
struct Harness {
    child: Child,
    _bridge: Endpoint,
    _optimization: Option<Optimization>,
}

impl Harness {
    /// Stays until Harness has exited, ending it if its window goes away.
    fn serve(mut self, mut window: UnixStream) -> io::Result<()> {
        let pid = Pid::from_child(&self.child);
        let signal = window.try_clone()?;
        // Observes the exit without reaping, so the PID stays Harness's own
        // until this value is dropped.
        thread::spawn(move || {
            let exited = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
            while let Err(rustix::io::Errno::INTR) = waitid(WaitId::Pid(pid), exited) {}
            let _ = signal.shutdown(std::net::Shutdown::Both);
        });
        // A byte asks for an immediate end; otherwise Harness saw its input
        // close as well and gets the usual time to finish.
        let asked = loop {
            match window.read(&mut [0]) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                read => break matches!(read, Ok(1)),
            }
        };
        if asked {
            let _ = self.child.kill();
        }
        Ok(())
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let deadline = Instant::now() + EXIT_GRACE;
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A booted Harness with this process on its pipes. Fields drop in order: its
/// input closes, which makes Harness exit, before `harness` waits for that.
struct Held {
    pipes: (ChildStdin, ChildStdout),
    noise: fs::File,
    plugin: Plugin,
    harness: Harness,
    launch: Value,
    env: Map<String, Value>,
    stamps: Vec<(PathBuf, Stamp)>,
    born: SystemTime,
}

impl Held {
    /// Boots Harness and has it confirm that it may wait.
    fn prepare(order: &Value) -> io::Result<Self> {
        let mut held = Self::boot(&order["launch"])?;
        let answer = held
            .plugin
            .call("spare/prepare", &order["route"], BOOT_TIMEOUT)?;
        match answer["refused"].as_str() {
            Some(reason) => Err(io::Error::other(reason.to_owned())),
            None => Ok(held),
        }
    }

    fn boot(launch: &Value) -> io::Result<Self> {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let catalog = launch["catalog"].as_array().map(|paths| {
            let path = |index: usize| PathBuf::from(text(&paths[index]));
            Selected::new(path(0), path(1))
        });
        let home = PathBuf::from(text(&launch["home"]));
        // Taken first, so a change while Harness boots counts as one.
        let stamps = stamps(launch);
        // Harness gets this process's directory, not the name it was ordered
        // by, which may have moved on since the window started.
        let directory = PathBuf::from(text(&launch["directory"]));
        let actual = stamp(Path::new("."));
        if actual.is_none() || !stamps.contains(&(directory, actual)) {
            return Err(io::Error::other(MOVED));
        }
        let env = environment().ok_or_else(|| io::Error::other("the environment is not text"))?;
        let (endpoint, listener) = Endpoint::create()?;
        let optimization = Optimization::prepare(PROFILE, catalog.as_ref())?;
        let overlay = optimization.as_ref().map(Optimization::patch);
        let patches = launch_patches(overlay, &[], Some(endpoint.patch()));
        let home = (launch["home option"] == true).then_some(home.as_path());
        let mut command = process::command(&text(&launch["dsh"]), PROFILE, home, &patches);
        let (mut child, noise) = process::spawn_piped(&mut command, &log_path())?;
        let pipes = (
            child.stdin.take().expect("piped stdin"),
            child.stdout.take().expect("piped stdout"),
        );
        let mut harness = Harness {
            child,
            _bridge: endpoint,
            _optimization: optimization,
        };
        let plugin = Plugin::accept(&listener, &mut harness.child)?;
        Ok(Self {
            pipes,
            noise,
            plugin,
            harness,
            launch: launch.clone(),
            env,
            stamps,
            born: SystemTime::now(),
        })
    }

    /// The wall clock counts time asleep; a clock set back expires it too.
    fn expired(&self) -> bool {
        !self.born.elapsed().is_ok_and(|age| age < MAX_AGE)
    }

    /// Waits for a window and says whether Harness fits it. Either way the
    /// wait is over: the latest launch decides what the next spare is for.
    /// None once this one is too old, an error once it can fit no window.
    fn wait(
        &mut self,
        listener: &UnixListener,
    ) -> io::Result<Option<(UnixStream, Result<(), String>)>> {
        // Kept across claims, so that abandoned ones cannot put it off.
        let mut look = Instant::now() + LOOK;
        while !self.expired() {
            let left = look.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.unchanged().map_err(io::Error::other)?;
                look = Instant::now() + LOOK;
                continue;
            }
            let left = Timespec::try_from(left).map_err(io::Error::other)?;
            let mut ready = [
                PollFd::new(listener, PollFlags::IN),
                PollFd::new(&self.plugin.stream, PollFlags::IN),
            ];
            match poll(&mut ready, Some(&left)) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
            let [window, plugin] = ready.map(|fd| !fd.revents().is_empty());
            if plugin {
                self.plugin.fill()?;
            }
            if window {
                let (window, _) = listener.accept()?;
                // A window that gave up before asking changes nothing.
                let Ok((claim, _)) = receive(&window, Instant::now() + CLAIM_TIMEOUT) else {
                    continue;
                };
                let fit = self.adopt(&claim);
                return Ok(Some((window, fit)));
            }
        }
        Ok(None)
    }

    /// Whether everything Harness read at boot is still as it was then.
    fn unchanged(&self) -> Result<(), String> {
        let now = stamps(&self.launch);
        match self.stamps.iter().zip(&now).find(|(old, new)| old != new) {
            Some((_, (file, _))) if self.launch["directory"].as_str() == file.to_str() => {
                Err(MOVED.into())
            }
            Some((_, (file, _))) => Err(format!("{} changed", file.display())),
            None => Ok(()),
        }
    }

    /// Turns Harness into the one the claiming window would have launched, or
    /// says what makes that impossible. Names only: values may be secret.
    fn adopt(&mut self, claim: &Value) -> Result<(), String> {
        // Again: the computer may have slept since the last look.
        if self.expired() {
            return Err("the spare was too old".into());
        }
        let held = self.launch.as_object().into_iter().flatten();
        for (name, value) in held {
            if claim["launch"][name] != *value {
                return Err(format!("the spare was for another {name}"));
            }
        }
        // The window's own directory, which its path may no longer name.
        let actual = json!(stamp(Path::new(".")));
        if actual.is_null() || claim["actual directory"] != actual {
            return Err(MOVED.into());
        }
        let wanted = claim["env"].as_object().ok_or("the claim was incomplete")?;
        let changes = window_changes(&self.env, wanted)
            .map_err(|name| format!("the environment variable {name} changed"))?;
        self.unchanged()?;
        self.plugin
            .call("spare/adopt", &json!({"env": changes}), HEALTH_TIMEOUT)
            .map_err(|_| "the spare did not answer in time".to_owned())?;
        Ok(())
    }

    /// Passes Harness's pipes on. macOS can break a descriptor whose sender
    /// closed it in transit, hence the receipt.
    fn hand_over(&self, window: &UnixStream) -> io::Result<()> {
        let (input, output) = &self.pipes;
        let received = std::str::from_utf8(&self.plugin.received).map_err(io::Error::other)?;
        let offer = json!({"received": received, "log": log_path().to_str()});
        let descriptors: [_; DESCRIPTORS] = [
            input.as_fd(),
            output.as_fd(),
            self.plugin.stream.as_fd(),
            self.noise.as_fd(),
        ];
        let deadline = Instant::now() + RECEIPT_TIMEOUT;
        send(window, &offer, &descriptors, deadline)?;
        receive(window, deadline).map(drop)
    }
}

/// The bridge plugin's connection while no window has it.
struct Plugin {
    stream: UnixStream,
    /// Whole and partial lines for the window: `bridge/ready` and anything
    /// that is not a reply to `call`.
    received: Vec<u8>,
}

impl Plugin {
    fn accept(listener: &UnixListener, harness: &mut Child) -> io::Result<Self> {
        listener.set_nonblocking(true)?;
        let deadline = Instant::now() + BOOT_TIMEOUT;
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false)?;
                    return Ok(Self {
                        stream,
                        received: Vec::new(),
                    });
                }
                Err(error) if error.kind() != io::ErrorKind::WouldBlock => return Err(error),
                Err(_) if harness.try_wait()?.is_some() || Instant::now() > deadline => {
                    return Err(io::Error::other("Harness did not start"));
                }
                Err(_) => thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    fn call(&mut self, method: &str, params: &Value, timeout: Duration) -> io::Result<Value> {
        let deadline = Instant::now() + timeout;
        // Text, so it can never answer one of the window's numbered requests.
        let request = json!({"jsonrpc": "2.0", "id": method, "method": method, "params": params});
        send(&self.stream, &request, &[], deadline)?;
        loop {
            let mut start = 0;
            while let Some(length) = self.received[start..]
                .iter()
                .position(|&byte| byte == b'\n')
            {
                let end = start + length + 1;
                let frame: Value = serde_json::from_slice(&self.received[start..end])?;
                if frame["id"] == method {
                    self.received.drain(start..end);
                    return match frame["error"]["message"].as_str() {
                        Some(error) => Err(io::Error::other(error.to_owned())),
                        None => Ok(frame["result"].clone()),
                    };
                }
                start = end;
            }
            wait_until(&self.stream, PollFlags::IN, deadline)?;
            self.fill()?;
        }
    }

    fn fill(&mut self) -> io::Result<()> {
        let mut chunk = [0; 4096];
        let read = self.stream.read(&mut chunk)?;
        if read == 0 || self.received.len() + read > MAX_MESSAGE {
            return Err(io::Error::other("Harness closed the bridge"));
        }
        self.received.extend_from_slice(&chunk[..read]);
        Ok(())
    }
}

/// Connects or fails at once: a holder that is not accepting is no help.
fn connect_now(path: &Path) -> io::Result<UnixStream> {
    let stream = UnixStream::from(socket(AddressFamily::UNIX, SocketType::STREAM, None)?);
    rustix::io::fcntl_setfd(&stream, rustix::io::FdFlags::CLOEXEC)?;
    stream.set_nonblocking(true)?;
    connect(&stream, &SocketAddrUnix::new(path)?)?;
    stream.set_nonblocking(false)?;
    Ok(stream)
}

/// Waits for `stream`, for no longer than until `deadline`.
fn wait_until(stream: &UnixStream, ready: PollFlags, deadline: Instant) -> io::Result<()> {
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let left = Timespec::try_from(left).map_err(io::Error::other)?;
        match poll(&mut [PollFd::new(stream, ready)], Some(&left)) {
            Ok(0) | Err(rustix::io::Errno::INTR) => {}
            Ok(_) => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
}

/// Sends one line, with `descriptors` on its first byte.
fn send(
    to: &UnixStream,
    message: &Value,
    descriptors: &[BorrowedFd<'_>],
    deadline: Instant,
) -> io::Result<()> {
    // macOS ignores `DONTWAIT` for sends. Undone, as the plugin's connection
    // is shared with the window later.
    to.set_nonblocking(true)?;
    let sent = send_nonblocking(to, message, descriptors, deadline);
    to.set_nonblocking(false)?;
    sent
}

fn send_nonblocking(
    to: &UnixStream,
    message: &Value,
    mut descriptors: &[BorrowedFd<'_>],
    deadline: Instant,
) -> io::Result<()> {
    let line = format!("{message}\n");
    let mut rest = line.as_bytes();
    while !rest.is_empty() {
        wait_until(to, PollFlags::OUT, deadline)?;
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(DESCRIPTORS))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        if !descriptors.is_empty() {
            control.push(SendAncillaryMessage::ScmRights(descriptors));
        }
        match sendmsg(to, &[IoSlice::new(rest)], &mut control, SendFlags::empty()) {
            Ok(sent) => {
                rest = &rest[sent..];
                descriptors = &[];
            }
            Err(rustix::io::Errno::WOULDBLOCK | rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// One line and the descriptors sent with it.
fn receive(from: &UnixStream, deadline: Instant) -> io::Result<(Value, Vec<OwnedFd>)> {
    let (mut line, mut descriptors) = (Vec::new(), Vec::new());
    while line.last() != Some(&b'\n') {
        let mut chunk = [0; 16 * 1024];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(DESCRIPTORS))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        wait_until(from, PollFlags::IN, deadline)?;
        let mut data = [IoSliceMut::new(&mut chunk)];
        let read = match recvmsg(from, &mut data, &mut control, RecvFlags::DONTWAIT) {
            Ok(received) => received.bytes,
            Err(rustix::io::Errno::WOULDBLOCK | rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        };
        for message in control.drain() {
            if let RecvAncillaryMessage::ScmRights(received) = message {
                descriptors.extend(received);
            }
        }
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if line.len() + read > MAX_MESSAGE {
            return Err(io::Error::other("the message is too long"));
        }
        line.extend_from_slice(&chunk[..read]);
    }
    for descriptor in &descriptors {
        // Not atomic on macOS, but nothing is launched meanwhile.
        rustix::io::fcntl_setfd(descriptor, rustix::io::FdFlags::CLOEXEC)?;
    }
    Ok((serde_json::from_slice(&line)?, descriptors))
}

#[cfg(test)]
mod tests;
