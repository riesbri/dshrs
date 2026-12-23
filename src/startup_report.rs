//! Lightweight opt-in startup timing report.
//!
//! Set `DSHRS_STARTUP_REPORT` to a new file path to write one private,
//! plain-text summary at exit. The report reuses [`crate::phase`] markers but
//! keeps only allowlisted startup event names, timings and fixed booleans/enums
//! in memory. It never reads Harness stderr, credentials, prompts, session
//! content, authentication headers or filesystem paths, and it writes nothing
//! during startup. An existing path or write failure leaves ordinary startup
//! untouched.

use std::{
    env,
    fs::OpenOptions,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Instant,
};

const SCHEMA_VERSION: u32 = 1;
const MAX_EVENTS: usize = 128;

#[derive(Clone, Copy)]
enum Field {
    Bool(bool),
    Version(u64),
    Source(&'static str),
}

struct Event {
    name: &'static str,
    at_us: u64,
    fields: Vec<(&'static str, Field)>,
}

struct ReportState {
    path: PathBuf,
    start: Instant,
    events: Vec<Event>,
    ready: bool,
    prompt_started: bool,
    prompt_stopped: bool,
    flushed: bool,
}

static STATE: OnceLock<Option<Mutex<ReportState>>> = OnceLock::new();

/// Reads the opt-in path once. No file is opened until [`flush`].
pub(crate) fn init() {
    STATE.get_or_init(|| {
        let path = env::var_os("DSHRS_STARTUP_REPORT")?;
        if path.is_empty() {
            return None;
        }
        Some(Mutex::new(ReportState {
            path: PathBuf::from(path),
            start: Instant::now(),
            events: Vec::new(),
            ready: false,
            prompt_started: false,
            prompt_stopped: false,
            flushed: false,
        }))
    });
}

fn known_event(name: &str) -> Option<&'static str> {
    Some(match name {
        "main_start" => "main_start",
        "args_parsed" => "args_parsed",
        "signals_ready" => "signals_ready",
        "managed_resolved" => "managed_resolved",
        "runtime_selected" => "runtime_selected",
        "optimization_prepared" => "optimization_prepared",
        "bridge_prepare_start" => "bridge_prepare_start",
        "bridge_prepare_done" => "bridge_prepare_done",
        "sdk_launch_start" => "sdk_launch_start",
        "child_spawn_start" => "child_spawn_start",
        "child_spawned" => "child_spawned",
        "sdk_threads_ready" => "sdk_threads_ready",
        "session_started" => "session_started",
        "initialize_queued" => "initialize_queued",
        "terminal_enter_start" => "terminal_enter_start",
        "terminal_ready" => "terminal_ready",
        "app_created" => "app_created",
        "run_enter" => "run_enter",
        "input_started" => "input_started",
        "first_frame_draw_start" => "first_frame_draw_start",
        "first_frame_submitted" => "first_frame_submitted",
        "bridge_ready" => "bridge_ready",
        "initialize_acked" => "initialize_acked",
        "ready_emitted" => "ready_emitted",
        "ready_applied" => "ready_applied",
        "resuming_applied" => "resuming_applied",
        "resume_effect" => "resume_effect",
        "resume_queued" => "resume_queued",
        "resume_reply" => "resume_reply",
        "cwd_queued" => "cwd_queued",
        "cwd_reply" => "cwd_reply",
        "history_queued" => "history_queued",
        "history_finished" => "history_finished",
        "history_translate_done" => "history_translate_done",
        "replay_start_applied" => "replay_start_applied",
        "replay_end_applied" => "replay_end_applied",
        "session_changed_applied" => "session_changed_applied",
        "submit_effect" => "submit_effect",
        "prompt_queued" => "prompt_queued",
        "prompt_receipt" => "prompt_receipt",
        "prompt_not_sent" => "prompt_not_sent",
        "accepted_applied" => "accepted_applied",
        "reply_applied" => "reply_applied",
        _ => return None,
    })
}

/// Parses fixed fields, discarding IDs, sizes, counts and any unknown key or
/// value shape. Only allowlisted booleans, versions and ready sources survive.
fn filter_fields(text: &str) -> Vec<(&'static str, Field)> {
    let mut out = Vec::new();
    for token in text.split_whitespace() {
        let Some((key, value)) = token.split_once('=') else {
            continue;
        };
        let key: &'static str = match key {
            "resume" => "resume",
            "bridge" => "bridge",
            "explicit" => "explicit",
            "switched" => "switched",
            "requested" => "requested",
            "ok" => "ok",
            "error" => "error",
            "applied" => "applied",
            "native" => "native",
            "abandoned" => "abandoned",
            "already_open" => "already_open",
            "warning" => "warning",
            "complete" => "complete",
            "resumed" => "resumed",
            "version" => "version",
            "source" => "source",
            _ => continue,
        };
        let field = match key {
            "resume" | "bridge" | "explicit" | "switched" | "requested" | "ok" | "error"
            | "applied" | "native" | "abandoned" | "already_open" | "warning" | "complete"
            | "resumed" => match value {
                "0" => Field::Bool(false),
                "1" => Field::Bool(true),
                _ => continue,
            },
            "version" => match value.parse::<u64>() {
                Ok(version) => Field::Version(version),
                Err(_) => continue,
            },
            "source" => match value {
                "startup" => Field::Source("startup"),
                "resume" => Field::Source("resume"),
                _ => continue,
            },
            _ => continue,
        };
        out.push((key, field));
    }
    out
}

