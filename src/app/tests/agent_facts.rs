//! The title, the footer, the dialogs and the model of the subagent on screen.

use super::{
    agents::{answer, conversation, said, sent, toast},
    *,
};
use crate::work::model::{ActionStatus, WorkEvent};
use serde_json::{Value, json};

/// What the app asked Harness about subagents, oldest first.
fn calls(app: &mut App) -> Vec<WorkCall> {
    let effects = app.take_effects().into_iter();
    effects
        .filter_map(|effect| match effect {
            Effect::Control(Control::Work(
                call @ (WorkCall::Facts { .. } | WorkCall::SelectModel { .. }),
            )) => Some(call),
            Effect::Control(Control::SelectModel { .. } | Control::SessionInfo { .. }) => {
                panic!("the main agent was asked: {effect:?}")
            }
            _ => None,
        })
        .collect()
}

fn call(app: &mut App) -> WorkCall {
    let mut calls = calls(app);
    assert_eq!(calls.len(), 1, "{calls:?}");
    calls.remove(0)
}

fn facts(model: &str, effort: &str) -> Value {
    json!({"sessionId": "s1",
        "current": {"provider": "acme", "model": model, "reasoningEffort": effort},
        "model": {"contextWindow": 200_000, "efforts": [
            {"id": "low", "name": "Low"}, {"id": "high", "name": "High"}]},
        "tokenUsage": {"uncachedInputTokens": 1_000, "cacheReadTokens": 3_000,
            "cacheWriteTokens": 0, "outputTokens": 77},
        "contextPressure": {"projectedTokens": 50_000, "pressureTokens": 50_000,
            "contextWindow": 200_000},
        "requestWindow": 200_000,
        "permissions": {"currentValue": "custom"},
        "workingDirectory": "/srv/child", "todos": []})
}

fn reply(app: &mut App, call: WorkCall, value: &Value) {
    let event = crate::work::model::complete(call, value, None, "s1").expect("an answer");
    app.apply(Update::Work(event));
}

fn requested(app: &mut App, call: &WorkCall) {
    let request_id = call.request_id().unwrap();
    answer(app, request_id, ActionStatus::Requested, None);
}

fn main_runs_on(app: &mut App, route: &str, effort: Option<String>) {
    app.apply(Update::Model(route.into()));
    app.apply(Update::Effort(effort));
}

/// A subagent on `acme/small` at low effort; the main agent is on `main/big`.
fn known() -> App {
    let mut app = agents_app(2, 0);
    main_runs_on(&mut app, "main/big", Some("medium".into()));
    app.permission = "workspace-write".into();
    app.info.cwd = "/srv/main".into();
    app.usage = (5_000, 999);
    app.set_cache_meter(true);
    app.take_effects();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let read = call(&mut app);
    reply(&mut app, read, &facts("small", "low"));
    app
}

fn all(app: &mut App) -> String {
    screen_rows(app, 160, 24).join("\n")
}

fn shift_tab(app: &mut App) {
    assert_eq!(press(app, KeyCode::BackTab), None);
}

#[test]
fn the_title_and_the_footer_are_the_subagents_until_esc() {
    let mut app = known();
    let shown = all(&mut app);
    for text in [
        "acme/small · low",
        "/srv/child",
        "access set at start",
        "↑4.0k ↓77",
        "CH75.0%",
        "(25%)",
    ] {
        assert!(shown.contains(text), "{text}: {shown}");
    }
    for text in ["main/big", "/srv/main", "workspace-write", "999"] {
        assert!(!shown.contains(text), "{text}: {shown}");
    }
    // What changes for the main agent meanwhile is there on return.
    main_runs_on(&mut app, "main/bigger", Some("high".into()));
    assert!(all(&mut app).contains("acme/small · low"));
    press(&mut app, KeyCode::Esc);
    let shown = all(&mut app);
    for text in [
        "main/bigger · high",
        "/srv/main",
        "workspace-write",
        "↑5.0k",
    ] {
        assert!(shown.contains(text), "{text}: {shown}");
    }
    assert!(!shown.contains("acme/") && !shown.contains("/srv/child"));
}

#[test]
fn nothing_of_the_main_agent_shows_while_the_facts_are_read() {
    let mut app = known();
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let shown = all(&mut app);
    for text in ["main/big", "acme/small", "/srv/", "workspace-write", "↓"] {
        assert!(!shown.contains(text), "{text}: {shown}");
    }
}

