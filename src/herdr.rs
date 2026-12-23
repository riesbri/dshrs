//! Minimal Herdr agent reporting.
//!
//! Herdr owns the pane and asks the agent running in it to report lifecycle
//! state, a resumable session command, and a release when the agent exits. The
//! frontend derives that state from presentation state it already maintains,
//! reports only on transitions, and does all process work on a bounded worker.
//! Outside Herdr (`HERDR_ENV` and its companion variables are absent) this
//! module is inert and the frontend writes exactly the same bytes as before.

use crate::{
    app::{App, Connection},
    cli, output,
};
use std::{
    env, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Stable identity of this integration. Herdr reserves the `herdr:` prefix for
/// its own integrations.
pub(crate) const SOURCE: &str = "dshrs";
/// The name Herdr shows in the sidebar.
pub(crate) const AGENT: &str = "dshrs";
const APP: &str = "dshrs";
/// A report is best effort; the UI never waits for it.
const REPORT_TIMEOUT: Duration = Duration::from_millis(750);
/// Release happens after terminal restore, but still may not stall shutdown.
const RELEASE_TIMEOUT: Duration = Duration::from_millis(300);
/// How long the main thread waits for the worker's terminal release job before
/// sending the release directly. This covers a report and a release each
/// reaching their own timeout (750 + 300 ms, plus scheduling slack), so the
/// fallback fires only when the worker itself is stuck, not merely slow.
const RELEASE_WAIT: Duration = Duration::from_millis(1_100);
/// Herdr's documented resume-command limits.
const MAX_ARGUMENTS: usize = 64;
const MAX_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Idle,
    Working,
    Blocked,
}

impl State {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked => "blocked",
        }
    }
}

/// The one state derived from the existing app state. A blocked state carries
/// the short reason Herdr shows beside the pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Status {
    pub(crate) state: State,
    pub(crate) message: Option<&'static str>,
}

impl Status {
    fn idle() -> Self {
        Self {
            state: State::Idle,
            message: None,
        }
    }

    fn working() -> Self {
        Self {
            state: State::Working,
            message: None,
        }
    }

    fn blocked(message: &'static str) -> Self {
        Self {
            state: State::Blocked,
            message: Some(message),
        }
    }
}

/// Project Herdr state from state the app already owns. This is deliberately a
/// pure read: there is no second state machine, timer, or polling loop.
pub(crate) fn status(app: &App) -> Status {
    // A lost connection is terminal for this frontend: no interaction can be
    // answered and the user must quit or restart. It outranks the live
    // interaction states so a stale approval cannot mask the disconnect.
    if app.connection == Connection::Lost {
        return Status::blocked("Harness disconnected");
    }
    if app.approval_active() {
        return Status::blocked("Tool approval");
    }
    if app.plan_review_active() {
        return Status::blocked("Plan review");
    }
    if app.awaiting_response().is_some() {
        return Status::blocked("Question");
    }
    if app.sign_in_status().is_some() {
        return Status::blocked("Sign-in");
    }
    // Connecting, resuming, an unacknowledged submission, a running turn
    // (including streaming and tool calls), or live Work all mean the agent is
    // not ready for another prompt. A non-ready connection cannot be idle.
    if app.connection != Connection::Ready
        || app.busy()
        || app.live.is_some()
        || app.work_summary.counts.is_running()
    {
        return Status::working();
    }
    Status::idle()
}

/// Herdr's environment, read once at startup. Every variable is required so a
/// partial or stale environment disables reporting instead of guessing.
#[derive(Clone)]
struct Config {
    binary: PathBuf,
    pane: String,
}

impl Config {
    fn detect() -> Option<Self> {
        if env::var("HERDR_ENV").ok().as_deref() != Some("1") {
            return None;
        }
        let pane = env::var("HERDR_PANE_ID")
            .ok()
            .filter(|pane| !pane.is_empty())?;
        let binary = env::var_os("HERDR_BIN_PATH").filter(|path| !path.is_empty())?;
        // The CLI inherits the socket path; its presence is part of detection.
        env::var_os("HERDR_SOCKET_PATH").filter(|path| !path.is_empty())?;
        Some(Self {
            binary: PathBuf::from(binary),
            pane,
        })
    }
}

/// The state/resume report and release commands, kept separate from process
/// execution so their shape is testable.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Resume {
    session: String,
    argv: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Job {
    status: Status,
    resume: Option<Resume>,
    seq: u64,
}

