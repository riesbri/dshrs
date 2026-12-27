use super::*;
use crate::work::model::{OutputChannel, complete, notification};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};

/// A dashboard over its own store, as `App` drives them.
struct Desk {
    ui: WorkUi,
    work: WorkStore,
    now: Instant,
    revision: u64,
}

fn capabilities() -> Value {
    json!({"jobs": true, "subagents": true, "workflows": true, "schedules": true,
        "interrupt": true, "jobStop": true, "conversations": true, "message": true})
}

/// Two subagents, one of which started another; a workflow; a job; finished
/// work of each kind; and a schedule.
fn full() -> Value {
    json!({
        "subagents": [
            {"id": "c1", "runId": "r1", "backend": "spawn", "label": "Architect", "local": true,
             "startedAt": 0, "busy": true, "interruptible": true, "tokens": 41_000,
             "activity": {"word": "reading", "title": "src/app.rs"}},
            {"id": "c2", "runId": "r2", "backend": "codex", "label": "Outside", "local": false,
             "startedAt": 0, "busy": false, "interruptible": true}],
        "workflows": [{"id": "w1", "label": "Audit", "startedAt": 0, "state": "running",
            "phase": "Scan", "membersStarted": 2, "membersActive": 1, "membersExecuting": 1,
            "stoppable": true,
            "members": [
                {"seq": 1, "label": "reader", "childId": "m1", "phase": "Scan",
                 "outcome": "completed"},
                {"seq": 2, "label": "checker", "childId": "m2", "phase": "Scan"}]}],
        "jobs": [{"id": "j1", "kind": "bash", "label": "cargo test", "state": "running",
            "startedAt": 0, "ownership": "this-session"}],
        "others": [
            {"id": "n1", "label": "Nested", "depth": 2, "running": true, "parentId": "c1",
             "busy": true, "startedAt": 12_000, "activity": {"word": "responding"}},
            {"id": "f1", "label": "Reviewer", "depth": 1, "running": false, "parentId": "s1",
             "runId": "rf", "outcome": "failed", "startedAt": 0, "endedAt": 50_000,
             "task": "Review the parser", "result": "No route to the model"},
            {"id": "m1", "label": "reader", "depth": 1, "running": false, "workflowId": "w1"}],
        "finishedJobs": [{"id": "j0", "kind": "bash", "label": "make", "state": "completed",
            "startedAt": 0, "endedAt": 60_000, "exitCode": 0, "ownership": "this-session"}],
        "schedules": [{"id": "d1", "title": "Nightly", "state": "waiting", "next": 100_000,
            "target": "this-session", "here": true, "updatedAt": "1", "prompt": "Run the tests"}],
        "slots": {"running": 3, "limit": 8},
    })
}

impl Desk {
    fn new(value: Value) -> Self {
        let now = Instant::now();
        let mut desk = Self {
            ui: WorkUi::new(true, now),
            work: WorkStore::default(),
            now,
            revision: 0,
        };
        desk.read(value);
        desk.screen(140, 40);
        desk
    }

    /// Harness answers a read with `value`.
    fn read(&mut self, mut value: Value) {
        self.revision += 1;
        value["sessionId"] = json!("s1");
        value["revision"] = json!(self.revision);
        value["now"] = json!(72_000);
        value["available"] = json!(true);
        value["capabilities"] = capabilities();
        self.work.refresh(self.now);
        let call = self.work.tick(self.now).expect("a read");
        let event = complete(call, &value, None, "s1").unwrap();
        self.apply(event);
    }

    fn apply(&mut self, event: WorkEvent) {
        self.work.apply(&event, self.now);
        self.ui.apply(event, &self.work, self.now);
    }

    fn press(&mut self, code: KeyCode) -> Action {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        self.ui.key(key, &self.work, self.now)
    }

