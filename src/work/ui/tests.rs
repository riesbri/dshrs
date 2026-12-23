use super::render::{MAX_RENDERED_OUTPUT_LINES, Row, WORK_FLAT_CHARS, flat, member_row, tail_text};
use super::*;
use crate::work::model::{MAX_OUTPUT_TAIL, MemberOutcome, WorkCounts};
use serde_json::json;

#[test]
fn duration_format_matches_activity_boundaries() {
    let cases = [
        (0, "0s"),
        (59, "59s"),
        (60, "1m"),
        (61, "1m 01s"),
        (3599, "59m 59s"),
        (3600, "1h"),
        (3665, "1h 01m"),
        (90_061, "25h 01m"),
    ];
    for (seconds, expected) in cases {
        assert_eq!(format_duration(seconds * 1000), expected);
    }
}

fn summary() -> WorkSummary {
    WorkSummary {
        revision: 1,
        available: true,
        capabilities: crate::work::model::WorkCapabilities {
            jobs: true,
            subagents: true,
            workflows: true,
            interrupt: true,
            job_stop: true,
            conversations: false,
            schedules: true,
        },
        counts: WorkCounts {
            workflows: 1,
            subagents: 1,
            jobs: 1,
            schedules: 0,
        },
    }
}

fn snapshot_value() -> serde_json::Value {
    json!({
        "sessionId": "s", "revision": 2, "now": 1_000, "available": true,
        "capabilities": {"jobs": true, "subagents": true, "workflows": true,
                         "interrupt": true, "jobStop": true},
        "counts": {"workflows": 1, "subagents": 1, "jobs": 1},
        "workflows": [{"id": "w1", "label": "Implementation", "startedAt": 0,
                       "state": "running", "phase": "Verification",
                       "membersStarted": 1, "membersActive": 1}],
        "subagents": [{"id": "child", "runId": "epoch-1", "backend": "spawn",
                       "label": "Architect", "local": true, "startedAt": 0,
                       "busy": true, "interruptible": true,
                       "activity": {"word": "reading", "title": "src/app.rs"}}],
        "jobs": [{"id": "bash-1", "kind": "bash", "label": "cargo test",
                  "state": "running", "startedAt": 0, "progress": "42s",
                  "ownership": "this-session"}]
    })
}

fn open() -> WorkUi {
    open_at(Instant::now())
}

