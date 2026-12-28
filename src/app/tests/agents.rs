//! A subagent's conversation in place of the main one, opened from the list
//! under the prompt or from `/work`.

use super::*;
use crate::work::{conversation::ConversationUpdate, model::ActionStatus};
use serde_json::{Value, json};

pub(super) fn conversation(app: &mut App, child: &str, method: &str, mut params: Value) {
    params["sessionId"] = json!("s1");
    params["childId"] = json!(child);
    let event = crate::work::model::notification(method, &params, "s1").expect("an update");
    app.apply(Update::Work(event));
}

pub(super) fn told(id: &str, text: &str) -> Value {
    json!({"event": {"type": "user/message",
        "data": {"id": id, "content": [{"type": "text", "text": text}]}}})
}

pub(super) fn said(text: &str) -> Value {
    json!({"event": {"type": "assistant/message",
        "data": {"message": {"content": [{"type": "text", "text": text}]}}}})
}

/// `agent 1` of `count` is on screen, running, with `replies` so far.
pub(super) fn viewing(count: usize, replies: usize) -> App {
    let mut app = agents_app(count, 0);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let events: Vec<_> = std::iter::once(told("m0", "Map the parser")["event"].clone())
        .chain((0..replies).map(|n| said(&format!("finding {n}"))["event"].clone()))
        .collect();
    conversation(
        &mut app,
        "child-1",
        "work/conversation",
        json!({"events": events, "running": true}),
    );
    app.take_effects();
    app
}

pub(super) fn sent(effect: Option<Effect>) -> (u64, String, String) {
    match effect {
        Some(Effect::Control(Control::Work(WorkCall::Message {
            request_id,
            child_id,
            text,
            ..
        }))) => (request_id, child_id, text),
        other => panic!("not a message: {other:?}"),
    }
}

pub(super) fn answer(
    app: &mut App,
    request_id: u64,
    status: ActionStatus,
    message_id: Option<&str>,
) {
    app.apply(Update::Work(crate::work::model::WorkEvent::Action {
        session: "s1".into(),
        request_id,
        status,
        message: "the subagent is gone".into(),
        message_id: message_id.map(str::to_owned),
    }));
}

pub(super) fn toast(app: &App) -> String {
    let toast = app.toast.as_ref();
    toast.map(|(text, ..)| text.clone()).unwrap_or_default()
}

#[test]
fn a_subagent_opens_above_the_prompt_and_the_main_page_comes_back_as_it_was() {
    let mut app = agents_app(2, 0);
    app.push(Cell::Assistant("the main answer".into()));
    type_text(&mut app, "main draft");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    conversation(
        &mut app,
        "child-1",
        "work/conversation",
        json!({"events": [told("m0", "Map the parser")["event"], said("Mapped it")["event"]],
            "running": true}),
    );
    let rows = screen_rows(&mut app, 100, 24);
    let all = rows.concat();
    assert!(app.modal.is_none());
    assert!(
        all.contains("Map the parser") && all.contains("Mapped it"),
        "{rows:#?}"
    );
    assert!(
        !all.contains("the main answer") && !all.contains("main draft"),
        "{rows:#?}"
    );
    assert!(all.contains("main › agent 1"), "{rows:#?}");
    assert!(rows[22].contains("● agent 1"), "{rows:#?}");
    assert!(all.contains("Esc main agent"), "{rows:#?}");
    // What the main agent does meanwhile goes to its own page.
    app.push(Cell::Assistant("more from main".into()));
    assert!(
        !screen_rows(&mut app, 100, 24)
            .concat()
            .contains("more from main")
    );
    press(&mut app, KeyCode::Esc);
    let all = screen_rows(&mut app, 100, 24).concat();
    assert!(all.contains("the main answer") && all.contains("more from main"));
    assert!(all.contains("main draft") && !all.contains("Mapped it"));
}

#[test]
fn enter_messages_the_subagent_on_screen_until_it_reads_it() {
    let mut app = viewing(2, 1);
    app.apply(Update::Running(true));
    type_text(&mut app, "also the lexer");
    let effect = press(&mut app, KeyCode::Enter);
    let (request, child, text) = sent(effect);
    assert_eq!(
        (child.as_str(), text.as_str()),
        ("child-1", "also the lexer")
    );
    assert!(app.queue.is_empty(), "nothing goes to the main agent");
    assert_eq!(app.waiting().collect::<Vec<_>>(), ["also the lexer"]);
    answer(&mut app, request, ActionStatus::Requested, Some("m1"));
    assert_eq!(app.waiting().count(), 1, "sent is not read");
    conversation(
        &mut app,
        "child-1",
        "work/conversation-event",
        told("m1", "also the lexer"),
    );
    assert_eq!(app.waiting().count(), 0);
    let all = screen_rows(&mut app, 100, 24).concat();
    assert_eq!(all.matches("also the lexer").count(), 1);
    // The end of a turn the user stepped into is worth a word.
    let end = json!({"event": {"type": "turn/end", "data": {"reason": {"kind": "completed"}}}});
    conversation(&mut app, "child-1", "work/conversation-event", end);
    assert!(toast(&app).contains("agent 1 finished"), "{}", toast(&app));
    assert!(screen_rows(&mut app, 100, 24).concat().contains("Finished"));
}

#[test]
fn a_refused_message_returns_to_the_prompt_before_what_was_typed_since() {
    let mut app = viewing(1, 0);
    type_text(&mut app, "first");
    let (request, ..) = sent(press(&mut app, KeyCode::Enter));
    type_text(&mut app, "second");
    answer(&mut app, request, ActionStatus::Failed, None);
    assert_eq!(app.shown_draft().text(), "first\nsecond");
    assert!(app.draft.is_empty(), "not into the main draft");
    assert_eq!(app.waiting().count(), 0);
    assert!(toast(&app).contains("Not sent"));
}