    /// `x`, let go, and `x` again.
    fn stop(&mut self) -> Action {
        assert!(matches!(self.press(KeyCode::Char('x')), Action::Stay));
        self.ui.key_released();
        self.press(KeyCode::Char('x'))
    }

    fn select(&mut self, key: &str) {
        let index = self.ui.order.iter().position(|known| known == key);
        let index = index.unwrap_or_else(|| panic!("{key} not in {:?}", self.ui.order));
        self.ui.select_row(index, &self.work, self.now);
    }

    fn screen(&mut self, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| self.ui.render(frame, &self.work, self.now))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    + "\n"
            })
            .collect()
    }

    fn notice(&self) -> &str {
        self.ui.notice.as_ref().map_or("", |notice| &notice.text)
    }
}

#[test]
fn everything_is_listed_by_state_with_nested_agents_under_their_parent() {
    let desk = &mut Desk::new(full());
    assert_eq!(
        desk.ui.order,
        [
            "subagent:r1",
            "other-subagent:n1",
            "subagent:r2",
            "workflow:w1",
            &desk.work.snapshot().unwrap().workflows[0].members[1].key("w1"),
            "job:j1",
            "job:j0",
            "other-subagent:f1",
            "schedule:d1",
        ]
    );
    let shown = desk.screen(140, 40);
    for text in [
        "Running",
        "Finished",
        "Scheduled",
        "6 running",
        "1 failed",
        "3 of 8 slots",
        "41.0k tokens",
        "Reading src/app.rs",
        "1m 12s",
        "in 28s",
    ] {
        assert!(shown.contains(text), "{text:?} in\n{shown}");
    }
    // Finished agents of a workflow show once asked for.
    assert!(!shown.contains("reader"), "{shown}");
    desk.select("workflow:w1");
    desk.press(KeyCode::Enter);
    let shown = desk.screen(140, 40);
    assert!(shown.contains("✓ reader"), "{shown}");
    // It is listed with its workflow, but it does not run.
    assert!(
        shown.contains("Running 6") && shown.contains("6 running"),
        "{shown}"
    );
}

#[test]
fn the_panel_shows_what_the_selection_is_about() {
    let desk = &mut Desk::new(full());
    let calls = desk.ui.take_calls();
    let [WorkCall::Detail { request_id, run_id }] = &calls[..] else {
        panic!("{calls:?}")
    };
    assert_eq!(run_id, "r1");
    let mut item = full()["subagents"][0].clone();
    item["task"] = json!("Plan the split\nof the module");
    item["outputTail"] = json!("Two seams found");
    item["route"] = json!({"provider": "deepseek", "model": "v4"});
    let call = WorkCall::Detail {
        request_id: *request_id,
        run_id: run_id.clone(),
    };
    let reply = json!({"sessionId": "s1", "found": true, "item": item});
    desk.apply(complete(call, &reply, None, "s1").unwrap());
    let shown = desk.screen(140, 40);
    for text in [
        "Plan the split",
        "of the module",
        "Two seams found",
        "deepseek/v4",
    ] {
        assert!(shown.contains(text), "{text:?} in\n{shown}");
    }
    desk.select("other-subagent:f1");
    let shown = desk.screen(140, 40);
    assert!(shown.contains("Review the parser") && shown.contains("No route to the model"));
    assert!(!shown.contains("Two seams found"));
    desk.select("schedule:d1");
    assert!(desk.screen(140, 40).contains("Run the tests"));
}

#[test]
fn a_narrow_terminal_shows_one_pane_at_a_time() {
    let desk = &mut Desk::new(full());
    desk.select("other-subagent:f1");
    let shown = desk.screen(80, 30);
    assert!(
        shown.contains("Running") && !shown.contains("Review the parser"),
        "{shown}"
    );
    desk.press(KeyCode::Char('i'));
    let shown = desk.screen(80, 30);
    assert!(
        !shown.contains("Running") && shown.contains("Review the parser"),
        "{shown}"
    );
    assert!(matches!(desk.press(KeyCode::Esc), Action::Stay));
    assert!(desk.screen(80, 30).contains("Running"));
    assert!(matches!(desk.press(KeyCode::Esc), Action::Close));
}

