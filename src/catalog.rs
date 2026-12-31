//! Newer Pi AI models without touching the running process, its profile, or the
//! installed Harness. A standalone pnpm install gets a staged copy with a newer
//! Pi AI; Desktop's bundled CLI and npm installs get newer model data only
//! ([`overlay`]).
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, DirBuilder, File},
    io::{self, ErrorKind},
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, TryRecvError, sync_channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub mod overlay;

const PI: &str = "@earendil-works/pi-ai";
const DSH: &str = "node_modules/.bin/dsh";
const LOCK: &str = "pnpm-lock.yaml";
const MANIFEST: &str = "package.json";
const SELECTION: &str = "selection.json";

// Resolve from the bundled adapter (not the root project or a global install).
// Pi AI does not export its package.json, so find it via Node's search paths.
const PROBE: &str = r#"
const { createRequire } = require('node:module');
const { existsSync } = require('node:fs');
const { join } = require('node:path');
const { pathToFileURL } = require('node:url');
const name = '@earendil-works/pi-ai';
const root = createRequire(join(process.cwd(), 'package.json'));
const dsh = root('@deepseek-ai/dsh/package.json');
let resolveFrom = root;
for (const name of ['dsh', 'dsh-official-bundles', 'dsh-llm-pi-ai']) {
    resolveFrom = createRequire(resolveFrom.resolve('@deepseek-ai/' + name + '/package.json'));
}
const adapter = resolveFrom('./package.json');
const manifest = resolveFrom.resolve.paths(name)
    .map(dir => join(dir, name, 'package.json')).find(existsSync);
if (process.argv[1] === 'verify') {
    import(pathToFileURL(resolveFrom.resolve('./' + adapter.main))).catch(error => {
        console.error(error);
        process.exitCode = 1;
    });
}
console.log(JSON.stringify({
    harness: dsh.version, adapter: adapter.version,
    range: adapter.dependencies[name], catalog: require(manifest).version,
}));
"#;

/// The generations staged for one Harness install and which of them is active.
struct Store(PathBuf);

pub struct Runtime {
    source: PathBuf,
    store: Store,
}

/// `executable` itself, or where `PATH` finds it.
fn on_path(executable: &str) -> Option<PathBuf> {
    let executable = Path::new(executable);
    if executable.components().count() > 1 {
        return Some(executable.to_owned());
    }
    env::split_paths(&env::var_os("PATH")?)
        .map(|dir| dir.join(executable))
        .find(|path| is_executable(path))
}

impl Runtime {
    pub fn find(executable: &str) -> Option<Self> {
        let shim = on_path(executable)?;
        let shim = shim.parent()?.canonicalize().ok()?.join(shim.file_name()?);
        let source = shim.parent()?.parent()?.parent()?;
        if shim != source.join(DSH)
            || !is_executable(&shim)
            || !source.join(MANIFEST).is_file()
            || !source.join(LOCK).is_file()
        {
            return None;
        }
        let mut state_name = source.file_name()?.to_os_string();
        state_name.push(".dshrs-catalog");
        Some(Self {
            source: source.into(),
            store: Store(source.with_file_name(state_name)),
        })
    }

    /// Only switch when the original runtime still matches what was staged.
    pub fn selected(&self) -> io::Result<Option<PathBuf>> {
        let state = self.store.selection()?;
        Ok(self.generation(&state["active"]).map(|dir| dir.join(DSH)))
    }

    fn generation(&self, id: &Value) -> Option<PathBuf> {
        let dir = self.store.generation(id)?;
        (is_executable(&dir.join(DSH))
            && [MANIFEST, LOCK].iter().all(|file| {
                fs::read(self.source.join(file))
                    .ok()
                    .zip(fs::read(dir.join(format!("source-{file}"))).ok())
                    .is_some_and(|(original, snapshot)| original == snapshot)
            }))
        .then_some(dir)
    }