fn report_arguments(pane: &str, job: &Job) -> Vec<String> {
    let mut arguments = vec![
        "pane".into(),
        "report-agent".into(),
        pane.into(),
        "--source".into(),
        SOURCE.into(),
        "--agent".into(),
        AGENT.into(),
        "--state".into(),
        job.status.state.as_str().into(),
        "--seq".into(),
        job.seq.to_string(),
    ];
    if let Some(message) = job.status.message {
        arguments.push("--message".into());
        arguments.push(message.into());
    }
    if let Some(resume) = &job.resume {
        arguments.push("--agent-session-id".into());
        arguments.push(resume.session.clone());
        arguments.push("--".into());
        arguments.extend(resume.argv.iter().cloned());
    }
    arguments
}

fn release_arguments(pane: &str, seq: u64) -> Vec<String> {
    vec![
        "pane".into(),
        "release-agent".into(),
        pane.into(),
        "--source".into(),
        SOURCE.into(),
        "--agent".into(),
        AGENT.into(),
        "--seq".into(),
        seq.to_string(),
    ]
}

/// Sequences must rise across reports and process restarts; a timestamp does
/// that without a persisted counter. The atomic keeps two reports made in the
/// same microsecond strictly ordered.
fn next_seq() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            elapsed.as_micros().min(u64::MAX as u128) as u64
        });
    let mut observed = LAST.load(Ordering::Relaxed);
    loop {
        let next = now.max(observed.saturating_add(1));
        match LAST.compare_exchange_weak(observed, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(current) => observed = current,
        }
    }
}

/// The frontend-side integration. `None` means Herdr was not detected and all
/// methods are no-ops.
pub(crate) struct Herdr {
    active: Option<Active>,
}

struct Active {
    reporter: Reporter,
    options: cli::Options,
    explicit_dsh: bool,
    status: Option<Status>,
    session: Option<String>,
}

impl Herdr {
    pub(crate) fn new(options: &cli::Options, explicit_dsh: bool) -> Self {
        let active = Config::detect().map(|config| Active {
            reporter: Reporter::start(config),
            options: options.clone(),
            explicit_dsh,
            status: None,
            session: None,
        });
        Self { active }
    }

    /// Whether startup detected a complete Herdr pane environment. Used to
    /// choose pane-focused conflict guidance without probing the host later.
    pub(crate) fn detected(&self) -> bool {
        self.active.is_some()
    }

    /// Called after the event loop has applied queued updates. Reporting only
    /// on a changed state or session is the coalescing boundary; no frame
    /// cadence or idle timer is involved.
    pub(crate) fn observe(
        &mut self,
        app: &App,
        frames: &output::Frames<io::Stdout>,
    ) -> io::Result<()> {
        let Some(active) = &mut self.active else {
            return Ok(());
        };
        let status = status(app);
        let session = app.info.session.clone();
        let status_changed = active.status != Some(status);
        if !status_changed && active.session.as_deref() == Some(session.as_str()) {
            return Ok(());
        }
        if status_changed {
            frames.emit(&output::program_status(
                status.state.as_str(),
                APP,
                status.message,
            ))?;
        }
        // A blocked disconnect still reports the resume command: the Harness
        // session is persisted, so the argv remains valid after the connection
        // is lost.
        let resume = resume_for(&active.options, active.explicit_dsh, &session);
        active.reporter.report(Job {
            status,
            resume,
            seq: next_seq(),
        });
        active.status = Some(status);
        active.session = Some(session);
        Ok(())
    }

    /// Best-effort release on every exit path. Called after the terminal is
    /// restored so a slow Herdr socket cannot delay the user's shell.
    pub(crate) fn release(&mut self) {
        if let Some(active) = self.active.take() {
            active.reporter.release();
        }
    }
}

fn resume_for(options: &cli::Options, explicit_dsh: bool, session: &str) -> Option<Resume> {
    if session.is_empty() {
        return None;
    }
    let argv = cli::resume_argv(options, explicit_dsh, session)?;
    // Keep the first word identical to the printed hint. If that plain
    // `dshrs` command is not on PATH (a direct target/ path or a
    // renamed install), report state only rather than guess another launcher.
    if !resume_arguments_are_valid(&argv, command_on_path) {
        return None;
    }
    Some(Resume {
        session: session.to_owned(),
        argv,
    })
}

/// Herdr rejects resume commands with a non-plain first word, an apostrophe or
/// control character, or more than 64 arguments / 8 KiB. The callback makes
/// the PATH rule testable without touching the process environment.
fn resume_arguments_are_valid(argv: &[String], on_path: impl FnOnce(&str) -> bool) -> bool {
    let Some(command) = argv.first() else {
        return false;
    };
    if argv.len() > MAX_ARGUMENTS {
        return false;
    }
    if argv
        .iter()
        .map(|argument| argument.len().saturating_add(1))
        .sum::<usize>()
        > MAX_BYTES
    {
        return false;
    }
    if command.is_empty()
        || command.starts_with('-')
        || !command
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        || !on_path(command)
        || argv
            .iter()
            .any(|argument| argument.chars().any(|c| c == '\'' || c.is_control()))
    {
        return false;
    }
    true
}