fn open_at(now: Instant) -> WorkUi {
    let mut ui = WorkUi::new("s".into(), summary(), now);
    ui.open_calls(now);
    let call = ui.take_calls().pop().expect("initial snapshot request");
    let event = crate::work::model::complete(call, &snapshot_value(), None, "s").unwrap();
    assert!(ui.apply(event, now));
    ui.view_width = 80;
    ui.view_height = 20;
    ui
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn refresh(ui: &mut WorkUi, value: &serde_json::Value) {
    ui.open_calls(Instant::now());
    let call = ui.queued.pop().expect("snapshot request");
    let event = crate::work::model::complete(call, value, None, "s").expect("snapshot event");
    assert!(ui.apply(event, Instant::now()));
}

fn row_text(row: &Row) -> String {
    row.line
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

#[test]
fn each_wheel_report_moves_one_item() {
    let mut ui = open();
    let keys = ui.nav_keys();
    assert!(keys.len() >= 3, "{keys:?}");
    let at = |ui: &WorkUi| {
        let selected = ui.overview_selected();
        keys.iter().position(|key| Some(key) == selected.as_ref())
    };
    let start = at(&ui).expect("a selected row");
    assert!(ui.wheel(true));
    assert_eq!(at(&ui), Some(start + 1));
    assert!(ui.wheel(true));
    assert_eq!(at(&ui), Some(start + 2));
    assert!(ui.wheel(false));
    assert_eq!(at(&ui), Some(start + 1));
}

#[test]
fn cadence_is_for_visible_spinner_or_clocks_not_pending_work() {
    use ratatui::{Terminal, backend::TestBackend};
    let now = Instant::now();
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    let mut compact = Terminal::new(TestBackend::new(30, 7)).unwrap();
    let mut loading = WorkUi::new("s".into(), summary(), now);
    terminal.draw(|frame| loading.render(frame, now)).unwrap();
    assert_eq!(loading.frame_cadence(), Some(SPINNER_CADENCE));
    compact.draw(|frame| loading.render(frame, now)).unwrap();
    assert_eq!(loading.frame_cadence(), None);
    assert_eq!(loading.deadline(now), Some(now));

    let mut ui = open_at(now);
    terminal.draw(|frame| ui.render(frame, now)).unwrap();
    assert_eq!(ui.frame_cadence(), Some(CLOCK_CADENCE));

    ui.push(Stage::Subagent("epoch-1".into()), now);
    ui.dirty_at = Some(now);
    terminal.draw(|frame| ui.render(frame, now)).unwrap();
    assert_eq!(ui.frame_cadence(), None, "the detail placeholder is static");
    assert_eq!(ui.deadline(now), Some(now + SNAPSHOT_INTERVAL));

    ui.pop(now);
    ui.push(Stage::Job("bash-1".into()), now);
    terminal.draw(|frame| ui.render(frame, now)).unwrap();
    assert_eq!(ui.frame_cadence(), Some(CLOCK_CADENCE));
}

/// The transport's timeout, as `SdkSession::fail_call` reports it.
fn timed_out(call: WorkCall) -> WorkEvent {
    crate::work::model::complete(
        call,
        &serde_json::Value::Null,
        Some("Timed out waiting for the Harness work bridge"),
        "s",
    )
    .unwrap()
}

#[test]
fn snapshot_timeout_backoff_and_dirty_coalescing_need_no_frames() {
    let now = Instant::now();
    let mut ui = WorkUi::new("s".into(), summary(), now);
    assert_eq!(ui.deadline(now), Some(now));
    ui.tick(now);
    let first = ui.take_calls().pop().expect("initial snapshot request");
    ui.dirty_at = Some(now);
    // The transport owns the request's deadline: none here.
    assert_eq!(ui.deadline(now), None);
    let timeout = now + Duration::from_secs(5);
    ui.tick(timeout + Duration::from_secs(60));
    assert!(ui.take_calls().is_empty());
    assert!(ui.pending_snapshot.is_some() && ui.notice.is_none());
    assert!(ui.apply(timed_out(first.clone()), timeout));
    assert!(ui.pending_snapshot.is_none());
    assert!(ui.notice.is_some());

    let retry = timeout + Duration::from_secs(2);
    assert_eq!(ui.deadline(timeout), Some(retry));
    ui.tick(retry - Duration::from_millis(1));
    assert!(ui.take_calls().is_empty());
    ui.tick(retry);
    let second = ui.take_calls().pop().expect("snapshot retry");
    assert_ne!(first.request_id(), second.request_id());
    let event = crate::work::model::complete(second, &snapshot_value(), None, "s").unwrap();
    assert!(ui.apply(event, retry));
    ui.dirty_at = Some(retry);
    let coalesced = retry + SNAPSHOT_INTERVAL;
    assert_eq!(ui.deadline(retry), Some(coalesced));
    ui.tick(coalesced - Duration::from_millis(1));
    assert!(ui.take_calls().is_empty());
    ui.tick(coalesced);
    assert!(matches!(
        ui.take_calls().as_slice(),
        [WorkCall::Snapshot { since: Some(2), .. }]
    ));
    let expiry = timeout + NOTICE_WINDOW;
    assert_eq!(ui.deadline(coalesced), Some(expiry));
    ui.tick(expiry);
    assert!(ui.take_calls().is_empty());
    assert!(ui.notice.is_none());
    assert_eq!(ui.deadline(expiry), None);
}

#[test]
fn detail_timeouts_come_from_the_transport_and_dirty_detail_is_throttled() {
    let now = Instant::now();
    let mut ui = open_at(now);
    ui.push(Stage::Subagent("epoch-1".into()), now);
    let first = ui.take_calls().pop().unwrap();
    assert_eq!(ui.deadline(now), None, "the transport owns the deadline");
    // A first read that times out leaves nothing to show: one notice, back
    // to the overview, and no request repeated behind the user's back.
    let timeout = now + Duration::from_secs(5);
    assert!(ui.apply(timed_out(first), timeout));
    assert_eq!(ui.top().stage, Stage::Overview);
    ui.tick(timeout);
    assert!(ui.take_calls().is_empty());

    ui.push(Stage::Subagent("epoch-1".into()), timeout);
    let second = ui.take_calls().pop().unwrap();
    let detail = WorkDetail::Subagent(Box::new(ui.snapshot.as_ref().unwrap().subagents[0].clone()));
    assert!(ui.apply(
        WorkEvent::Detail {
            session: "s".into(),
            request_id: second.request_id().unwrap(),
            kind: detail.key().kind,
            id: "epoch-1".into(),
            result: Ok(Some(detail)),
        },
        timeout
    ));
    ui.detail_dirty = true;
    let refresh = timeout + DETAIL_INTERVAL;
    assert_eq!(ui.deadline(timeout), Some(refresh));
    ui.tick(refresh - Duration::from_millis(1));
    assert!(ui.take_calls().is_empty());
    ui.tick(refresh);
    let mut calls = ui.take_calls();
    let third = calls.pop().expect("one detail refresh");
    assert!(calls.is_empty() && matches!(third, WorkCall::Detail { .. }));
    // A refresh that times out keeps the detail already shown.
    let late = refresh + Duration::from_secs(5);
    assert!(ui.apply(timed_out(third), late));
    assert_eq!(ui.top().stage, Stage::Subagent("epoch-1".into()));
    assert!(ui.detail.is_some());
    ui.tick(late);
    assert!(ui.take_calls().is_empty());
    ui.disconnect();
    let expiry = late + NOTICE_WINDOW;
    assert_eq!(ui.deadline(late), Some(expiry));
    ui.tick(expiry);
    assert!(ui.take_calls().is_empty());
    assert_eq!(ui.deadline(expiry), None);
}

#[test]
fn subagent_status_dots_are_static_and_follow_harness_busy() {
    let mut ui = open();
    let rows = ui.overview_rows(Instant::now());
    let text = rows.iter().map(row_text).collect::<Vec<_>>().join("\n");
    assert!(text.contains("● Architect"), "{text}");
    assert!(text.contains("Reading"), "{text}");
    assert!(
        !text.chars().any(|ch| "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏".contains(ch)),
        "overview must not animate a subagent mark: {text}"
    );

    let mut idle = snapshot_value();
    idle["subagents"][0]["busy"] = json!(false);
    idle["subagents"][0]["activity"] = serde_json::Value::Null;
    refresh(&mut ui, &idle);
    let rows = ui.overview_rows(Instant::now());
    let text = rows.iter().map(row_text).collect::<Vec<_>>().join("\n");
    assert!(text.contains("○ Architect"), "{text}");
    assert!(!text.contains("Working"), "{text}");

    let mut item = idle["subagents"][0].clone();
    item["local"] = json!(true);
    ui.pending_detail = Some(PendingDetail {
        id: 77,
        key: WorkKey::subagent("epoch-1"),
    });
    let event = crate::work::model::complete(
        WorkCall::Detail {
            request_id: 77,
            kind: WorkKind::Subagent,
            id: "epoch-1".into(),
        },
        &json!({"sessionId": "s", "found": true, "kind": "subagent", "item": item}),
        None,
        "s",
    )
    .unwrap();
    ui.apply(event, Instant::now());
    let rows = ui.subagent_rows("epoch-1");
    let text = rows.iter().map(row_text).collect::<Vec<_>>().join("\n");
    assert!(text.contains("○ no activity reported"), "{text}");
    assert!(!text.contains("provider-managed"), "{text}");
    assert!(!text.contains('●'), "{text}");
    assert!(!text.contains('⠋'), "{text}");
}

#[test]
fn workflow_member_dots_use_the_same_static_status_rules() {
    let ui = open();
    let child = ui.snapshot.as_ref().unwrap().subagents[0].clone();
    let mut member = WorkflowMember {
        seq: 1,
        label: "Member".into(),
        phase: None,
        child_id: child.id.clone(),
        outcome: None,
        subagent: Some(child.clone()),
    };
    let active = row_text(&member_row(&member, "member:w:1", false, 80, 1_000));
    assert!(active.contains("● Member"), "{active}");
    assert!(active.contains("Reading"), "{active}");
    assert!(
        !active.chars().any(|ch| "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏".contains(ch)),
        "workflow members must not animate: {active}"
    );

    let mut idle_child = child;
    idle_child.busy = false;
    idle_child.activity = None;
    member.subagent = Some(idle_child);
    let idle = row_text(&member_row(&member, "member:w:1", false, 80, 1_000));
    assert!(idle.contains("○ Member"), "{idle}");

    member.outcome = Some(MemberOutcome::Completed);
    member.subagent = None;
    let completed = row_text(&member_row(&member, "member:w:1", false, 80, 1_000));
    assert!(completed.contains("✓ Member"), "{completed}");
    assert!(completed.contains("completed"), "{completed}");

    for (outcome, expected) in [
        (MemberOutcome::Failed, "✕"),
        (MemberOutcome::Cancelled, "⊘"),
    ] {
        member.outcome = Some(outcome);
        let text = row_text(&member_row(&member, "member:w:1", false, 80, 1_000));
        assert!(text.contains(expected), "{text}");
    }
}

#[test]
fn overview_elapsed_uses_the_snapshot_clock() {
    let mut ui = open();
    let rows = ui.overview_rows(Instant::now());
    let text = rows
        .iter()
        .map(|row| {
            row.line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Architect"), "{text}");
    assert!(text.contains("1s"), "{text}");
}

#[test]
fn selection_follows_the_identity_not_the_row_index() {
    let mut ui = open();
    ui.move_selection(1);
    assert_eq!(ui.top().selected.as_deref(), Some("subagent:epoch-1"));
    let mut changed = snapshot_value();
    changed["revision"] = json!(3);
    changed["workflows"][0]["label"] = json!("Renamed");
    let WorkEvent::Snapshot { result, .. } = crate::work::model::complete(
        WorkCall::Snapshot {
            request_id: 2,
            since: Some(2),
        },
        &changed,
        None,
        "s",
    )
    .unwrap() else {
        panic!()
    };
    ui.pending_snapshot = Some(Pending { id: 2 });
    ui.apply(
        WorkEvent::Snapshot {
            request_id: 2,
            session: "s".into(),
            result,
        },
        Instant::now(),
    );
    assert_eq!(ui.top().selected.as_deref(), Some("subagent:epoch-1"));
}

#[test]
fn esc_pops_one_hierarchy_level_and_closes_from_the_overview() {
    let mut ui = open();
    ui.top_mut().selected = Some("workflow:w1".into());
    ui.inspect(Instant::now());
    assert!(matches!(ui.top().stage, Stage::Workflow(_)));
    assert!(matches!(
        ui.key(key(KeyCode::Esc), Instant::now()),
        Action::Stay
    ));
    assert!(matches!(ui.top().stage, Stage::Overview));
    assert!(matches!(
        ui.key(key(KeyCode::Esc), Instant::now()),
        Action::Close
    ));
}

#[test]
fn narrow_frame_hides_the_cursor_and_only_escape_acts() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut ui = open();
    let mut terminal = Terminal::new(TestBackend::new(30, 6)).unwrap();
    terminal
        .draw(|frame| ui.render(frame, Instant::now()))
        .unwrap();
    assert!(ui.compact);
    assert!(matches!(
        ui.key(key(KeyCode::Enter), Instant::now()),
        Action::Stay
    ));
    assert!(matches!(
        ui.key(key(KeyCode::Char('k')), Instant::now()),
        Action::Stay
    ));
    assert!(matches!(
        ui.key(key(KeyCode::Esc), Instant::now()),
        Action::Close
    ));
}

#[test]
fn job_stop_arms_the_exact_identity_and_expires() {
    let start = Instant::now();
    let mut ui = open_at(start);
    ui.top_mut().selected = Some("job:bash-1".into());
    ui.inspect(start);
    assert!(matches!(
        ui.key(key(KeyCode::Char('k')), start),
        Action::Stay
    ));
    assert_eq!(
        ui.armed_stop.as_ref().map(|armed| armed.key.id.as_str()),
        Some("bash-1")
    );
    let expiry = start + STOP_WINDOW;
    assert_eq!(ui.deadline(start), Some(expiry));
    assert!(matches!(
        ui.key(key(KeyCode::Char('k')), expiry),
        Action::Stay
    ));
    // The expired arming did not confirm. This press starts a fresh,
    // independent confirmation window; it never inherits the old one.
    assert!(
        ui.armed_stop
            .as_ref()
            .is_some_and(|armed| armed.expires == expiry + STOP_WINDOW)
    );
    let expires_again = expiry + STOP_WINDOW;
    assert_eq!(ui.deadline(expiry), Some(expires_again));
    let _ = ui.take_calls();
    ui.tick(expires_again);
    assert!(ui.take_calls().is_empty());
    assert!(ui.armed_stop.is_none());
    assert_eq!(ui.deadline(expires_again), None);
}

#[test]
fn repeated_k_never_confirms_a_job_stop() {
    let start = Instant::now();
    let mut ui = open();
    ui.top_mut().selected = Some("job:bash-1".into());
    ui.inspect(start);
    ui.key(key(KeyCode::Char('k')), start);
    let repeat = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE);
    let repeat = KeyEvent {
        kind: KeyEventKind::Repeat,
        ..repeat
    };
    assert!(matches!(
        ui.key(repeat, start + Duration::from_millis(100)),
        Action::Stay
    ));
    assert!(ui.armed_stop.is_some());
}

#[test]
fn held_k_reported_as_press_never_confirms_or_rearms() {
    let start = Instant::now();
    let mut ui = open();
    ui.top_mut().selected = Some("job:bash-1".into());
    ui.inspect(start);
    assert!(matches!(
        ui.key(key(KeyCode::Char('k')), start),
        Action::Stay
    ));
    let expires = ui.armed_stop.as_ref().expect("armed").expires;
    // Legacy terminals without enhanced keyboard reporting send autorepeat
    // as Press, and their initial delay can be long. The first repeat here
    // arrives after 900 ms, still inside the 1 s quiet gap, and must not
    // count; every later repeat refreshes that gap.
    let mut at = start + Duration::from_millis(900);
    let mut events = 0;
    while at <= start + Duration::from_millis(2_000) {
        assert!(
            matches!(ui.key(key(KeyCode::Char('k')), at), Action::Stay),
            "a held k at {at:?} must not confirm"
        );
        events += 1;
        at += Duration::from_millis(40);
    }
    assert!(events >= 25);
    assert!(at > start + Duration::from_millis(1_900));
    // Every held press refreshed the quiet-gap clock but never extended the
    // armed window, so a long hold cannot keep the confirmation alive.
    assert_eq!(ui.armed_stop.as_ref().expect("armed").expires, expires);
    assert!(
        !ui.take_calls()
            .iter()
            .any(|call| matches!(call, WorkCall::StopJob { .. }))
    );
}

#[test]
fn deliberate_k_after_a_quiet_gap_confirms_a_stop() {
    let start = Instant::now();
    let mut ui = open();
    ui.top_mut().selected = Some("job:bash-1".into());
    ui.inspect(start);
    assert!(matches!(
        ui.key(key(KeyCode::Char('k')), start),
        Action::Stay
    ));
    // A short legacy autorepeat burst, reported as Press, cannot confirm.
    for offset in [900, 940, 980, 1_020] {
        assert!(matches!(
            ui.key(
                key(KeyCode::Char('k')),
                start + Duration::from_millis(offset)
            ),
            Action::Stay
        ));
    }
    let quiet_at = start + Duration::from_millis(1_020 + 1_050);
    let action = ui.key(key(KeyCode::Char('k')), quiet_at);
    let Action::Call(WorkCall::StopJob { job_id, .. }) = action else {
        panic!("expected a stop after the quiet gap: {action:?}");
    };
    assert_eq!(job_id, "bash-1");
}

#[test]
fn output_is_bounded_and_controls_are_neutralized() {
    let mut tail = JobTail::default();
    tail.reset("bash-1");
    tail.push(JobOutput {
        from: 0,
        next: 10,
        total: 10,
        gap: false,
        settled: false,
        chunks: vec![OutputChunk {
            at: 0,
            text: "hello\u{1b}[31m\nworld\n".into(),
            channel: Some(OutputChannel::Stderr),
            gap_before: false,
        }],
    });
    assert_eq!(tail.lines().count(), 2);
    let rendered: Vec<String> = tail.lines().map(|line| flat(&line.text)).collect();
    assert_eq!(rendered[0], "hello�[31m");
    assert_eq!(rendered[1], "world");
    let mut huge = JobTail::default();
    huge.reset("bash-1");
    huge.push(JobOutput {
        from: 0,
        next: 1,
        total: 1,
        gap: false,
        settled: false,
        chunks: vec![OutputChunk {
            at: 0,
            text: "x\n".repeat(JOB_MAX_LINES + 20),
            channel: None,
            gap_before: false,
        }],
    });
    assert!(huge.lines.len() <= JOB_MAX_LINES);
}

#[test]
fn request_ids_do_not_collide_across_a_close_and_reopen() {
    let mut first = WorkUi::new("s".into(), summary(), Instant::now());
    first.open_calls(Instant::now());
    let one = first.take_calls()[0].request_id().unwrap();
    let mut second = WorkUi::new("s".into(), summary(), Instant::now());
    second.open_calls(Instant::now());
    let two = second.take_calls()[0].request_id().unwrap();
    assert_ne!(one, two);
}

#[test]
fn a_dashboard_without_work_explains_itself_in_full() {
    for width in [50, 100] {
        let mut ui = WorkUi::no_bridge("s".into());
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 20)).unwrap();
        terminal
            .draw(|frame| ui.render(frame, Instant::now()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let text: String = (0..20)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .map(|at| buffer[at].symbol())
            .collect();
        let words: Vec<_> = text
            .split_whitespace()
            .filter(|word| *word != "│")
            .collect();
        let text = words.join(" ");
        assert!(text.contains("which is not connected."), "{text}");
        assert!(text.contains("workflows, jobs and schedules."), "{text}");
        assert!(text.contains("esc close"), "{text}");
        assert!(!text.contains("select"), "{text}");
    }
}

#[test]
fn unavailable_and_disconnected_states_still_escape() {
    let mut ui = WorkUi::no_bridge("s".into());
    assert!(matches!(
        ui.key(key(KeyCode::Esc), Instant::now()),
        Action::Close
    ));
    ui = WorkUi::new("s".into(), summary(), Instant::now());
    ui.disconnect();
    assert!(matches!(
        ui.key(key(KeyCode::Esc), Instant::now()),
        Action::Close
    ));
    assert!(matches!(
        ui.key(key(KeyCode::Enter), Instant::now()),
        Action::Stay
    ));
}

#[test]
fn foreign_events_and_stale_rosters_cannot_replace_current_state() {
    use crate::work::model::WorkCapabilities;
    let mut ui = open();
    assert!(!ui.apply(
        WorkEvent::Changed {
            session: "other".into(),
            revision: 99,
            available: true,
            capabilities: WorkCapabilities::default(),
            counts: WorkCounts {
                workflows: 9,
                subagents: 9,
                jobs: 9,
                schedules: 0,
            },
            activity: true,
        },
        Instant::now(),
    ));
    assert_eq!(ui.summary.counts.jobs, 1);
    let mut stale = snapshot_value();
    stale["revision"] = json!(1);
    stale["jobs"] = json!([]);
    ui.open_calls(Instant::now());
    let id = ui.take_calls()[0].request_id().unwrap();
    ui.pending_snapshot = Some(Pending { id });
    let event = crate::work::model::complete(
        WorkCall::Snapshot {
            request_id: id,
            since: None,
        },
        &stale,
        None,
        "s",
    )
    .unwrap();
    ui.apply(event, Instant::now());
    assert_eq!(ui.snapshot.as_ref().unwrap().jobs.len(), 1);
    // The rejected reply must schedule another read, not freeze the roster.
    assert!(ui.dirty_at.is_some());
    ui.tick(Instant::now() + SNAPSHOT_INTERVAL * 2);
    let calls = ui.take_calls();
    assert!(
        calls
            .iter()
            .any(|call| matches!(call, WorkCall::Snapshot { .. }))
    );
}

#[test]
fn removed_selection_reanchors_by_position_not_by_row_offset() {
    let mut ui = open();
    ui.move_selection(1);
    assert_eq!(ui.top().selected.as_deref(), Some("subagent:epoch-1"));
    let mut changed = snapshot_value();
    changed["revision"] = json!(3);
    changed["subagents"] = json!([]);
    changed["counts"] = json!({"workflows": 1, "subagents": 0, "jobs": 1});
    let WorkEvent::Snapshot { result, .. } = crate::work::model::complete(
        WorkCall::Snapshot {
            request_id: 2,
            since: Some(2),
        },
        &changed,
        None,
        "s",
    )
    .unwrap() else {
        panic!()
    };
    ui.pending_snapshot = Some(Pending { id: 2 });
    ui.apply(
        WorkEvent::Snapshot {
            request_id: 2,
            session: "s".into(),
            result,
        },
        Instant::now(),
    );
    // The old item index was 1; headings never count as positions.
    assert_eq!(ui.top().selected.as_deref(), Some("job:bash-1"));
}

#[test]
fn stale_armed_stop_cannot_transfer_to_a_replacement_job() {
    let start = Instant::now();
    let mut ui = open();
    ui.top_mut().selected = Some("job:bash-1".into());
    ui.inspect(start);
    assert!(matches!(
        ui.key(key(KeyCode::Char('k')), start),
        Action::Stay
    ));
    assert!(ui.armed_stop.is_some());

    let mut replaced = snapshot_value();
    replaced["revision"] = json!(3);
    replaced["jobs"] = json!([{
        "id": "bash-2", "kind": "bash", "label": "cargo clippy",
        "state": "running", "startedAt": 0, "progress": "0s",
        "ownership": "this-session"
    }]);
    refresh(&mut ui, &replaced);
    // The authoritative read removed the armed job, so its detail stage
    // pops and the consent dies with it.
    assert!(matches!(ui.top().stage, Stage::Overview));
    assert!(ui.armed_stop.is_none());
    assert!(matches!(
        ui.key(
            key(KeyCode::Char('k')),
            start + Duration::from_millis(1_500)
        ),
        Action::Stay
    ));

    // Even after the overview re-anchors the visible row to B, the next
    // destructive key refuses until the reader selects the new identity.
    let mut later = replaced.clone();
    later["revision"] = json!(4);
    refresh(&mut ui, &later);
    assert_eq!(ui.top().selected.as_deref(), Some("job:bash-2"));
    assert!(ui.selection_reanchored);
    assert!(matches!(
        ui.key(
            key(KeyCode::Char('k')),
            start + Duration::from_millis(1_501)
        ),
        Action::Stay
    ));
    assert!(
        !ui.take_calls()
            .iter()
            .any(|call| matches!(call, WorkCall::StopJob { .. }))
    );
}

#[test]
fn replaced_subagent_row_cannot_inherit_an_interrupt() {
    let start = Instant::now();
    let mut ui = open();
    ui.top_mut().selected = Some("subagent:epoch-1".into());
    let mut replaced = snapshot_value();
    replaced["revision"] = json!(3);
    replaced["subagents"][0]["runId"] = json!("epoch-2");
    refresh(&mut ui, &replaced);
    assert_eq!(ui.top().selected.as_deref(), Some("subagent:epoch-2"));
    assert!(ui.selection_reanchored);
    assert!(matches!(
        ui.key(key(KeyCode::Char('k')), start),
        Action::Stay
    ));
    assert!(
        !ui.take_calls()
            .iter()
            .any(|call| matches!(call, WorkCall::Interrupt { .. }))
    );
    assert_eq!(
        ui.notice.as_ref().map(|notice| notice.tone),
        Some(NoticeTone::Warning)
    );
}

#[test]
fn a_stream_of_changed_revisions_keeps_requesting_snapshots() {
    use crate::work::model::WorkCapabilities;
    let mut ui = open();
    let start = Instant::now();
    let base = ui.snapshot.as_ref().unwrap().revision;
    let mut requested = 0;
    for step in 1..=12u64 {
        ui.apply(
            WorkEvent::Changed {
                session: "s".into(),
                revision: base + step,
                available: true,
                capabilities: WorkCapabilities {
                    jobs: true,
                    subagents: true,
                    workflows: true,
                    interrupt: true,
                    job_stop: true,
                    conversations: false,
                    schedules: true,
                },
                counts: WorkCounts {
                    workflows: 1,
                    subagents: 1,
                    jobs: 1,
                    schedules: 0,
                },
                activity: true,
            },
            start + Duration::from_millis(step * 200),
        );
        ui.tick(start + Duration::from_millis(step * 200 + 200));
        let calls = ui.take_calls();
        if calls
            .iter()
            .any(|call| matches!(call, WorkCall::Snapshot { .. }))
        {
            requested += 1;
            // Stand in for the bridge reply so the next tick is not held
            // behind this request; the next Changed is still newer.
            ui.pending_snapshot = None;
            if let Some(snapshot) = &mut ui.snapshot {
                snapshot.revision = base + step;
            }
        }
    }
    assert!(requested >= 10, "only {requested} snapshot requests");
}

#[test]
fn a_roster_revision_with_unchanged_counts_still_refreshes() {
    use crate::work::model::WorkCapabilities;
    let mut ui = open();
    let revision = ui.snapshot.as_ref().unwrap().revision + 1;
    assert!(ui.apply(
        WorkEvent::Changed {
            session: "s".into(),
            revision,
            available: true,
            capabilities: WorkCapabilities {
                jobs: true,
                subagents: true,
                workflows: true,
                interrupt: true,
                job_stop: true,
                conversations: false,
                schedules: true,
            },
            counts: WorkCounts {
                workflows: 1,
                subagents: 1,
                jobs: 1,
                schedules: 0,
            },
            activity: false,
        },
        Instant::now(),
    ));
    assert!(ui.dirty_at.is_some());
    ui.tick(Instant::now() + SNAPSHOT_INTERVAL * 2);
    let calls = ui.take_calls();
    assert!(
        calls
            .iter()
            .any(|call| matches!(call, WorkCall::Snapshot { .. }))
    );
}

#[test]
fn failed_initial_snapshot_waits_before_its_bounded_retry() {
    let mut ui = WorkUi::new("s".into(), summary(), Instant::now());
    ui.pending_snapshot = Some(Pending { id: 1 });
    ui.apply(
        WorkEvent::Snapshot {
            request_id: 1,
            session: "s".into(),
            result: Err("no projection".into()),
        },
        Instant::now(),
    );
    assert!(ui.snapshot_failed);
    let later = Instant::now() + SNAPSHOT_INTERVAL * 2;
    ui.tick(later);
    let calls = ui.take_calls();
    assert!(
        !calls
            .iter()
            .any(|call| matches!(call, WorkCall::Snapshot { .. }))
    );
}

#[test]
fn detail_failure_returns_to_the_parent_stage() {
    let mut ui = open();
    ui.top_mut().selected = Some("subagent:epoch-1".into());
    ui.inspect(Instant::now());
    let pending = ui.pending_detail.clone().expect("detail request");
    ui.apply(
        WorkEvent::Detail {
            request_id: pending.id,
            session: "s".into(),
            kind: WorkKind::Subagent,
            id: "epoch-1".into(),
            result: Err("gone".into()),
        },
        Instant::now(),
    );
    assert!(matches!(ui.top().stage, Stage::Overview));
}

#[test]
fn interrupt_and_stop_target_the_exact_live_identity() {
    let start = Instant::now();
    let mut ui = open();
    ui.top_mut().selected = Some("subagent:epoch-1".into());
    let action = ui.key(key(KeyCode::Char('k')), start);
    let Action::Call(WorkCall::Interrupt { run_id, .. }) = action else {
        panic!("expected an interrupt: {action:?}");
    };
    assert_eq!(run_id, "epoch-1");

    let mut ui = open();
    ui.top_mut().selected = Some("job:bash-1".into());
    ui.inspect(start);
    assert!(matches!(
        ui.key(key(KeyCode::Char('k')), start),
        Action::Stay
    ));
    let action = ui.key(
        key(KeyCode::Char('k')),
        start + Duration::from_millis(1_100),
    );
    let Action::Call(WorkCall::StopJob { job_id, .. }) = action else {
        panic!("expected a stop: {action:?}");
    };
    assert_eq!(job_id, "bash-1");
}

/// An unanswered destructive control may still have run in Harness. The
/// transport's timeout is its only outcome: one notice, never a retry.
#[test]
fn an_unanswered_interrupt_may_already_have_applied() {
    const TIMED_OUT: &str = "Timed out waiting for the Harness work bridge. \
            The interrupt may already have been applied.";
    let start = Instant::now();
    let mut ui = open();
    ui.top_mut().selected = Some("subagent:epoch-1".into());
    let Action::Call(call @ WorkCall::Interrupt { .. }) = ui.key(key(KeyCode::Char('k')), start)
    else {
        panic!("expected an interrupt");
    };
    assert!(ui.pending_action.is_some());
    assert_eq!(ui.deadline(start), None, "the transport owns the deadline");
    ui.tick(start + Duration::from_secs(60));
    assert!(ui.take_calls().is_empty());
    assert!(ui.pending_action.is_some() && ui.notice.is_none());

    let timeout = start + Duration::from_secs(5);
    let failed =
        crate::work::model::complete(call, &serde_json::Value::Null, Some(TIMED_OUT), "s").unwrap();
    assert!(ui.apply(failed.clone(), timeout));
    assert!(ui.pending_action.is_none());
    let notice = ui.notice.as_ref().map(|notice| notice.text.as_str());
    assert_eq!(notice, Some(TIMED_OUT));
    // Nothing is resent, and a duplicate outcome changes nothing.
    ui.tick(timeout);
    let calls = ui.take_calls();
    assert!(
        calls
            .iter()
            .all(|call| matches!(call, WorkCall::Snapshot { .. }))
    );
    assert!(ui.take_calls().is_empty());
    assert!(!ui.apply(failed, timeout));
}

#[test]
fn non_interruptible_children_never_emit_an_interrupt() {
    let start = Instant::now();
    let mut ui = open();
    if let Some(snapshot) = &mut ui.snapshot {
        snapshot.subagents[0].interruptible = false;
    }
    ui.top_mut().selected = Some("subagent:epoch-1".into());
    assert!(matches!(
        ui.key(key(KeyCode::Char('k')), start),
        Action::Stay
    ));
    assert!(ui.notice.is_some());
}

#[test]
fn an_unavailable_job_output_ack_clears_the_empty_pane() {
    let mut ui = open();
    ui.top_mut().selected = Some("job:bash-1".into());
    ui.inspect(Instant::now());
    assert!(ui.output.is_some());
    let changed = ui.apply(
        WorkEvent::JobOutputAck {
            session: "s".into(),
            job_id: "bash-1".into(),
            active: false,
        },
        Instant::now(),
    );
    assert!(changed);
    assert!(ui.output.is_none());
    assert!(ui.notice.is_some());
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
    terminal
        .draw(|frame| ui.render(frame, Instant::now()))
        .unwrap();
    assert_eq!(
        ui.frame_cadence(),
        Some(CLOCK_CADENCE),
        "the live job row still advances"
    );
}

#[test]
fn a_transient_snapshot_error_retries_after_a_backoff() {
    let start = Instant::now();
    let mut ui = open();
    ui.open_calls(start);
    let id = ui.take_calls()[0].request_id().unwrap();
    ui.pending_snapshot = Some(Pending { id });
    let event = crate::work::model::complete(
        WorkCall::Snapshot {
            request_id: id,
            since: None,
        },
        &serde_json::json!({}),
        Some("temporary"),
        "s",
    )
    .unwrap();
    assert!(ui.apply(event, start));
    assert!(ui.snapshot_failed);
    ui.tick(start + Duration::from_millis(500));
    assert!(
        ui.take_calls()
            .iter()
            .all(|call| !matches!(call, WorkCall::Snapshot { .. }))
    );
    ui.tick(start + Duration::from_secs(3));
    assert!(
        ui.take_calls()
            .iter()
            .any(|call| matches!(call, WorkCall::Snapshot { .. }))
    );
}

#[test]
fn job_output_follows_the_newest_lines_and_caps_rows_per_frame() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut ui = open();
    ui.top_mut().selected = Some("job:bash-1".into());
    ui.inspect(Instant::now());
    let _ = ui.take_calls();
    let mut tail = JobTail::default();
    tail.reset("bash-1");
    let text: String = (0..2_000).map(|index| format!("line {index}\n")).collect();
    tail.push(JobOutput {
        from: 0,
        next: text.len() as u64,
        total: text.len() as u64,
        gap: false,
        settled: false,
        chunks: vec![OutputChunk {
            at: 0,
            text,
            channel: None,
            gap_before: false,
        }],
    });
    ui.output = Some(tail);
    let rows = ui.job_rows("bash-1", Instant::now());
    assert!(rows.len() < MAX_RENDERED_OUTPUT_LINES + 32);
    let rendered = rows
        .iter()
        .map(|row| {
            row.line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("earlier output not shown"));
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
    terminal
        .draw(|frame| ui.render(frame, Instant::now()))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let shown: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
    assert!(shown.contains("line 1999"));
    assert_eq!(
        ui.top().scroll,
        ui.total_rows.saturating_sub(ui.view_height)
    );
    let start = ui.output.as_ref().unwrap().next;
    ui.output.as_mut().unwrap().push(JobOutput {
        from: start,
        next: start + 9,
        total: start + 9,
        gap: false,
        settled: false,
        chunks: vec![OutputChunk {
            at: start,
            text: "line 2000\n".into(),
            channel: None,
            gap_before: false,
        }],
    });
    terminal
        .draw(|frame| ui.render(frame, Instant::now()))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let shown: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
    assert!(shown.contains("line 2000"));
}

#[test]
fn a_settled_job_releases_its_output_observation() {
    let mut ui = open();
    ui.top_mut().selected = Some("job:bash-1".into());
    ui.inspect(Instant::now());
    let _ = ui.take_calls();
    assert!(ui.output.is_some());
    let mut changed = snapshot_value();
    changed["revision"] = json!(3);
    changed["jobs"] = json!([]);
    changed["counts"] = json!({"workflows": 1, "subagents": 1, "jobs": 0});
    ui.open_calls(Instant::now());
    let id = ui.take_calls()[0].request_id().unwrap();
    ui.pending_snapshot = Some(Pending { id });
    let event = crate::work::model::complete(
        WorkCall::Snapshot {
            request_id: id,
            since: None,
        },
        &changed,
        None,
        "s",
    )
    .unwrap();
    ui.apply(event, Instant::now());
    assert!(matches!(ui.top().stage, Stage::Overview));
    assert!(
        ui.take_calls()
            .iter()
            .any(|call| matches!(call, WorkCall::JobOutput { active: false, .. }))
    );
}

#[test]
fn a_job_that_began_stopping_cannot_receive_the_confirmation() {
    let start = Instant::now();
    let mut ui = open();
    ui.top_mut().selected = Some("job:bash-1".into());
    ui.inspect(start);
    assert!(matches!(
        ui.key(key(KeyCode::Char('k')), start),
        Action::Stay
    ));
    let mut changed = snapshot_value();
    changed["revision"] = json!(3);
    changed["jobs"][0]["state"] = json!("stopping");
    let WorkEvent::Snapshot { result, .. } = crate::work::model::complete(
        WorkCall::Snapshot {
            request_id: 2,
            since: Some(2),
        },
        &changed,
        None,
        "s",
    )
    .unwrap() else {
        panic!()
    };
    ui.pending_snapshot = Some(Pending { id: 2 });
    ui.apply(
        WorkEvent::Snapshot {
            request_id: 2,
            session: "s".into(),
            result,
        },
        start,
    );
    let action = ui.key(key(KeyCode::Char('k')), start + Duration::from_millis(100));
    assert!(matches!(action, Action::Stay));
    assert!(ui.armed_stop.is_none());
}

#[test]
#[ignore]
fn benchmark_fifty_subagents() {
    use ratatui::{Terminal, backend::TestBackend};
    use std::time::Instant as StdInstant;
    for count in [1usize, 5, 10, 25, 50] {
        let agents: Vec<_> = (0..count)
            .map(|index| {
                let word = ["reading", "editing", "thinking", "searching"][index % 4];
                serde_json::json!({
                    "id": format!("child-{index}"), "runId": format!("epoch-{index}"),
                    "backend": "spawn", "label": format!("Worker {index}"), "local": true,
                    "startedAt": 0, "busy": index % 3 != 0, "interruptible": true,
                    "mode": "continuable", "residency": "resident",
                    "activity": {"word": word,
                                 "title": format!("src/module_{index}.rs")}
                })
            })
            .collect();
        let value = serde_json::json!({
            "sessionId": "s", "revision": 1, "now": 1_000_000, "available": true,
            "capabilities": {"jobs": false, "subagents": true, "workflows": false,
                             "interrupt": true, "jobStop": false},
            "counts": {"workflows": 0, "subagents": count, "jobs": 0},
            "workflows": [], "jobs": [], "subagents": agents
        });
        let mut ui = WorkUi::new("s".into(), summary(), Instant::now());
        ui.open_calls(Instant::now());
        let id = ui.take_calls()[0].request_id().unwrap();
        ui.pending_snapshot = Some(Pending { id });
        let event = crate::work::model::complete(
            WorkCall::Snapshot {
                request_id: id,
                since: None,
            },
            &value,
            None,
            "s",
        )
        .unwrap();
        ui.apply(event, Instant::now());
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        let frames = 200;
        let start = StdInstant::now();
        for frame in 0..frames {
            terminal
                .draw(|f| ui.render(f, Instant::now() + Duration::from_millis(frame)))
                .unwrap();
        }
        let per = start.elapsed().as_secs_f64() * 1000.0 / frames as f64;
        println!("subagents={count} render={per:.3}ms/frame");
    }
}

#[test]
fn job_output_preserves_blank_lines_and_ignores_a_rewound_cursor() {
    let mut tail = JobTail::default();
    tail.reset("j");
    tail.push(JobOutput {
        from: 0,
        next: 12,
        total: 12,
        gap: false,
        settled: false,
        chunks: vec![OutputChunk {
            at: 0,
            text: "hello\n\nworld\n".into(),
            channel: Some(OutputChannel::Stderr),
            gap_before: false,
        }],
    });
    let lines: Vec<&str> = tail.lines().map(|line| line.text.as_str()).collect();
    assert_eq!(lines, ["hello", "", "world"]);
    tail.push(JobOutput {
        from: 0,
        next: 1,
        total: 1,
        gap: false,
        settled: false,
        chunks: vec![OutputChunk {
            at: 0,
            text: "stale".into(),
            channel: None,
            gap_before: false,
        }],
    });
    assert_eq!(tail.lines().count(), 3);
    assert_eq!(tail.next, 12);
}

#[test]
fn work_flat_and_output_tail_keep_their_separate_bounds() {
    let long = "x".repeat(5_000);
    assert_eq!(flat(&long).chars().count(), WORK_FLAT_CHARS);
    assert_eq!(flat(&long).chars().count(), 4096);
    assert_eq!(tail_text(&long, 1_000).chars().count(), MAX_OUTPUT_TAIL);
    assert_eq!(MAX_OUTPUT_TAIL, 512);
    let tail = tail_text("a\u{202e}\u{2028}\x1bb\tc", 40);
    assert!(!tail.chars().any(crate::display::is_unsafe), "{tail:?}");
}

#[test]
fn bidi_format_characters_are_neutralized() {
    let value = flat("left\u{202e}right\u{200e}\u{feff}\u{2028}tail");
    assert!(!value.contains('\u{202e}'));
    assert!(!value.contains('\u{200e}'));
    assert!(!value.contains('\u{feff}'));
    assert!(!value.contains('\u{2028}'));
}

#[test]
fn partial_capability_absence_is_named_in_the_frame() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut ui = open();
    if let Some(snapshot) = &mut ui.snapshot {
        snapshot.capabilities.jobs = true;
        snapshot.capabilities.subagents = false;
        snapshot.capabilities.workflows = false;
    }
    ui.summary.capabilities.jobs = true;
    ui.summary.capabilities.subagents = false;
    ui.summary.capabilities.workflows = false;
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
    terminal
        .draw(|frame| ui.render(frame, Instant::now()))
        .unwrap();
    let text: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(text.contains("Not installed in this profile: subagents, workflows, schedules."));
}

#[test]
fn rendering_shows_sections_counts_and_output_tail() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut ui = open();
    let mut terminal = Terminal::new(TestBackend::new(90, 26)).unwrap();
    terminal
        .draw(|frame| ui.render(frame, Instant::now()))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let text: String = (0..26)
        .map(|y| {
            (0..90)
                .map(|x| buffer[(x, y)].symbol().to_owned())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("WORKFLOWS"));
    assert!(text.contains("SUBAGENTS"));
    assert!(text.contains("JOBS"));
    assert!(text.contains("Architect"));
    assert!(text.contains("Reading"));
    assert!(text.contains("Implementation"));
    assert!(text.contains("esc close"));
}

#[test]
fn detail_preserves_scroll_and_shows_explicit_absence() {
    let mut ui = open();
    ui.top_mut().selected = Some("subagent:epoch-1".into());
    ui.inspect(Instant::now());
    let detail_id = ui.pending_detail.as_ref().expect("detail request").id;
    let item = json!({
        "id": "child", "runId": "epoch-1", "backend": "spawn", "label": "Architect",
        "local": false, "startedAt": 0, "busy": false, "interruptible": false,
        "mode": "external"
    });
    let event = crate::work::model::complete(
        WorkCall::Detail {
            request_id: detail_id,
            kind: WorkKind::Subagent,
            id: "epoch-1".into(),
        },
        &json!({"sessionId": "s", "found": true, "kind": "subagent", "item": item}),
        None,
        "s",
    )
    .unwrap();
    ui.apply(event, Instant::now());
    let rows = ui.subagent_rows("epoch-1");
    let text = rows
        .iter()
        .map(|row| {
            row.line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("provider-managed"));
    assert!(!text.contains("tokens"));
    assert!(!text.contains("model "));
}

#[test]
fn a_click_selects_the_drawn_row_and_stopping_is_never_a_click() {
    use crate::mouse::{self, Mouse, Target};
    use ratatui::{Terminal, backend::TestBackend};
    let now = Instant::now();
    let mut ui = open_at(now);
    let mut mouse = Mouse::default();
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| {
            mouse::begin();
            ui.render(frame, now);
            mouse.present(mouse::take(), frame.buffer_mut());
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let row = |y: u16| -> String { (0..80).map(|x| buffer[(x, y)].symbol()).collect() };
    let y = (0..24).find(|y| row(*y).contains("cargo test")).unwrap();
    mouse.down(20, y, now);
    let Some(Target::Row { index, .. }) = mouse.up(20, y, now) else {
        panic!("the job row is not clickable");
    };
    assert!(ui.select_row(index));
    assert_eq!(ui.overview_selected().as_ref(), ui.nav_keys().get(index));
    assert!(!ui.select_row(99));
    // No drawn target is the stop key.
    for (n, (x, y)) in (0..24)
        .flat_map(|y| (0..80).map(move |x| (x, y)))
        .enumerate()
    {
        let at = now + std::time::Duration::from_secs(n as u64 + 2);
        mouse.down(x, y, at);
        if let Some(Target::Key(key)) = mouse.up(x, y, at) {
            assert_ne!(key.code, KeyCode::Char('k'));
        }
    }
}

/// Open Work with conversations available, a second subagent and a finished one.
fn open_conversations() -> WorkUi {
    let mut value = snapshot_value();
    value["capabilities"]["conversations"] = json!(true);
    value["revision"] = json!(3);
    let mut second = value["subagents"][0].clone();
    second["id"] = json!("child-2");
    second["runId"] = json!("epoch-2");
    second["label"] = json!("Reviewer");
    value["subagents"].as_array_mut().unwrap().push(second);
    value["others"] = json!([{"id": "done", "label": "Scout", "depth": 1, "running": false}]);
    let mut ui = open();
    refresh(&mut ui, &value);
    ui.top_mut().selected = Some("subagent:epoch-1".into());
    ui
}

fn conversation(ui: &mut WorkUi, method: &str, child: &str, mut params: serde_json::Value) -> bool {
    params["sessionId"] = json!("s");
    params["childId"] = json!(child);
    let event = crate::work::model::notification(method, &params, "s").expect("conversation");
    ui.apply(event, Instant::now())
}

fn screen(ui: &mut WorkUi, width: u16, height: u16) -> String {
    use ratatui::{Terminal, backend::TestBackend};
    crate::theme::with_test_palette("tide", || {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| ui.render(frame, Instant::now()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    })
}

fn assistant(seq: u64, reasoning: &str, text: &str) -> serde_json::Value {
    json!({"type": "assistant/message", "seq": seq, "data": {"message": {"content": [
        {"type": "reasoning", "text": reasoning}, {"type": "text", "text": text}]}}})
}

fn opened() -> serde_json::Value {
    json!({"running": true, "truncated": false, "inherited": false, "events": [
        {"type": "user/message", "seq": 0, "data": {"content": [{"type": "text", "text": "Find the callers."}]}},
        {"type": "turn/start", "seq": 1, "data": {}},
        assistant(2, "Look in the middleware first.", "Checking it."),
        {"type": "tool/call", "seq": 3, "data": {"callId": "c", "name": "read", "arguments": "{\"path\":\"src/auth.rs\"}"}},
        {"type": "tool/result", "seq": 4, "data": {"message": {"toolCallId": "c", "content": "fn refresh()"}}},
    ], "unfinished": {"reasoning": "The second caller ", "text": ""}})
}

#[test]
fn a_subagent_opens_its_conversation_with_reasoning_and_tools() {
    let mut ui = open_conversations();
    ui.key(key(KeyCode::Enter), Instant::now());
    assert_eq!(
        ui.take_calls(),
        [WorkCall::Conversation {
            child_id: "child".into(),
            active: true
        }]
    );
    assert!(screen(&mut ui, 100, 30).contains("Reading the conversation…"));
    assert!(conversation(
        &mut ui,
        "work/conversation",
        "child",
        opened()
    ));
    let text = screen(&mut ui, 100, 30);
    for shown in [
        "Subagent 1 of 3 · Architect",
        "● running",
        "Find the callers.",
        "Look in the middleware first.",
        "Checking it.",
        "src/auth.rs",
        "The second caller",
        "k interrupt",
        "esc back",
    ] {
        assert!(text.contains(shown), "{shown:?} missing from\n{text}");
    }
    // Esc only goes back.
    assert!(matches!(
        ui.key(key(KeyCode::Esc), Instant::now()),
        Action::Stay
    ));
    assert_eq!(ui.top().stage, Stage::Overview);
    assert_eq!(
        ui.take_calls(),
        [WorkCall::Conversation {
            child_id: "child".into(),
            active: false
        }]
    );
}

#[test]
fn a_committed_step_replaces_its_stream_without_repeating_it() {
    let mut ui = open_conversations();
    ui.key(key(KeyCode::Enter), Instant::now());
    conversation(&mut ui, "work/conversation", "child", opened());
    for (kind, text) in [("reasoning", "skips the check."), ("text", "Found two.")] {
        conversation(
            &mut ui,
            "work/conversation-stream",
            "child",
            json!({"kind": kind, "text": text}),
        );
    }
    let text = screen(&mut ui, 100, 30);
    assert!(
        text.contains("The second caller skips the check."),
        "{text}"
    );
    let done = assistant(5, "The second caller skips the check.", "Found two.");
    conversation(
        &mut ui,
        "work/conversation-event",
        "child",
        json!({"event": done}),
    );
    let text = screen(&mut ui, 100, 30);
    assert_eq!(text.matches("skips the check.").count(), 1, "{text}");
    assert_eq!(text.matches("Found two.").count(), 1, "{text}");
    conversation(
        &mut ui,
        "work/conversation-event",
        "child",
        json!({"event": {"type": "turn/end", "seq": 6, "data": {"reason": {"kind": "aborted", "reason": {"kind": "user"}}}}}),
    );
    let text = screen(&mut ui, 100, 30);
    assert!(
        text.contains("Interrupted.") && text.contains("○ idle"),
        "{text}"
    );
}

#[test]
fn reading_back_holds_the_page_while_the_subagent_goes_on() {
    let mut ui = open_conversations();
    ui.key(key(KeyCode::Enter), Instant::now());
    let events: Vec<_> = (0..40)
        .map(|n| assistant(n, "", &format!("reply {n}")))
        .collect();
    conversation(
        &mut ui,
        "work/conversation",
        "child",
        json!({"running": true, "events": events}),
    );
    assert!(screen(&mut ui, 80, 14).contains("reply 39"));
    ui.key(key(KeyCode::PageUp), Instant::now());
    let before = screen(&mut ui, 80, 14);
    assert!(
        !before.contains("reply 39") && before.contains("end latest"),
        "{before}"
    );
    conversation(
        &mut ui,
        "work/conversation-event",
        "child",
        json!({"event": assistant(40, "", "reply 40")}),
    );
    assert_eq!(screen(&mut ui, 80, 14), before);
    ui.key(key(KeyCode::End), Instant::now());
    assert!(screen(&mut ui, 80, 14).contains("reply 40"));
}

#[test]
fn next_and_previous_switch_conversations_and_ignore_the_one_left() {
    let mut ui = open_conversations();
    ui.key(key(KeyCode::Enter), Instant::now());
    ui.take_calls();
    ui.key(key(KeyCode::Char('n')), Instant::now());
    assert_eq!(
        ui.take_calls(),
        [WorkCall::Conversation {
            child_id: "child-2".into(),
            active: true
        }]
    );
    // A frame of the subagent left behind, already on its way.
    assert!(!conversation(
        &mut ui,
        "work/conversation",
        "child",
        opened()
    ));
    ui.key(key(KeyCode::Char('n')), Instant::now());
    conversation(
        &mut ui,
        "work/conversation",
        "done",
        json!({"running": false, "inherited": true, "truncated": true,
               "events": [assistant(9, "Old thought.", "Old reply.")]}),
    );
    let text = screen(&mut ui, 100, 30);
    for shown in [
        "Subagent 3 of 3 · Scout",
        "finished",
        "Old thought.",
        "copy of its parent",
        "Earlier messages",
    ] {
        assert!(text.contains(shown), "{shown:?} missing from\n{text}");
    }
    assert!(!text.contains("k interrupt"), "{text}");
    ui.key(key(KeyCode::Char('n')), Instant::now());
    assert_eq!(ui.conversation_target().unwrap().child_id, "child");
    ui.key(key(KeyCode::Char('p')), Instant::now());
    assert_eq!(ui.conversation_target().unwrap().child_id, "done");
}

#[test]
fn thinking_folds_and_details_open_over_the_conversation() {
    let mut ui = open_conversations();
    ui.key(key(KeyCode::Enter), Instant::now());
    conversation(
        &mut ui,
        "work/conversation",
        "child",
        json!({"running": true,
        "events": [assistant(0, "First line.\n\nSecond line.", "Reply.")]}),
    );
    assert!(screen(&mut ui, 100, 20).contains("Second line."));
    ui.key(key(KeyCode::Char('t')), Instant::now());
    let text = screen(&mut ui, 100, 20);
    assert!(
        text.contains("First line.") && !text.contains("Second line."),
        "{text}"
    );
    ui.take_calls();
    ui.key(key(KeyCode::Char('i')), Instant::now());
    assert_eq!(ui.top().stage, Stage::Subagent("epoch-1".into()));
    assert!(matches!(
        &ui.take_calls()[..],
        [WorkCall::Detail { id, .. }] if id == "epoch-1"
    ));
    // The conversation is still followed underneath.
    ui.key(key(KeyCode::Esc), Instant::now());
    assert!(ui.take_calls().is_empty());
    assert!(screen(&mut ui, 100, 20).contains("First line."));
}

#[test]
fn k_in_a_conversation_interrupts_only_the_subagent_shown() {
    let mut ui = open_conversations();
    ui.key(key(KeyCode::Enter), Instant::now());
    ui.key(key(KeyCode::Char('n')), Instant::now());
    let Action::Call(WorkCall::Interrupt { run_id, .. }) =
        ui.key(key(KeyCode::Char('k')), Instant::now())
    else {
        panic!("the subagent shown can be interrupted");
    };
    assert_eq!(run_id, "epoch-2");
    let mut finished = open_conversations();
    finished.top_mut().selected = Some("other-subagent:done".into());
    finished.key(key(KeyCode::Enter), Instant::now());
    assert!(matches!(
        finished.key(key(KeyCode::Char('k')), Instant::now()),
        Action::Stay
    ));
}

#[test]
fn a_conversation_that_cannot_open_says_why_and_a_lost_bridge_keeps_what_is_shown() {
    let mut ui = open_conversations();
    ui.key(key(KeyCode::Enter), Instant::now());
    let call = ui.take_calls().remove(0);
    let event = crate::work::model::complete(
        call,
        &json!(null),
        Some("that subagent does not belong to this session"),
        "s",
    )
    .unwrap();
    assert!(ui.apply(event, Instant::now()));
    assert!(screen(&mut ui, 100, 20).contains("does not belong to this session"));

    let mut ui = open_conversations();
    ui.key(key(KeyCode::Enter), Instant::now());
    conversation(&mut ui, "work/conversation", "child", opened());
    ui.take_calls();
    ui.disconnect();
    let text = screen(&mut ui, 100, 30);
    assert!(
        text.contains("Checking it.") && text.contains("paused"),
        "{text}"
    );
    for code in ['k', 'n', 'i'] {
        ui.key(key(KeyCode::Char(code)), Instant::now());
    }
    assert!(ui.take_calls().is_empty());
}

#[test]
fn conversation_text_cannot_control_the_terminal() {
    let mut ui = open_conversations();
    ui.key(key(KeyCode::Enter), Instant::now());
    conversation(
        &mut ui,
        "work/conversation",
        "child",
        json!({"running": true,
        "events": [assistant(0, "think\u{1b}[31m", "reply\u{1b}]0;title\u{7}"),
            {"type": "tool/call", "seq": 1, "data": {"callId": "c", "name": "ba\u{1b}sh", "arguments": "{}"}},
            {"type": "tool/result", "seq": 2, "data": {"message": {"toolCallId": "c", "content": "out\u{9b}2J"}}}],
        "unfinished": {"reasoning": "live\u{1b}c", "text": ""}}),
    );
    let text = screen(&mut ui, 100, 30);
    assert!(
        !text.chars().any(|c| c != '\n' && c.is_control()),
        "{text:?}"
    );
}

#[test]
fn finished_subagents_are_listed_without_active_work() {
    let value = json!({"sessionId": "s", "revision": 4, "now": 1, "available": true,
        "capabilities": {"jobs": true, "subagents": true, "workflows": true, "conversations": true},
        "counts": {"workflows": 0, "subagents": 0, "jobs": 0},
        "workflows": [], "subagents": [], "jobs": [],
        "others": [{"id": "done", "label": "Scout", "depth": 2, "running": false}]});
    let mut ui = open();
    refresh(&mut ui, &value);
    let text = screen(&mut ui, 100, 20);
    assert!(text.contains("OTHER SUBAGENTS"), "{text}");
    assert!(
        text.contains("Scout · finished · started by a subagent"),
        "{text}"
    );
    ui.key(key(KeyCode::Enter), Instant::now());
    assert_eq!(ui.conversation_target().unwrap().child_id, "done");
}

#[test]
fn a_workflow_member_opens_beside_the_other_members() {
    let mut ui = open_conversations();
    ui.push(Stage::Workflow("w1".into()), Instant::now());
    let call = ui.take_calls().pop().unwrap();
    let event = crate::work::model::complete(
        call,
        &json!({"sessionId": "s", "found": true, "item": {"id": "w1", "label": "W", "state": "running",
            "members": [{"seq": 1, "label": "one", "childId": "m1", "outcome": "completed"},
                        {"seq": 2, "label": "two", "childId": "m2"}]}}),
        None,
        "s",
    )
    .unwrap();
    ui.apply(event, Instant::now());
    ui.key(key(KeyCode::Enter), Instant::now());
    assert_eq!(ui.conversation_target().unwrap().child_id, "m1");
    ui.key(key(KeyCode::Char('n')), Instant::now());
    assert_eq!(ui.conversation_target().unwrap().child_id, "m2");
    ui.key(key(KeyCode::Esc), Instant::now());
    assert_eq!(ui.top().stage, Stage::Workflow("w1".into()));
}

#[test]
fn a_new_attempt_of_the_same_length_replaces_the_one_drawn() {
    let stream = |ui: &mut WorkUi, params| {
        conversation(ui, "work/conversation-stream", "child", params);
    };
    let clear = json!({"kind": "end", "outcome": {"kind": "abandoned"}});
    for kind in ["reasoning", "text"] {
        // A retry is announced by Start, with or without the Clear before it.
        for ends in [vec![clear.clone()], vec![]] {
            let mut ui = open_conversations();
            ui.key(key(KeyCode::Enter), Instant::now());
            conversation(
                &mut ui,
                "work/conversation",
                "child",
                json!({"running": true, "events": []}),
            );
            stream(&mut ui, json!({"kind": "start"}));
            stream(&mut ui, json!({"kind": kind, "text": "old"}));
            assert!(screen(&mut ui, 100, 20).contains(" old "));
            for end in ends {
                stream(&mut ui, end);
            }
            stream(&mut ui, json!({"kind": "start"}));
            stream(&mut ui, json!({"kind": kind, "text": "new"}));
            let text = screen(&mut ui, 100, 20);
            assert!(
                text.contains(" new ") && !text.contains(" old "),
                "{kind}\n{text}"
            );
        }
    }
    // Opening again replaces the unfinished step the same way.
    let mut ui = open_conversations();
    ui.key(key(KeyCode::Enter), Instant::now());
    for part in ["old", "new"] {
        conversation(
            &mut ui,
            "work/conversation",
            "child",
            json!({"running": true, "events": [], "unfinished": {"reasoning": part, "text": ""}}),
        );
        let text = screen(&mut ui, 100, 20);
        assert!(text.contains(&format!(" {part} ")), "{text}");
    }
}

/// Opens a conversation of `replies` short replies and scrolls to its top.
fn top_of_long_conversation(
    replies: u64,
    truncated: bool,
    inherited: bool,
    height: u16,
) -> (WorkUi, String) {
    let mut ui = open_conversations();
    ui.key(key(KeyCode::Enter), Instant::now());
    let events: Vec<_> = (0..replies)
        .map(|n| assistant(n, "", &format!("reply {n}.")))
        .collect();
    conversation(
        &mut ui,
        "work/conversation",
        "child",
        json!({"running": true, "truncated": truncated, "inherited": inherited, "events": events}),
    );
    assert!(screen(&mut ui, 100, height).contains(&format!("reply {}.", replies - 1)));
    ui.key(key(KeyCode::Home), Instant::now());
    let top = screen(&mut ui, 100, height);
    (ui, top)
}

#[test]
fn a_long_conversation_says_at_its_top_what_is_missing() {
    for replies in [511, 512, 600] {
        let (_, top) = top_of_long_conversation(replies, true, true, 14);
        assert!(top.contains("copy of its parent"), "{replies}\n{top}");
        assert_eq!(
            top.matches("Earlier messages").count(),
            1,
            "{replies}\n{top}"
        );
        let first = format!("reply {}.", replies.saturating_sub(512));
        assert!(top.contains(&first), "{first} missing from\n{top}");
    }
    // Nothing is missing until the view itself drops its oldest messages.
    let (_, top) = top_of_long_conversation(512, false, false, 14);
    assert!(
        top.contains("reply 0.") && !top.contains("Earlier messages"),
        "{top}"
    );
    let (_, top) = top_of_long_conversation(513, false, false, 14);
    assert!(
        top.contains("reply 1.") && top.contains("Earlier messages"),
        "{top}"
    );
}

#[test]
fn dropping_old_messages_live_adds_the_notice_and_holds_the_page() {
    let (mut ui, _) = top_of_long_conversation(512, false, false, 14);
    ui.key(key(KeyCode::PageDown), Instant::now());
    let before = screen(&mut ui, 100, 14);
    for n in 512..515 {
        conversation(
            &mut ui,
            "work/conversation-event",
            "child",
            json!({"event": assistant(n, "", &format!("reply {n}."))}),
        );
        assert_eq!(screen(&mut ui, 100, 14), before);
    }
    ui.key(key(KeyCode::Home), Instant::now());
    let top = screen(&mut ui, 100, 14);
    assert!(
        top.contains("Earlier messages") && top.contains("reply 3."),
        "{top}"
    );
}

fn schedules_snapshot() -> serde_json::Value {
    let mut value = snapshot_value();
    value["capabilities"]["schedules"] = json!(true);
    value["counts"]["schedules"] = json!(1);
    value["schedules"] = json!([
        {"id": "mine", "title": "Watch PRs", "prompt": "Look at #293 and #294.",
         "state": "waiting", "repeat": "every 5 minutes, 24 times", "next": 246_000,
         "nextText": "Wed 23 Dec, 13:38", "target": "this-session", "here": true,
         "updatedAt": "2026-12-23T12:33:00.024Z"},
        {"id": "theirs", "title": "Nightly report", "prompt": "Report.",
         "state": "paused", "next": 90_000, "target": "other-session", "here": false}
    ]);
    value
}

fn with_schedules() -> WorkUi {
    let value = schedules_snapshot();
    let now = Instant::now();
    let mut ui = WorkUi::new("s".into(), summary(), now);
    ui.open_calls(now);
    let call = ui.take_calls().pop().unwrap();
    ui.apply(
        crate::work::model::complete(call, &value, None, "s").unwrap(),
        now,
    );
    ui.view_width = 90;
    ui.view_height = 20;
    ui
}

fn text_of(rows: &[Row]) -> String {
    rows.iter()
        .map(|row| row.line.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn schedules_are_listed_and_open_to_their_facts() {
    crate::theme::with_test_palette("tide", || {
        let mut ui = with_schedules();
        let now = Instant::now();
        let text = text_of(&ui.overview_rows(now));
        assert!(text.contains("1 job · 1 schedule"), "{text}");
        assert!(
            text.contains("Watch PRs · in 4m") && text.contains("every 5 minutes, 24 times"),
            "{text}"
        );
        assert!(
            text.contains("Nightly report · paused · another session"),
            "{text}"
        );
        ui.top_mut().selected = Some("schedule:mine".into());
        ui.inspect(now);
        assert_eq!(ui.top().stage, Stage::Schedule("mine".into()));
        assert!(ui.take_calls().is_empty(), "the row has every fact");
        let text = text_of(&ui.schedule_rows("mine"));
        assert!(text.contains("Wed 23 Dec, 13:38 (in 4m"), "{text}");
        assert!(
            text.contains("not yet") && text.contains("Look at #293"),
            "{text}"
        );
    });
}

#[test]
fn a_schedule_pauses_at_once_and_is_deleted_by_a_second_k() {
    let mut ui = with_schedules();
    let now = Instant::now();
    ui.top_mut().selected = Some("schedule:mine".into());
    ui.inspect(now);
    let Action::Call(call) = ui.key(key(KeyCode::Char('p')), now) else {
        panic!("p did not pause")
    };
    let (method, params) = crate::work::model::call_request(&call, "s");
    assert_eq!(method, "work/schedule");
    assert_eq!(
        params,
        json!({"sessionId": "s", "id": "mine", "action": "pause",
            "expectedUpdatedAt": "2026-12-23T12:33:00.024Z"})
    );
    ui.apply(
        crate::work::model::complete(
            call,
            &json!({"sessionId": "s", "status": "requested", "message": "Schedule paused."}),
            None,
            "s",
        )
        .unwrap(),
        now,
    );
    assert!(matches!(ui.key(key(KeyCode::Char('k')), now), Action::Stay));
    assert!(ui.schedule_hint().contains("k confirm delete"));
    let held = now + Duration::from_millis(500);
    assert!(matches!(
        ui.key(key(KeyCode::Char('k')), held),
        Action::Stay
    ));
    let Action::Call(WorkCall::Schedule {
        action, updated_at, ..
    }) = ui.key(key(KeyCode::Char('k')), held + K_TAP_GAP)
    else {
        panic!("a second k did not delete")
    };
    assert_eq!(action, crate::work::model::ScheduleAction::Delete);
    assert_eq!(updated_at.as_deref(), Some("2026-12-23T12:33:00.024Z"));
}

#[test]
fn another_sessions_schedule_is_read_only() {
    let mut ui = with_schedules();
    let now = Instant::now();
    ui.top_mut().selected = Some("schedule:theirs".into());
    ui.inspect(now);
    assert_eq!(ui.schedule_hint(), "↑↓ scroll · esc back");
    for code in ['p', 'k'] {
        assert!(matches!(
            ui.key(key(KeyCode::Char(code)), now),
            Action::Stay
        ));
        assert!(ui.notice.take().unwrap().text.contains("Open the session"));
    }
    assert!(ui.armed_stop.is_none() && ui.pending_action.is_none());
}

/// Delivers a later roster whose schedule `mine` has the given revision.
fn schedule_changes(ui: &mut WorkUi, updated_at: &str, now: Instant) {
    let mut value = schedules_snapshot();
    let revision = ui.snapshot.as_ref().unwrap().revision + 1;
    value["revision"] = json!(revision);
    value["schedules"][0]["prompt"] = json!("Merge #294.");
    value["schedules"][0]["updatedAt"] = json!(updated_at);
    ui.dirty_at = Some(now);
    let call = ui.request_snapshot(now, None).unwrap();
    assert!(ui.apply(
        crate::work::model::complete(call, &value, None, "s").unwrap(),
        now,
    ));
}

#[test]
fn a_schedule_that_changes_between_presses_must_be_confirmed_again() {
    let mut ui = with_schedules();
    let start = Instant::now();
    ui.top_mut().selected = Some("schedule:mine".into());
    ui.inspect(start);
    let k = key(KeyCode::Char('k'));
    assert!(matches!(ui.key(k, start), Action::Stay));
    schedule_changes(&mut ui, "2026-12-23T12:38:00.000Z", start);
    assert_eq!(ui.top().stage, Stage::Schedule("mine".into()));
    assert!(
        ui.schedule_hint().contains("k delete"),
        "the hint still offered to confirm"
    );
    let second = start + K_TAP_GAP;
    assert!(matches!(ui.key(k, second), Action::Stay));
    assert!(ui.pending_action.is_none(), "the changed one was deleted");
    let notice = &ui.notice.as_ref().unwrap().text;
    assert!(notice.contains("It changed meanwhile"), "{notice}");
    let Action::Call(WorkCall::Schedule { updated_at, .. }) = ui.key(k, second + K_TAP_GAP) else {
        panic!("the reviewed revision could not be deleted")
    };
    assert_eq!(updated_at.as_deref(), Some("2026-12-23T12:38:00.000Z"));
}

#[test]
fn a_refused_stale_change_is_said_and_read_again() {
    let mut ui = with_schedules();
    let now = Instant::now();
    ui.top_mut().selected = Some("schedule:mine".into());
    ui.inspect(now);
    ui.dirty_at = None;
    let Action::Call(call) = ui.key(key(KeyCode::Char('p')), now) else {
        panic!("p did not pause")
    };
    let reply = json!({"sessionId": "s", "status": "failed",
        "message": "The schedule changed meanwhile. Review it, then try again."});
    ui.apply(
        crate::work::model::complete(call, &reply, None, "s").unwrap(),
        now,
    );
    assert!(ui.notice.as_ref().unwrap().text.contains("Review it"));
    assert_eq!(ui.dirty_at, Some(now), "the roster was not read again");
    assert!(ui.pending_action.is_none());
}
