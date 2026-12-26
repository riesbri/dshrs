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
    assert!(all.contains("Message agent 1"), "{rows:#?}");
    assert!(rows[22].contains("• agent 1"), "{rows:#?}");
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
    assert!(rows.concat().contains("• agent 1"), "{rows:#?}");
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
    assert!(all.contains("finding 0") && !all.contains("• main"));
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
    assert!(!all.contains("finding 0") && !all.contains("Message agent"));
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