    fn change(&self, rollback: bool, canceled: &AtomicBool) -> io::Result<String> {
        let _lock = self.store.lock()?;
        let previous = self.store.selection()?;
        let active = self.generation(&previous["active"]);
        let stage = self.store.stage()?;

        if rollback {
            if active.is_none() {
                return Ok("No catalog update to roll back.".into());
            }
            let prior = self
                .generation(&previous["previous"])
                .map(|_| previous["previous"].clone())
                .unwrap_or(Value::Null);
            self.store.select(&stage.0, prior, Value::Null, canceled)?;
            return Ok("Catalog rolled back for the next launch.".into());
        }
        let current = active.as_deref().unwrap_or(&self.source);
        let installed = probe(current, &stage.0, false, canceled)?;
        let range = required(&installed, "range")?;
        let output = run(
            &stage.0,
            &stage.0,
            "pnpm",
            &["view", &format!("{PI}@{range}"), "version", "--json"],
            canceled,
        )?;
        let available: Value = serde_json::from_slice(&output)?;
        let latest = newest_stable(&available).ok_or_else(|| {
            io::Error::other("Registry returned no compatible stable Pi AI version.")
        })?;
        let version = required(&installed, "catalog")?;
        if latest == version
            || stable(version)
                .zip(stable(latest))
                .is_some_and(|(old, new)| old > new)
        {
            return Ok(format!(
                "Pi AI {version} is already up to date for this Harness."
            ));
        }

        if ["pnpm-workspace.yaml", ".npmrc"]
            .iter()
            .any(|file| self.source.join(file).exists())
        {
            return Err(io::Error::other(
                "Catalog updates require a standalone pnpm runtime without local workspace or npm configuration.",
            ));
        }
        for file in [MANIFEST, LOCK] {
            fs::copy(
                self.source.join(file),
                stage.0.join(format!("source-{file}")),
            )?;
            fs::copy(stage.0.join(format!("source-{file}")), stage.0.join(file))?;
        }
        fs::write(
            stage.0.join("pnpm-workspace.yaml"),
            format!(
                "packages:\n  - '.'\noverrides:\n  '@deepseek-ai/dsh-llm-pi-ai>{PI}': '{latest}'\n"
            ),
        )?;
        run(
            &stage.0,
            &stage.0,
            "pnpm",
            &["install", "--no-frozen-lockfile", "--ignore-scripts"],
            canceled,
        )?;
        let candidate = probe(&stage.0, &stage.0, true, canceled)?;
        let dsh = stage.0.join(DSH);
        let version_output = run(
            &stage.0,
            &stage.0,
            dsh.as_os_str(),
            &["--version"],
            canceled,
        )?;
        if candidate["catalog"] != latest
            || candidate["harness"] != installed["harness"]
            || candidate["adapter"] != installed["adapter"]
            || String::from_utf8_lossy(&version_output).trim() != required(&installed, "harness")?
        {
            return Err(io::Error::other(
                "The staged Harness did not load the requested catalog with the original adapter.",
            ));
        }
        let id = stage.0.file_name().and_then(|name| name.to_str()).unwrap();
        if self.generation(&json!(id)).is_none() {
            return Err(io::Error::other(
                "The base Harness changed during the update; try again.",
            ));
        }
        let previous = active
            .map(|_| previous["active"].clone())
            .unwrap_or(Value::Null);
        self.store.select(&stage.0, json!(id), previous, canceled)?;
        stage.keep();
        Ok(format!(
            "Pi AI {version} → {latest} verified. Restart dshrs to use the new catalog."
        ))
    }
}

impl Store {
    fn selection(&self) -> io::Result<Value> {
        match fs::read(self.0.join(SELECTION)) {
            Ok(data) => Ok(serde_json::from_slice(&data)?),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Value::Null),
            Err(error) => Err(error),
        }
    }

    /// The directory of a generation id, refusing anything that is not one.
    fn generation(&self, id: &Value) -> Option<PathBuf> {
        let id = id.as_str()?;
        let suffix = id.strip_prefix("generation-")?;
        if suffix.is_empty()
            || !suffix
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'-')
        {
            return None;
        }
        Some(self.0.join(id))
    }

    /// Held for a whole operation, so two dshrs processes cannot interleave.
    fn lock(&self) -> io::Result<File> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.0)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.0.join("lock"))?;
        lock.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => {
                io::Error::other("Another catalog operation is running.")
            }
            std::fs::TryLockError::Error(error) => error,
        })?;
        Ok(lock)
    }

    fn stage(&self) -> io::Result<Stage> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let dir = self.0.join(format!(
            "generation-{}-{}",
            std::process::id(),
            stamp.as_nanos()
        ));
        DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Stage(dir))
    }

    fn select(
        &self,
        stage: &Path,
        active: Value,
        previous: Value,
        canceled: &AtomicBool,
    ) -> io::Result<()> {
        let pending = stage.join(SELECTION);
        fs::write(
            &pending,
            serde_json::to_vec(&json!({ "active": active, "previous": previous }))?,
        )?;
        if canceled.load(Ordering::Relaxed) {
            return Err(io::Error::new(
                ErrorKind::Interrupted,
                "Catalog operation canceled.",
            ));
        }
        fs::rename(pending, self.0.join(SELECTION))
    }
}

pub fn is_executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

struct Stage(PathBuf);

