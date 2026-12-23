//! Opt-in phase markers for the startup/reopen benchmark.
//!
//! Dormant unless `DSHRS_PHASE_LOG` names a writable file. Each marker is one
//! appended tab-separated line:
//!
//! `frontend <pid> <name> <epoch_us> <elapsed_us> <fields>`
//!
//! Fields are fixed names and numbers (sizes, counts, durations, ids, flags):
//! never prompts, responses, secrets, session ids or event payloads. The first
//! marker initializes `elapsed_us` from the start of `main`.

use std::{
    env,
    fs::{File, OpenOptions},
    io::Write,
    sync::{Mutex, OnceLock},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

struct PhaseLog {
    file: Mutex<File>,
    buffer: Mutex<Vec<u8>>,
    start: Instant,
}

static LOG: OnceLock<Option<PhaseLog>> = OnceLock::new();

fn log() -> Option<&'static PhaseLog> {
    LOG.get_or_init(|| {
        let path = env::var_os("DSHRS_PHASE_LOG")?;
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()?;
        Some(PhaseLog {
            file: Mutex::new(file),
            buffer: Mutex::new(Vec::new()),
            start: Instant::now(),
        })
    })
    .as_ref()
}

pub(crate) fn enabled() -> bool {
    log().is_some()
}

/// Records a marker in memory. Markers are written to the file only by
/// [`flush`], so timed work never pays for a log write at that instant.
pub(crate) fn mark(name: &str, fields: impl std::fmt::Display) {
    if let Some(log) = log() {
        let epoch_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_micros());
        let elapsed_us = log.start.elapsed().as_micros();
        let mut buffer = log
            .buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = writeln!(
            buffer,
            "frontend\t{}\t{}\t{}\t{}\t{}",
            std::process::id(),
            name,
            epoch_us,
            elapsed_us,
            fields
        );
    }
    crate::startup_report::mark(name, &fields);
}

/// Writes and clears all buffered markers. Idempotent and cheap when no phase
/// log is configured.
pub(crate) fn flush() {
    if let Some(log) = log() {
        let mut buffer = log
            .buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !buffer.is_empty() {
            let mut file = log
                .file
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let _ = file.write_all(&buffer);
            buffer.clear();
        }
    }
    crate::startup_report::flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_are_dormant_without_a_log_path() {
        // Tests do not set DSHRS_PHASE_LOG; marking must be harmless.
        mark("test_marker", "-");
        assert!(!enabled());
    }
}