#[test]
fn enter_and_m_open_the_conversation_of_a_subagent() {
    let desk = &mut Desk::new(full());
    for (key, child) in [("subagent:r1", "c1"), ("other-subagent:f1", "f1")] {
        desk.select(key);
        for code in [KeyCode::Enter, KeyCode::Char('m')] {
            match desk.press(code) {
                Action::Open(target) => assert_eq!(target.child_id, child),
                other => panic!("{other:?}"),
            }
        }
    }
    desk.select("subagent:r2");
    assert!(matches!(desk.press(KeyCode::Enter), Action::Stay));
    assert!(desk.notice().contains("outside Harness"));
}

#[test]
fn a_second_x_stops_exactly_the_selected_item() {
    let desk = &mut Desk::new(full());
    match desk.stop() {
        Action::Call(WorkCall::Interrupt { run_id, .. }) => assert_eq!(run_id, "r1"),
        other => panic!("{other:?}"),
    }
    // Until Harness answers, no other control goes out.
    desk.select("workflow:w1");
    assert!(matches!(desk.press(KeyCode::Char('x')), Action::Stay));
    assert!(desk.notice().contains("Waiting for Harness"));
    for (key, wanted) in [("workflow:w1", "w1"), ("job:j1", "j1")] {
        let desk = &mut Desk::new(full());
        desk.select(key);
        match desk.stop() {
            Action::Call(WorkCall::StopWorkflow { run_id: id, .. })
            | Action::Call(WorkCall::StopJob { job_id: id, .. }) => assert_eq!(id, wanted),
            other => panic!("{other:?}"),
        }
    }
    let desk = &mut Desk::new(full());
    for (key, said) in [
        ("job:j0", "already ended"),
        ("other-subagent:f1", "already ended"),
        ("other-subagent:n1", "Another subagent started"),
    ] {
        desk.select(key);
        assert!(matches!(desk.press(KeyCode::Char('x')), Action::Stay));
        assert!(desk.notice().contains(said), "{key}: {}", desk.notice());
        desk.ui.key_released();
    }
}

#[test]
fn a_held_x_or_one_aimed_at_another_row_stops_nothing() {
    let desk = &mut Desk::new(full());
    for _ in 0..5 {
        assert!(matches!(desk.press(KeyCode::Char('x')), Action::Stay));
        desk.now += Duration::from_millis(400);
    }
    let desk = &mut Desk::new(full());
    desk.select("job:j1");
    desk.press(KeyCode::Char('x'));
    desk.ui.key_released();
    // The job is gone and another takes its row.
    let mut value = full();
    value["jobs"][0]["id"] = json!("j2");
    desk.read(value);
    assert!(matches!(desk.press(KeyCode::Char('x')), Action::Stay));
    assert!(
        desk.notice().contains("selection changed"),
        "{}",
        desk.notice()
    );
}

#[test]
fn the_selection_follows_a_subagent_that_finishes() {
    let desk = &mut Desk::new(full());
    let mut value = full();
    let gone = value["subagents"].as_array_mut().unwrap().remove(0);
    let others = value["others"].as_array_mut().unwrap();
    others.push(
        json!({"id": gone["id"], "label": "Architect", "depth": 1, "running": false,
        "parentId": "s1", "runId": "r1", "outcome": "completed", "startedAt": 0,
        "endedAt": 71_000, "result": "Split it in two"}),
    );
    desk.read(value);
    assert_eq!(desk.ui.selected.as_deref(), Some("other-subagent:c1"));
    assert!(desk.screen(140, 40).contains("Split it in two"));
}