impl Stage {
    fn keep(mut self) {
        self.0 = PathBuf::new();
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn required<'a>(data: &'a Value, field: &str) -> io::Result<&'a str> {
    data[field].as_str().ok_or_else(|| {
        io::Error::other(format!(
            "Missing {field} in the bundled Harness package graph."
        ))
    })
}

fn stable(version: &str) -> Option<[u64; 3]> {
    let parts: [&str; 3] = version.split('.').collect::<Vec<_>>().try_into().ok()?;
    Some([
        parts[0].parse().ok()?,
        parts[1].parse().ok()?,
        parts[2].parse().ok()?,
    ])
}

fn newest_stable(available: &Value) -> Option<&str> {
    let values = available
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(std::slice::from_ref(available));
    values
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|version| stable(version).map(|key| (key, version)))
        .max()
        .map(|(_, version)| version)
}

fn probe(runtime: &Path, stage: &Path, verify: bool, canceled: &AtomicBool) -> io::Result<Value> {
    let mode = if verify { "verify" } else { "read" };
    Ok(serde_json::from_slice(&run(
        runtime,
        stage,
        "node",
        &["-e", PROBE, mode],
        canceled,
    )?)?)
}

fn run(
    cwd: &Path,
    stage: &Path,
    program: impl AsRef<std::ffi::OsStr>,
    args: &[&str],
    canceled: &AtomicBool,
) -> io::Result<Vec<u8>> {
    let mut command = Command::new(program);
    command.args(args).current_dir(cwd);
    execute(command, stage, canceled)
}

fn execute(mut command: Command, stage: &Path, canceled: &AtomicBool) -> io::Result<Vec<u8>> {
    let program = command.get_program().to_owned();
    let output = stage.join("command.stdout");
    let diagnostic = stage.join("command.stderr");
    let mut child = command
        .env("CI", "true")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(File::create(&output)?)
        .stderr(File::create(&diagnostic)?)
        .spawn()
        .map_err(|error| {
            io::Error::other(format!(
                "Could not start {}: {error}",
                program.to_string_lossy()
            ))
        })?;
    let started = Instant::now();
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None)
                if !canceled.load(Ordering::Relaxed)
                    && started.elapsed() < Duration::from_secs(180) =>
            {
                thread::sleep(Duration::from_millis(40));
            }
            result => {
                // The updater owns the process group, never the Harness session.
                // `process_group(0)` made the child its own group leader. This
                // branch runs only when `try_wait` has not reaped it, and
                // `wait` below reaps it only after this signal, so the group
                // id is still ours and cannot have been reused.
                // SAFETY: the negated id is the live, un-reaped child's group.
                unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
                let _ = child.kill();
                let _ = child.wait();
                break result.and(Err(io::Error::other(
                    "Catalog operation canceled or timed out.",
                )));
            }
        }
    }?;
    if !result.success() {
        let stderr = fs::read_to_string(&diagnostic).unwrap_or_default();
        let stdout = fs::read_to_string(&output).unwrap_or_default();
        let details = stderr
            .lines()
            .find(|line| !line.trim().is_empty())
            .or_else(|| {
                stdout
                    .lines()
                    .find(|line| line.contains("ERR_") || line.contains("[ERROR]"))
            })
            .unwrap_or("")
            .chars()
            .take(240)
            .collect::<String>();
        return Err(io::Error::other(format!(
            "{} failed ({result}). {details}",
            program.to_string_lossy()
        )));
    }
    let data = fs::read(&output)?;
    fs::remove_file(output)?;
    fs::remove_file(diagnostic)?;
    Ok(data)
}

pub struct Job {
    canceled: Arc<AtomicBool>,
    /// The outcome, sent before the UI is woken. Completion is this message,
    /// never the thread's exit: a wakeup that arrives while the thread is
    /// still unwinding must still find the result.
    result: Receiver<io::Result<String>>,
    thread: Option<JoinHandle<()>>,
}

impl Job {
    pub fn start(executable: &str, rollback: bool, waker: crate::wake::Waker) -> io::Result<Self> {
        if let Some(runtime) = Runtime::find(executable) {
            return Self::spawn(
                move |canceled| runtime.change(rollback, canceled),
                waker,
                || {},
            );
        }
        let overlay = overlay::Overlay::find(executable)?.ok_or_else(|| {
            io::Error::other(
                "This command needs the DeepSeek Harness desktop app, or Harness installed with npm or pnpm. Launch with its own dsh, not a wrapper.",
            )
        })?;
        Self::spawn(
            move |canceled| overlay.change(rollback, canceled),
            waker,
            || {},
        )
    }