#[test]
fn a_step_reads_the_facts_again_and_only_one_read_is_out() {
    let mut app = known();
    let step = |app: &mut App| {
        conversation(app, "child-1", "work/conversation-event", said("on it"));
    };
    step(&mut app);
    let read = call(&mut app);
    assert!(matches!(
        read,
        WorkCall::Facts {
            include_model: false,
            ..
        }
    ));
    step(&mut app);
    step(&mut app);
    assert!(calls(&mut app).is_empty());
    reply(&mut app, read, &facts("small", "low"));
    let again = call(&mut app);
    reply(&mut app, again, &facts("small", "low"));
    assert!(calls(&mut app).is_empty());
    // Text on its way asks nothing.
    let delta = json!({"kind": "text", "text": "word"});
    conversation(&mut app, "child-1", "work/conversation-stream", delta);
    assert!(calls(&mut app).is_empty());
}

#[test]
fn shift_tab_changes_only_the_subagents_effort() {
    let mut app = known();
    shift_tab(&mut app);
    shift_tab(&mut app);
    let read = call(&mut app);
    reply(&mut app, read, &facts("small", "low"));
    let choice = call(&mut app);
    let WorkCall::SelectModel {
        child_id,
        provider,
        model,
        effort,
        ..
    } = &choice
    else {
        panic!("{choice:?}")
    };
    assert_eq!(
        (child_id.as_str(), provider.as_str(), model.as_str()),
        ("child-1", "acme", "small")
    );
    assert_eq!(effort.as_deref(), Some("high"));
    shift_tab(&mut app);
    assert!(calls(&mut app).is_empty(), "one change at a time");
    // It neither holds the main agent's prompt nor counts as its change.
    assert_eq!(app.model_change, ModelChange::Stable);
    type_text(&mut app, "wait");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.shown_draft().text(), "wait", "it could run at low");
    requested(&mut app, &choice);
    let read = call(&mut app);
    reply(&mut app, read, &facts("small", "high"));
    assert_eq!(toast(&app), "Reasoning: high");
    assert!(app.shown().flashing && app.reasoning_flash.is_none());
    assert!(all(&mut app).contains("acme/small · high"));
    let later = Instant::now() + Duration::from_secs(2);
    assert!(app.deadline(later).is_some_and(|at| at <= later));
    app.tick(later);
    assert!(!app.shown().flashing);
    assert_eq!(app.effort.as_deref(), Some("medium"));
}

#[test]
fn a_refused_choice_says_whose_it_was_also_after_leaving() {
    for leave in [false, true] {
        let mut app = known();
        shift_tab(&mut app);
        let read = call(&mut app);
        reply(&mut app, read, &facts("small", "low"));
        let choice = call(&mut app);
        if leave {
            press(&mut app, KeyCode::Esc);
            app.take_effects();
        }
        let request_id = choice.request_id().unwrap();
        answer(&mut app, request_id, ActionStatus::Failed, None);
        assert!(
            toast(&app).starts_with("agent 1: reasoning not changed"),
            "{}",
            toast(&app)
        );
        assert_eq!(calls(&mut app).len(), usize::from(!leave));
        assert!(!app.agent_changing().is_some());
        assert_eq!(app.effort.as_deref(), Some("medium"));
    }
}

#[test]
fn answers_for_a_subagent_that_was_left_reach_neither_another_nor_main() {
    let mut app = known();
    shift_tab(&mut app);
    let read = call(&mut app);
    press(&mut app, KeyCode::Esc);
    app.open_agent("subagent:run-2", Instant::now());
    app.take_effects();
    reply(&mut app, read, &facts("small", "low"));
    assert!(calls(&mut app).is_empty(), "no effort is chosen any more");
    assert!(!all(&mut app).contains("acme/small"));
}

#[test]
fn an_older_answer_does_not_undo_a_newer_one() {
    let mut app = known();
    let step = said("on it");
    conversation(&mut app, "child-1", "work/conversation-event", step);
    let old = call(&mut app);
    type_text(&mut app, "/context");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let new = call(&mut app);
    reply(&mut app, new, &facts("large", "high"));
    reply(&mut app, old, &facts("small", "low"));
    assert_eq!(app.shown().model, "acme/large");
}

