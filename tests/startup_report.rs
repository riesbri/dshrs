//! The opt-in startup report creates one private new file on exit, leaves the
//! terminal streams unchanged, and never includes the report path or secrets.
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct TempFile(PathBuf);

impl TempFile {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "dshrs-startup-report-test-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_file(&path);
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_dshrs")
}

fn run(report: &Path, args: &[&str]) -> std::process::Output {
    Command::new(binary())
        .args(args)
        .env("DSHRS_STARTUP_REPORT", report)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap()
}

#[test]
fn early_exit_report_is_private_safe_and_does_not_touch_streams() {
    let report = TempFile::new("version");
    let output = run(report.path(), &["--version"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "dshrs 0.1.0\n");
    assert!(output.stderr.is_empty(), "{output:?}");
    let text = fs::read_to_string(report.path()).expect("report written");
    assert!(text.starts_with("dshrs startup report (schema 1; dshrs 0.1.0)\n"));
    assert!(text.contains("result=early_exit"));
    assert!(text.contains("main_start"));
    let path_text = report.path().to_string_lossy();
    assert!(!text.contains(path_text.as_ref()), "report leaked its path");
    assert!(
        !text.contains("DSHRS"),
        "report leaked an environment name:\n{text}"
    );
    assert_eq!(
        fs::metadata(report.path()).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn a_preexisting_report_path_is_never_overwritten() {
    let report = TempFile::new("existing");
    fs::write(report.path(), "keep\n").unwrap();
    let output = run(report.path(), &["--version"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read_to_string(report.path()).unwrap(), "keep\n");
}

#[test]
fn stopped_before_ready_exit_still_flushes_only_safe_markers() {
    let report = TempFile::new("non-tty");
    let output = run(
        report.path(),
        &["--model", "fixture/model", "--dsh", "/nonexistent-dsh"],
    );
    assert!(!output.status.success(), "{output:?}");
    let text = fs::read_to_string(report.path()).expect("report written");
    assert!(text.contains("result=stopped_before_ready"));
    assert!(text.contains("main_start"));
    assert!(text.contains("args_parsed"));
    assert!(!text.contains("/nonexistent-dsh"));
    assert!(!text.contains("fixture/model"));
    assert!(text.contains("resume=no"));
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        !err.contains("startup report"),
        "report changed stderr: {err}"
    );
}