fn command_on_path(command: &str) -> bool {
    let Some(path) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&path).any(|directory| crate::catalog::is_executable(&directory.join(command)))
}

/// A bounded worker with one replaceable slot: while a report runs, newer
/// states overwrite the waiting one instead of queueing. Release is the
/// worker's terminal job, so an ordinary in-flight report finishes first. The
/// UI only locks the slot, never waits for Herdr.
struct Reporter {
    config: Config,
    mailbox: Arc<Mailbox>,
    /// Signalled when the worker exits after its terminal release job.
    done: mpsc::Receiver<()>,
    started: bool,
    released: AtomicBool,
}

impl Reporter {
    fn start(config: Config) -> Self {
        let mailbox = Arc::new(Mailbox::default());
        let worker_mailbox = Arc::clone(&mailbox);
        let worker_config = config.clone();
        let (done_tx, done) = mpsc::channel();
        let started = thread::Builder::new()
            .name("herdr-report".into())
            .spawn(move || {
                run_worker(&worker_config, &worker_mailbox);
                // Also disconnects the channel if the worker unwinds.
                let _ = done_tx.send(());
            })
            .is_ok();
        Self {
            config,
            mailbox,
            done,
            started,
            released: AtomicBool::new(false),
        }
    }

    fn report(&self, job: Job) {
        if self.started {
            self.mailbox.publish(job);
        }
    }

    fn release(&self) {
        if self.released.swap(true, Ordering::AcqRel) {
            return;
        }
        if self.started {
            // Serialize with any in-flight report. The worker returns right
            // after the release, so `done` is its shutdown signal.
            self.mailbox.publish_release(next_seq());
            if self.done.recv_timeout(RELEASE_WAIT).is_ok() {
                self.mailbox.close();
                return;
            }
            // The worker is stalled past its own command deadlines. Fall
            // through to a direct best-effort send. Closing the mailbox drops
            // a release that is still queued, but a worker that already picked
            // up the terminal job may finish it after this send; the duplicate
            // release-agent is harmless because release is idempotent.
        }
        self.mailbox.close();
        run_command(
            &self.config.binary,
            &release_arguments(&self.config.pane, next_seq()),
            RELEASE_TIMEOUT,
        );
    }
}

impl Drop for Reporter {
    fn drop(&mut self) {
        self.mailbox.close();
    }
}

#[derive(Default)]
struct Mailbox {
    slot: Mutex<Slot>,
    ready: Condvar,
}

enum Pending {
    Report(Job),
    Release(u64),
}

#[derive(Default)]
struct Slot {
    latest: Option<Pending>,
    closed: bool,
}

impl Mailbox {
    fn publish(&self, job: Job) {
        self.publish_pending(Pending::Report(job));
    }

    fn publish_release(&self, seq: u64) {
        self.publish_pending(Pending::Release(seq));
    }

    fn publish_pending(&self, pending: Pending) {
        // The lock covers only slot bookkeeping, never process work.
        let mut slot = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !slot.closed {
            slot.latest = Some(pending);
            self.ready.notify_one();
        }
    }

    fn close(&self) {
        let mut slot = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.closed = true;
        slot.latest = None;
        self.ready.notify_all();
    }