#[test]
fn each_conversation_keeps_its_own_draft() {
    let mut app = viewing(2, 0);
    type_text(&mut app, "for one");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.shown_draft().is_empty());
    type_text(&mut app, "for two");
    press(&mut app, KeyCode::Esc);
    assert!(app.draft.is_empty());
    for (key, text) in [("subagent:run-1", "for one"), ("subagent:run-2", "for two")] {
        app.open_agent(key, Instant::now());
        assert_eq!(app.shown_draft().text(), text);
    }
    app.open_agent("main", Instant::now());
    assert!(!app.viewing() && app.draft.is_empty());
}

#[test]
fn what_belongs_to_the_main_agent_is_refused_beside_a_subagent() {
    let mut app = viewing(1, 0);
    for text in ["/compact", "/new", "!ls"] {
        type_text(&mut app, text);
        assert!(app.suggestions().is_empty(), "{text}");
        assert_eq!(press(&mut app, KeyCode::Enter), None, "{text}");
        assert!(
            toast(&app).contains("main agent"),
            "{text}: {}",
            toast(&app)
        );
        assert!(app.viewing());
        control(&mut app, 'c');
    }
    assert!(shell_runs(&mut app).is_empty());
    // Ctrl+C with nothing typed returns, and interrupts nothing.
    app.apply(Update::Running(true));
    assert_eq!(control(&mut app, 'c'), None);
    assert!(!app.viewing() && app.running);
}

#[test]
fn an_approval_shows_the_main_conversation_and_gives_the_subagents_back() {
    let mut app = viewing(1, 1);
    type_text(&mut app, "half a thought");
    app.push(Cell::Assistant("main asks".into()));
    app.apply(Update::Approval(crate::transport::Approval {
        ticket: 7,
        tool: "bash".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    assert!(!app.viewing() && app.approval_active());
    let all = screen_rows(&mut app, 100, 24).concat();
    assert!(all.contains("main asks") && !all.contains("finding 0"));
    // What the subagent says meanwhile is not lost.
    conversation(
        &mut app,
        "child-1",
        "work/conversation-event",
        said("still going"),
    );
    app.interactions.clear();
    assert!(app.viewing());
    assert_eq!(app.shown_draft().text(), "half a thought");
    let all = screen_rows(&mut app, 100, 24).concat();
    assert!(all.contains("still going") && !all.contains("main asks"));
}

#[test]
fn scrolling_and_find_work_on_the_conversation_on_screen() {
    let mut app = viewing(1, 60);
    for n in 0..60 {
        app.push(Cell::Assistant(format!("main {n}")));
    }
    screen_rows(&mut app, 100, 24);
    press(&mut app, KeyCode::PageUp);
    assert!(app.shown_viewport().away_from_tail());
    assert!(!app.viewport.away_from_tail(), "the main page stays put");
    control(&mut app, 'f');
    type_text(&mut app, "finding 3");
    press(&mut app, KeyCode::Enter);
    screen_rows(&mut app, 100, 24);
    assert!(app.shown_find().is_some() && app.find.is_none());
    press(&mut app, KeyCode::Esc);
    assert!(app.viewing(), "Esc closes find first");
    // As in the main conversation: first back to the latest, and only a
    // press well after that means something else.
    let escape = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let pause = ESCAPE_GUARD + GLIDE;
    let now = Instant::now() + pause;
    app.handle_key_with_voice(escape, now);
    assert!(app.viewing() && !app.shown_viewport().away_from_tail());
    app.handle_key_with_voice(escape, now + pause);
    assert!(!app.viewing());
}

#[test]
fn x_twice_stops_the_selected_subagent_only_from_the_list() {
    let mut app = agents_app(2, 0);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Char('x')), None);
    assert!(toast(&app).contains("Press x again to stop agent 2"));
    // Held: the terminal reports more presses without a release.
    assert_eq!(press(&mut app, KeyCode::Char('x')), None);
    release(&mut app, 'x');
    let effect = press(&mut app, KeyCode::Char('x'));
    assert!(
        matches!(&effect, Some(Effect::Control(Control::Work(WorkCall::Interrupt { run_id, .. })))
            if run_id == "run-2"),
        "{effect:?}"
    );
    press(&mut app, KeyCode::Esc);
    type_text(&mut app, "xx");
    assert_eq!(app.draft.text(), "xx");
}

#[test]
fn an_open_conversation_stays_when_its_subagent_ends_or_the_list_is_off() {
    let mut app = viewing(1, 1);
    run_agents(&mut app, 2, 0, 0);
    let rows = screen_rows(&mut app, 100, 24);
    assert!(rows.concat().contains("finding 0"), "{rows:#?}");
    assert!(rows.concat().contains("✓ agent 1"), "{rows:#?}");
    press(&mut app, KeyCode::Esc);
    let calls = work_calls(&mut app);
    assert!(
        calls
            .iter()
            .any(|call| matches!(call, WorkCall::Watch { active: false })),
        "{calls:?}"
    );
    assert!(!screen_rows(&mut app, 100, 24).concat().contains("agent 1"));

    let mut app = viewing(1, 1);
    app.show_agent_list(false);
    let all = screen_rows(&mut app, 100, 24).concat();
    assert!(all.contains("finding 0") && !all.contains("● agent 1"));
    assert!(work_calls(&mut app).is_empty(), "still followed");
}

#[test]
fn another_session_takes_the_subagents_page_and_drafts_away() {
    let mut app = viewing(1, 1);
    type_text(&mut app, "old session");
    app.apply(Update::SessionChanged {
        session: "s2".into(),
        resumed: false,
    });
    assert!(!app.viewing());
    assert!(app.desks.is_empty());
    let late = ConversationUpdate::Failed("late".into());
    app.apply(Update::Work(crate::work::model::WorkEvent::Conversation {
        session: "s1".into(),
        child_id: "child-1".into(),
        update: late,
    }));
    assert!(!screen_rows(&mut app, 100, 24).concat().contains("late"));
}

#[test]
fn a_lost_bridge_returns_to_the_main_agent() {
    let mut app = viewing(1, 1);
    app.apply(Update::Bridge(false));
    assert!(!app.viewing());
    let all = screen_rows(&mut app, 100, 24).concat();
    assert!(!all.contains("finding 0") && !all.contains("main › agent"));
}

#[test]
fn enter_in_work_opens_the_conversation_in_the_chat() {
    let mut app = agents_app(2, 0);
    let now = Instant::now();
    app.open_work(now);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none() && app.viewing());
    let calls = work_calls(&mut app);
    assert!(calls.iter().any(|call| matches!(
        call, WorkCall::Conversation { child_id, active: true } if child_id == "child-2"
    )));
    assert!(
        !calls
            .iter()
            .any(|call| matches!(call, WorkCall::Watch { active: false })),
        "the watch goes on: {calls:?}"
    );
}

