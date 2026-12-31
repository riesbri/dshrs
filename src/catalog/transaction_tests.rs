use super::*;

const CHILD: &str = "DSHRS_CATALOG_TEST_ROOT";
const HARNESS: &str = "0.2.2-rc.5";
const ADAPTER: &str = "0.2.2-rc.5";
const BASE_MANIFEST: &str =
    r#"{"dependencies":{"@deepseek-ai/dsh":"0.2.2-rc.5"},"scripts":{"postinstall":"exit 99"}}"#;
const BASE_LOCK: &str = "original pnpm lock fixture\n";

// These shims never invoke Node, a package manager, or the network. Only the
// production worker reads/writes transaction state; the fake installer writes
// a candidate shim and probe result in the directory it was asked to install in.
const NODE: &str = r#"#!/bin/sh
set -eu
[ "$#" -eq 3 ] && [ "$1" = -e ] && [ "$CI" = true ] || exit 91
case "$3" in read|verify) ;; *) exit 92 ;; esac
printf 'node %s %s\n' "$3" "$PWD" >> "$DSHRS_CATALOG_TEST_ROOT/calls"
if [ "$3" = verify ]; then
    root=$DSHRS_CATALOG_TEST_ROOT
    selection="$root/runtime.dshrs-catalog/selection.json"
    if [ -f "$root/expected-selection" ]; then
        /usr/bin/cmp "$selection" "$root/expected-selection"
    else
        [ ! -e "$selection" ] || exit 93
    fi
    if [ -f verify-fails ]; then
        printf 'fixture adapter import failed\n' >&2
        exit 42
    fi
fi
IFS= read -r result < probe.json
printf '%s\n' "$result"
"#;

const PNPM: &str = r#"#!/bin/sh
set -eu
root=$DSHRS_CATALOG_TEST_ROOT
[ "$CI" = true ] || exit 90
case "$PWD" in "$root/runtime.dshrs-catalog/generation-"*) ;; *) exit 91 ;; esac
printf '%s %s\n' "$*" "$PWD" >> "$root/calls"
case "$1" in
    view)
        [ "$#" -eq 4 ] && [ "$2" = '@earendil-works/pi-ai@^1.9.0' ] &&
            [ "$3" = version ] && [ "$4" = --json ] || exit 92
        IFS= read -r result < "$root/registry.json"
        printf '%s\n' "$result"
        ;;
    install)
        [ "$#" -eq 3 ] && [ "$2" = --no-frozen-lockfile ] && [ "$3" = --ignore-scripts ] || exit 93
        /usr/bin/cmp package.json "$root/runtime/package.json"
        /usr/bin/cmp pnpm-lock.yaml "$root/runtime/pnpm-lock.yaml"
        {
            IFS= read -r packages
            IFS= read -r pattern
            IFS= read -r overrides
            IFS= read -r entry
        } < pnpm-workspace.yaml
        prefix="  '@deepseek-ai/dsh-llm-pi-ai>@earendil-works/pi-ai': '"
        case "$entry" in "$prefix"*"'") ;; *) exit 94 ;; esac
        catalog=${entry#"$prefix"}
        catalog=${catalog%"'"}
        harness=0.2.2-rc.5
        adapter=0.2.2-rc.5
        cli=$harness
        printf 'generated lock with %s\n' "$catalog" > pnpm-lock.yaml
        IFS= read -r scenario < "$root/scenario"
        case "$scenario" in
            ok) ;;
            install) printf 'fixture install failed\n' >&2; exit 41 ;;
            verify) : > verify-fails ;;
            catalog) catalog=1.9.0 ;;
            harness) harness=0.2.2-rc.6 ;;
            adapter) adapter=0.2.2-rc.6 ;;
            cli) cli=0.2.2-rc.6 ;;
            drift) printf 'changed during install\n' > "$root/runtime/pnpm-lock.yaml" ;;
            cancel)
                /bin/sleep 30 &
                child=$!
                printf '%s\n' "$$" > "$root/cancel-parent.pid"
                printf '%s\n' "$child" > "$root/cancel-child.pid"
                wait "$child"
                ;;
            *) exit 95 ;;
        esac
        /bin/mkdir -p node_modules/.bin
        /bin/cp "$root/runtime/node_modules/.bin/dsh" node_modules/.bin/dsh
        printf '%s\n' "$cli" > cli-version
        printf '{"harness":"%s","adapter":"%s","range":"^1.9.0","catalog":"%s"}\n' \
            "$harness" "$adapter" "$catalog" > probe.json
        ;;
    *) exit 96 ;;
esac
"#;