#[test]
fn a_jobs_output_is_followed_only_while_it_is_selected() {
    let desk = &mut Desk::new(full());
    desk.ui.take_calls();
    desk.select("job:j1");
    let calls = desk.ui.take_calls();
    assert!(
        matches!(&calls[..], [WorkCall::JobOutput { job_id, active: true }] if job_id == "j1"),
        "{calls:?}"
    );
    let chunk: String = (0..400).map(|n| format!("line {n}\n")).collect();
    let params = json!({"sessionId": "s1", "jobId": "j1", "from": 0, "next": 9, "total": 9,
        "chunks": [{"at": 0, "text": chunk, "channel": "stdout"}]});
    desk.apply(notification("work/job-output", &params, "s1").unwrap());
    assert!(desk.screen(140, 40).contains("line 399"));
    desk.press(KeyCode::PageUp);
    let shown = desk.screen(140, 40);
    assert!(
        !shown.contains("line 399") && shown.contains("line 38"),
        "{shown}"
    );
    desk.select("subagent:r1");
    let calls = desk.ui.take_calls();
    assert!(
        calls.iter().any(|call| matches!(call,
            WorkCall::JobOutput { job_id, active: false } if job_id == "j1")),
        "{calls:?}"
    );
    desk.select("job:j1");
    desk.ui.take_calls();
    desk.ui.close();
    assert!(matches!(
        desk.ui.take_calls()[..],
        [WorkCall::JobOutput { active: false, .. }]
    ));
}

#[test]
fn schedules_pause_at_once_and_a_changed_one_is_confirmed_again() {
    let desk = &mut Desk::new(full());
    desk.select("schedule:d1");
    assert!(matches!(
        desk.press(KeyCode::Char('p')),
        Action::Call(WorkCall::Schedule {
            action: ScheduleAction::Pause,
            ..
        })
    ));
    let desk = &mut Desk::new(full());
    desk.select("schedule:d1");
    desk.press(KeyCode::Char('x'));
    desk.ui.key_released();
    let mut value = full();
    value["schedules"][0]["updatedAt"] = json!("2");
    desk.read(value.clone());
    assert!(matches!(desk.press(KeyCode::Char('x')), Action::Stay));
    assert!(desk.notice().contains("It changed meanwhile"));
    desk.ui.key_released();
    assert!(matches!(
        desk.press(KeyCode::Char('x')),
        Action::Call(WorkCall::Schedule { action: ScheduleAction::Delete, updated_at, .. })
            if updated_at.as_deref() == Some("2")
    ));
    value["schedules"][0]["here"] = json!(false);
    let desk = &mut Desk::new(value);
    desk.select("schedule:d1");
    assert!(matches!(desk.press(KeyCode::Char('x')), Action::Stay));
    assert!(desk.notice().contains("Open the session"));
}

#[test]
fn the_first_click_selects_and_the_second_reports_an_open() {
    let desk = &mut Desk::new(full());
    assert!(!desk.ui.select_row(2, &desk.work, desk.now));
    assert!(desk.ui.select_row(2, &desk.work, desk.now));
    assert!(!desk.ui.select_row(99, &desk.work, desk.now));
}

#[test]
fn nothing_to_list_says_why() {
    let now = Instant::now();
    let mut desk = Desk::new(json!({}));
    assert!(
        desk.screen(100, 30)
            .contains("No subagents, workflows, jobs or schedules yet")
    );
    desk.ui.disconnect();
    assert!(desk.screen(100, 30).contains("disconnected"));
    assert!(matches!(desk.press(KeyCode::Esc), Action::Close));
    desk.ui = WorkUi::new(false, now);
    assert!(desk.screen(100, 30).contains("--no-bridge"));
    desk.ui = WorkUi::new(true, now);
    desk.work = WorkStore::default();
    assert!(desk.screen(100, 30).contains("Reading Harness work"));
}