#[test]
fn the_view_fits_every_terminal_size() {
    let mut app = viewing(2, 3);
    type_text(&mut app, "a message");
    for width in (1..=130).step_by(3) {
        for height in [1, 2, 3, 5, 8, 9, 10, 11, 12, 24, 60] {
            screen_rows(&mut app, width, height);
        }
    }
    assert!(
        screen_rows(&mut app, 100, 24)
            .concat()
            .contains("a message")
    );
}

#[test]
fn a_refused_message_returns_only_to_the_subagent_it_was_for() {
    let mut app = viewing(2, 0);
    type_text(&mut app, "for one");
    let (request, ..) = sent(press(&mut app, KeyCode::Enter));
    app.open_agent("subagent:run-2", Instant::now());
    type_text(&mut app, "for two");
    answer(&mut app, request, ActionStatus::Failed, None);
    assert_eq!(app.shown_draft().text(), "for two");
    assert!(
        toast(&app).contains("that subagent's prompt"),
        "{}",
        toast(&app)
    );
    app.open_agent("subagent:run-1", Instant::now());
    assert_eq!(app.shown_draft().text(), "for one");
    assert_eq!(app.waiting().count(), 0);
}

#[test]
fn a_message_nobody_confirmed_stays_until_the_log_is_read_again() {
    let mut app = viewing(1, 0);
    type_text(&mut app, "maybe");
    let (request, ..) = sent(press(&mut app, KeyCode::Enter));
    answer(&mut app, request, ActionStatus::Uncertain, None);
    assert!(app.shown_draft().is_empty(), "sending it twice is worse");
    assert_eq!(app.waiting().collect::<Vec<_>>(), ["unconfirmed: maybe"]);
    let log = json!({"events": [told("m0", "Map the parser")["event"]], "running": true});
    conversation(&mut app, "child-1", "work/conversation", log);
    assert_eq!(app.waiting().count(), 0);
}

#[test]
fn an_earlier_prompt_with_the_same_text_is_not_the_message_on_its_way() {
    let mut app = viewing(1, 0);
    type_text(&mut app, "go on");
    let (request, ..) = sent(press(&mut app, KeyCode::Enter));
    let log = |ids: &[&str]| {
        let events: Vec<_> = ids
            .iter()
            .map(|id| told(id, "go on")["event"].clone())
            .collect();
        json!({"events": events, "running": true})
    };
    conversation(&mut app, "child-1", "work/conversation", log(&["old"]));
    assert_eq!(app.waiting().count(), 1);
    // Read before Harness's answer named it: the answer settles it.
    conversation(
        &mut app,
        "child-1",
        "work/conversation",
        log(&["old", "m1"]),
    );
    assert_eq!(app.waiting().count(), 1);
    answer(&mut app, request, ActionStatus::Requested, Some("m1"));
    assert_eq!(app.waiting().count(), 0);
}

#[test]
fn a_command_hidden_in_a_paste_or_a_second_line_is_not_run_beside_a_subagent() {
    let mut app = viewing(1, 0);
    app.on_page(|app| app.draft.set("/work\n"));
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(app.modal.is_none(), "a second line hides it");
    assert!(
        toast(&app).contains("visible, single-line"),
        "{}",
        toast(&app)
    );
    assert_eq!(app.shown_draft().text(), "/work\n");
}

#[test]
fn sending_a_recalled_prompt_keeps_the_draft_it_covered_in_history() {
    let mut app = viewing(1, 0);
    app.history = vec!["older".into()];
    type_text(&mut app, "half written");
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Up);
    assert_eq!(app.shown_draft().text(), "older");
    let (_, _, text) = sent(press(&mut app, KeyCode::Enter));
    assert_eq!(text, "older");
    let kept = app
        .history
        .iter()
        .any(|entry| entry.text() == "half written");
    assert!(kept, "the covered draft is gone");
}

#[test]
fn x_let_go_reaches_the_second_press_through_the_input_filter() {
    let mut app = agents_app(1, 0);
    press(&mut app, KeyCode::Down);
    let mut stopped = None;
    for kind in [
        KeyEventKind::Press,
        KeyEventKind::Release,
        KeyEventKind::Press,
    ] {
        let mut key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
        key.kind = kind;
        if takes_key(key) {
            stopped = app.key(key);
        }
    }
    assert!(stopped.is_some(), "{}", toast(&app));
    let mut other = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
    other.kind = KeyEventKind::Release;
    assert!(!takes_key(other));
}