    fn next(&self) -> Option<Pending> {
        let mut slot = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if slot.closed {
                return None;
            }
            if let Some(pending) = slot.latest.take() {
                return Some(pending);
            }
            slot = self
                .ready
                .wait(slot)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

fn run_worker(config: &Config, mailbox: &Mailbox) {
    while let Some(pending) = mailbox.next() {
        match pending {
            Pending::Report(job) => run_command(
                &config.binary,
                &report_arguments(&config.pane, &job),
                REPORT_TIMEOUT,
            ),
            Pending::Release(seq) => {
                run_command(
                    &config.binary,
                    &release_arguments(&config.pane, seq),
                    RELEASE_TIMEOUT,
                );
                return;
            }
        }
    }
}

/// Runs one Herdr CLI call without inheriting the terminal and kills it at the
/// deadline. Output is discarded: Herdr replies with JSON on stdout, and the
/// frontend's stdout belongs to the terminal.
fn run_command(binary: &Path, arguments: &[String], timeout: Duration) {
    let Ok(mut child) = Command::new(binary)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resume() -> Resume {
        Resume {
            session: "session-1".into(),
            argv: vec![
                "dshrs".into(),
                "--model".into(),
                "lab/m".into(),
                "--resume".into(),
                "session-1".into(),
            ],
        }
    }

    #[test]
    fn report_arguments_keep_state_and_resume_on_the_documented_sides() {
        let job = Job {
            status: Status::blocked("Tool approval"),
            resume: Some(resume()),
            seq: 7,
        };
        assert_eq!(
            report_arguments("w1:p1", &job),
            [
                "pane",
                "report-agent",
                "w1:p1",
                "--source",
                "dshrs",
                "--agent",
                "dshrs",
                "--state",
                "blocked",
                "--seq",
                "7",
                "--message",
                "Tool approval",
                "--agent-session-id",
                "session-1",
                "--",
                "dshrs",
                "--model",
                "lab/m",
                "--resume",
                "session-1",
            ]
        );
    }

    #[test]
    fn release_arguments_are_scoped_to_the_same_agent() {
        assert_eq!(
            release_arguments("w1:p1", 9),
            [
                "pane",
                "release-agent",
                "w1:p1",
                "--source",
                "dshrs",
                "--agent",
                "dshrs",
                "--seq",
                "9",
            ]
        );
    }

    #[test]
    fn sequences_are_strictly_increasing() {
        let first = next_seq();
        let second = next_seq();
        assert!(second > first);
    }

    #[test]
    fn undetected_herdr_is_inactive() {
        assert!(!Herdr { active: None }.detected());
    }

    #[test]
    fn release_wait_covers_both_command_deadlines() {
        assert!(RELEASE_WAIT >= REPORT_TIMEOUT + RELEASE_TIMEOUT);
    }

    #[test]
    fn release_waits_for_an_in_flight_report() {
        use std::{fs, os::unix::fs::PermissionsExt};

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!("dshrs-herdr-{}-{unique}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let logger = dir.join("logger");
        fs::write(
            &logger,
            "#!/bin/sh\n\
             dir=$(dirname \"$0\")\n\
             case \"$*\" in\n\
               *report-agent*) : > \"$dir/report-started\"; sleep 0.2 ;;\n\
             esac\n\
             printf '%s\\n' \"$*\" >> \"$dir/log\"\n",
        )
        .unwrap();
        fs::set_permissions(&logger, fs::Permissions::from_mode(0o755)).unwrap();

        let reporter = Reporter::start(Config {
            binary: logger,
            pane: "w1:p1".into(),
        });
        reporter.report(Job {
            status: Status::working(),
            resume: None,
            seq: 1,
        });

        // Let the report start, then queue release while it is still running.
        let marker = dir.join("report-started");
        let deadline = Instant::now() + Duration::from_secs(2);
        while !marker.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(marker.exists(), "the report did not start");
        reporter.release();

        let log = fs::read_to_string(dir.join("log")).unwrap();
        let lines: Vec<_> = log.lines().collect();
        assert_eq!(lines.len(), 2, "{log:?}");
        assert!(lines[0].contains(" report-agent "), "{log:?}");
        assert!(lines[1].contains(" release-agent "), "{log:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resume_arguments_follow_herdrs_restore_rules() {
        let argv = resume().argv;
        assert!(resume_arguments_are_valid(&argv, |command| {
            command == "dshrs"
        }));
        assert!(!resume_arguments_are_valid(&argv, |_| false));
        assert!(!resume_arguments_are_valid(
            &["/opt/bin/dshrs".into()],
            |_| true
        ));
        assert!(!resume_arguments_are_valid(
            &["dshrs".into(), "it's".into()],
            |_| true
        ));
        assert!(!resume_arguments_are_valid(
            &["dshrs".into(), "bad\u{1b}id".into()],
            |_| true
        ));
        let too_many: Vec<String> = std::iter::once("dshrs".to_owned())
            .chain((0..MAX_ARGUMENTS).map(|_| "x".to_owned()))
            .collect();
        assert!(!resume_arguments_are_valid(&too_many, |_| true));
        let too_long = vec!["dshrs".to_owned(), "x".repeat(MAX_BYTES)];
        assert!(!resume_arguments_are_valid(&too_long, |_| true));
    }

    #[test]
    fn a_blocked_disconnect_report_keeps_the_resume_command() {
        let resume = resume();
        let job = Job {
            status: Status::blocked("Harness disconnected"),
            resume: Some(resume.clone()),
            seq: 7,
        };
        let arguments = report_arguments("w1:p1", &job);
        assert!(
            arguments
                .windows(2)
                .any(|pair| pair[0] == "--message" && pair[1] == "Harness disconnected")
        );
        let separator = arguments
            .iter()
            .position(|argument| argument == "--")
            .expect("resume separator");
        assert_eq!(&arguments[separator + 1..], &resume.argv[..]);
    }
}