#[test]
fn no_text_of_harness_breaks_the_screen_at_any_size() {
    let mut value = full();
    let hostile = "two\nlines\t\u{1b}[31m\u{202e} 検索 🐳 ".repeat(20);
    value["subagents"][0]["label"] = json!(hostile);
    value["others"][1]["result"] = json!(hostile);
    value["jobs"][0]["label"] = json!(hostile);
    let desk = &mut Desk::new(value);
    let params = json!({"sessionId": "s1", "jobId": "j1", "from": 0, "next": 9, "total": 9,
        "chunks": [{"at": 0, "text": hostile, "channel": "stderr"}]});
    for key in desk.ui.order.clone() {
        desk.select(&key);
        desk.apply(notification("work/job-output", &params, "s1").unwrap());
        for width in (1..=170).step_by(7) {
            for height in [1, 2, 5, 9, 12, 24, 50] {
                for open in [false, true] {
                    desk.ui.panel_open = open;
                    let shown = desk.screen(width, height);
                    assert!(!shown.contains('\u{1b}') && !shown.contains('\u{202e}'));
                }
            }
        }
    }
}

#[test]
fn output_is_bounded_and_ignores_a_rewound_cursor() {
    let mut tail = JobTail::of("j");
    let mut push = |from: u64, next: u64, text: &str| {
        let params = json!({"sessionId": "s", "jobId": "j", "from": from, "next": next,
            "total": next, "chunks": [{"at": from, "text": text, "channel": "stderr"}]});
        match notification("work/job-output", &params, "s") {
            Some(WorkEvent::JobOutput { output, .. }) => tail.push(output),
            other => panic!("{other:?}"),
        }
    };
    push(0, 12, "one\n\nthree\n");
    push(0, 4, "again\n");
    let lines: Vec<_> = tail.lines().map(|line| line.text.clone()).collect();
    assert_eq!(lines, ["one", "", "three"]);
    assert_eq!(
        tail.lines().next().unwrap().channel,
        Some(OutputChannel::Stderr)
    );
}

/// Run by hand: `cargo test --release benchmark_fifty -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn benchmark_fifty_subagents() {
    let mut value = full();
    let one = value["subagents"][0].clone();
    value["subagents"] = (0..50)
        .map(|n| {
            let mut item = one.clone();
            item["runId"] = json!(format!("run-{n}"));
            item["id"] = json!(format!("child-{n}"));
            item
        })
        .collect();
    let desk = &mut Desk::new(value);
    let started = Instant::now();
    for _ in 0..1_000 {
        desk.screen(140, 50);
    }
    println!("{:?} per frame", started.elapsed() / 1_000);
}

#[test]
fn times_go_on_while_anything_shown_has_one() {
    let desk = &mut Desk::new(full());
    assert_eq!(desk.ui.frame_cadence(&desk.work), Some(CLOCK_CADENCE));
    // Only finished work: each row says how long ago.
    for kept in ["others", "finishedJobs"] {
        let mut value = json!({});
        value[kept] = match kept {
            "others" => json!([full()["others"][1]]),
            _ => full()[kept].clone(),
        };
        let desk = &mut Desk::new(value);
        assert_eq!(
            desk.ui.frame_cadence(&desk.work),
            Some(CLOCK_CADENCE),
            "{kept}"
        );
        assert!(desk.screen(140, 40).contains(" ago"), "{kept}");
    }
    // It finished in an earlier run: nothing on screen changes.
    let old = json!({"others": [{"id": "o", "label": "Old", "depth": 1, "running": false}]});
    let desk = &mut Desk::new(old);
    assert_eq!(desk.ui.frame_cadence(&desk.work), None);
    desk.screen(30, 5);
    assert_eq!(desk.ui.frame_cadence(&desk.work), None);
    let new = WorkUi::new(true, desk.now);
    assert_eq!(
        new.frame_cadence(&WorkStore::default()),
        Some(SPINNER_CADENCE)
    );
}