#[test]
fn x_on_a_row_that_cannot_be_stopped_says_why_and_types_nothing() {
    let mut app = agents_app(1, 1);
    for (steps, why) in [
        (1, "stop the main agent instead"),
        (0, "Only subagents and workflows"),
    ] {
        press(&mut app, KeyCode::Down);
        for _ in 0..steps {
            press(&mut app, KeyCode::Down);
        }
        if steps == 0 {
            press(&mut app, KeyCode::Up);
        }
        assert_eq!(press(&mut app, KeyCode::Char('x')), None);
        assert!(toast(&app).contains(why), "{}", toast(&app));
        assert!(app.agent_list.focused() && app.draft.is_empty());
        let all = screen_rows(&mut app, 100, 24).concat();
        assert!(!all.contains("x stop"), "it would not");
        press(&mut app, KeyCode::Esc);
    }
}

#[test]
fn escape_in_the_list_returns_to_the_main_agents_prompt() {
    let mut app = viewing(2, 0);
    press(&mut app, KeyCode::Down);
    assert!(app.agent_list.focused());
    let rows = screen_rows(&mut app, 100, 24);
    assert!(rows[19].contains("x stop  Esc main agent"), "{rows:#?}");
    press(&mut app, KeyCode::Esc);
    assert!(!app.viewing() && !app.agent_list.focused());
    type_text(&mut app, "next");
    assert_eq!(app.draft.text(), "next");
}

#[test]
fn a_subagents_keys_leave_the_main_agents_turn_times_alone() {
    let mut app = agents_app(1, 0);
    app.apply(Update::Running(true));
    let verb = app.verb_since;
    assert!(verb.is_some());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    conversation(
        &mut app,
        "child-1",
        "work/conversation",
        json!({"events": [], "running": true, "unfinished": {"reasoning": "hm", "text": ""}}),
    );
    type_text(&mut app, "typing here");
    assert_eq!(app.verb_since, verb);
}

#[test]
fn a_file_lookup_does_not_follow_to_another_prompt() {
    let mut app = viewing(1, 0);
    type_text(&mut app, "@src");
    let asked = app.files.last_id;
    assert!(asked > 0 && app.files.pending.is_some());
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    app.close_agent_view(Instant::now());
    assert!(app.files.pending.is_none() && !app.files.completing);
    assert_eq!(app.files.last_id, asked, "its answer matches nothing later");
}

#[test]
fn the_model_of_its_log_never_stands_in_for_the_one_in_force() {
    let mut app = viewing(1, 0);
    let opened = json!({"events": [], "running": true,
        "route": {"provider": "deepseek", "model": "v4", "reasoningEffort": "high"}});
    conversation(&mut app, "child-1", "work/conversation", opened);
    let rows = screen_rows(&mut app, 100, 24);
    assert_eq!(rows[0].trim(), "◈ Subagent agent 1", "the prompt has it");
    let border = rows.iter().find(|row| row.contains("main › agent 1"));
    assert!(
        border.is_some_and(|row| !row.contains("deepseek")),
        "{rows:#?}"
    );
    let click = |app: &mut App, chip| {
        app.on_page(|app| app.click(crate::mouse::Target::Open(chip), Instant::now()));
    };
    click(&mut app, crate::mouse::Chip::Permissions);
    assert!(app.modal.is_none());
    assert!(
        toast(&app).contains("/permission applies to the main agent"),
        "{}",
        toast(&app)
    );
}

#[test]
fn only_these_commands_work_beside_a_subagent() {
    // A new one must be checked against the page on screen.
    let names: Vec<_> = crate::commands::COMMANDS
        .iter()
        .filter(|(command, ..)| command.works_beside_agents())
        .map(|(command, ..)| command.name())
        .collect();
    assert_eq!(
        names.join(" "),
        "/model /reasoning /help /session /usage /context /cache /todos /history /find /work \
         /skills /voice /view /thinking /diffs /theme /enter /model /settings /quit /quit"
    );
}

#[test]
fn a_skill_is_offered_and_sent_to_the_subagent_on_screen() {
    let mut app = viewing(1, 0);
    app.apply(Update::SkillMatches(Ok(vec![(
        "review".into(),
        "Reads a change".into(),
    )])));
    type_text(&mut app, "/rev");
    let offered = app.on_page(|app| app.suggestions());
    assert_eq!(offered[0].label, "/review");
    let (_, child, text) = sent(press(&mut app, KeyCode::Enter));
    assert_eq!((child.as_str(), text.as_str()), ("child-1", "/review"));
}

#[test]
fn a_subagent_stays_listed_a_while_after_it_ended() {
    use crate::work::{list::AgentList, model::complete, store::WorkStore};
    let now = Instant::now();
    let mut work = WorkStore::default();
    work.refresh(now);
    let ended = |id: &str, outcome: &str| {
        json!({"id": id, "label": id, "depth": 1, "running": false, "runId": id,
            "outcome": outcome, "startedAt": 0, "endedAt": 60_000})
    };
    let value = json!({"sessionId": "s", "revision": 1, "now": 70_000, "available": true,
        "capabilities": {}, "counts": {}, "others": [ended("broke", "failed"),
        ended("halted", "stopped"), ended("done", "completed"),
        {"id": "new", "label": "new", "depth": 1, "running": false, "runId": "new",
            "outcome": "completed", "result": "42 passed", "startedAt": 0, "endedAt": 67_000}]});
    let call = work.tick(now).unwrap();
    work.apply(&complete(call, &value, None, "s").unwrap(), now);
    let mut list = AgentList::default();
    list.sync(&work, None, now);
    assert_eq!(list.deadline(), Some(now + Duration::from_secs(2)));
    let open = |list: &AgentList, id: &str| list.open(&format!("other-subagent:{id}")).is_some();
    assert!(open(&list, "broke") && open(&list, "halted") && open(&list, "new"));
    assert!(!open(&list, "done"), "one that finished goes sooner");
    list.sync(&work, None, now + Duration::from_secs(2));
    assert!(!open(&list, "new"));
    let goes = now + Duration::from_secs(20);
    assert_eq!(list.deadline(), Some(goes));
    list.sync(&work, None, goes);
    assert!(!open(&list, "broke") && !open(&list, "main"));
    assert_eq!(list.deadline(), None);
}