/// True when the reporter is armed and `name` is an allowlisted startup event.
/// Used before formatting fields on the hot path.
pub(crate) fn wants(name: &str) -> bool {
    STATE.get().and_then(|state| state.as_ref()).is_some() && known_event(name).is_some()
}

/// Records an allowlisted marker. Called from [`crate::phase::mark`]; dormant
/// and allocation-free when no report is configured.
pub(crate) fn mark(name: &str, fields: &dyn std::fmt::Display) {
    let Some(state) = STATE.get().and_then(Option::as_ref) else {
        return;
    };
    if !wants(name) {
        return;
    }
    let text = fields.to_string();
    let mut state = state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.flushed || state.events.len() >= MAX_EVENTS {
        return;
    }
    let Some(name) = known_event(name) else {
        return;
    };
    let at_us = u64::try_from(state.start.elapsed().as_micros()).unwrap_or(u64::MAX);
    let parsed = filter_fields(&text);
    record_event(&mut state, name, at_us, parsed);
}

fn record_event(
    state: &mut ReportState,
    name: &'static str,
    at_us: u64,
    fields: Vec<(&'static str, Field)>,
) {
    let is_prompt = matches!(
        name,
        "submit_effect"
            | "prompt_queued"
            | "prompt_receipt"
            | "prompt_not_sent"
            | "accepted_applied"
            | "reply_applied"
    );
    if is_prompt {
        if !state.ready || state.prompt_stopped {
            return;
        }
        if name == "submit_effect" {
            if state.prompt_started {
                return;
            }
            state.prompt_started = true;
        } else if !state.prompt_started {
            return;
        }
        state.events.push(Event {
            name,
            at_us,
            fields,
        });
        if name == "reply_applied" {
            state.prompt_stopped = true;
        }
        return;
    }
    if state.ready {
        return;
    }
    state.events.push(Event {
        name,
        at_us,
        fields,
    });
    if name == "ready_applied" {
        state.ready = true;
    }
}

fn value(state: &ReportState, name: &str, key: &str) -> Option<Field> {
    state
        .events
        .iter()
        .find(|event| event.name == name)
        .and_then(|event| {
            event
                .fields
                .iter()
                .find(|(candidate, _)| *candidate == key)
                .map(|(_, value)| *value)
        })
}

fn bool_field(state: &ReportState, name: &str, key: &str) -> Option<bool> {
    match value(state, name, key) {
        Some(Field::Bool(value)) => Some(value),
        _ => None,
    }
}

fn at(state: &ReportState, name: &str) -> Option<u64> {
    state
        .events
        .iter()
        .find(|event| event.name == name)
        .map(|event| event.at_us)
}

fn offset_ms(later: u64, earlier: u64) -> String {
    format!("{:.1}", later.saturating_sub(earlier) as f64 / 1000.0)
}

fn render(state: &ReportState, version: &str) -> String {
    let mut out = String::new();
    let ready = at(state, "ready_applied").is_some();
    let initialize_acked = at(state, "initialize_acked");
    let initialize_failed = bool_field(state, "initialize_acked", "error") == Some(true);
    let result = if ready {
        "ready"
    } else if initialize_failed {
        "initialize_failed"
    } else if at(state, "args_parsed").is_some() {
        "stopped_before_ready"
    } else {
        "early_exit"
    };
    out.push_str(&format!(
        "dshrs startup report (schema {SCHEMA_VERSION}; dshrs {version})\n"
    ));
    out.push_str(&format!("result={result}\n"));

    let mut flags = Vec::new();
    if let Some(explicit) = bool_field(state, "managed_resolved", "explicit") {
        flags.push(format!(
            "launch={}",
            if explicit { "explicit" } else { "managed" }
        ));
    }
    if let Some(switched) = bool_field(state, "runtime_selected", "switched") {
        flags.push(format!(
            "runtime_switched={}",
            if switched { "yes" } else { "no" }
        ));
    }
    if let Some(applied) = bool_field(state, "optimization_prepared", "applied") {
        flags.push(format!(
            "optimization_overlay={}",
            if applied { "yes" } else { "no" }
        ));
    }
    if let Some(requested) = bool_field(state, "bridge_prepare_done", "requested") {
        flags.push(format!(
            "bridge_requested={}",
            if requested { "yes" } else { "no" }
        ));
    }
    if let Some(ok) = bool_field(state, "bridge_prepare_done", "ok") {
        flags.push(format!("bridge_ok={}", if ok { "yes" } else { "no" }));
    }
    if let Some(resume) = bool_field(state, "args_parsed", "resume") {
        flags.push(format!("resume={}", if resume { "yes" } else { "no" }));
    }
    if let Some(error) = bool_field(state, "initialize_acked", "error") {
        flags.push(format!(
            "initialize_ok={}",
            if error { "no" } else { "yes" }
        ));
    }
    if let Some(Field::Source(source)) = value(state, "ready_emitted", "source") {
        flags.push(format!("ready_source={source}"));
    }
    if let Some(Field::Version(protocol)) = value(state, "bridge_ready", "version") {
        flags.push(format!("bridge_protocol={protocol}"));
    }
    if !flags.is_empty() {
        out.push_str(&flags.join(" "));
        out.push('\n');
    }
    if initialize_failed {
        out.push_str("initialize_reported_error=yes\n");
    }

    let base = at(state, "main_start").unwrap_or(0);
    const OFFSETS: &[&str] = &[
        "args_parsed",
        "signals_ready",
        "managed_resolved",
        "runtime_selected",
        "optimization_prepared",
        "bridge_prepare_start",
        "bridge_prepare_done",
        "sdk_launch_start",
        "child_spawn_start",
        "child_spawned",
        "sdk_threads_ready",
        "session_started",
        "initialize_queued",
        "terminal_enter_start",
        "terminal_ready",
        "app_created",
        "run_enter",
        "input_started",
        "first_frame_draw_start",
        "first_frame_submitted",
        "bridge_ready",
        "initialize_acked",
        "resume_effect",
        "resume_queued",
        "resume_reply",
        "cwd_queued",
        "cwd_reply",
        "history_queued",
        "history_finished",
        "history_translate_done",
        "replay_start_applied",
        "replay_end_applied",
        "session_changed_applied",
        "resuming_applied",
        "ready_emitted",
        "ready_applied",
    ];
    out.push_str("\noffsets from main_start (ms; stages overlap)\n");
    for name in OFFSETS {
        if let Some(time) = at(state, name) {
            out.push_str(&format!("  {name:28} {}\n", offset_ms(time, base)));
        }
    }

    out.push_str("\ncritical path (ms)\n");
    if let (Some(spawn), Some(start)) = (at(state, "child_spawned"), at(state, "child_spawn_start"))
    {
        out.push_str(&format!(
            "  child_spawn_call             {}\n",
            offset_ms(spawn, start)
        ));
    }
    if let (Some(spawn), Some(bridge)) = (at(state, "child_spawned"), at(state, "bridge_ready")) {
        out.push_str(&format!(
            "  harness_boot_to_bridge       {}\n",
            offset_ms(bridge, spawn)
        ));
    }
    if let (Some(bridge), Some(ack)) = (at(state, "bridge_ready"), at(state, "initialize_acked")) {
        let gap = offset_ms(ack, bridge);
        out.push_str(&format!("  bridge_to_initialize_ack    {gap}\n"));
    }
    let end = at(state, "ready_applied");
    if let (Some(ack), Some(end)) = (initialize_acked, end) {
        out.push_str(&format!(
            "  initialize_ack_to_ready     {}\n",
            offset_ms(end, ack)
        ));
    }
    if let Some(end) = end {
        out.push_str(&format!(
            "  total_to_ready              {}\n",
            offset_ms(end, base)
        ));
    }
    if let (Some(reply), Some(queued)) = (at(state, "resume_reply"), at(state, "resume_queued")) {
        out.push_str(&format!(
            "  resume_queued_to_reply      {}\n",
            offset_ms(reply, queued)
        ));
    }
    if let (Some(history), Some(reply)) = (at(state, "history_finished"), at(state, "resume_reply"))
    {
        out.push_str(&format!(
            "  resume_reply_to_history_end {}\n",
            offset_ms(history, reply)
        ));
    }

    if state.prompt_started || at(state, "submit_effect").is_some() {
        out.push_str("\nfirst prompt (ms from submit_effect)\n");
        let submit = at(state, "submit_effect").unwrap_or(base);
        for name in [
            "prompt_queued",
            "prompt_receipt",
            "prompt_not_sent",
            "accepted_applied",
            "reply_applied",
        ] {
            if let Some(time) = at(state, name) {
                let mut details = Vec::new();
                if name == "prompt_receipt" || name == "prompt_not_sent" {
                    if let Some(native) = bool_field(state, name, "native") {
                        details.push(format!("native={}", if native { "yes" } else { "no" }));
                    }
                    if let Some(abandoned) = bool_field(state, name, "abandoned") {
                        details.push(format!(
                            "abandoned={}",
                            if abandoned { "yes" } else { "no" }
                        ));
                    }
                    if let Some(error) = bool_field(state, name, "error") {
                        details.push(format!("error={}", if error { "yes" } else { "no" }));
                    }
                }
                let suffix = if details.is_empty() {
                    String::new()
                } else {
                    format!("  ({})", details.join(" "))
                };
                out.push_str(&format!(
                    "  {name:20} {}{suffix}\n",
                    offset_ms(time, submit)
                ));
            }
        }
        let pairs = [
            ("submit_effect", "prompt_queued", "submit_to_queued"),
            ("prompt_queued", "prompt_receipt", "queued_to_receipt"),
            ("prompt_receipt", "accepted_applied", "receipt_to_accepted"),
            ("accepted_applied", "reply_applied", "accepted_to_reply"),
            ("submit_effect", "reply_applied", "submit_to_first_reply"),
        ];
        let mut deltas = Vec::new();
        for (from, to, label) in pairs {
            if let (Some(start), Some(end)) = (at(state, from), at(state, to)) {
                deltas.push(format!("  {label:24} {}\n", offset_ms(end, start)));
            }
        }
        if !deltas.is_empty() {
            out.push_str("first prompt deltas (ms)\n");
            for line in deltas {
                out.push_str(&line);
            }
        }
        if at(state, "reply_applied").is_none() {
            out.push_str("  first_reply=pending_or_not_observed\n");
        }
    }

    let mut notes = Vec::new();
    if let (Some(spawn), Some(bridge)) = (at(state, "child_spawned"), at(state, "bridge_ready"))
        && bridge.saturating_sub(spawn) >= 3_000_000
    {
        notes.push(format!(
            "Harness boot to bridge took {} ms; plugin loading or host I/O may dominate",
            offset_ms(bridge, spawn)
        ));
    }
    if let (Some(bridge), Some(ack)) = (at(state, "bridge_ready"), initialize_acked)
        && ack.saturating_sub(bridge) >= 1_000_000
    {
        notes.push(format!(
            "bridge to initialize ack took {} ms; Harness route validation may be waiting on a model listing (default 5000 ms)",
            offset_ms(ack, bridge)
        ));
    }
    if bool_field(state, "bridge_prepare_done", "requested") == Some(true)
        && bool_field(state, "bridge_prepare_done", "ok") == Some(false)
    {
        notes.push(
            "the embedded bridge was not prepared; interrupt and history are unavailable".into(),
        );
    }
    if initialize_failed {
        notes.push("Harness rejected initialize; no selected-route validation completed".into());
    }
    if !notes.is_empty() {
        out.push_str("\nnotes\n");
        for note in notes {
            out.push_str(&format!("  {note}\n"));
        }
    }
    out
}

/// Writes the report once to a new private file. Silent on any failure;
/// an existing path is never overwritten or truncated.
pub(crate) fn flush() {
    let Some(state) = STATE.get().and_then(Option::as_ref) else {
        return;
    };
    let mut state = state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.flushed {
        return;
    }
    state.flushed = true;
    let path = state.path.clone();
    let text = render(&state, env!("CARGO_PKG_VERSION"));
    write_private(&path, &text);
}

fn write_private(path: &Path, text: &str) {
    let Ok(mut file) = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    else {
        return;
    };
    let _ = file.write_all(text.as_bytes());
    let _ = file.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> ReportState {
        ReportState {
            path: PathBuf::from("/nonexistent/dshrs-report-do-not-write"),
            start: Instant::now(),
            events: Vec::new(),
            ready: false,
            prompt_started: false,
            prompt_stopped: false,
            flushed: false,
        }
    }

    fn raw(state: &mut ReportState, name: &str, at_ms: u64, fields: &str) {
        if let Some(name) = known_event(name) {
            record_event(state, name, at_ms * 1000, filter_fields(fields));
        }
    }

    #[test]
    fn report_is_dormant_without_configuration() {
        assert!(STATE.get().is_none());
        mark("main_start", &"-");
    }

    #[test]
    fn filters_unknown_fields_and_renders_only_safe_timing() {
        let mut state = state();
        raw(&mut state, "main_start", 0, "-");
        raw(
            &mut state,
            "args_parsed",
            1,
            "resume=0 bridge=1 prompt=SECRET",
        );
        raw(
            &mut state,
            "managed_resolved",
            2,
            "explicit=1 path=/Users/private",
        );
        raw(&mut state, "optimization_prepared", 3, "applied=1");
        raw(&mut state, "bridge_prepare_done", 4, "requested=1 ok=1");
        raw(&mut state, "child_spawn_start", 5, "-");
        raw(&mut state, "child_spawned", 6, "-");
        raw(&mut state, "bridge_ready", 100, "version=3");
        raw(
            &mut state,
            "initialize_acked",
            2100,
            "id=99 error=0 token=SECRET",
        );
        raw(&mut state, "ready_emitted", 2110, "source=startup");
        raw(&mut state, "ready_applied", 2111, "-");
        raw(&mut state, "submit_effect", 2200, "-");
        raw(
            &mut state,
            "prompt_queued",
            2201,
            "id=42 native=0 text=SECRET",
        );
        raw(
            &mut state,
            "prompt_receipt",
            2210,
            "id=42 native=0 abandoned=0 error=0",
        );
        raw(&mut state, "accepted_applied", 2211, "-");
        raw(&mut state, "reply_applied", 2310, "bytes=5000 text=SECRET");
        raw(&mut state, "submit_effect", 2500, "-");
        raw(&mut state, "prompt_queued", 2501, "id=43");
        let text = render(&state, "0.1.0");
        assert!(text.contains("result=ready"));
        assert!(text.contains("launch=explicit"));
        assert!(text.contains("optimization_overlay=yes"));
        assert!(text.contains("ready_source=startup"));
        assert!(text.contains("bridge_protocol=3"));
        assert!(text.contains("bridge_to_initialize_ack"));
        assert!(text.contains("2000.0"));
        assert!(text.contains("notes"));
        assert!(text.contains("model listing"));
        assert!(text.contains("submit_to_first_reply"));
        for forbidden in [
            "SECRET",
            "/Users/private",
            "id=99",
            "id=42",
            "bytes",
            "text=",
        ] {
            assert!(!text.contains(forbidden), "{forbidden} leaked:\n{text}");
        }
    }

    #[test]
    fn records_only_startup_until_ready_and_first_prompt_reply() {
        let mut state = state();
        raw(&mut state, "main_start", 0, "-");
        raw(&mut state, "ready_applied", 10, "-");
        raw(&mut state, "route_read_reply", 20, "ok=1");
        raw(&mut state, "prompt_queued", 21, "id=1");
        raw(&mut state, "submit_effect", 22, "-");
        raw(&mut state, "reply_applied", 30, "bytes=10");
        raw(&mut state, "submit_effect", 40, "-");
        raw(&mut state, "prompt_queued", 41, "id=2");
        let names: Vec<_> = state.events.iter().map(|event| event.name).collect();
        assert_eq!(
            names,
            [
                "main_start",
                "ready_applied",
                "submit_effect",
                "reply_applied"
            ]
        );
    }

    #[test]
    fn reports_initialize_failure_and_early_exit() {
        let mut report = state();
        raw(&mut report, "main_start", 0, "-");
        raw(&mut report, "args_parsed", 1, "resume=0 bridge=1");
        raw(&mut report, "initialize_acked", 20, "id=1 error=1");
        let text = render(&report, "0.1.0");
        assert!(text.contains("result=initialize_failed"));
        assert!(text.contains("initialize_ok=no"));
        assert!(text.contains("initialize_reported_error=yes"));

        let mut early = state();
        raw(&mut early, "main_start", 0, "-");
        let text = render(&early, "0.1.0");
        assert!(text.contains("result=early_exit"));
    }

    #[test]
    fn creates_private_new_file_and_never_overwrites() {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "dshrs-startup-report-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("report.txt");
        write_private(&path, "first\n");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\n");
        write_private(&path, "second\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
