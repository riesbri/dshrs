//! Buffered phase markers must reach `DSHRS_PHASE_LOG` on early exits.
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_LOG: AtomicU64 = AtomicU64::new(0);

struct TempLog(PathBuf);

impl TempLog {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "dshrs-phase-{label}-{}-{}.log",
            std::process::id(),
            NEXT_LOG.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_file(&path);
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempLog {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_dshrs")
}

fn marker_names(log: &Path) -> Vec<String> {
    let text = fs::read_to_string(log).expect("phase log was flushed");
    text.lines()
        .map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            assert_eq!(fields[0], "frontend", "{line}");
            assert!(fields[1].parse::<u32>().is_ok(), "{line}");
            fields[2].to_owned()
        })
        .collect()
}

fn command(log: &Path, args: &[&str]) -> std::process::Output {
    Command::new(binary())
        .args(args)
        .env("DSHRS_PHASE_LOG", log)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap()
}

#[test]
fn early_exits_flush_buffered_phase_markers() {
    // `--version` returns before argument parsing.
    let version = TempLog::new("version");
    let output = command(version.path(), &["--version"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(marker_names(version.path()), ["main_start"]);

    // Argument errors exit directly with `process::exit(2)`.
    let invalid = TempLog::new("invalid");
    let output = command(invalid.path(), &["--definitely-not-an-option"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(marker_names(invalid.path()), ["main_start"]);

    // A non-terminal return happens after argument parsing and uses `?`/Err.
    let non_tty = TempLog::new("non-tty");
    let output = command(
        non_tty.path(),
        &["--model", "fixture/model", "--dsh", "/nonexistent-dsh"],
    );
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(marker_names(non_tty.path()), ["main_start", "args_parsed"]);
}