#[test]
fn settings_turns_the_list_under_the_prompt_off() {
    let mut app = agents_app(1, 0);
    type_text(&mut app, "/settings");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
    type_text(&mut app, "subagent list");
    press(&mut app, KeyCode::Enter);
    assert!(!app.agent_list.enabled);
    assert_eq!(
        app.take_unsaved_preferences().unwrap()["subagent_list"],
        false
    );
    while app.modal.is_some() {
        press(&mut app, KeyCode::Esc);
    }
    assert!(!screen_rows(&mut app, 100, 24).concat().contains("agent 1"));
}

#[test]
fn a_working_subagents_dot_pulses_and_a_waiting_ones_does_not() {
    crate::theme::with_test_palette("tide", || {
        let mut app = agents_app(1, 0);
        let since = app.agent_list.since.expect("it is listed");
        let dot = |app: &mut App, column: u16, row: u16, after: u64| {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
            let now = since + Duration::from_millis(after);
            terminal
                .draw(|frame| {
                    crate::view::render_at(app, frame, now);
                })
                .unwrap();
            let cell = &terminal.backend().buffer()[(column, row)];
            (cell.symbol().to_owned(), cell.fg)
        };
        let (bright, dim) = (dot(&mut app, 4, 23, 100), dot(&mut app, 4, 23, 700));
        assert_eq!((bright.0.as_str(), dim.0.as_str()), ("●", "●"));
        assert_ne!(bright.1, dim.1);
        assert_eq!(bright, dot(&mut app, 4, 23, 1_300));
        app.apply(Update::Running(true));
        assert_eq!(dot(&mut app, 2, 22, 100), dot(&mut app, 2, 22, 700));
        assert_eq!(dot(&mut app, 2, 22, 100).0, "m", "main has no dot");
    });
}

#[test]
fn another_prompt_with_the_same_text_read_live_is_not_the_message_on_its_way() {
    let mut app = viewing(1, 0);
    type_text(&mut app, "go on");
    let (request, ..) = sent(press(&mut app, KeyCode::Enter));
    let read = |app: &mut App, id: &str| {
        conversation(app, "child-1", "work/conversation-event", told(id, "go on"));
    };
    read(&mut app, "other");
    assert_eq!(app.waiting().count(), 1);
    answer(&mut app, request, ActionStatus::Requested, Some("m1"));
    read(&mut app, "m1");
    assert_eq!(app.waiting().count(), 0);
}

#[test]
fn an_unconfirmed_message_goes_once_the_log_shows_it() {
    // Read after the answer was given up on, or before.
    for read_first in [false, true] {
        let mut app = viewing(1, 0);
        type_text(&mut app, "maybe");
        let (request, ..) = sent(press(&mut app, KeyCode::Enter));
        for step in [read_first, !read_first] {
            if step {
                let event = told("m1", "maybe");
                conversation(&mut app, "child-1", "work/conversation-event", event);
            } else {
                answer(&mut app, request, ActionStatus::Uncertain, None);
            }
        }
        assert_eq!(app.waiting().count(), 0, "read first: {read_first}");
    }
}

#[test]
fn a_prompt_from_another_agent_is_shown_as_its_own() {
    let mut app = viewing(1, 0);
    let mut from_main = told("m1", "Find every caller\nof parse()");
    from_main["event"]["data"]["from"] = json!("main");
    for event in [from_main, told("m2", "And the lexer?")] {
        conversation(&mut app, "child-1", "work/conversation-event", event);
    }
    let rows = screen_rows(&mut app, 100, 24);
    let at = |text: &str| rows.iter().position(|row| row.trim() == text);
    let from = at("From main").expect("who wrote it");
    assert_eq!(at("│ Find every caller"), Some(from + 1), "{rows:#?}");
    assert_eq!(at("│ of parse()"), Some(from + 2), "{rows:#?}");
    assert!(at("› And the lexer?").is_some(), "{rows:#?}");
}

#[test]
fn what_another_agent_wrote_settles_none_of_the_users_messages() {
    let mut app = viewing(1, 0);
    type_text(&mut app, "go on");
    let (request, ..) = sent(press(&mut app, KeyCode::Enter));
    answer(&mut app, request, ActionStatus::Uncertain, None);
    let mut from_main = told("m1", "go on");
    from_main["event"]["data"]["from"] = json!("main");
    conversation(&mut app, "child-1", "work/conversation-event", from_main);
    assert_eq!(app.waiting().count(), 1);
}

/// What the list under the prompt shows of a snapshot, 60 columns wide.
struct Listed {
    work: crate::work::store::WorkStore,
    list: crate::work::list::AgentList,
    now: Instant,
}

impl Listed {
    fn new(mut value: Value) -> Self {
        let now = Instant::now();
        let mut work = crate::work::store::WorkStore::default();
        work.refresh(now);
        let facts = json!({"sessionId": "s", "revision": 1, "now": 70_000, "available": true,
            "capabilities": {}, "counts": {}});
        for (key, fact) in facts.as_object().unwrap() {
            value[key] = fact.clone();
        }
        let call = work.tick(now).unwrap();
        let read = crate::work::model::complete(call, &value, None, "s");
        work.apply(&read.unwrap(), now);
        Self {
            work,
            list: Default::default(),
            now,
        }
    }