    /// Runs `work` on a worker thread: publishes its outcome, then wakes the
    /// UI, then runs `after` (nothing, outside tests).
    fn spawn(
        work: impl FnOnce(&AtomicBool) -> io::Result<String> + Send + 'static,
        waker: crate::wake::Waker,
        after: impl FnOnce() + Send + 'static,
    ) -> io::Result<Self> {
        let canceled = Arc::new(AtomicBool::new(false));
        let flag = canceled.clone();
        let (outcome, result) = sync_channel(1);
        let thread = thread::Builder::new()
            .name("catalog-update".into())
            .spawn(move || {
                let value = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&flag)))
                    .unwrap_or_else(|_| Err(io::Error::other("Catalog worker failed.")));
                let _ = outcome.send(value);
                waker.ring();
                after();
            })?;
        Ok(Self {
            canceled,
            result,
            thread: Some(thread),
        })
    }

    pub fn poll(&mut self) -> Option<io::Result<String>> {
        match self.result.try_recv() {
            Ok(value) => Some(value),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err(io::Error::other("Catalog worker failed.")))
            }
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.canceled.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod job_tests {
    use super::*;
    use crate::wake::{self, Wake};
    use std::time::{Duration, Instant};

    #[test]
    fn completion_is_delivered_even_while_the_worker_is_still_running() {
        let (wakeups, waker, _input) = wake::channel();
        let (release, held) = std::sync::mpsc::channel::<()>();
        // The worker publishes and rings, then stays alive: the window in
        // which a check of the thread's exit would see "not finished".
        let mut job = Job::spawn(
            |_| Ok("catalog updated".into()),
            waker,
            // Bounded, so a regression fails this test instead of hanging it.
            move || {
                let _ = held.recv_timeout(Duration::from_secs(5));
            },
        )
        .unwrap();
        // No terminal input: only the worker's ring wakes the loop.
        let deadline = Instant::now() + Duration::from_secs(5);
        assert!(matches!(wakeups.wait(Some(deadline)), Some(Wake::Ready)));
        assert!(!job.thread.as_ref().unwrap().is_finished());
        assert_eq!(job.poll().unwrap().unwrap(), "catalog updated");
        release.send(()).unwrap();
    }

    #[test]
    fn a_failed_or_panicking_worker_still_completes() {
        let (wakeups, waker, _input) = wake::channel();
        let mut job = Job::spawn(|_| panic!("boom"), waker, || {}).unwrap();
        assert!(matches!(
            wakeups.wait(Some(Instant::now() + Duration::from_secs(5))),
            Some(Wake::Ready)
        ));
        let error = job.poll().unwrap().unwrap_err();
        assert_eq!(error.to_string(), "Catalog worker failed.");
        // Once the worker has gone, a job with no result left reports a
        // failure rather than waiting forever.
        job.thread.take().unwrap().join().unwrap();
        assert!(job.poll().unwrap().is_err());
    }
}

#[cfg(test)]
mod transaction_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_the_highest_stable_registry_match() {
        assert_eq!(
            newest_stable(&json!(["1.9.0", "1.10.0", "2.0.0-rc.1"])),
            Some("1.10.0")
        );
        assert_eq!(newest_stable(&json!("1.6.0")), Some("1.6.0"));
        assert_eq!(newest_stable(&json!(["2.0.0-rc.1"])), None);
    }

    #[test]
    fn selection_requires_the_original_manifest_and_lock() -> io::Result<()> {
        let root = env::temp_dir().join(format!("dshrs-catalog-test-{}", std::process::id()));
        let runtime = Runtime {
            source: root.join("runtime"),
            store: Store(root.join("state")),
        };
        fs::create_dir(&root)?;
        let _cleanup = Stage(root);
        fs::create_dir(&runtime.source)?;
        fs::create_dir(&runtime.store.0)?;
        let generation = runtime.store.stage()?;
        let id = generation.0.file_name().unwrap().to_str().unwrap();
        for file in [MANIFEST, LOCK] {
            fs::write(runtime.source.join(file), "original")?;
            fs::write(generation.0.join(format!("source-{file}")), "original")?;
        }
        fs::create_dir_all(generation.0.join(DSH).parent().unwrap())?;
        let shim = generation.0.join(DSH);
        File::create(&shim)?;
        runtime.store.select(
            &generation.0,
            json!(id),
            Value::Null,
            &AtomicBool::new(false),
        )?;
        assert_eq!(runtime.selected()?, None);
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
        assert_eq!(runtime.selected()?, Some(shim));
        fs::write(runtime.source.join(LOCK), "changed")?;
        assert_eq!(runtime.selected()?, None);
        assert!(runtime.generation(&json!("../runtime")).is_none());
        Ok(())
    }
}