const SHIM: &str = r#"#!/bin/sh
set -eu
[ "$#" -eq 1 ] && [ "$1" = --version ] || exit 90
printf 'dsh --version %s\n' "$PWD" >> "$DSHRS_CATALOG_TEST_ROOT/calls"
IFS= read -r version < cli-version
printf '%s\n' "$version"
"#;

// The updater must signal its child group through libc, not by starting a
// `kill` process: procps-ng parses `kill -KILL -<pid>` as a signal to pid -1.
const FAKE_KILL: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$DSHRS_CATALOG_TEST_ROOT/kill-called"
exit 127
"#;

struct Fixture {
    root: PathBuf,
    runtime: Runtime,
}

impl Fixture {
    fn new(root: PathBuf) -> Self {
        fn executable(path: &Path, script: &str) {
            fs::write(path, script).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let bin = root.join("bin");
        let source = root.join("runtime");
        let shim = source.join(DSH);
        fs::create_dir_all(shim.parent().unwrap()).unwrap();
        executable(&bin.join("pnpm"), PNPM);
        executable(&bin.join("node"), NODE);
        executable(&bin.join("kill"), FAKE_KILL);
        executable(&shim, SHIM);
        fs::write(source.join(MANIFEST), BASE_MANIFEST).unwrap();
        fs::write(source.join(LOCK), BASE_LOCK).unwrap();
        fs::write(source.join("cli-version"), format!("{HARNESS}\n")).unwrap();
        fs::write(
            source.join("probe.json"),
            format!("{}\n", json!({"harness": HARNESS, "adapter": ADAPTER, "range": "^1.9.0", "catalog": "1.9.0"})),
        )
        .unwrap();
        fs::write(root.join("scenario"), "ok\n").unwrap();
        fs::write(root.join("calls"), "").unwrap();
        let runtime = Runtime::find(shim.to_str().unwrap()).unwrap();
        assert_eq!(runtime.store.0, root.join("runtime.dshrs-catalog"));
        Self { root, runtime }
    }

    fn registry(&self, versions: Value) {
        fs::write(self.root.join("registry.json"), format!("{versions}\n")).unwrap();
    }

    fn run(&self, rollback: bool) -> io::Result<String> {
        let base = self.runtime.source.join(DSH);
        if let Ok(selection) = fs::read(self.runtime.store.0.join(SELECTION)) {
            fs::write(self.root.join("expected-selection"), selection).unwrap();
        }
        let mut job = Job::start(
            base.to_str().unwrap(),
            rollback,
            crate::wake::Waker::detached(),
        )?;
        let started = Instant::now();
        loop {
            if let Some(result) = job.poll() {
                return result;
            }
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "fixture job timed out"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn generations(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<_> = fs::read_dir(&self.runtime.store.0)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("generation-")
            })
            .collect();
        dirs.sort();
        dirs
    }

    fn selected(&self) -> Option<PathBuf> {
        // Rediscover with the original shim path, as on the next launch.
        Runtime::find(self.runtime.source.join(DSH).to_str().unwrap())
            .unwrap()
            .selected()
            .unwrap()
            .map(|shim| {
                assert!(is_executable(&shim));
                let dir = shim.ancestors().nth(3).unwrap();
                assert_eq!(shim, dir.join(DSH));
                dir.to_owned()
            })
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.root.join("calls")).unwrap()
    }
}

