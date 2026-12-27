//! A subagent's conversation in place of the main one, opened from the list
//! under the prompt or from `/work`.

use super::*;
use crate::work::{conversation::ConversationUpdate, model::ActionStatus};
use serde_json::{Value, json};

fn conversation(app: &mut App, child: &str, method: &str, mut params: Value) {
    params["sessionId"] = json!("s1");
    params["childId"] = json!(child);
    let event = crate::work::model::notification(method, &params, "s1").expect("an update");
    app.apply(Update::Work(event));
}

fn told(id: &str, text: &str) -> Value {
    json!({"event": {"type": "user/message",
        "data": {"id": id, "content": [{"type": "text", "text": text}]}}})
}

fn said(text: &str) -> Value {
    json!({"event": {"type": "assistant/message",
        "data": {"message": {"content": [{"type": "text", "text": text}]}}}})
}

/// `agent 1` of `count` is on screen, running, with `replies` so far.
fn viewing(count: usize, replies: usize) -> App {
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

fn sent(effect: Option<Effect>) -> (u64, String, String) {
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

fn answer(app: &mut App, request_id: u64, status: ActionStatus, message_id: Option<&str>) {
    app.apply(Update::Work(crate::work::model::WorkEvent::Action {
        session: "s1".into(),
        request_id,
        status,
        message: "the subagent is gone".into(),
        message_id: message_id.map(str::to_owned),
    }));
}

fn toast(app: &App) -> String {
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
fn the_models_name_shows_and_its_footer_items_are_the_main_agents() {
    let mut app = viewing(1, 0);
    let opened = json!({"events": [], "running": true,
        "route": {"provider": "deepseek", "model": "v4", "reasoningEffort": "high"}});
    conversation(&mut app, "child-1", "work/conversation", opened);
    let rows = screen_rows(&mut app, 100, 24);
    assert_eq!(rows[0].trim(), "◈ Subagent agent 1", "the prompt has it");
    let border = rows.iter().find(|row| row.contains("main › agent 1"));
    assert!(border.unwrap().contains("deepseek/v4 · high"), "{rows:#?}");
    use crate::mouse::{Chip, Target};
    for chip in [
        Chip::Model,
        Chip::Reasoning,
        Chip::Permissions,
        Chip::Context,
        Chip::Cache,
    ] {
        app.toast = None;
        app.on_page(|app| app.click(Target::Open(chip), Instant::now()));
        assert!(app.modal.is_none(), "{chip:?}");
        assert!(
            toast(&app).contains("applies to the main agent"),
            "{chip:?}"
        );
    }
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
        "/help /usage /history /find /work /voice /view /thinking /diffs /theme /enter \
         /settings /quit /quit"
    );
}

#[test]
fn a_skill_is_refused_beside_a_subagent_with_the_draft_kept() {
    let mut app = viewing(1, 0);
    app.apply(Update::SkillMatches(Ok(vec![(
        "review".into(),
        "Reads a change".into(),
    )])));
    type_text(&mut app, "/review the parser");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(
        toast(&app).contains("Skills run in the main agent"),
        "{}",
        toast(&app)
    );
    assert_eq!(app.shown_draft().text(), "/review the parser");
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
            "outcome": "completed", "result": "42 passed", "startedAt": 0, "endedAt": 65_000}]});
    let call = work.tick(now).unwrap();
    work.apply(&complete(call, &value, None, "s").unwrap(), now);
    let mut list = AgentList::default();
    list.sync(&work, None, now);
    assert_eq!(list.deadline(), Some(now + Duration::from_secs(5)));
    let open = |list: &AgentList, id: &str| list.open(&format!("other-subagent:{id}")).is_some();
    assert!(open(&list, "broke") && open(&list, "halted") && open(&list, "new"));
    assert!(!open(&list, "done"), "one that finished goes sooner");
    list.sync(&work, None, now + Duration::from_secs(5));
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

#[test]
fn the_list_is_a_tree_and_counts_what_it_leaves_out() {
    use crate::work::{conversation::Target, list::AgentList, model::complete, store::WorkStore};
    let now = Instant::now();
    let mut work = WorkStore::default();
    work.refresh(now);
    let run = |id: &str| {
        json!({"id": id, "runId": id, "backend": "spawn", "label": id, "local": true,
            "startedAt": 0, "busy": true, "interruptible": true})
    };
    let below = |id: &str, parent: &str, depth: u64| json!({"id": id, "label": id, "depth": depth, "running": true, "parentId": parent});
    let value = json!({"sessionId": "s", "revision": 1, "now": 70_000, "available": true,
        "capabilities": {}, "counts": {}, "subagents": [run("scout"), run("critic")],
        "others": [below("deep", "helper", 3), below("helper", "scout", 2),
            below("orphan", "gone", 2)]});
    let call = work.tick(now).unwrap();
    work.apply(&complete(call, &value, None, "s").unwrap(), now);
    let mut list = AgentList::default();
    let mut rows = |viewed: Option<&str>| {
        let viewed = viewed.map(|id| Target {
            child_id: id.into(),
            name: id.into(),
        });
        list.sync(&work, viewed.as_ref(), now);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 7)).unwrap();
        terminal
            .draw(|frame| {
                list.render(frame, frame.area(), &work, false, None, now);
            })
            .unwrap();
        let screen = terminal.backend().to_string();
        let names = screen.lines().map(|line| {
            let line = line.trim_matches('"').trim().trim_end_matches("1m 10s");
            line.trim_end()
                .trim_end_matches("Running")
                .trim_end()
                .to_owned()
        });
        let names: Vec<String> = names.filter(|line| !line.is_empty()).collect();
        (names, list.path())
    };
    let (names, _) = rows(None);
    assert_eq!(
        names,
        ["main", "├ ● scout (+2)", "├ ● critic", "└ ● orphan"]
    );
    let (names, path) = rows(Some("helper"));
    assert_eq!(
        names,
        [
            "main",
            "├ ● scout",
            "│ └ ● helper",
            "│   └ ● deep",
            "├ ● critic",
            "↓ 1 more"
        ]
    );
    assert_eq!(path.as_deref(), Some("main › scout › helper"));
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
fn a_prompt_without_an_id_settles_only_an_unconfirmed_message() {
    let mut app = viewing(1, 0);
    type_text(&mut app, "go on");
    let (request, ..) = sent(press(&mut app, KeyCode::Enter));
    let mut read = told("", "go on");
    read["event"]["data"].as_object_mut().unwrap().remove("id");
    conversation(&mut app, "child-1", "work/conversation-event", read.clone());
    assert_eq!(app.waiting().count(), 1);
    answer(&mut app, request, ActionStatus::Uncertain, None);
    conversation(&mut app, "child-1", "work/conversation-event", read);
    assert_eq!(app.waiting().count(), 0);
}