    /// The rows after `ms`, each without the time at its end.
    fn rows(&mut self, viewed: Option<&str>, ms: u64) -> Vec<String> {
        let viewed = viewed.map(|id| crate::work::conversation::Target {
            child_id: id.into(),
            name: id.into(),
        });
        let now = self.now + Duration::from_millis(ms);
        self.list.sync(&self.work, viewed.as_ref(), now);
        let height = self.list.height(20);
        if height == 0 {
            return Vec::new();
        }
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, height)).unwrap();
        terminal
            .draw(|frame| {
                let pulse = Some((true, now));
                self.list
                    .render(frame, frame.area(), &self.work, false, pulse, now);
            })
            .unwrap();
        let screen = terminal.backend().to_string();
        let rows = screen.lines().map(|line| {
            // The time is in the last columns.
            let line: String = line.trim_matches('"').chars().take(50).collect();
            line.trim().to_owned()
        });
        rows.filter(|row| !row.is_empty()).collect()
    }
}

fn run(id: &str, started: u64, word: &str) -> Value {
    json!({"id": id, "runId": id, "backend": "spawn", "label": id, "local": true,
        "startedAt": started, "busy": true, "interruptible": true, "activity": {"word": word}})
}

fn below(id: &str, parent: &str, depth: u64) -> Value {
    json!({"id": id, "label": id, "depth": depth, "running": true, "busy": true,
        "activity": {"word": "running"}, "parentId": parent})
}

fn done(id: &str, started: u64, ended: u64) -> Value {
    json!({"id": id, "label": id, "depth": 1, "running": false, "runId": id,
        "outcome": "completed", "startedAt": started, "endedAt": ended})
}

#[test]
fn the_list_is_a_tree_and_counts_what_it_leaves_out() {
    let mut listed = Listed::new(json!({
        "subagents": [run("scout", 1, "thinking"), run("critic", 2, "thinking")],
        "others": [below("deep", "helper", 3), below("helper", "scout", 2),
            below("orphan", "gone", 2)],
        "workflows": [{"id": "w", "label": "audit", "startedAt": 3, "state": "running",
            "membersStarted": 1, "membersActive": 1, "membersExecuting": 1,
            "members": [{"seq": 1, "label": "reader", "childId": "reader"}]}]}));
    assert_eq!(
        listed.rows(None, 0),
        [
            "main",
            "├ ● scout (+2)  Thinking",
            "├ ● critic      Thinking",
            "├ ◆ audit       Workflow · 1 active",
            "└ ● orphan      Running"
        ]
    );
    assert!(listed.list.path().is_empty());
    let rows = listed.rows(Some("helper"), 0);
    assert_eq!(
        rows[..4],
        [
            "main",
            "├ ● scout     Thinking",
            "│ └ ● helper  Running",
            "│   └ ● deep  Running"
        ]
    );
    assert_eq!(listed.list.path(), ["main", "scout", "helper"]);
    // The list may be off: the prompt's border still says where one is.
    listed.list.enabled = false;
    assert!(listed.rows(Some("helper"), 0).is_empty());
    assert_eq!(listed.list.path(), ["main", "scout", "helper"]);
}

#[test]
fn a_folded_workflow_counts_what_its_agents_started() {
    let mut listed = Listed::new(json!({
        "others": [below("helper", "reader", 2)],
        "workflows": [{"id": "w", "label": "audit", "startedAt": 3, "state": "running",
            "membersStarted": 1, "membersActive": 1, "membersExecuting": 1,
            "members": [{"seq": 1, "label": "reader", "childId": "reader"}]}]}));
    assert!(listed.rows(None, 0)[1].contains("audit (+1)"));
}

#[test]
fn five_subagents_fit_and_one_that_ends_keeps_its_place_until_it_goes() {
    let mut listed = Listed::new(json!({
        "subagents": [run("one", 1, "waiting"), run("three", 3, "waiting"),
            run("four", 4, "waiting"), run("five", 5, "waiting")],
        "others": [done("two", 2, 69_000)]}));
    let rows = listed.rows(None, 0);
    assert_eq!(rows.len(), 6, "{rows:#?}");
    assert!(rows[2].starts_with("├ ✓ two"), "{rows:#?}");
    assert!(listed.rows(None, 3_900)[2].contains("two"));
    assert!(listed.rows(None, 4_000)[2].contains("three"));
}

#[test]
fn only_a_subagent_that_does_something_pulses() {
    crate::theme::with_test_palette("tide", || {
        let mut idle = run("idle", 3, "waiting");
        idle["busy"] = json!(false);
        let mut listed = Listed::new(json!({
            "subagents": [run("starts", 1, "waiting"), run("thinks", 2, "thinking"), idle]}));
        listed.rows(None, 0);
        let (list, work, now) = (&mut listed.list, &listed.work, listed.now);
        let mut dots = |bright: bool| {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 5)).unwrap();
            terminal
                .draw(|frame| {
                    list.render(frame, frame.area(), work, false, Some((bright, now)), now);
                })
                .unwrap();
            let buffer = terminal.backend().buffer().clone();
            [2, 3, 4].map(|row| (buffer[(4, row)].symbol().to_owned(), buffer[(4, row)].fg))
        };
        let (bright, dim) = (dots(true), dots(false));
        assert_eq!(bright[0], dim[0], "it waits for the model");
        let t = crate::theme::get();
        assert_eq!(Some(bright[0].1), t.muted().fg, "it does not stand out");
        assert_eq!(Some(bright[1].1), t.accent().fg);
        assert_ne!(bright[1].1, dim[1].1, "it thinks");
        assert_eq!(bright[2], dim[2]);
        assert_eq!([&bright[0].0, &bright[1].0, &bright[2].0], ["●", "●", "○"]);
    });
}