fn isolated(test: &str, run: impl FnOnce(Fixture)) {
    if let Some(root) = env::var_os(CHILD) {
        run(Fixture::new(root.into()));
        return;
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp = env::temp_dir().canonicalize().unwrap();
    // Tests run in parallel threads and the clock may repeat a value; each
    // test runs once per process, so its name keeps the root unique.
    let root = tmp.join(format!("catalog-{}-{test}-{stamp}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&root).unwrap();
    let _cleanup = Stage(root.clone());
    for dir in ["bin", "home"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    let module = module_path!().split_once("::").unwrap().1;
    let name = format!("{module}::{test}");
    let output = Command::new(env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture"])
        .env_clear()
        .env(CHILD, &root)
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("home"))
        .env("TMPDIR", &root)
        .env("PATH", root.join("bin"))
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "fixture subprocess failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn wait_for_pid(path: &Path, deadline: Instant) -> i32 {
    loop {
        if let Ok(text) = fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse::<i32>()
        {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {}",
            path.display()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn process_gone(pid: i32) -> bool {
    // SAFETY: signal 0 only checks whether the process exists.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
    }
    #[cfg(target_os = "linux")]
    if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat"))
        && let Some((_, fields)) = stat.rsplit_once(')')
    {
        // A killed orphan can wait as a zombie under an init that does not reap.
        return fields.trim_start().starts_with('Z');
    }
    false
}

#[test]
fn stages_selects_and_rolls_back_catalog_generations() {
    isolated("stages_selects_and_rolls_back_catalog_generations", |f| {
        assert_eq!(f.selected(), None);
        f.registry(json!(["1.10.0", "1.9.9", "1.11.0-rc.1"]));
        assert!(f.run(false).unwrap().contains("1.9.0 → 1.10.0 verified"));
        let first = f.selected().unwrap();
        assert_eq!(f.generations(), std::slice::from_ref(&first));
        for (name, contents) in [(MANIFEST, BASE_MANIFEST), (LOCK, BASE_LOCK)] {
            assert_eq!(
                fs::read_to_string(f.runtime.source.join(name)).unwrap(),
                contents
            );
            assert_eq!(
                fs::read_to_string(first.join(format!("source-{name}"))).unwrap(),
                contents
            );
        }
        assert_eq!(
            fs::read_to_string(first.join(MANIFEST)).unwrap(),
            BASE_MANIFEST
        );
        assert_eq!(
            fs::read_to_string(first.join(LOCK)).unwrap(),
            "generated lock with 1.10.0\n"
        );
        assert_eq!(
            fs::read_to_string(first.join("pnpm-workspace.yaml")).unwrap(),
            "packages:\n  - '.'\noverrides:\n  '@deepseek-ai/dsh-llm-pi-ai>@earendil-works/pi-ai': '1.10.0'\n"
        );
        assert!(!f.runtime.source.join("pnpm-workspace.yaml").exists());
        let source = f.runtime.source.display();
        let stage = first.display();
        assert_eq!(
            f.calls(),
            format!(
                "node read {source}\nview {PI}@^1.9.0 version --json {stage}\ninstall --no-frozen-lockfile --ignore-scripts {stage}\nnode verify {stage}\ndsh --version {stage}\n"
            )
        );

        assert!(
            f.run(false)
                .unwrap()
                .contains("1.10.0 is already up to date")
        );
        assert_eq!(f.selected(), Some(first.clone()));
        assert_eq!(f.generations(), std::slice::from_ref(&first));
        assert_eq!(f.calls().matches("install --no-frozen-lockfile").count(), 1);

        f.registry(json!("1.10.1"));
        assert!(f.run(false).unwrap().contains("1.10.0 → 1.10.1 verified"));
        let second = f.selected().unwrap();
        assert_ne!(first, second);
        assert_eq!(f.generations().len(), 2);
        let state = f.runtime.store.selection().unwrap();
        assert_eq!(
            state["active"].as_str().unwrap(),
            second.file_name().unwrap()
        );
        assert_eq!(
            state["previous"].as_str().unwrap(),
            first.file_name().unwrap()
        );
        for (name, contents) in [(MANIFEST, BASE_MANIFEST), (LOCK, BASE_LOCK)] {
            fs::write(f.runtime.source.join(name), "changed since staging\n").unwrap();
            assert_eq!(f.selected(), None, "drift in {name}");
            fs::write(f.runtime.source.join(name), contents).unwrap();
            assert_eq!(f.selected(), Some(second.clone()));
        }

        let calls = f.calls();
        assert!(f.run(true).unwrap().contains("rolled back"));
        assert_eq!(f.selected(), Some(first));
        assert!(f.run(true).unwrap().contains("rolled back"));
        assert_eq!(f.selected(), None);
        assert_eq!(
            f.runtime.store.selection().unwrap(),
            json!({"active": null, "previous": null})
        );
        assert_eq!(f.run(true).unwrap(), "No catalog update to roll back.");
        assert_eq!(f.generations().len(), 2);
        assert_eq!(f.calls(), calls, "rollback must not run external tools");
    });
}

#[test]
fn failed_updates_keep_the_selected_generation() {
    isolated("failed_updates_keep_the_selected_generation", |f| {
        f.registry(json!("1.10.0"));
        f.run(false).unwrap();
        let first = f.selected().unwrap();
        let selection = f.runtime.store.0.join(SELECTION);
        let before = fs::read(&selection).unwrap();
        let unchanged = || {
            assert_eq!(fs::read(&selection).unwrap(), before);
            assert_eq!(f.generations(), std::slice::from_ref(&first));
        };

        f.registry(json!(["1.10.1-rc.1"]));
        assert!(
            f.run(false)
                .unwrap_err()
                .to_string()
                .contains("no compatible stable")
        );
        assert_eq!(f.calls().matches("install --no-frozen-lockfile").count(), 1);
        unchanged();
        assert_eq!(f.selected(), Some(first.clone()));

        f.registry(json!("1.10.1"));
        for (scenario, message) in [
            ("install", "fixture install failed"),
            ("verify", "fixture adapter import failed"),
            ("catalog", "did not load the requested catalog"),
            ("harness", "did not load the requested catalog"),
            ("adapter", "did not load the requested catalog"),
            ("cli", "did not load the requested catalog"),
            ("drift", "base Harness changed during the update"),
        ] {
            fs::write(f.root.join("scenario"), format!("{scenario}\n")).unwrap();
            let error = f.run(false).unwrap_err().to_string();
            assert!(error.contains(message), "{scenario}: {error}");
            unchanged();
            if scenario == "drift" {
                assert_eq!(f.selected(), None);
                fs::write(f.runtime.source.join(LOCK), BASE_LOCK).unwrap();
            }
            assert_eq!(f.selected(), Some(first.clone()), "{scenario}");
        }

        fs::write(f.root.join("scenario"), "ok\n").unwrap();
        assert!(f.run(false).unwrap().contains("1.10.0 → 1.10.1 verified"));
        assert_ne!(f.selected(), Some(first));
        assert_eq!(f.generations().len(), 2);
    });
}

#[test]
fn refuses_unsupported_or_locked_catalog_updates() {
    isolated("refuses_unsupported_or_locked_catalog_updates", |f| {
        let wrapper = f.root.join("bin/node");
        let error = Job::start(
            wrapper.to_str().unwrap(),
            false,
            crate::wake::Waker::detached(),
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("not a wrapper"));
        assert!(f.calls().is_empty());
        assert!(!f.runtime.store.0.exists());

        f.registry(json!("1.10.0"));
        for name in [".npmrc", "pnpm-workspace.yaml"] {
            let config = f.runtime.source.join(name);
            fs::write(&config, "# isolated fixture\n").unwrap();
            let error = f.run(false).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("without local workspace or npm configuration")
            );
            assert_eq!(f.selected(), None);
            assert!(f.generations().is_empty());
            assert!(!f.calls().contains("install --no-frozen-lockfile"));
            fs::remove_file(config).unwrap();
        }

        let lock = File::options()
            .read(true)
            .write(true)
            .open(f.runtime.store.0.join("lock"))
            .unwrap();
        lock.try_lock().unwrap();
        let calls = f.calls();
        assert_eq!(
            f.run(false).unwrap_err().to_string(),
            "Another catalog operation is running."
        );
        assert_eq!(f.calls(), calls);
        assert!(f.generations().is_empty());
        drop(lock);

        f.run(false).unwrap();
        assert!(f.selected().is_some());
    });
}

#[test]
fn canceling_an_update_kills_its_process_group_without_external_kill() {
    use std::os::unix::process::CommandExt;
    isolated(
        "canceling_an_update_kills_its_process_group_without_external_kill",
        |f| {
            struct KillOnDrop(std::process::Child);
            impl Drop for KillOnDrop {
                fn drop(&mut self) {
                    let _ = self.0.kill();
                    let _ = self.0.wait();
                }
            }
            f.registry(json!("1.10.0"));
            fs::write(f.root.join("scenario"), "cancel\n").unwrap();
            fs::write(f.root.join("calls"), "").unwrap();

            let survivor = Command::new("/bin/sleep")
                .arg("30")
                .process_group(0)
                .spawn()
                .unwrap();
            let survivor_pid = survivor.id() as i32;
            let _survivor = KillOnDrop(survivor);

            let base = f.runtime.source.join(DSH);
            let job = Job::start(
                base.to_str().unwrap(),
                false,
                crate::wake::Waker::detached(),
            )
            .unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            let parent = wait_for_pid(&f.root.join("cancel-parent.pid"), deadline);
            let child = wait_for_pid(&f.root.join("cancel-child.pid"), deadline);
            // The operation's shell is its own group leader and its child is
            // in that same group, away from the unrelated survivor.
            assert_eq!(unsafe { libc::getpgid(parent) }, parent);
            assert_eq!(unsafe { libc::getpgid(child) }, parent);
            assert_eq!(unsafe { libc::getpgid(survivor_pid) }, survivor_pid);

            drop(job);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !(process_gone(parent) && process_gone(child)) {
                assert!(
                    Instant::now() < deadline,
                    "canceling the update left processes behind: parent={parent}, child={child}"
                );
                thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(
                unsafe { libc::kill(survivor_pid, 0) },
                0,
                "an unrelated process group was killed"
            );
            assert!(
                !f.root.join("kill-called").exists(),
                "catalog cancellation started an external kill"
            );
            assert_eq!(f.selected(), None);
            assert!(f.generations().is_empty());
        },
    );
}