#[test]
fn the_wheel_scrolls_what_is_under_the_pointer() {
    let mut value = full();
    let long: Vec<String> = (0..80).map(|n| format!("line {n}")).collect();
    value["others"][1]["result"] = json!(long.join("\n"));
    let desk = &mut Desk::new(value);
    desk.select("other-subagent:f1");
    desk.screen(140, 20);
    let (over_list, over_panel) = ((10, 10), (130, 10));
    desk.ui.wheel(over_panel, true, &desk.work, desk.now);
    assert_eq!(desk.ui.selected.as_deref(), Some("other-subagent:f1"));
    assert_eq!(desk.ui.panel_top, 1);
    desk.ui.wheel(over_list, false, &desk.work, desk.now);
    assert_eq!(desk.ui.selected.as_deref(), Some("job:j0"));
}

#[test]
fn what_a_workflows_agent_started_is_listed_under_it() {
    let mut value = full();
    let nested = json!({"id": "n2", "label": "Digger", "depth": 2, "running": true,
        "parentId": "m2"});
    value["others"].as_array_mut().unwrap().push(nested);
    let desk = &mut Desk::new(value);
    let at = |key: &str| desk.ui.order.iter().position(|known| known == key);
    let member = desk.work.snapshot().unwrap().workflows[0].members[1].key("w1");
    assert_eq!(
        at("other-subagent:n2"),
        at(&member).map(|index| index + 1),
        "{:?}",
        desk.ui.order
    );
}

#[test]
fn the_details_of_a_run_are_read_again_no_more_often_than_allowed() {
    let desk = &mut Desk::new(full());
    let answer = |desk: &mut Desk| {
        let calls = desk.ui.take_calls();
        let [call @ WorkCall::Detail { .. }] = &calls[..] else {
            panic!("{calls:?}")
        };
        let reply = json!({"sessionId": "s1", "found": true, "item": full()["subagents"][0]});
        desk.apply(complete(call.clone(), &reply, None, "s1").unwrap());
    };
    answer(desk);
    desk.read(full());
    desk.read(full());
    assert!(desk.ui.take_calls().is_empty(), "too soon");
    assert_eq!(desk.ui.deadline(desk.now), Some(desk.now + DETAIL_INTERVAL));
    desk.now += DETAIL_INTERVAL;
    desk.ui.tick(&desk.work, desk.now);
    answer(desk);
    // One that failed is tried again, later.
    desk.read(full());
    desk.now += DETAIL_INTERVAL;
    desk.ui.tick(&desk.work, desk.now);
    let call = desk.ui.take_calls().pop().unwrap();
    desk.apply(complete(call, &Value::Null, Some("timed out"), "s1").unwrap());
    assert_eq!(desk.ui.deadline(desk.now), Some(desk.now + DETAIL_RETRY));
}

#[test]
fn a_job_that_began_stopping_or_ended_takes_no_second_x() {
    for state in ["stopping", "completed"] {
        let desk = &mut Desk::new(full());
        desk.select("job:j1");
        assert!(matches!(desk.press(KeyCode::Char('x')), Action::Stay));
        let mut value = full();
        value["jobs"][0]["state"] = json!(state);
        desk.read(value);
        desk.ui.key_released();
        assert!(
            matches!(desk.press(KeyCode::Char('x')), Action::Stay),
            "{state}"
        );
    }
}

#[test]
fn an_unanswered_stop_says_that_it_may_have_happened() {
    let desk = &mut Desk::new(full());
    let Action::Call(call) = desk.stop() else {
        panic!("a stop")
    };
    let late = complete(
        call,
        &Value::Null,
        Some("It may already have been applied"),
        "s1",
    );
    desk.apply(late.unwrap().uncertain());
    assert!(desk.notice().contains("may already"), "{}", desk.notice());
    let tone = desk.ui.notice.as_ref().map(|notice| notice.tone);
    assert_eq!(tone, Some(NoticeTone::Warning));
}