#[test]
fn a_nested_one_that_ended_lingers_only_beside_its_parent() {
    let mut nested = done("helper", 2, 69_000);
    nested["depth"] = json!(2);
    nested["parentId"] = json!("scout");
    let mut listed = Listed::new(json!({
        "subagents": [run("scout", 1, "thinking")], "others": [nested]}));
    let rows = listed.rows(None, 0);
    assert_eq!(rows, ["main", "└ ● scout  Thinking"], "nor is it counted");
    let rows = listed.rows(Some("scout"), 0);
    assert!(rows[2].starts_with("  └ ✓ helper") || rows[2].starts_with("└ ✓ helper"));
    assert_eq!(listed.rows(Some("scout"), 4_000).len(), 2);
}

#[test]
fn a_nested_one_rests_while_it_waits_for_the_model() {
    crate::theme::with_test_palette("tide", || {
        let mut waits = below("waits", "gone", 2);
        waits["activity"]["word"] = json!("waiting");
        let mut listed = Listed::new(json!({"others": [waits, below("works", "gone", 2)]}));
        assert_eq!(
            listed.rows(None, 0),
            ["main", "├ ● waits  Waiting", "└ ● works  Running"]
        );
        let (list, work, now) = (&mut listed.list, &listed.work, listed.now);
        let mut dots = |bright: bool| {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 4)).unwrap();
            terminal
                .draw(|frame| {
                    list.render(frame, frame.area(), work, false, Some((bright, now)), now);
                })
                .unwrap();
            [2, 3].map(|row| terminal.backend().buffer()[(4, row)].fg)
        };
        let (bright, dim) = (dots(true), dots(false));
        assert_eq!(bright[0], dim[0]);
        assert_ne!(bright[1], dim[1]);
    });
}

/// `agent 1` has ended, and is on screen if `open`.
fn ended(open: bool) -> App {
    let mut app = if open {
        viewing(1, 1)
    } else {
        agents_app(1, 0)
    };
    let mut agent = done("child-1", 0, 71_000);
    agent["label"] = json!("agent 1");
    let counts = json!({"workflows": 0, "subagents": 0, "jobs": 0});
    let facts = json!({"sessionId": "s1", "revision": 2, "now": 72_000, "available": true,
        "capabilities": {"subagents": true, "conversations": true, "message": true},
        "counts": counts, "activity": true, "others": [agent]});
    let changed = crate::work::model::notification("work/changed", &facts, "s1");
    app.apply(Update::Work(changed.unwrap()));
    app.tick(Instant::now() + Duration::from_secs(10));
    let call = work_calls(&mut app).pop().expect("a read");
    let read = crate::work::model::complete(call, &facts, None, "s1");
    app.apply(Update::Work(read.unwrap()));
    screen_rows(&mut app, 100, 24);
    app
}

#[test]
fn x_once_removes_one_that_ended_and_leaves_its_conversation() {
    for open in [false, true] {
        let mut app = ended(open);
        assert!(
            screen_rows(&mut app, 100, 24)
                .concat()
                .contains("✓ agent 1")
        );
        press(&mut app, KeyCode::Down);
        let footer = screen_rows(&mut app, 100, 24).concat();
        assert!(footer.contains("x remove"), "{footer}");
        assert_eq!(press(&mut app, KeyCode::Char('x')), None);
        assert!(!app.viewing());
        let all = screen_rows(&mut app, 100, 24).concat();
        assert!(!all.contains("agent 1"), "{all}");
        type_text(&mut app, "next");
        assert_eq!(app.draft.text(), "next", "the prompt has the keyboard");
    }
}

#[test]
fn one_that_is_not_listed_wakes_nothing_when_its_time_is_over() {
    let mut nested = done("helper", 2, 69_000);
    nested["depth"] = json!(2);
    nested["parentId"] = json!("scout");
    let mut listed = Listed::new(json!({
        "subagents": [run("scout", 1, "thinking")], "others": [nested]}));
    listed.rows(None, 0);
    assert_eq!(listed.list.deadline(), None);
    listed.rows(Some("scout"), 0);
    assert!(listed.list.deadline().is_some());
}

#[test]
fn another_session_takes_the_file_lookup_away() {
    let mut app = agents_app(1, 0);
    type_text(&mut app, "@src");
    let asked = app.files.last_id;
    assert!(app.files.pending.is_some());
    app.files.dismissed = Some(0);
    app.files.completing = true;
    app.apply(Update::SessionChanged {
        session: "s2".into(),
        resumed: false,
    });
    let files = &app.files;
    assert!(files.pending.is_none() && files.dismissed.is_none() && !files.completing);
    assert_eq!(files.last_id, asked);
}

#[test]
fn the_prompts_border_invents_no_way_to_a_subagent_it_does_not_know() {
    let mut app = viewing(1, 0);
    let border = |app: &mut App, width: u16| {
        let rows = screen_rows(app, width, 24);
        rows.into_iter().find(|row| row.starts_with('╭')).unwrap()
    };
    assert!(border(&mut app, 100).contains("╭ main › agent 1 "));
    assert!(border(&mut app, 17).contains("… › agent 1"));
    app.agent_list.clear();
    let border = border(&mut app, 100);
    assert!(border.contains("╭ agent 1 "), "{border}");
}