#[test]
fn the_reasoning_picker_survives_a_change_of_the_main_agents_model() {
    let mut app = known();
    type_text(&mut app, "/reasoning");
    press(&mut app, KeyCode::Enter);
    let read = call(&mut app);
    reply(&mut app, read, &facts("small", "low"));
    assert!(all(&mut app).contains("Reasoning effort"));
    main_runs_on(&mut app, "main/other", None);
    assert!(app.modal.is_some());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let choice = call(&mut app);
    assert!(
        matches!(&choice, WorkCall::SelectModel { child_id, model, effort: Some(effort), .. }
            if child_id == "child-1" && model == "small" && effort == "high"),
        "{choice:?}"
    );
}

#[test]
fn the_main_agents_late_picker_does_not_open_over_a_subagent() {
    let mut app = known();
    press(&mut app, KeyCode::Esc);
    type_text(&mut app, "/reasoning");
    let Some(Effect::Control(Control::SessionInfo { request_id, .. })) =
        press(&mut app, KeyCode::Enter)
    else {
        panic!("a read of the main agent")
    };
    app.open_agent("subagent:run-1", Instant::now());
    let mut info = crate::sdk::session_info(&facts("big", "low"));
    info.route = Some("main/big".into());
    app.apply(Update::SessionInfo {
        request_id,
        result: Ok(Box::new(info)),
    });
    assert!(app.viewing() && app.modal.is_none());
}