#[test]
fn an_expanded_ended_workflow_keeps_what_its_agents_started() {
    let value = json!({
        "endedWorkflows": [{"id": "w9", "label": "Audit", "startedAt": 0, "endedAt": 60_000,
            "state": "completed", "membersStarted": 1, "membersActive": 0, "membersExecuting": 0,
            "members": [{"seq": 1, "label": "reader", "childId": "m1", "outcome": "completed"}]}],
        "others": [
            {"id": "m1", "label": "reader", "depth": 1, "running": false, "workflowId": "w9"},
            {"id": "n1", "label": "Digger", "depth": 2, "running": false, "parentId": "m1",
             "runId": "rn", "outcome": "completed", "startedAt": 0, "endedAt": 50_000}],
    });
    let desk = &mut Desk::new(value);
    let digger = "other-subagent:n1".to_owned();
    assert!(desk.ui.order.contains(&digger), "{:?}", desk.ui.order);
    desk.select("workflow:w9");
    desk.press(KeyCode::Enter);
    let member = desk.work.snapshot().unwrap().ended_workflows[0].members[0].key("w9");
    assert_eq!(desk.ui.order, ["workflow:w9".to_owned(), member, digger]);
}

#[test]
fn the_dashboard_is_as_tall_as_its_content_and_never_shrinks_while_open() {
    let tall = |desk: &mut Desk| {
        let screen = desk.screen(80, 40);
        let at = |corner: &str| screen.lines().position(|line| line.contains(corner));
        at("╰").unwrap() - at("╭").unwrap() + 1
    };
    let job = |n: usize| {
        json!({"id": format!("j{n}"), "kind": "bash", "label": format!("job {n}"),
            "state": "running", "startedAt": 0, "ownership": "this-session"})
    };
    let jobs = |count: usize| json!({"jobs": (0..count).map(job).collect::<Vec<_>>()});
    let mut desk = Desk::new(jobs(1));
    desk.ui.tallest = 0;
    // The frame, the row for a notice, a heading and the job.
    assert_eq!(tall(&mut desk), 5);
    desk.read(jobs(6));
    assert_eq!(tall(&mut desk), 10);
    desk.read(jobs(2));
    assert_eq!(tall(&mut desk), 10);
}

#[test]
fn a_nested_subagent_says_what_it_does_and_for_how_long() {
    let desk = &mut Desk::new(full());
    let shown = desk.screen(140, 40);
    let row = shown.lines().find(|line| line.contains("Nested")).unwrap();
    assert!(row.contains("Responding") && row.contains("1m"), "{row}");
    assert!(
        shown.contains("Running 6") && shown.contains("6 running"),
        "{shown}"
    );
    desk.select("other-subagent:n1");
    let shown = desk.screen(140, 40);
    assert!(shown.contains("now        Responding"), "{shown}");
    assert!(shown.contains("running    1m"), "{shown}");
}

#[test]
fn what_goes_on_under_one_that_ended_is_listed_as_running() {
    let ended = |id: &str, parent: &str, at: u64| {
        json!({"id": id, "label": id, "depth": 2, "running": false, "parentId": parent,
            "runId": id, "outcome": "completed", "startedAt": 0, "endedAt": at})
    };
    let desk = &mut Desk::new(json!({
        "subagents": [{"id": "c1", "runId": "r1", "backend": "spawn", "label": "Architect",
            "local": true, "startedAt": 0, "busy": true, "interruptible": true}],
        "others": [ended("gone", "c1", 60_000), ended("below", "gone", 50_000),
            {"id": "goes", "label": "goes", "depth": 3, "running": true, "parentId": "gone"},
            // Harness reports no such loop; if it did, both would be listed once.
            ended("loop-1", "loop-2", 1), ended("loop-2", "loop-1", 1)],
    }));
    assert_eq!(
        desk.ui.order,
        [
            "subagent:r1",
            "other-subagent:goes",
            "other-subagent:gone",
            "other-subagent:below",
            "other-subagent:loop-1",
            "other-subagent:loop-2"
        ]
    );
}