#[test]
fn a_subagent_being_stopped_says_so_unless_harness_refuses() {
    let mut app = agents_app(1, 0);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char('x'));
    release(&mut app, 'x');
    let Some(Effect::Control(Control::Work(WorkCall::Interrupt { request_id, .. }))) =
        press(&mut app, KeyCode::Char('x'))
    else {
        panic!("not stopped");
    };
    let row = |app: &mut App| screen_rows(app, 100, 24)[23].clone();
    assert!(row(&mut app).contains("● agent 1  Stopping"));
    answer(&mut app, request_id, ActionStatus::Failed, None);
    assert!(row(&mut app).contains("Reading"), "{}", row(&mut app));
}

#[test]
fn a_prompt_without_an_id_settles_only_an_unconfirmed_message() {
    let mut app = viewing(1, 0);
    type_text(&mut app, "go on");
    let (request, ..) = sent(press(&mut app, KeyCode::Enter));
    let mut read = told("", "go on");
    read["event"]["data"].as_object_mut().unwrap().remove("id");
    conversation(&mut app, "child-1", "work/conversation-event", read.clone());
    assert_eq!(app.waiting().count(), 1, "its answer is still due");
    answer(&mut app, request, ActionStatus::Uncertain, None);
    assert_eq!(app.waiting().count(), 0, "the log showed it already");
    type_text(&mut app, "go on");
    let (request, ..) = sent(press(&mut app, KeyCode::Enter));
    answer(&mut app, request, ActionStatus::Uncertain, None);
    assert_eq!(app.waiting().count(), 1);
    conversation(&mut app, "child-1", "work/conversation-event", read);
    assert_eq!(app.waiting().count(), 0);
}

#[test]
fn a_nested_one_shows_for_how_long_it_runs() {
    let mut nested = below("helper", "scout", 2);
    nested["startedAt"] = json!(30_000);
    let mut listed = Listed::new(json!({
        "subagents": [run("scout", 1, "thinking")], "others": [nested]}));
    listed.rows(Some("scout"), 0);
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 5)).unwrap();
    let (list, work, now) = (&mut listed.list, &listed.work, listed.now);
    terminal
        .draw(|frame| {
            list.render(frame, frame.area(), work, false, None, now);
        })
        .unwrap();
    let screen = terminal.backend().to_string();
    let row = screen.lines().find(|line| line.contains("helper")).unwrap();
    assert!(row.contains("40s"), "{row}");
}

#[test]
fn x_removes_any_row_that_only_the_open_conversation_keeps() {
    let old = json!({"id": "old", "label": "old", "depth": 1, "running": false});
    let mut listed = Listed::new(json!({
        "subagents": [run("scout", 1, "thinking")], "others": [old],
        "workflows": [{"id": "w", "label": "audit", "startedAt": 3, "state": "running",
            "membersStarted": 1, "membersActive": 1, "membersExecuting": 1,
            "members": [{"seq": 1, "label": "reader", "childId": "reader",
                "outcome": "completed"}]}]}));
    for id in ["reader", "old", "unlisted"] {
        assert!(
            listed
                .rows(Some(id), 0)
                .concat()
                .contains(&format!("✓ {id}"))
                || listed
                    .rows(Some(id), 0)
                    .concat()
                    .contains(&format!("○ {id}"))
        );
        listed.list.focus();
        let (_, name, stop) = listed.list.selected_stop().unwrap();
        assert_eq!((name, stop), (id, &Ok(crate::work::list::Stop::Dismiss)));
        assert!(!listed.rows(None, 0).concat().contains(id));
    }
}

#[test]
fn a_refused_stop_leaves_another_that_was_accepted_alone() {
    let mut app = agents_app(2, 0);
    press(&mut app, KeyCode::Down);
    for status in [ActionStatus::Requested, ActionStatus::Failed] {
        press(&mut app, KeyCode::Char('x'));
        release(&mut app, 'x');
        let Some(Effect::Control(Control::Work(WorkCall::Interrupt { request_id, .. }))) =
            press(&mut app, KeyCode::Char('x'))
        else {
            panic!("not stopped");
        };
        release(&mut app, 'x');
        answer(&mut app, request_id, status, None);
        press(&mut app, KeyCode::Down);
    }
    let rows = screen_rows(&mut app, 100, 24).concat();
    assert!(rows.contains("agent 1  Stopping"), "{rows}");
    assert!(!rows.contains("agent 2  Stopping"), "{rows}");
}

#[test]
fn x_removes_a_finished_workflow_agent_above_the_open_conversation() {
    let mut listed = Listed::new(json!({
        "others": [below("helper", "reader", 2)],
        "workflows": [{"id": "w", "label": "audit", "startedAt": 3, "state": "running",
            "membersStarted": 1, "membersActive": 0, "membersExecuting": 0,
            "members": [{"seq": 1, "label": "reader", "childId": "reader",
                "outcome": "completed"}]}]}));
    let rows = listed.rows(Some("helper"), 0);
    assert!(rows[2].contains("✓ reader") && rows[3].contains("● helper"));
    listed.list.focus();
    listed.list.step(false);
    let (key, _, stop) = listed.list.selected_stop().unwrap();
    assert_eq!(
        (key, stop),
        ("member:w:1", &Ok(crate::work::list::Stop::Dismiss))
    );
    listed.list.dismiss("member:w:1");
    let rows = listed.rows(Some("helper"), 0);
    assert_eq!(rows.len(), 3, "{rows:#?}");
    assert!(rows[1].contains("audit") && !rows[1].contains("(+"));
    assert!(rows[2].contains("● helper"), "it goes on after it");
    // Opened again, it is listed.
    assert!(listed.rows(Some("reader"), 0).concat().contains("✓ reader"));
}