#[test]
fn an_approval_closes_the_picker_and_no_late_one_opens_over_it() {
    let mut app = known();
    type_text(&mut app, "/reasoning");
    press(&mut app, KeyCode::Enter);
    let read = call(&mut app);
    app.apply(Update::Approval(crate::transport::Approval {
        ticket: 7,
        tool: "bash".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    reply(&mut app, read, &facts("small", "low"));
    assert!(app.modal.is_none() && app.approval_active());
    assert!(!all(&mut app).contains("acme/small"));
}

#[test]
fn the_model_picker_marks_and_changes_the_subagents_model() {
    let mut app = known();
    type_text(&mut app, "/model");
    press(&mut app, KeyCode::Enter);
    app.apply(Update::Models(crate::transport::Catalog::Ready(vec![
        ProviderModels {
            provider: "acme".into(),
            models: vec![
                ("small".into(), "small".into()),
                ("tiny".into(), "tiny".into()),
            ],
            error: None,
        },
    ])));
    let shown = all(&mut app);
    let row = shown.lines().find(|row| row.contains("current"));
    assert!(row.is_some_and(|row| row.contains("acme/small")), "{shown}");
    app.take_effects();
    type_text(&mut app, "tiny");
    press(&mut app, KeyCode::Enter);
    let choice = call(&mut app);
    assert!(
        matches!(&choice, WorkCall::SelectModel { model, effort: None, .. } if model == "tiny")
    );
    requested(&mut app, &choice);
    let read = call(&mut app);
    let mut tiny = facts("tiny", "low");
    tiny["model"]["contextWindow"] = json!(64_000);
    reply(&mut app, read, &tiny);
    assert!(
        toast(&app).contains("acme/tiny") && toast(&app).contains("smaller context"),
        "{}",
        toast(&app)
    );
    assert_eq!(app.info.model, "main/big");
}

#[test]
fn a_dashboard_is_about_the_agent_it_was_opened_for() {
    use crate::mouse::{Chip, Target};
    let mut app = known();
    app.on_page(|app| app.click(Target::Open(Chip::Context), Instant::now()));
    let read = call(&mut app);
    let mut fuller = facts("small", "low");
    fuller["contextPressure"]["projectedTokens"] = json!(100_000);
    // The main agent's model changes, which closes only its own dialog.
    main_runs_on(&mut app, "main/other", None);
    reply(&mut app, read, &fuller);
    assert!(all(&mut app).contains("(50%)"));
    press(&mut app, KeyCode::Esc);
    assert!(app.viewing() && app.modal.is_none(), "Esc closes it first");
    app.on_page(|app| app.click(Target::Open(Chip::Usage), Instant::now()));
    let read = call(&mut app);
    reply(&mut app, read, &facts("small", "low"));
    assert!(all(&mut app).contains("output 77"));
    press(&mut app, KeyCode::Esc);
    app.on_page(|app| app.click(Target::Open(Chip::Cache), Instant::now()));
    // The session goes away, and the dialog with it.
    app.reset_work();
    assert!(app.modal.is_none() && !app.viewing());
}

/// Enter with a message that must stay in the prompt.
fn message_waits(app: &mut App) {
    assert_eq!(press(app, KeyCode::Enter), None);
    assert_eq!(app.shown_draft().text(), "wait");
    let sent = app.take_effects();
    assert!(sent.is_empty(), "{sent:?}");
}

#[test]
fn a_message_waits_from_the_key_until_the_change_is_seen() {
    let mut app = known();
    type_text(&mut app, "wait");
    shift_tab(&mut app);
    let read = call(&mut app);
    message_waits(&mut app);
    reply(&mut app, read, &facts("small", "low"));
    let choice = call(&mut app);
    message_waits(&mut app);
    requested(&mut app, &choice);
    let read = call(&mut app);
    message_waits(&mut app);
    reply(&mut app, read, &facts("small", "high"));
    let (_, child, text) = sent(press(&mut app, KeyCode::Enter));
    assert_eq!((child.as_str(), text.as_str()), ("child-1", "wait"));
}

#[test]
fn a_failed_read_lets_messages_go_again() {
    for confirming in [false, true] {
        let mut app = known();
        shift_tab(&mut app);
        let mut read = call(&mut app);
        if confirming {
            reply(&mut app, read, &facts("small", "low"));
            let choice = call(&mut app);
            requested(&mut app, &choice);
            read = call(&mut app);
        }
        app.apply(Update::Work(WorkEvent::Facts {
            session: "s1".into(),
            child_id: "child-1".into(),
            request_id: read.request_id().unwrap(),
            result: Err("timed out".into()),
        }));
        assert!(app.agent_changing().is_none());
        assert!(toast(&app).contains("timed out"), "{}", toast(&app));
        assert!(!app.shown().flashing);
    }
}

#[test]
fn an_explicit_model_replaces_a_cycle_that_is_still_reading() {
    let mut app = known();
    shift_tab(&mut app);
    let cycle = call(&mut app);
    type_text(&mut app, "/model acme/large");
    press(&mut app, KeyCode::Enter);
    let choice = call(&mut app);
    assert!(matches!(&choice, WorkCall::SelectModel { model, .. } if model == "large"));
    // Before the choice is answered, and after it is in force.
    reply(&mut app, cycle.clone(), &facts("small", "low"));
    assert!(calls(&mut app).is_empty());
    requested(&mut app, &choice);
    let read = call(&mut app);
    reply(&mut app, read, &facts("large", "low"));
    reply(&mut app, cycle, &facts("small", "low"));
    assert!(calls(&mut app).is_empty());
    assert_eq!(app.shown().model, "acme/large");
}

#[test]
fn an_overtaken_cycle_reads_again_before_it_chooses() {
    let mut app = known();
    shift_tab(&mut app);
    let cycle = call(&mut app);
    let step = said("on it");
    conversation(&mut app, "child-1", "work/conversation-event", step);
    let newer = call(&mut app);
    reply(&mut app, newer, &facts("large", "high"));
    reply(&mut app, cycle, &facts("small", "low"));
    let again = call(&mut app);
    assert!(matches!(again, WorkCall::Facts { .. }), "{again:?}");
    reply(&mut app, again, &facts("large", "high"));
    let choice = call(&mut app);
    assert!(
        matches!(&choice, WorkCall::SelectModel { model, .. } if model == "large"),
        "{choice:?}"
    );
}

#[test]
fn a_choice_that_is_not_in_force_is_not_announced() {
    let mut app = known();
    shift_tab(&mut app);
    let read = call(&mut app);
    reply(&mut app, read, &facts("small", "low"));
    let choice = call(&mut app);
    requested(&mut app, &choice);
    let read = call(&mut app);
    reply(&mut app, read, &facts("small", "low"));
    assert_eq!(
        toast(&app),
        "agent 1: reasoning not changed · it runs on acme/small · low"
    );
    assert!(!app.shown().flashing && app.agent_changing().is_none());
}

/// Chooses `acme/<model>`, and has Harness take it; the read that confirms it.
fn choose(app: &mut App, model: &str) -> WorkCall {
    type_text(app, &format!("/model acme/{model}"));
    press(app, KeyCode::Enter);
    let choice = call(app);
    requested(app, &choice);
    call(app)
}

fn holding(model: &str, window: u64) -> Value {
    let mut facts = facts(model, "low");
    facts["model"]["contextWindow"] = json!(window);
    // No request on the new model yet, so nothing measures against it.
    facts["contextPressure"]["contextWindow"] = Value::Null;
    facts
}

fn reopen(app: &mut App) {
    press(app, KeyCode::Esc);
    assert!(!app.viewing());
    app.open_agent("subagent:run-1", Instant::now());
}

#[test]
fn a_smaller_context_is_one_smaller_than_that_of_the_last_request() {
    // Its last request was on 200k.
    let mut app = known();
    for (model, window, warns) in [
        ("mid", 128_000, true),
        ("tiny", 64_000, true),
        ("mid", 128_000, true),
        ("wide", 200_000, false),
    ] {
        let read = choose(&mut app, model);
        reply(&mut app, read, &holding(model, window));
        let said = toast(&app).to_owned();
        assert_eq!(said.contains("smaller context"), warns, "{model}: {said}");
        // Nothing read before is needed for it: not even the opening read.
        reopen(&mut app);
        app.take_effects();
    }
}

#[test]
fn a_message_waits_also_after_leaving_and_reopening() {
    for acknowledged_before in [true, false] {
        let mut app = known();
        type_text(&mut app, "/model acme/large");
        press(&mut app, KeyCode::Enter);
        let choice = call(&mut app);
        if acknowledged_before {
            requested(&mut app, &choice);
        }
        press(&mut app, KeyCode::Esc);
        if !acknowledged_before {
            requested(&mut app, &choice);
        }
        let confirm = call(&mut app);
        app.open_agent("subagent:run-1", Instant::now());
        app.take_effects();
        type_text(&mut app, "wait");
        message_waits(&mut app);
        reply(&mut app, confirm, &facts("large", "low"));
        assert_eq!(toast(&app), "Model: acme/large");
        assert_eq!(app.shown().model, "acme/large");
        let (_, child, _) = sent(press(&mut app, KeyCode::Enter));
        assert_eq!(child, "child-1");
    }
}

#[test]
fn a_reopened_conversation_can_overtake_the_confirming_read() {
    let mut app = known();
    let confirm = choose(&mut app, "large");
    reopen(&mut app);
    let opening = call(&mut app);
    reply(&mut app, opening, &facts("large", "low"));
    reply(&mut app, confirm, &facts("small", "low"));
    assert_eq!(app.shown().model, "acme/large");
    type_text(&mut app, "wait");
    assert!(app.agent_changing().is_some());
    let again = call(&mut app);
    message_waits(&mut app);
    reply(&mut app, again, &facts("large", "low"));
    assert_eq!(toast(&app), "Model: acme/large");
    assert!(app.agent_changing().is_none());
}

#[test]
fn an_overtaken_answer_confirms_nothing_after_leaving_either() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Newer {
        ThenLeave,
        AfterLeaving,
        AfterReopening,
    }
    for order in [Newer::ThenLeave, Newer::AfterLeaving, Newer::AfterReopening] {
        let mut app = known();
        let confirm = choose(&mut app, "large");
        let step = said("on it");
        conversation(&mut app, "child-1", "work/conversation-event", step);
        let newer = call(&mut app);
        let newer = |app: &mut App| reply(app, newer, &facts("small", "low"));
        if order == Newer::ThenLeave {
            newer(&mut app);
            press(&mut app, KeyCode::Esc);
        } else {
            press(&mut app, KeyCode::Esc);
            if order == Newer::AfterReopening {
                app.open_agent("subagent:run-1", Instant::now());
            }
            newer(&mut app);
        }
        app.take_effects();
        let before = toast(&app).to_owned();
        reply(&mut app, confirm, &facts("large", "low"));
        assert_eq!(toast(&app), before, "{order:?}: nothing is known yet");
        let again = call(&mut app);
        reply(&mut app, again, &facts("small", "low"));
        assert_eq!(
            toast(&app),
            "agent 1: model not changed · it runs on acme/small · low",
            "{order:?}"
        );
        assert!(calls(&mut app).is_empty(), "{order:?}");
    }
}

#[test]
fn a_default_is_not_confirmed_when_the_model_could_not_be_read() {
    for (effort, said) in [
        (json!("high"), "agent 1: model not confirmed"),
        // Without any effort it is the default, whatever that is.
        (Value::Null, "Model: acme/other"),
    ] {
        let mut app = known();
        let read = choose(&mut app, "other default");
        let mut other = facts("other", "low");
        other["current"]["reasoningEffort"] = effort;
        other["model"] = Value::Null;
        reply(&mut app, read, &other);
        assert!(toast(&app).starts_with(said), "{}", toast(&app));
        assert!(app.agent_changing().is_none());
    }
}

#[test]
fn facts_leave_the_list_as_it_is() {
    let mut app = known();
    let step = said("on it");
    conversation(&mut app, "child-1", "work/conversation-event", step);
    let read = call(&mut app);
    // Making the list again would fill it.
    app.agent_list.clear();
    let wanted = |app: &App| app.agent_list.wants(Default::default());
    reply(&mut app, read, &facts("small", "low"));
    assert!(!wanted(&app));
    app.sync_work(Instant::now());
    assert!(wanted(&app));
}

#[test]
fn a_change_is_confirmed_while_another_conversation_is_open() {
    let mut app = known();
    let confirm = choose(&mut app, "large");
    press(&mut app, KeyCode::Esc);
    app.open_agent("subagent:run-2", Instant::now());
    app.take_effects();
    assert!(app.agent_changing().is_none(), "only its own messages wait");
    reply(&mut app, confirm, &facts("large", "low"));
    assert_eq!(toast(&app), "agent 1: Model: acme/large");
    assert_eq!(app.shown().model, "", "it is not about this one");
    shift_tab(&mut app);
    assert!(matches!(call(&mut app), WorkCall::Facts { .. }));
}

#[test]
fn the_watch_stays_until_a_change_is_confirmed() {
    let mut app = known();
    let confirm = choose(&mut app, "large");
    // Nothing is left to show: only the change needs Harness's answer.
    app.show_agent_list(false);
    app.close_agent_view(Instant::now());
    let stops = |app: &mut App| {
        app.take_effects().iter().any(|effect| {
            matches!(
                effect,
                Effect::Control(Control::Work(WorkCall::Watch { active: false }))
            )
        })
    };
    assert!(!stops(&mut app));
    reply(&mut app, confirm, &facts("large", "low"));
    assert!(stops(&mut app));
}

#[test]
fn the_default_effort_is_checked_against_the_one_the_model_names() {
    for (named, effort, taken) in [
        (Some("low"), "low", true),
        (Some("low"), "high", false),
        // Harness chose it for the new model, which names none.
        (None, "high", true),
    ] {
        let mut app = known();
        let read = choose(&mut app, "other default");
        let mut other = facts("other", effort);
        other["model"]["defaultEffort"] = json!(named);
        reply(&mut app, read, &other);
        let said = toast(&app).to_owned();
        assert_eq!(said == "Model: acme/other", taken, "{said}");
        assert_eq!(said.contains("not changed"), !taken, "{said}");
    }
}

#[test]
fn an_inspection_goes_with_the_conversation_it_is_about() {
    for command in ["/usage", "/todos", "/session"] {
        for answered in [false, true] {
            let mut app = known();
            type_text(&mut app, command);
            press(&mut app, KeyCode::Enter);
            let read = call(&mut app);
            if answered {
                reply(&mut app, read, &facts("small", "low"));
            }
            assert!(app.modal.is_some(), "{command}");
            app.reset_work();
            assert!(app.modal.is_none() && !app.viewing(), "{command}");
        }
    }
}

#[test]
fn the_picker_compares_routes_as_harness_spells_them() {
    let mut app = known();
    let odd = "sma\u{202e}ll";
    let step = said("on it");
    conversation(&mut app, "child-1", "work/conversation-event", step);
    let read = call(&mut app);
    reply(&mut app, read, &facts(odd, "low"));
    assert_ne!(app.shown().model, format!("acme/{odd}"));
    app.models = vec![ProviderModels {
        provider: "acme".into(),
        models: vec![(odd.into(), "odd".into())],
        error: None,
    }];
    type_text(&mut app, "/model");
    press(&mut app, KeyCode::Enter);
    let shown = all(&mut app);
    assert!(shown.contains("current"), "{shown}");
}
