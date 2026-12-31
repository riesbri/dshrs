use super::live::LiveThoughtPlacement;
use super::session_info::{cache_rate, cache_usage_unavailable, cache_view, context_summary};
use super::sessions::{
    SESSION_PICKER_HINT, SESSION_REFRESH_HINT, SESSION_REFRESH_WAIT_HINT, SESSIONS_PREFETCH_IDLE,
};
use super::*;
use crate::{
    modal::{ContextView, SessionsModal},
    select,
    steer::PendingSteer,
    transcript::Toggle,
    transport::{
        Catalog, Compaction, CompactionOutcome, PermissionList, PermissionPreset,
        PermissionSelection, ProviderReadError, QueueClear, QueueRecall, RecallFailure, Secret,
        SessionEntry, SessionInfo, SessionTitle, SignInOutcome, Stream, Todo, TodoStatus, Update,
    },
    viewport::{ESCAPE_GUARD, GLIDE, Geometry, Intent},
};
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

#[test]
fn pasted_payload_is_lossless_and_recalled_atomically() {
    let mut app = app();
    let payload = "hello\r\nworld\t\u{1b}  ";
    app.paste(payload);
    assert!(matches!(app.submit(), Some(Effect::Submit(ref text)) if text == payload));
    app.apply(Update::Accepted);
    app.recall(-1);
    assert_eq!(app.draft.text(), payload);
    assert_eq!(app.draft.collapsed_pastes().len(), 1);
}

#[test]
fn pasted_single_line_commands_execute_on_deliberate_enter() {
    // A pasted command with arguments goes straight through submit(),
    // rather than the completion popup.
    let mut app = app();
    app.paste("/PlAn off");
    assert!(app.suggestions().is_empty());
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/plan off".into()))
    );

    let mut app = fresh_app();
    app.paste("/MoDeL fixture/fixture");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::SelectModel {
            route: "fixture/fixture".into(),
            effort: None,
        }))
    );
    assert!(app.draft.is_empty());

    // Support classification is still enforced after a paste.
    let mut app = fresh_app();
    app.paste("/ExPoRt log");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.draft.text(), "/ExPoRt log");
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("not supported through session/query")
    );

    let mut app = fresh_app();
    app.paste("/PlAn");
    app.paste(&"x".repeat(crate::composer::LIMIT));
    assert_eq!(app.draft.text(), "/PlAn");
}

#[test]
fn typed_command_with_a_pasted_argument_executes() {
    let mut app = app();
    type_text(&mut app, "/model ");
    app.paste("fixture/fixture");
    assert!(app.draft.has_paste());
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::SelectModel {
            route: "fixture/fixture".into(),
            effort: None,
        }))
    );
}

#[test]
fn edited_pasted_command_executes() {
    let mut app = app();
    app.paste("/pla");
    type_text(&mut app, "n");
    assert_eq!(app.draft.text(), "/plan");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/plan".into()))
    );
}

#[test]
fn paste_alone_never_submits_or_runs_a_command() {
    let mut app = app();
    app.paste("/plan");
    assert_eq!(app.take_effects(), []);
    assert!(!app.busy());
    assert_eq!(app.draft.text(), "/plan");
}

#[test]
fn command_autocomplete_works_after_a_paste() {
    let mut app = app();
    app.paste("/pl");
    assert!(app.draft.has_paste());
    assert_eq!(app.suggestions()[0].label, "/plan");
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.draft.text(), "/plan");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/plan".into()))
    );
}

#[test]
fn recalled_pasted_commands_stay_visible_and_execute() {
    let mut app = app();
    app.paste("/plan");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/plan".into()))
    );
    app.apply(Update::Accepted);
    app.recall(-1);
    assert_eq!(app.draft.text(), "/plan");
    assert!(app.draft.collapsed_pastes().is_empty());
    assert!(app.draft.has_paste());
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/plan".into()))
    );
}

#[test]
fn recalled_pasted_commands_can_be_edited_and_resubmitted() {
    let mut app = app();
    app.paste("/plan");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/plan".into()))
    );
    app.apply(Update::Accepted);
    app.recall(-1);
    type_text(&mut app, " off");
    assert_eq!(app.draft.text(), "/plan off");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/plan off".into()))
    );
}

#[test]
fn recalled_single_line_pasted_prompts_come_back_inline_and_exact() {
    let mut app = app();
    app.paste("ordinary prompt  ");
    assert!(matches!(app.submit(), Some(Effect::Submit(ref text)) if text == "ordinary prompt  "));
    app.apply(Update::Accepted);
    app.recall(-1);
    assert_eq!(app.draft.text(), "ordinary prompt  ");
    assert_eq!(app.draft.collapsed_pastes().len(), 0);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("ordinary prompt  ".into()))
    );
}

#[test]
fn editing_a_concealed_paste_into_a_command_stays_inert() {
    let mut app = app();
    assert!(app.draft.paste_collapsed("/MODE"));
    type_text(&mut app, "L fixture/fixture");
    assert_eq!(app.draft.text(), "/MODEL fixture/fixture");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("visible, single-line")
    );
}

#[test]
fn typed_multiline_command_stays_out_of_dispatch() {
    let mut app = app();
    type_text(&mut app, "/plan");
    chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    assert_eq!(app.draft.text(), "/plan\n");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.draft.text(), "/plan\n");
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("visible, single-line")
    );
}

#[test]
fn concealed_multiline_and_control_pastes_stay_out_of_command_dispatch() {
    for payload in [
        "/plan\n",
        "/plan\tnow",
        "/permissions \u{1b}[31m",
        &format!("/goal {}", "x".repeat(900)),
    ] {
        let mut app = app();
        app.paste(payload);
        assert!(!app.draft.is_visible_single_line(), "{payload:?}");
        assert!(app.take_effects().is_empty(), "{payload:?}");
        assert!(app.suggestions().is_empty(), "{payload:?}");
        assert_eq!(press(&mut app, KeyCode::Enter), None, "{payload:?}");
        assert_eq!(app.draft.text(), payload);
        assert!(
            app.toast
                .as_ref()
                .unwrap()
                .0
                .contains("visible, single-line"),
            "{payload:?}"
        );
    }
}

#[test]
fn deleted_paste_does_not_block_a_typed_command() {
    let mut app = app();
    app.paste("ordinary text");
    assert!(app.draft.has_paste());
    for _ in 0.."ordinary text".chars().count() {
        press(&mut app, KeyCode::Backspace);
    }
    assert_eq!(app.draft.text(), "");
    assert!(app.draft.has_paste());
    type_text(&mut app, "/plan");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/plan".into()))
    );
}

#[test]
fn pasted_unknown_slash_and_whitespace_remain_prompts() {
    let mut app = app();
    app.paste("/not-a-command");
    assert!(matches!(app.submit(), Some(Effect::Submit(ref text)) if text == "/not-a-command"));
    app.apply(Update::Rejected("no".into()));
    app.draft.clear();
    app.paste("   ");
    assert!(matches!(app.submit(), Some(Effect::Submit(ref text)) if text == "   "));
}

fn fresh_app() -> App {
    app()
}

fn app() -> App {
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "s1".into(),
    });
    app.apply(Update::Ready);
    // Most tests predate the footer cache rate and assert exact context
    // read counts; cache tests enable the meter explicitly.
    app.cache_meter = false;
    // Likewise for the slash menu's one skill read per session.
    app.skills.read_live = Some(true);
    app
}

fn press(app: &mut App, code: KeyCode) -> Option<Effect> {
    app.key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn chord(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Option<Effect> {
    app.key(KeyEvent::new(code, modifiers))
}

fn type_text(app: &mut App, text: &str) {
    for ch in text.chars() {
        press(app, KeyCode::Char(ch));
    }
}

#[test]
fn herdr_state_is_projected_from_existing_app_state() {
    use crate::herdr::{State, status};

    let state = |app: &App| status(app).state;
    let blocked = |app: &App| {
        let status = status(app);
        (status.state, status.message)
    };

    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "s1".into(),
    });
    // Startup is connecting, so it is not idle yet.
    assert_eq!(state(&app), State::Working);
    app.apply(Update::Ready);
    assert_eq!(state(&app), State::Idle);

    app.apply(Update::TurnStarted);
    assert_eq!(state(&app), State::Working);
    app.apply(Update::Approval(crate::transport::Approval {
        ticket: 21,
        tool: "fixture-tool".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    assert_eq!(blocked(&app), (State::Blocked, Some("Tool approval")));
    app.apply(Update::ApprovalSettled { ticket: 21 });
    assert_eq!(state(&app), State::Working);
    app.apply(Update::Running(false));
    assert_eq!(state(&app), State::Idle);

    let plan = plan_review_questions();
    app.apply(Update::Questions(plan.clone()));
    assert_eq!(blocked(&app), (State::Blocked, Some("Plan review")));
    app.apply(Update::QuestionsWithdrawn {
        request: plan.request.clone(),
    });
    assert_eq!(state(&app), State::Idle);

    let mut question = plan_review_questions();
    question.ticket = 22;
    question.request = "r2".into();
    question.items[0].plan_review = false;
    app.apply(Update::Questions(question));
    assert_eq!(blocked(&app), (State::Blocked, Some("Question")));
    app.apply(Update::QuestionsWithdrawn {
        request: "r2".into(),
    });
    assert_eq!(state(&app), State::Idle);

    app.apply(Update::Resuming);
    assert_eq!(state(&app), State::Working);
    app.apply(Update::ResumeFailed("fixture failure".into()));
    assert_eq!(state(&app), State::Idle);

    app.apply(Update::Stream(Stream::Start));
    assert_eq!(state(&app), State::Working);
    app.apply(Update::Stream(Stream::Clear));
    assert_eq!(state(&app), State::Idle);

    app.work.summary.counts.jobs = 1;
    assert_eq!(state(&app), State::Working);
    app.work.summary.counts.jobs = 0;
    assert_eq!(state(&app), State::Idle);

    complete_provider_read(&mut app, Ok(vec![codex_row("dormant")]));
    let attempt = start_auth(&mut app, "openai-codex");
    assert_eq!(blocked(&app), (State::Blocked, Some("Sign-in")));
    app.apply(auth_prompt(attempt));
    assert_eq!(blocked(&app), (State::Blocked, Some("Sign-in")));
    app.apply(Update::SignInDone {
        attempt,
        result: Ok(SignInOutcome::Cancelled),
    });
    assert_eq!(state(&app), State::Idle);
}

#[test]
fn herdr_state_reports_a_lost_harness_as_blocked() {
    use crate::herdr::{State, status};

    let blocked = |app: &App| {
        let status = status(app);
        (status.state, status.message)
    };
    let disconnect = |app: &mut App| {
        app.apply(Update::Disconnected("Harness closed its SDK output".into()));
    };

    // Disconnecting at the ready prompt must not look idle.
    let mut ready = app();
    disconnect(&mut ready);
    assert_eq!(
        blocked(&ready),
        (State::Blocked, Some("Harness disconnected"))
    );
    let lost = status(&ready);
    assert_eq!(
        crate::output::program_status(lost.state.as_str(), crate::herdr::AGENT, lost.message),
        b"\x1b]7501;state=blocked:app=dshrs:msg=SGFybmVzcyBkaXNjb25uZWN0ZWQ=\x1b\\"
    );

    // A turn in flight cannot continue, so the disconnect outranks working.
    let mut running = app();
    running.apply(Update::TurnStarted);
    assert_eq!(blocked(&running).0, State::Working);
    disconnect(&mut running);
    assert_eq!(
        blocked(&running),
        (State::Blocked, Some("Harness disconnected"))
    );

    // A panel that can never be answered loses to the disconnect message.
    let mut approving = app();
    approving.apply(Update::TurnStarted);
    approving.apply(Update::Approval(crate::transport::Approval {
        ticket: 31,
        tool: "fixture-tool".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    assert_eq!(blocked(&approving), (State::Blocked, Some("Tool approval")));
    disconnect(&mut approving);
    assert_eq!(
        blocked(&approving),
        (State::Blocked, Some("Harness disconnected"))
    );

    // Connecting and resuming are still working, not blocked.
    let connecting = App::new(Info::default());
    assert_eq!(status(&connecting).state, State::Working);
    let mut resuming = app();
    resuming.apply(Update::Resuming);
    assert_eq!(status(&resuming).state, State::Working);
}

fn se(
    id: &str,
    title: Option<&str>,
    delegated: bool,
    resume_id: Option<&str>,
    live: bool,
    cwd: Option<&str>,
    opened_ms: u64,
) -> SessionEntry {
    SessionEntry {
        id: id.into(),
        title: title.map(str::to_owned),
        opened_ms,
        cwd: cwd.map(str::to_owned),
        live,
        delegated,
        title_unavailable: false,
        title_loaded: true,
        resume_id: resume_id.map(str::to_owned),
    }
}

/// Roots A/B, child and grandchild of A, newer child of B, orphan and cycle.
fn session_fixture() -> SessionCatalog {
    SessionCatalog {
        entries: vec![
            se(
                "root-a",
                Some("Review"),
                false,
                Some("root-a"),
                false,
                Some("/work/repo-a"),
                100,
            ),
            se(
                "root-b",
                Some("Implementation"),
                false,
                Some("root-b"),
                false,
                Some("/work/repo-b"),
                90,
            ),
            se(
                "child-a",
                Some("Check migration"),
                true,
                Some("root-a"),
                false,
                Some("/work/child-a"),
                80,
            ),
            se(
                "grand-a",
                Some("Check tests"),
                true,
                Some("root-a"),
                false,
                Some("/work/grand-a"),
                70,
            ),
            se(
                "child-b",
                Some("Newer child"),
                true,
                Some("root-b"),
                false,
                Some("/work/child-b"),
                110,
            ),
            se(
                "orphan",
                Some("Orphan child"),
                true,
                None,
                false,
                Some("/work/orphan"),
                60,
            ),
            se("cycle-a", Some("Cycle A"), true, None, false, None, 50),
            se("cycle-b", Some("Cycle B"), true, None, false, None, 40),
        ],
        root_total: 2,
        delegated_total: 6,
    }
}

fn app_with_catalog(catalog: SessionCatalog) -> App {
    let mut app = fresh_app();
    app.apply(Update::Sessions(Ok(catalog)));
    app
}

fn open_sessions_test(app: &mut App) -> Option<Effect> {
    type_text(app, "/sessions");
    press(app, KeyCode::Enter)
}

fn sessions_view(app: &App) -> &SessionsModal {
    match &app.modal {
        Some(Modal::Sessions(view)) => view,
        _ => panic!("sessions modal is open"),
    }
}

fn sessions_root_picker(app: &App) -> &Picker {
    &sessions_view(app).root
}

fn sessions_active_picker(app: &App) -> &Picker {
    sessions_view(app).active()
}

fn render_modal(app: &mut App, width: u16, height: u16) -> Vec<String> {
    use ratatui::{Terminal, backend::TestBackend};
    let history = app.history.clone();
    let mut modal = app.modal.take().expect("modal is open");
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| modal.render_at(frame, frame.area(), &history))
        .unwrap();
    app.modal = Some(modal);
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol().to_owned())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

fn texts(app: &App) -> Vec<String> {
    app.transcript
        .cells()
        .filter_map(|cell| match cell {
            Cell::User(text) => Some(format!("user:{text}")),
            Cell::Told { from, text } => Some(format!("{from}:{text}")),
            Cell::Assistant(text) => Some(format!("assistant:{text}")),
            Cell::Thinking(thought) => Some(format!("thinking:{}", thought.text)),
            Cell::Tool(tool) => Some(format!(
                "tool:{}:{}",
                tool.name,
                tool.output.as_deref().unwrap_or("…")
            )),
            Cell::Shell(shell) => Some(format!("shell:{}", shell.command)),
            Cell::Todos(todos) => Some(format!("todos:{}", todos.len())),
            Cell::Notice(text) => Some(format!("notice:{text}")),
            Cell::Subagent(name) => Some(format!("in:{name}")),
            Cell::SubagentsStarted(started) => Some(format!(
                "started:{}",
                started
                    .iter()
                    .map(|of| of.title.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            )),
            Cell::SubagentSettled { summary, outcome } => {
                Some(format!("settled:{summary}:{outcome:?}"))
            }
            Cell::Error(text) => Some(format!("error:{text}")),
            Cell::Header(_) => None,
        })
        .collect()
}

fn staged_image(name: &str) -> Image {
    Image {
        name: name.into(),
        mime: "image/gif",
        bytes: 6,
        data: String::from("R0lGODlh").into(),
        file: None,
    }
}

/// The order a real Harness emits for one prompt (recorded from 0.2.2-rc.5).
fn harness_turn(app: &mut App, prompt: &str, events: Vec<Update>) {
    app.apply(Update::Inbox {
        start: 0,
        removed: 0,
        inserted: vec![prompt.into()],
        canceled: false,
    });
    app.apply(Update::Running(true));
    app.apply(Update::TurnStarted);
    app.apply(Update::Inbox {
        start: 0,
        removed: 1,
        inserted: vec![],
        canceled: false,
    });
    app.apply(Update::Accepted);
    for event in events {
        app.apply(event);
    }
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Running(false));
    app.apply(Update::Settled { error: None });
}

#[test]
fn subagent_updates_become_sanitized_cells_counted_as_messages() {
    let mut app = app();
    let before = app.unseen().messages;
    app.apply(Update::SubagentStarted {
        child: "c1".into(),
        model: None,
        title: "probe\u{202e}".into(),
    });
    app.apply(Update::SubagentSettled {
        summary: "agent-1 finished.\u{7}".into(),
        outcome: crate::transport::SubagentOutcome::Completed,
    });
    assert_eq!(
        texts(&app),
        ["started:probe�", "settled:agent-1 finished.�:Completed"]
    );
    assert_eq!(app.unseen().messages, before + 2);
}

#[test]
fn prompt_appears_when_harness_consumes_it() {
    let mut app = app();
    type_text(&mut app, "hello");
    chord(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    type_text(&mut app, "there");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("hello\nthere".into()))
    );
    assert!(app.busy() && texts(&app).is_empty());
    harness_turn(
        &mut app,
        "hello\nthere",
        vec![Update::Reply("world".into())],
    );
    assert_eq!(texts(&app), ["user:hello\nthere", "assistant:world"]);
    assert_eq!(app.history, ["hello\nthere"]);
    assert!(app.draft.is_empty() && !app.busy());
}

#[test]
fn tool_calls_reasoning_and_usage() {
    let mut app = app();
    type_text(&mut app, "run");
    press(&mut app, KeyCode::Enter);
    harness_turn(
        &mut app,
        "run",
        vec![
            Update::Reasoning("plan it".into()),
            Update::Usage {
                input: 1000,
                output: 50,
                prompt_tokens: None,
                route: None,
            },
            Update::ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                arguments: r#"{"command":"echo hi"}"#.into(),
            },
            Update::ToolResult {
                id: "c1".into(),
                output: "hi".into(),
                error: false,
                diffs: None,
            },
            Update::Reply("hi".into()),
            Update::Usage {
                input: 200,
                output: 5,
                prompt_tokens: None,
                route: None,
            },
        ],
    );
    assert_eq!(
        texts(&app),
        [
            "user:run",
            "thinking:plan it",
            "tool:bash:hi",
            "assistant:hi"
        ]
    );
    assert_eq!(app.usage, (1200, 55));
}

#[test]
fn static_plan_review_does_not_drive_or_starve_transient_deadlines() {
    let mut app = app();
    let now = Instant::now();
    app.apply_at(Update::TurnStarted, now);
    app.apply_at(Update::Questions(plan_review_questions()), now);
    assert!(app.busy() && app.plan_review_active());
    assert_eq!(app.deadline(now), None);

    app.toast = Some(("toast".into(), Tone::Warning, now));
    app.quit_armed = Some(now);
    app.reasoning_flash = Some(now);
    let flash_end = now + REASONING_FLASH;
    let toast_end = now + TOAST;
    assert_eq!(app.deadline(now), Some(flash_end));
    assert!(!app.tick(flash_end - Duration::from_nanos(1)));
    assert!(app.tick(flash_end));
    assert_eq!(app.deadline(flash_end), Some(toast_end));
    assert!(app.tick(toast_end));
    assert!(app.quit_armed.is_none());
    assert_eq!(app.deadline(toast_end), None);
    assert!(app.busy() && app.plan_review_active());
}

#[test]
fn live_output_counter_catches_up_without_touching_accounting() {
    let mut app = app();
    let start = Instant::now();

    app.apply_at(Update::TurnStarted, start);
    app.apply_at(
        Update::Usage {
            input: 10,
            output: 240,
            prompt_tokens: None,
            route: None,
        },
        start,
    );
    assert_eq!(app.usage, (10, 240));
    assert_eq!(app.output_tokens_shown(), 0);
    assert!(app.token_display.animating());

    app.advance_tokens(start + Duration::from_millis(80));
    let mid = app.output_tokens_shown();
    assert!(mid > 0 && mid < 240, "{mid}");

    // Retarget from what is drawn, not from the previous target.
    app.apply_at(
        Update::Usage {
            input: 5,
            output: 140,
            prompt_tokens: None,
            route: None,
        },
        start + Duration::from_millis(80),
    );
    assert_eq!(app.usage, (15, 380));
    assert_eq!(app.output_tokens_shown(), mid);
    assert!(app.token_display.animating());

    // A report with no new output must not extend the deadline. It still
    // advances the drawn value to the report's timestamp.
    app.apply_at(
        Update::Usage {
            input: 1,
            output: 0,
            prompt_tokens: None,
            route: None,
        },
        start + Duration::from_millis(120),
    );
    assert_eq!(app.usage, (16, 380));
    let advanced = app.output_tokens_shown();
    assert!(advanced > mid && advanced < 380, "{mid} -> {advanced}");
    app.advance_tokens(start + Duration::from_millis(80) + crate::tokens::CATCH_UP);
    assert_eq!(app.output_tokens_shown(), 380);
    assert!(!app.token_display.animating());
}

#[test]
fn output_catch_up_survives_turns_and_resets_with_a_session() {
    let mut app = app();
    let start = Instant::now();
    app.apply_at(Update::TurnStarted, start);
    app.apply_at(
        Update::Usage {
            input: 0,
            output: 1000,
            prompt_tokens: None,
            route: None,
        },
        start,
    );
    app.advance_tokens(start + Duration::from_millis(50));
    assert!(app.output_tokens_shown() > 0 && app.output_tokens_shown() < 1000);

    app.apply_at(
        Update::TurnEnded {
            problem: Some("interrupted".into()),
        },
        start + Duration::from_millis(60),
    );
    assert_eq!(app.usage.1, 1000);
    assert_eq!(app.output_tokens_shown(), 1000);
    assert!(!app.token_display.animating());

    // A new turn keeps the cumulative total instead of starting over.
    app.apply_at(Update::TurnStarted, start + Duration::from_millis(100));
    assert_eq!(app.output_tokens_shown(), 1000);
    assert!(!app.token_display.animating());

    app.apply_at(
        Update::Usage {
            input: 0,
            output: 400,
            prompt_tokens: None,
            route: None,
        },
        start + Duration::from_millis(120),
    );
    assert_eq!(app.usage, (0, 1400));
    app.advance_tokens(start + Duration::from_millis(160));
    assert!(
        app.output_tokens_shown() > 1000 && app.output_tokens_shown() < 1400,
        "{}",
        app.output_tokens_shown()
    );

    // A session change cancels the old catch-up and accounting.
    app.apply_at(
        Update::SessionChanged {
            session: "s2".into(),
            resumed: false,
        },
        start + Duration::from_millis(200),
    );
    assert_eq!(app.usage, (0, 0));
    assert_eq!(app.output_tokens_shown(), 0);
    assert!(!app.token_display.animating());

    app.apply_at(Update::TurnStarted, start + Duration::from_millis(300));
    app.apply_at(
        Update::Usage {
            input: 0,
            output: 500,
            prompt_tokens: None,
            route: None,
        },
        start + Duration::from_millis(320),
    );
    app.advance_tokens(start + Duration::from_millis(360));
    assert!(app.output_tokens_shown() > 0 && app.output_tokens_shown() < 500);

    // Disconnection settles on the confirmed total without rewriting it.
    app.apply_at(
        Update::Disconnected("gone".into()),
        start + Duration::from_millis(400),
    );
    assert_eq!(app.usage.1, 500);
    assert_eq!(app.output_tokens_shown(), 500);
    assert!(!app.token_display.animating());
}

#[test]
fn settlement_snaps_the_cumulative_output_counter() {
    let mut app = app();
    let start = Instant::now();
    app.apply_at(Update::TurnStarted, start);
    app.apply_at(
        Update::Usage {
            input: 20,
            output: 900,
            prompt_tokens: None,
            route: None,
        },
        start,
    );
    app.advance_tokens(start + Duration::from_millis(40));
    assert!(app.token_display.animating());

    app.apply_at(
        Update::Settled { error: None },
        start + Duration::from_millis(50),
    );
    assert_eq!(app.usage, (20, 900));
    assert_eq!(app.output_tokens_shown(), 900);
    assert!(!app.token_display.animating());
}

#[test]
fn replayed_usage_snaps_and_never_animates_into_a_live_turn() {
    let mut app = app();
    let start = Instant::now();
    app.apply_at(Update::HistoryStart, start);
    assert!(!app.busy());

    app.apply_at(
        Update::Usage {
            input: 0,
            output: 900,
            prompt_tokens: None,
            route: None,
        },
        start + Duration::from_millis(10),
    );
    assert_eq!(app.usage.1, 900);
    assert_eq!(app.output_tokens_shown(), 900);
    assert!(!app.token_display.animating());

    // A historical turn/start is not the live turn and must not reset it.
    app.apply_at(Update::TurnStarted, start + Duration::from_millis(20));
    assert_eq!(app.output_tokens_shown(), 900);
    assert!(!app.busy());

    app.apply_at(
        Update::HistoryEnd {
            complete: true,
            oldest_seq: None,
        },
        start + Duration::from_millis(30),
    );
    assert_eq!(app.output_tokens_shown(), 900);
    assert!(!app.token_display.animating());

    // The first live turn continues from replay's confirmed cumulative
    // total; only a new session resets it.
    app.apply_at(Update::TurnStarted, start + Duration::from_millis(40));
    assert_eq!(app.output_tokens_shown(), 900);
    app.apply_at(
        Update::Usage {
            input: 0,
            output: 300,
            prompt_tokens: None,
            route: None,
        },
        start + Duration::from_millis(50),
    );
    assert_eq!(app.usage.1, 1200);
    assert!(app.token_display.animating());
    assert_eq!(app.output_tokens_shown(), 900);
    app.advance_tokens(start + Duration::from_millis(50) + crate::tokens::CATCH_UP);
    assert_eq!(app.output_tokens_shown(), 1200);
    assert!(!app.token_display.animating());
}

#[test]
fn prompts_queue_in_harness_while_it_works() {
    let mut app = app();
    type_text(&mut app, "first");
    press(&mut app, KeyCode::Enter);
    app.apply(Update::Inbox {
        start: 0,
        removed: 0,
        inserted: vec!["first".into()],
        canceled: false,
    });
    app.apply(Update::TurnStarted);
    app.apply(Update::Inbox {
        start: 0,
        removed: 1,
        inserted: vec![],
        canceled: false,
    });
    app.apply(Update::Accepted);
    type_text(&mut app, "second");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("second".into()))
    );
    app.apply(Update::Inbox {
        start: 0,
        removed: 0,
        inserted: vec!["second".into()],
        canceled: false,
    });
    app.apply(Update::Accepted);
    assert_eq!(app.queued().collect::<Vec<_>>(), ["second"]);
    assert!(app.draft.is_empty());
    app.apply(Update::Reply("one".into()));
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::TurnStarted);
    app.apply(Update::Inbox {
        start: 0,
        removed: 1,
        inserted: vec![],
        canceled: false,
    });
    assert!(app.queue.is_empty());
    assert_eq!(texts(&app), ["user:first", "assistant:one", "user:second"]);
}

#[test]
fn queue_clear_waits_for_harness_and_never_echoes_canceled_prompts() {
    let mut app = app();
    app.bridge = true;
    type_text(&mut app, "A");
    press(&mut app, KeyCode::Enter);
    let splice = |start, removed, inserted: Vec<Queued>, canceled| Update::Inbox {
        start,
        removed,
        inserted,
        canceled,
    };
    app.apply(splice(0, 0, vec!["A".into()], false));
    app.apply(Update::Running(true));
    app.apply(Update::TurnStarted);
    app.apply(splice(0, 1, vec![], false));
    app.apply(Update::Accepted);
    // More than the three visible rows, identical text and injected context.
    let context = Queued {
        text: "context".into(),
        user: false,
    };
    let queued = vec![
        "B".into(),
        context.clone(),
        "C".into(),
        "C".into(),
        "D".into(),
    ];
    app.apply(splice(0, 0, queued, false));
    app.staged.push(staged_image("keep.gif"));
    let history = app.history.clone();

    // Bare /queue reports user prompts only and changes nothing.
    type_text(&mut app, "/queue");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(
        app.toast.as_ref().unwrap().0,
        "4 queued prompts · /queue clear cancels them"
    );
    assert_eq!(app.queue.len(), 5);

    // The clear goes to Harness; nothing changes until it answers.
    type_text(&mut app, "/QUEUE  clear ");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::ClearQueue))
    );
    assert_eq!(app.queue.len(), 5);
    assert!(!app.toast.as_ref().unwrap().0.contains("Cleared"));

    // Harness's canceled splices remove the rows without echoing them.
    app.apply(splice(0, 1, vec![], true));
    for _ in 0..3 {
        app.apply(splice(1, 1, vec![], true));
    }
    assert_eq!(app.queue, [context]);
    assert_eq!(app.queued().count(), 0);
    assert_eq!(texts(&app), ["user:A"]);
    app.apply(Update::QueueCleared(QueueClear::Done {
        cleared: 4,
        missing: 0,
    }));
    assert_eq!(app.toast.as_ref().unwrap().0, "Cleared 4 queued prompts");
    // The turn, its mode and staging are untouched, and history gains only
    // the commands, not the canceled prompts.
    assert!(app.running && app.steer && !app.admitting);
    assert_eq!(app.staged.len(), 1);
    assert_eq!(app.history[..history.len()], history);
    assert_eq!(app.history[history.len()..], ["/queue", "/QUEUE  clear"]);

    // A replacement withdraws the old text without echoing either.
    app.apply(splice(0, 0, vec!["E".into()], false));
    app.apply(splice(0, 1, vec!["E edited".into()], true));
    assert_eq!(app.queued().collect::<Vec<_>>(), ["E edited"]);
    // A finishes normally; the edited prompt and context are claimed as before.
    app.apply(Update::Reply("done".into()));
    app.apply(Update::TurnEnded { problem: None });
    app.apply(splice(0, 1, vec![], false));
    app.apply(splice(0, 1, vec![], false));
    assert!(app.queue.is_empty());
    assert_eq!(texts(&app), ["user:A", "assistant:done", "user:E edited"]);

    for (outcome, text, tone) in [
        (
            QueueClear::Done {
                cleared: 0,
                missing: 2,
            },
            "No queued prompts",
            Tone::Info,
        ),
        (
            QueueClear::Done {
                cleared: 1,
                missing: 1,
            },
            "Cleared 1 queued prompt · 1 had already left the queue",
            Tone::Info,
        ),
        (
            QueueClear::Partial {
                cleared: 2,
                error: "append failed".into(),
                cleanup: false,
            },
            "Cleared 2 queued prompts, then stopped: append failed · the rest stay queued",
            Tone::Error,
        ),
        (
            QueueClear::Partial {
                cleared: 1,
                error: "upload cleanup is unavailable in this Harness profile".into(),
                cleanup: false,
            },
            "Cleared 1 queued prompt, then stopped: upload cleanup is unavailable in this Harness profile · the rest stay queued",
            Tone::Error,
        ),
        (
            QueueClear::Partial {
                cleared: 0,
                error: "upload cleanup is unavailable in this Harness profile".into(),
                cleanup: false,
            },
            "Queue not cleared: upload cleanup is unavailable in this Harness profile",
            Tone::Error,
        ),
        (
            QueueClear::Partial {
                cleared: 1,
                error: "cleanup failed".into(),
                cleanup: true,
            },
            "Cleared 1 queued prompt, but upload cleanup failed: cleanup failed · the rest stay queued",
            Tone::Error,
        ),
        (
            QueueClear::Rejected("no live session".into()),
            "Queue not cleared: no live session",
            Tone::Error,
        ),
        (
            QueueClear::Unsent("A queue clear is already in progress".into()),
            "Queue not cleared: A queue clear is already in progress",
            Tone::Warning,
        ),
        (
            QueueClear::Unknown("Timed out".into()),
            "Queue clear unconfirmed: Timed out · check the queue before retrying",
            Tone::Warning,
        ),
    ] {
        app.apply(Update::QueueCleared(outcome));
        let (shown, shown_tone, _) = app.toast.as_ref().unwrap();
        assert_eq!((shown.as_str(), *shown_tone), (text, tone));
    }
    assert!(app.take_effects().is_empty(), "no retry, no prompt");
}

#[test]
fn steering_never_drops_staged_payload_and_waits_for_acceptance() {
    let mut app = app();
    app.bridge = true;
    app.running = true;
    app.steer = true;
    let image = Image {
        name: "frame.gif".into(),
        mime: "image/gif",
        bytes: 6,
        data: String::from("R0lGODlh").into(),
        file: None,
    };
    app.staged.push(image.clone());
    // Harness steers with text only: the attachment goes to the next turn.
    for draft in ["", "keep these bytes"] {
        app.draft.set(draft);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Effect::Submit(draft.into()))
        );
        assert_eq!(app.staged, std::slice::from_ref(&image));
        app.apply(Update::Rejected("busy".into()));
        assert_eq!(app.draft.text(), draft);
        assert_eq!(app.staged, std::slice::from_ref(&image));
        assert!(!app.admitting);
    }
    app.staged.clear();
    let expected = Some(Effect::Control(Control::Steer {
        text: "keep these bytes".into(),
    }));
    assert_eq!(press(&mut app, KeyCode::Enter), expected);
    assert!(app.admitting);
    // The draft is hidden with the pending row, not shown a second time.
    assert_eq!(app.draft.text(), "");
    app.apply(Update::Settled { error: None });
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        None,
        "old settlement is not a receipt"
    );
    app.apply(Update::Rejected("bridge was not available".into()));
    assert_eq!(app.draft.text(), "keep these bytes");
    assert!(app.history.is_empty());

    app.running = true;
    assert_eq!(press(&mut app, KeyCode::Enter), expected);
    assert_eq!(app.draft.text(), "");
    app.apply(Update::SubmissionUncertain("transport stopped".into()));
    assert_eq!(app.draft.text(), "keep these bytes");
    assert!(app.history.is_empty());
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("check before retrying")
    );
    let repeat = KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat);
    assert_eq!(app.key(repeat), None);
    assert_eq!(press(&mut app, KeyCode::Enter), expected);
    app.draft.set("next draft");
    app.apply(Update::Accepted);
    app.apply(Update::Accepted);
    assert_eq!(app.history, ["keep these bytes"]);
    assert_eq!(app.draft.text(), "next draft");
    assert_eq!(app.key(repeat), None);
}

#[test]
fn review_probe_replay() {
    let mut a = steer_app();
    for k in [1, 2] {
        a.transcript.clear();
        a.apply(Update::HistoryStart);
        a.apply(inserted(k, "same-durable-id", "original", None));
        a.apply(Update::SteerClaimed { key: k });
        a.apply(Update::SteerConfirmed {
            key: k,
            text: "confirmed".into(),
        });
        a.apply(Update::HistoryEnd {
            complete: true,
            oldest_seq: Some(1),
        });
        assert!(
            texts(&a).iter().any(|t| t.contains("confirmed")),
            "replay {k}: {:?}",
            texts(&a)
        );
    }
}
#[test]
fn review_probe_overflow() {
    let mut a = steer_app();
    submit_steer(&mut a, "recover");
    a.draft.set(&"x".repeat(crate::composer::LIMIT - 1));
    assert!(!a.draft.is_empty());
    a.apply(Update::Rejected("no".into()));
    assert!(!a.draft.is_empty(), "lost newer draft");
}
#[test]
fn review_probe_cancel() {
    let mut a = steer_app();
    for (key, t) in [(1, "A"), (2, "B")] {
        submit_steer(&mut a, t);
        a.apply(Update::Accepted);
        a.apply(inserted(key, t, t, None));
    }
    for key in [1, 2] {
        a.apply(Update::SteerCanceled { key });
    }
    assert_eq!(a.draft.text(), "A\n\nB");
}
#[test]
fn review_more_desync() {
    let mut a = steer_app();
    a.apply(Update::SteerSyncLost("lost".into()));
    a.draft.set("again");
    if press(&mut a, KeyCode::Enter).is_some() {
        a.apply(Update::Accepted);
        a.apply(inserted(11, "id", "again", None));
        a.apply(Update::SteerClaimed { key: 11 });
        a.apply(Update::SteerConfirmed {
            key: 11,
            text: "again".into(),
        });
    }
    assert!(a.steers.is_empty(), "stuck {:?}", a.steers);
}
fn steer_app() -> App {
    let mut app = app();
    app.bridge = true;
    app.running = true;
    app.steer = true;
    app
}

fn submit_steer(app: &mut App, text: &str) {
    app.draft.set(text);
    assert_eq!(
        press(app, KeyCode::Enter),
        Some(Effect::Control(Control::Steer { text: text.into() }))
    );
}

fn inserted(key: u64, id: &str, text: &str, before: Option<u64>) -> Update {
    Update::SteerInserted {
        key,
        id: Some(id.into()),
        text: text.into(),
        before,
    }
}

#[test]
fn a_turn_that_is_stopping_takes_a_new_prompt_instead_of_a_steer() {
    let mut app = steer_app();
    assert_eq!(press(&mut app, KeyCode::Esc), Some(Effect::Interrupt));
    app.draft.set("rather do this");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("rather do this".into()))
    );
    assert!(app.steers.is_empty());
    let mut app = steer_app();
    press(&mut app, KeyCode::Esc);
    app.apply(Update::InterruptFailed("no".into()));
    submit_steer(&mut app, "still running");
}

#[test]
fn pending_steer_reconciles_receipt_insertion_claim_and_confirmation() {
    let mut app = steer_app();
    let count = app.transcript.arrivals().messages;
    submit_steer(&mut app, "RECEIPT-FIRST");
    assert_eq!(app.steers.len(), 1);
    assert_eq!(app.steers[0].state, PendingSteerState::Submitting);
    assert!(app.steers[0].key.is_none() && app.steers[0].id.is_none());
    // The pending row is the single visible copy; the composer is clear.
    assert_eq!(app.draft.text(), "");
    assert!(texts(&app).is_empty(), "pending steer entered transcript");
    assert_eq!(app.transcript.arrivals().messages, count);

    // The bridge receipt arrives before the durable insertion splice: the
    // row becomes pending while still waiting for its inbox identity.
    app.apply(Update::Accepted);
    assert!(!app.admitting);
    assert_eq!(app.draft.text(), "");
    assert_eq!(app.steers.len(), 1);
    assert_eq!(app.steers[0].state, PendingSteerState::Pending);
    assert!(app.steers[0].key.is_none() && app.steers[0].id.is_none());
    assert_eq!(texts(&app), Vec::<String>::new());
    assert_eq!(app.transcript.arrivals().messages, count);

    let uid = app.steers[0].uid;
    app.apply(inserted(11, "id-1", "RECEIPT-FIRST", None));
    assert_eq!(
        app.steers,
        [PendingSteer {
            uid,
            key: Some(11),
            id: Some("id-1".into()),
            text: "RECEIPT-FIRST".into(),
            state: PendingSteerState::Pending,
        }]
    );
    // A duplicate insertion (same key or id) changes nothing.
    app.apply(inserted(11, "id-1", "RECEIPT-FIRST", None));
    app.apply(inserted(12, "id-1", "RECEIPT-FIRST", None));
    assert_eq!(app.steers.len(), 1);
    assert_eq!(texts(&app), Vec::<String>::new());
    assert_eq!(app.transcript.arrivals().messages, count);

    // Claiming is not consumption: the row remains (text-labeled claimed)
    // and nothing is committed until Harness's authoritative user/message.
    app.apply(Update::SteerClaimed { key: 11 });
    assert_eq!(app.steers.len(), 1);
    assert_eq!(app.steers[0].state, PendingSteerState::Claimed);
    assert_eq!(texts(&app), Vec::<String>::new());
    assert_eq!(app.transcript.arrivals().messages, count);

    // Confirmed consumption moves exactly one authoritative copy into
    // chronology; repeated confirmations and a duplicate receipt add nothing.
    app.apply(Update::SteerConfirmed {
        key: 11,
        text: "RECEIPT-FIRST".into(),
    });
    assert!(app.steers.is_empty());
    assert_eq!(texts(&app), ["user:RECEIPT-FIRST ↳ steer"]);
    assert_eq!(app.transcript.arrivals().messages, count + 1);
    app.apply(Update::SteerConfirmed {
        key: 11,
        text: "RECEIPT-FIRST".into(),
    });
    app.apply(Update::SteerClaimed { key: 11 });
    // A stale duplicate insertion for the finished key/id cannot resurrect.
    app.apply(inserted(11, "id-1", "RECEIPT-FIRST", None));
    app.apply(Update::Accepted);
    assert!(app.steers.is_empty());
    assert_eq!(texts(&app), ["user:RECEIPT-FIRST ↳ steer"]);
    assert_eq!(app.transcript.arrivals().messages, count + 1);

    // Cancellation withdraws the pending row without a transcript echo.
    submit_steer(&mut app, "CANCELED-STEER");
    app.apply(Update::Accepted);
    app.apply(inserted(13, "id-cancel", "CANCELED-STEER", None));
    app.apply(Update::SteerCanceled { key: 13 });
    app.apply(inserted(13, "id-cancel", "CANCELED-STEER", None));
    assert!(app.steers.is_empty());
    assert_eq!(texts(&app), ["user:RECEIPT-FIRST ↳ steer"]);
    assert_eq!(app.transcript.arrivals().messages, count + 1);

    // Insertion before the bridge receipt already proves admission while
    // retaining the hidden draft until the receipt/terminal state.
    submit_steer(&mut app, "INSERT-FIRST");
    assert!(app.admitting);
    assert_eq!(app.draft.text(), "");
    app.apply(inserted(14, "id-2", "INSERT-FIRST", None));
    assert_eq!(app.steers.len(), 1);
    assert_eq!(app.steers[0].state, PendingSteerState::Pending);
    assert_eq!(app.steers[0].key, Some(14));
    assert_eq!(app.steers[0].id.as_deref(), Some("id-2"));
    assert!(app.admitting);
    assert_eq!(app.draft.text(), "");
    app.apply(Update::Accepted);
    assert!(!app.admitting);
    assert_eq!(app.draft.text(), "");
    assert_eq!(app.steers.len(), 1);
    assert_eq!(app.steers[0].state, PendingSteerState::Pending);
    app.apply(Update::SteerClaimed { key: 14 });
    app.apply(Update::SteerConfirmed {
        key: 14,
        text: "INSERT-FIRST".into(),
    });
    assert!(app.steers.is_empty());
    assert_eq!(
        texts(&app),
        ["user:RECEIPT-FIRST ↳ steer", "user:INSERT-FIRST ↳ steer"]
    );

    // A non-steer Accepted does not touch an existing pending steer.
    submit_steer(&mut app, "STILL-PENDING");
    app.apply(Update::Accepted);
    app.apply(inserted(15, "id-3", "STILL-PENDING", None));
    app.steer = false;
    app.draft.set("ordinary prompt");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("ordinary prompt".into()))
    );
    app.apply(Update::Accepted);
    assert_eq!(app.steers.len(), 1);
    assert_eq!(app.steers[0].text, "STILL-PENDING");
    assert_eq!(app.steers[0].state, PendingSteerState::Pending);
    assert_eq!(app.draft.text(), "");
}

#[test]
fn steer_rewrite_publishes_authoritative_content_not_original_text() {
    let mut app = steer_app();
    let count = app.transcript.arrivals().messages;
    submit_steer(&mut app, "ORIGINAL SUBMITTED");
    app.apply(Update::Accepted);
    app.apply(inserted(21, "old-id", "ORIGINAL SUBMITTED", None));
    app.apply(Update::SteerClaimed { key: 21 });
    assert_eq!(app.steers[0].state, PendingSteerState::Claimed);
    assert_eq!(app.transcript.arrivals().messages, count);
    // A pre-step hook rewrote both identity and content; the SDK correlates
    // the claimed batch and confirms the authoritative text.
    app.apply(Update::SteerConfirmed {
        key: 21,
        text: "REWRITTEN BY HOOK".into(),
    });
    assert!(app.steers.is_empty());
    assert_eq!(texts(&app), ["user:REWRITTEN BY HOOK ↳ steer"]);
    assert!(
        texts(&app)
            .iter()
            .all(|text| !text.contains("ORIGINAL SUBMITTED")),
        "{:?}",
        texts(&app)
    );
    assert_eq!(app.transcript.arrivals().messages, count + 1);
}

#[test]
fn steer_dispatch_hides_draft_and_restores_it_without_overwriting_newer_edits() {
    let mut app = steer_app();
    // Exact draft restoration when the composer was untouched, including
    // trailing whitespace that submission trims for the wire text.
    app.draft.set("  exact bytes  ");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Steer {
            text: "  exact bytes".into()
        }))
    );
    assert_eq!(app.draft.text(), "", "draft must hide while submitting");
    app.apply(Update::Rejected("bridge refused".into()));
    assert_eq!(app.draft.text(), "  exact bytes  ");
    assert!(app.steers.is_empty());
    assert!(texts(&app).is_empty());
    assert!(app.take_effects().is_empty(), "steer must never be retried");

    // A newer draft typed while submitting survives rejection and the
    // restored original is placed before it without overwriting it.
    submit_steer(&mut app, "ORIGINAL");
    assert_eq!(app.draft.text(), "");
    app.draft.set("newer draft");
    app.apply(Update::Rejected("turn ended".into()));
    assert_eq!(app.draft.text(), "ORIGINAL\n\nnewer draft");
    assert!(app.steers.is_empty());
    assert!(texts(&app).is_empty());

    // Uncertain delivery without durable insertion also removes the row
    // and restores the original alongside newer edits.
    app.draft.set("UNCERTAIN");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Steer {
            text: "UNCERTAIN".into()
        }))
    );
    app.draft.set("newer while uncertain");
    app.apply(Update::SubmissionUncertain("timed out".into()));
    assert!(app.steers.is_empty());
    assert_eq!(app.draft.text(), "UNCERTAIN\n\nnewer while uncertain");
    assert!(app.take_effects().is_empty(), "steer must never be retried");

    // A durable insertion makes the bridge's uncertain receipt
    // non-terminal: the pending row stays and confirmation publishes once.
    submit_steer(&mut app, "UNCERTAIN-SENT");
    app.apply(inserted(31, "id-31", "UNCERTAIN-SENT", None));
    app.draft.set("newer after insert");
    app.apply(Update::SubmissionUncertain("timed out".into()));
    assert_eq!(app.steers.len(), 1);
    assert_eq!(app.steers[0].state, PendingSteerState::Pending);
    app.apply(Update::SteerClaimed { key: 31 });
    app.apply(Update::SteerConfirmed {
        key: 31,
        text: "UNCERTAIN-SENT".into(),
    });
    assert!(app.steers.is_empty());
    assert_eq!(app.draft.text(), "newer after insert");
    assert_eq!(
        texts(&app)
            .into_iter()
            .filter(|text| text.starts_with("user:"))
            .collect::<Vec<_>>(),
        ["user:UNCERTAIN-SENT ↳ steer"]
    );
}

#[test]
fn claimed_steer_rejection_restores_draft_once_without_a_transcript_copy() {
    let mut app = steer_app();
    let count = app.transcript.arrivals().messages;
    submit_steer(&mut app, "HOOK-REJECTED");
    app.apply(Update::Accepted);
    app.apply(inserted(41, "id-41", "HOOK-REJECTED", None));
    app.apply(Update::SteerClaimed { key: 41 });
    assert_eq!(app.steers[0].state, PendingSteerState::Claimed);
    app.apply(Update::SteerUnconfirmed {
        key: 41,
        reason: "Harness rejected the steer".into(),
    });
    assert!(app.steers.is_empty());
    assert_eq!(app.draft.text(), "HOOK-REJECTED");
    assert!(texts(&app).is_empty(), "rejected steer entered transcript");
    assert_eq!(app.transcript.arrivals().messages, count);
    assert!(
            app.toast.as_ref().is_some_and(
                |toast| toast.0.contains("rejected") && toast.0.contains("draft restored")
            ),
            "{:?}",
            app.toast
        );
    // Duplicate terminal updates cannot resurrect the row or restore twice.
    app.apply(Update::SteerUnconfirmed {
        key: 41,
        reason: "Harness rejected the steer".into(),
    });
    app.apply(Update::SteerClaimed { key: 41 });
    app.apply(Update::SteerConfirmed {
        key: 41,
        text: "HOOK-REJECTED".into(),
    });
    app.apply(inserted(41, "id-41", "HOOK-REJECTED", None));
    assert!(app.steers.is_empty());
    assert_eq!(app.draft.text(), "HOOK-REJECTED");
    assert!(texts(&app).is_empty());

    // After a bridge receipt dropped the hidden recovery, a claimed
    // rejection still restores the entry's submitted text; a newer draft
    // is preserved after it rather than overwritten.
    submit_steer(&mut app, "CLAIMED-LATER");
    app.apply(Update::Accepted);
    app.draft.set("newer edit");
    app.apply(inserted(42, "id-42", "CLAIMED-LATER", None));
    app.apply(Update::SteerClaimed { key: 42 });
    app.apply(Update::SteerUnconfirmed {
        key: 42,
        reason: "Harness did not confirm the steered message".into(),
    });
    assert_eq!(app.draft.text(), "CLAIMED-LATER\n\nnewer edit");
    assert!(texts(&app).is_empty());
    assert!(app.take_effects().is_empty(), "steer must never be retried");
}

#[test]
fn repeated_identical_steers_keep_separate_entries_in_order() {
    let mut app = steer_app();
    submit_steer(&mut app, "same text");
    app.apply(Update::Accepted);
    let uid_a = app.steers[0].uid;
    assert_eq!(app.steers[0].state, PendingSteerState::Pending);

    // A second identical steer is submitted before the first insertion
    // arrives; both are receipt-first and still have no identity.
    submit_steer(&mut app, "same text");
    let uid_b = app.steers[1].uid;
    assert_ne!(uid_a, uid_b);
    assert_eq!(app.steers[1].state, PendingSteerState::Submitting);

    // Insertions arrive in submission order and pair one-to-one.
    app.apply(inserted(21, "id-a", "same text", None));
    assert_eq!(app.steers[0].uid, uid_a);
    assert_eq!(app.steers[0].key, Some(21));
    assert_eq!(app.steers[0].id.as_deref(), Some("id-a"));
    assert_eq!(app.steers[1].uid, uid_b);
    assert!(app.steers[1].key.is_none() && app.steers[1].id.is_none());
    app.apply(inserted(22, "id-b", "same text", None));
    assert_eq!(app.steers[1].uid, uid_b);
    assert_eq!(app.steers[1].key, Some(22));
    assert_eq!(app.steers[1].id.as_deref(), Some("id-b"));
    assert_eq!(app.steers[1].state, PendingSteerState::Pending);
    app.apply(Update::Accepted);
    assert_eq!(app.steers.len(), 2);
    assert_eq!(
        app.steers.iter().map(|steer| steer.key).collect::<Vec<_>>(),
        [Some(21), Some(22)]
    );

    // Canceling the first leaves the second pending, in order.
    app.apply(Update::SteerCanceled { key: 21 });
    assert_eq!(
        app.steers.iter().map(|steer| steer.uid).collect::<Vec<_>>(),
        [uid_b]
    );
    assert!(texts(&app).is_empty());

    // A third identical steer follows; claiming and confirming B then C
    // appends two separate authoritative copies in order.
    submit_steer(&mut app, "same text");
    let uid_c = app.steers[1].uid;
    app.apply(Update::Accepted);
    app.apply(inserted(23, "id-c", "same text", None));
    assert_eq!(app.steers[1].uid, uid_c);
    assert_eq!(app.steers[1].key, Some(23));
    app.apply(Update::SteerClaimed { key: 22 });
    app.apply(Update::SteerClaimed { key: 23 });
    app.apply(Update::SteerConfirmed {
        key: 22,
        text: "same text".into(),
    });
    app.apply(Update::SteerConfirmed {
        key: 23,
        text: "same text".into(),
    });
    assert!(app.steers.is_empty());
    assert_eq!(
        texts(&app),
        ["user:same text ↳ steer", "user:same text ↳ steer",]
    );
}

#[test]
fn pending_steer_order_follows_harness_next_step_splices() {
    let mut app = steer_app();
    app.apply(inserted(1, "a", "A", None));
    app.apply(inserted(2, "b", "B", None));
    // Harness prepend and middle insert carry anchors computed by the SDK.
    app.apply(inserted(3, "c", "C", Some(1)));
    app.apply(inserted(4, "d", "D", Some(2)));
    assert_eq!(
        app.steers
            .iter()
            .map(|steer| steer.text.as_str())
            .collect::<Vec<_>>(),
        ["C", "A", "D", "B"]
    );
    // Removal alignment keeps the surviving anchors' order.
    app.apply(Update::SteerCanceled { key: 3 });
    assert_eq!(
        app.steers
            .iter()
            .map(|steer| steer.text.as_str())
            .collect::<Vec<_>>(),
        ["A", "D", "B"]
    );
    // A local Submitting entry waits after keyed entries; its insertion
    // moves it to the Harness position (before B) and duplicate insertion
    // updates do not reorder or duplicate it.
    submit_steer(&mut app, "E");
    assert_eq!(
        app.steers
            .iter()
            .map(|steer| steer.text.as_str())
            .collect::<Vec<_>>(),
        ["A", "D", "B", "E"]
    );
    app.apply(inserted(5, "e", "E", Some(2)));
    assert_eq!(
        app.steers
            .iter()
            .map(|steer| steer.text.as_str())
            .collect::<Vec<_>>(),
        ["A", "D", "E", "B"]
    );
    app.apply(inserted(5, "e", "E", Some(2)));
    app.apply(inserted(6, "a", "A", Some(1)));
    assert_eq!(app.steers.len(), 4);
    // An append without an anchor stays after keyed entries and before a
    // local unkeyed submission still waiting for its own insertion.
    app.apply(inserted(7, "f", "F", None));
    app.apply(Update::Accepted);
    assert_eq!(
        app.steers
            .iter()
            .map(|steer| steer.text.as_str())
            .collect::<Vec<_>>(),
        ["A", "D", "E", "B", "F"]
    );
    // Claim state changes preserve order; confirmation removes exactly one
    // row and inserts the authoritative copy.
    for key in [1, 2, 4, 5, 7] {
        app.apply(Update::SteerClaimed { key });
    }
    assert!(
        app.steers
            .iter()
            .all(|steer| steer.state == PendingSteerState::Claimed)
    );
    app.apply(Update::SteerConfirmed {
        key: 4,
        text: "D rewritten".into(),
    });
    assert_eq!(
        app.steers.iter().map(|steer| steer.key).collect::<Vec<_>>(),
        [Some(1), Some(5), Some(2), Some(7)]
    );
    assert_eq!(texts(&app), ["user:D rewritten ↳ steer"]);
}

#[test]
fn pending_steer_is_not_consumed_by_admission_reply_turn_end_or_stream_end() {
    let mut app = steer_app();
    submit_steer(&mut app, "only confirmation consumes");
    app.apply(Update::Accepted);
    app.apply(inserted(71, "id-71", "only confirmation consumes", None));
    app.apply(Update::Reply("an unrelated reply".into()));
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Text("still streaming".into())));
    app.apply(Update::Stream(Stream::Owned(2)));
    app.apply(Update::Stream(Stream::Commit(2)));
    app.apply(Update::Stream(Stream::Clear));
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Running(false));
    assert_eq!(app.steers.len(), 1);
    assert_eq!(app.steers[0].state, PendingSteerState::Pending);
    assert!(
        texts(&app)
            .iter()
            .all(|text| !text.starts_with("user:only confirmation")),
        "{:?}",
        texts(&app)
    );
    // Claiming still commits nothing; only the authoritative message does.
    app.apply(Update::SteerClaimed { key: 71 });
    assert_eq!(app.steers.len(), 1);
    assert_eq!(app.steers[0].state, PendingSteerState::Claimed);
    assert_eq!(
        app.transcript.arrivals().messages,
        1,
        "only the reply arrived"
    );
    app.apply(Update::SteerConfirmed {
        key: 71,
        text: "only confirmation consumes".into(),
    });
    assert!(app.steers.is_empty());
    assert_eq!(
        texts(&app)
            .into_iter()
            .filter(|text| text.starts_with("user:"))
            .collect::<Vec<_>>(),
        ["user:only confirmation consumes ↳ steer"]
    );
}

#[test]
fn steering_replay_claim_waits_for_durable_user_message_and_confirms_once() {
    let mut app = steer_app();
    app.apply(Update::HistoryStart);
    app.apply(inserted(41, "id-41", "replayed steer", None));
    assert_eq!(app.steers.len(), 1);
    assert_eq!(app.steers[0].state, PendingSteerState::Pending);
    let count = app.transcript.arrivals().messages;
    app.apply(Update::SteerClaimed { key: 41 });
    assert_eq!(app.steers.len(), 1);
    assert_eq!(app.steers[0].state, PendingSteerState::Claimed);
    assert!(texts(&app).is_empty(), "replay claim pushed its own echo");
    assert_eq!(app.transcript.arrivals().messages, count);
    // Same authoritative confirmation path as live: one final cell.
    app.apply(Update::SteerConfirmed {
        key: 41,
        text: "replayed steer".into(),
    });
    assert!(app.steers.is_empty());
    assert_eq!(texts(&app), ["user:replayed steer ↳ steer"]);
    assert_eq!(app.transcript.arrivals().messages, count + 1);
    // A replayed rejection removes the claimed row without a false copy.
    app.apply(inserted(42, "id-42", "rejected history", None));
    app.apply(Update::SteerClaimed { key: 42 });
    app.apply(Update::SteerUnconfirmed {
        key: 42,
        reason: "Harness rejected the steer".into(),
    });
    assert!(app.steers.is_empty());
    assert_eq!(texts(&app), ["user:replayed steer ↳ steer"]);
    app.apply(Update::HistoryEnd {
        complete: true,
        oldest_seq: Some(1),
    });
}

#[test]
fn steer_sync_loss_clears_rows_restores_local_draft_and_ignores_stale_updates() {
    let mut app = steer_app();
    submit_steer(&mut app, "before sync loss");
    app.apply(Update::Accepted);
    app.apply(inserted(51, "id-51", "before sync loss", None));
    assert_eq!(app.steers.len(), 1);
    app.apply(Update::SteerSyncLost(
        "The next-step inbox exceeded the tracked bound".into(),
    ));
    assert!(app.steers.is_empty());
    assert_eq!(app.draft.text(), "before sync loss");
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|toast| toast.0.contains("exceeded the tracked bound")),
        "{:?}",
        app.toast
    );
    let count = app.transcript.arrivals().messages;
    // Stale steering updates cannot resurrect rows or append a copy.
    app.apply(inserted(52, "id-52", "stale", None));
    app.apply(Update::SteerClaimed { key: 52 });
    app.apply(Update::SteerConfirmed {
        key: 52,
        text: "stale".into(),
    });
    app.apply(Update::SteerCanceled { key: 52 });
    app.apply(Update::SteerUnconfirmed {
        key: 52,
        reason: "stale".into(),
    });
    assert!(app.steers.is_empty());
    assert_eq!(texts(&app), Vec::<String>::new());
    assert_eq!(app.transcript.arrivals().messages, count);
    // A fresh history replay rebuilds tracking and accepts new rows.
    app.apply(Update::HistoryStart);
    app.apply(inserted(53, "id-53", "from replay", None));
    assert_eq!(app.steers.len(), 1);
    assert_eq!(app.steers[0].text, "from replay");
    app.apply(Update::HistoryEnd {
        complete: true,
        oldest_seq: Some(1),
    });
}

#[test]
fn disconnect_session_switch_and_history_start_clear_pending_steers() {
    let mut app = steer_app();
    submit_steer(&mut app, "before disconnect");
    app.apply(Update::Accepted);
    app.apply(inserted(54, "id-54", "before disconnect", None));
    assert_eq!(app.steers.len(), 1);
    app.apply(Update::Disconnected("gone".into()));
    assert!(app.steers.is_empty());
    assert!(!app.steers.has_submitting());
    // The hidden draft is recoverable across disconnection.
    assert_eq!(app.draft.text(), "before disconnect");
    let count = app.transcript.arrivals().messages;
    // Late transport updates after disconnection cannot resurrect rows or
    // append a final user cell.
    app.apply(inserted(55, "id-55", "late", None));
    app.apply(Update::SteerClaimed { key: 54 });
    app.apply(Update::SteerConfirmed {
        key: 54,
        text: "late".into(),
    });
    app.apply(Update::SteerUnconfirmed {
        key: 54,
        reason: "late".into(),
    });
    app.apply(Update::SteerCanceled { key: 54 });
    assert!(app.steers.is_empty());
    assert!(!texts(&app).contains(&"user:late".to_string()));
    assert_eq!(app.transcript.arrivals().messages, count);

    // Session switch clears pending steering; replay rebuilds from its own
    // page after clearing, and local /clear leaves Harness-owned pending
    // steering alone.
    let mut app = steer_app();
    submit_steer(&mut app, "old session");
    app.apply(Update::Accepted);
    app.apply(inserted(56, "id-56", "old session", None));
    app.apply(Update::SessionChanged {
        session: "s2".into(),
        resumed: false,
    });
    assert!(app.steers.is_empty());

    app.steer = true;
    app.bridge = true;
    app.running = true;
    submit_steer(&mut app, "new session");
    app.apply(Update::Accepted);
    app.apply(inserted(57, "id-57", "new session", None));
    app.apply(Update::HistoryStart);
    assert!(app.steers.is_empty());
    app.apply(inserted(58, "id-58", "from replay", None));
    assert_eq!(app.steers.len(), 1);
    assert_eq!(app.steers[0].text, "from replay");
    app.apply(Update::HistoryEnd {
        complete: true,
        oldest_seq: Some(1),
    });
    // /clear only clears the screen; the pending Harness inbox row stays.
    type_text(&mut app, "/clear");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.steers.len(), 1);
    assert_eq!(app.steers[0].text, "from replay");
}

#[test]
fn confirmed_steer_does_not_pull_a_reader_away_from_history() {
    let mut app = steer_app();
    for line in 0..60 {
        app.apply(Update::Notice(format!("line {line:02}")));
    }
    submit_steer(&mut app, "while reading");
    app.apply(Update::Accepted);
    app.apply(inserted(61, "id-61", "while reading", None));
    app.apply(Update::SteerClaimed { key: 61 });
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 16)).unwrap();
    terminal
        .draw(|frame| crate::view::render(&mut app, frame))
        .unwrap();
    for _ in 0..10 {
        app.key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
    }
    let now = Instant::now() + std::time::Duration::from_millis(300);
    app.tick(now);
    terminal
        .draw(|frame| crate::view::render(&mut app, frame))
        .unwrap();
    assert!(app.viewport.showing_history());
    let top = app.viewport.displayed_top();
    let hidden = app.viewport.hidden_below();
    app.apply(Update::SteerConfirmed {
        key: 61,
        text: "while reading".into(),
    });
    assert!(app.steers.is_empty());
    terminal
        .draw(|frame| crate::view::render(&mut app, frame))
        .unwrap();
    assert!(app.viewport.showing_history());
    assert_eq!(app.viewport.displayed_top(), top);
    assert!(app.viewport.hidden_below() > hidden);
    assert_eq!(app.unseen().messages, 1);
    assert_eq!(
        texts(&app).last().map(String::as_str),
        Some("user:while reading ↳ steer")
    );
}

#[test]
fn admission_uncertainty_blocks_submission_and_steering_without_rewriting_the_latch() {
    let mut app = app();
    app.stage(staged_image("original.gif"));
    app.draft.set("original");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("original".into()))
    );
    app.apply(Update::AdmissionUncertain("deadline".into()));
    assert!(!app.admitting);
    assert_eq!(app.uncertain_submission.as_ref().unwrap().text, "original");
    assert_eq!(app.uncertain_submission.as_ref().unwrap().images, 1);

    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.uncertain_submission.as_ref().unwrap().text, "original");
    assert_eq!(app.staged.len(), 1);

    app.running = true;
    app.steer = true;
    app.bridge = true;
    app.draft.set("steer now");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(app.toast.as_ref().unwrap().0.contains("unconfirmed"));
    assert_eq!(app.uncertain_submission.as_ref().unwrap().text, "original");
    assert!(!app.admitting);
    assert_eq!(app.staged.len(), 1);

    // The blocked attempts did not overwrite the original submission:
    // a late receipt still consumes its attachment prefix and recalls the
    // original text, while the newer draft survives.
    app.apply(Update::Accepted);
    assert!(app.uncertain_submission.is_none());
    assert!(app.staged.is_empty());
    assert_eq!(app.draft.text(), "steer now");
    assert_eq!(app.history, ["original"]);
}

#[test]
fn late_prompt_ack_consumes_the_original_prefix_and_keeps_appended_attachments() {
    let mut app = app();
    app.stage(staged_image("original.gif"));
    app.draft.set("original");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("original".into()))
    );
    app.apply(Update::AdmissionUncertain("deadline".into()));
    app.draft.set("edited");
    let newer = staged_image("newer.gif");
    app.stage(newer.clone());

    app.apply(Update::Accepted);
    assert!(app.uncertain_submission.is_none());
    assert!(!app.admitting);
    assert_eq!(app.draft.text(), "edited");
    assert_eq!(app.staged, [newer]);
    assert_eq!(app.history, ["original"]);
}

#[test]
fn late_prompt_ack_never_consumes_a_replaced_attachment() {
    let mut app = app();
    app.stage(staged_image("original.gif"));
    app.draft.set("original");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("original".into()))
    );
    app.apply(Update::AdmissionUncertain("deadline".into()));
    app.unstage_last();
    let replacement = staged_image("replacement.gif");
    app.stage(replacement.clone());
    app.draft.set("edited");

    app.apply(Update::Accepted);
    assert_eq!(app.staged, [replacement]);
    assert_eq!(app.draft.text(), "edited");
    assert_eq!(app.history, ["original"]);
}

#[test]
fn late_prompt_ack_consumes_only_its_unchanged_attachment_prefix() {
    let mut app = app();
    app.stage(staged_image("original.gif"));
    app.draft.set("original");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("original".into()))
    );
    app.apply(Update::AdmissionUncertain("deadline".into()));
    app.draft.set("edited");

    app.apply(Update::Accepted);
    assert!(app.staged.is_empty());
    assert_eq!(app.draft.text(), "edited");
    assert_eq!(app.history, ["original"]);
}

#[test]
fn late_native_command_result_names_the_original_command() {
    let mut app = app();
    app.draft.set("/compact");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/compact".into()))
    );
    app.apply(Update::AdmissionUncertain("deadline".into()));
    app.draft.set("next");
    app.apply(Update::Accepted);
    assert_eq!(app.late_command.as_deref(), Some("/compact"));
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.draft.text(), "next");
    app.apply(Update::CommandDone {
        text: "Compacted".into(),
        error: false,
    });
    assert_eq!(app.draft.text(), "next");
    assert_eq!(app.history, ["/compact"]);
    assert!(app.late_command.is_none());
    assert!(
        texts(&app)
            .iter()
            .any(|line| line == "notice:Harness command · /compact"),
        "{:?}",
        texts(&app)
    );
    assert!(
        !texts(&app)
            .iter()
            .any(|line| line.contains("Harness command · next")),
        "{:?}",
        texts(&app)
    );
}

#[test]
fn late_rejection_preserves_newer_draft_and_attachments() {
    let mut app = app();
    let original = staged_image("original.gif");
    app.stage(original.clone());
    app.draft.set("original");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("original".into()))
    );
    app.apply(Update::AdmissionUncertain("deadline".into()));
    app.draft.set("edited");
    let newer = staged_image("newer.gif");
    app.stage(newer.clone());

    app.apply(Update::Rejected("refused".into()));
    assert!(app.uncertain_submission.is_none());
    assert!(!app.admitting);
    assert_eq!(app.draft.text(), "edited");
    assert_eq!(app.staged, [original, newer]);
    assert!(app.history.is_empty());
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("Harness refused the prompt")
    );
}

#[test]
fn late_rejection_of_a_native_command_still_names_the_command() {
    let mut app = app();
    app.draft.set("/compact");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/compact".into()))
    );
    app.apply(Update::AdmissionUncertain("deadline".into()));
    app.draft.set("edited");
    app.apply(Update::Rejected("refused".into()));
    assert_eq!(app.draft.text(), "edited");
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("Harness refused the command")
    );
}

#[test]
fn session_switch_clears_uncertain_submission_before_a_late_ack() {
    let mut app = app();
    app.stage(staged_image("original.gif"));
    app.draft.set("original");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("original".into()))
    );
    app.apply(Update::AdmissionUncertain("deadline".into()));
    assert_eq!(
        app.pick_session("s2".into(), None),
        Some(Effect::Resume("s2".into()))
    );
    app.apply(Update::SessionChanged {
        session: "s2".into(),
        resumed: false,
    });
    assert!(app.uncertain_submission.is_none());
    assert!(app.draft.is_empty());
    assert!(app.staged.is_empty());

    let newer = staged_image("newer.gif");
    app.stage(newer.clone());
    app.draft.set("new draft");
    app.apply(Update::Accepted);
    assert_eq!(app.draft.text(), "new draft");
    assert_eq!(app.staged, [newer]);
    assert!(app.history.is_empty());

    // The uncertain session's draft and staged image were stashed,
    // not dropped: returning restores them, still fenced from the
    // late acknowledgement's consumption rules above.
    app.apply(Update::Ready);
    assert_eq!(
        app.pick_session("s1".into(), None),
        Some(Effect::Resume("s1".into()))
    );
    app.apply(Update::SessionChanged {
        session: "s1".into(),
        resumed: true,
    });
    assert_eq!(app.draft.text(), "original");
    assert_eq!(
        app.staged
            .iter()
            .map(|image| image.name.as_str())
            .collect::<Vec<_>>(),
        ["original.gif"]
    );
    assert!(app.uncertain_submission.is_none());
}

#[test]
fn reopened_session_hides_launch_cwd_until_the_read_lands() {
    let mut app = app();
    app.apply(Update::SessionChanged {
        session: "resumed".into(),
        resumed: true,
    });
    assert_eq!(app.info.cwd, CWD_UNCONFIRMED);
    assert!(matches!(
        app.transcript.cells().next(),
        Some(Cell::Header(info)) if info.cwd == CWD_UNCONFIRMED
    ));
    app.apply(Update::Failed(
        "Timed out reading the session directory; retry /cd or reopen the session".into(),
    ));
    assert_eq!(app.info.cwd, CWD_UNCONFIRMED);
    app.apply(Update::Cwd(String::new()));
    assert_eq!(app.info.cwd, CWD_UNCONFIRMED);
    app.apply(Update::Cwd("/work/reopened".into()));
    assert_eq!(app.info.cwd, "/work/reopened");
    assert!(matches!(
        app.transcript.cells().next(),
        Some(Cell::Header(info)) if info.cwd == "/work/reopened"
    ));
}

#[test]
fn session_commit_pushes_one_header_and_preserves_fresh_and_resumed_state() {
    // Fresh SessionChanged and main's direct session_started path commit
    // the launch cwd, Ready, and the fresh-session notice.
    for direct in [false, true] {
        let mut app = app();
        app.push(Cell::Notice("previous".into()));
        if direct {
            app.session_started("fresh".into());
        } else {
            app.apply(Update::SessionChanged {
                session: "fresh".into(),
                resumed: false,
            });
        }
        assert_eq!(app.info.session, "fresh");
        assert_eq!(app.info.cwd, "~");
        assert_eq!(app.connection, Connection::Ready);
        assert!(!app.session_live);
        assert_eq!(app.toast.as_ref().unwrap().0, "New Harness session");
        assert_eq!(
            app.transcript
                .cells()
                .filter(|cell| matches!(cell, Cell::Header(_)))
                .count(),
            1
        );
        assert!(texts(&app).is_empty());
    }

    // Reopening commits one header with the unconfirmed cwd followed by
    // the resumed notice, clears any prior toast, and marks the session
    // live and resuming.
    let mut app = app();
    app.push(Cell::Notice("previous".into()));
    app.toast = Some(("stale".into(), Tone::Info, Instant::now()));
    app.apply(Update::SessionChanged {
        session: "resumed".into(),
        resumed: true,
    });
    assert_eq!(app.info.session, "resumed");
    assert_eq!(app.info.cwd, CWD_UNCONFIRMED);
    assert_eq!(app.connection, Connection::Resuming);
    assert!(app.session_live);
    assert!(app.toast.is_none());
    let mut cells = app.transcript.cells();
    assert!(matches!(
        cells.next(),
        Some(Cell::Header(info))
            if info.session == "resumed" && info.cwd == CWD_UNCONFIRMED
    ));
    assert!(matches!(
        cells.next(),
        Some(Cell::Notice(text)) if text.starts_with("Resumed this session.")
    ));
    assert!(cells.next().is_none(), "header is pushed exactly once");
}

#[test]
fn staged_occurrences_cannot_be_removed_while_their_submission_is_pending() {
    let mut app = app();
    let attachment = |name: &str| Image {
        name: name.into(),
        mime: "image/gif",
        bytes: 6,
        data: String::from("R0lGODlh").into(),
        file: None,
    };
    app.staged.push(attachment("submitted.gif"));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit(String::new()))
    );
    app.draft.set("/detach");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.draft.text(), "/detach");
    app.draft.clear();
    app.staged.push(attachment("late.gif"));
    press(&mut app, KeyCode::Backspace);
    assert_eq!(app.staged.len(), 2);
    app.apply(Update::Accepted);
    assert_eq!(app.staged, [attachment("late.gif")]);
}

#[test]
fn rejected_prompt_keeps_draft_with_the_reason() {
    let mut app = app();
    type_text(&mut app, "keep me");
    press(&mut app, KeyCode::Enter);
    app.apply(Update::Rejected("SDK server is not initialized".into()));
    assert_eq!(app.draft.text(), "keep me");
    assert!(!app.busy());
    assert!(app.toast.as_ref().unwrap().0.contains("not initialized"));
}

#[test]
fn native_commands_echo_and_report() {
    let mut app = app();
    type_text(&mut app, "/compact");
    assert_eq!(app.suggestions()[0].label, "/compact");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/compact".into()))
    );
    app.apply(Update::Accepted);
    app.apply(Update::CommandDone {
        text: "Compacted 4 items".into(),
        error: false,
    });
    app.apply(Update::Settled { error: None });
    assert_eq!(
        texts(&app),
        [
            "notice:Harness command · /compact",
            "notice:Compacted 4 items"
        ]
    );
}

#[test]
fn empty_and_failed_turns_are_reported() {
    let mut app = app();
    type_text(&mut app, "a");
    press(&mut app, KeyCode::Enter);
    harness_turn(&mut app, "a", vec![Update::Reply("  ".into())]);
    app.apply(Update::TurnEnded {
        problem: Some("Turn failed: rate limited".into()),
    });
    assert_eq!(
        texts(&app),
        [
            "user:a",
            "notice:No reply from Harness for this turn.",
            "error:Turn failed: rate limited"
        ]
    );
}

#[test]
fn input_waits_for_connection_and_stops_after_disconnect() {
    let mut app = App::new(Info::default());
    type_text(&mut app, "early");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.draft.text(), "early");
    app.apply(Update::Ready);
    assert!(press(&mut app, KeyCode::Enter).is_some());
    app.apply(Update::Disconnected("Harness closed its SDK output".into()));
    assert!(!app.busy());
    type_text(&mut app, "late");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(texts(&app)[0].starts_with("error:Harness closed"));
}

#[test]
fn connection_loss_teardown_shares_cleanup_and_keeps_provider_error_variant() {
    for (disconnect, expected) in [
        (
            Update::Disconnected("SDK closed".into()),
            ProviderReadError::RuntimeDisconnected,
        ),
        (Update::Bridge(false), ProviderReadError::BridgeDisconnected),
    ] {
        let mut app = app();
        app.bridge = true;
        app.reasoning_cycle = Some(ReasoningCycle {
            route: "fixture/fixture".into(),
            effort: "high".into(),
            confirm_by: Some(Instant::now()),
        });
        app.reasoning_flash = Some(Instant::now());
        app.context = Some(ContextSample {
            projected: Some(10),
            window: Some(100),
            view: ContextView::row("Context", "10 of 100"),
        });
        app.context_refresh_after = true;
        app.work.summary.counts.jobs = 2;
        app.apply(disconnect);
        assert!(app.reasoning_cycle.is_none());
        assert!(app.reasoning_flash.is_none());
        assert!(app.context.is_none());
        assert!(!app.context_refresh_after);
        assert_eq!(app.work.summary, Default::default());
        assert!(matches!(
            &app.provider_read,
            ProviderRead::Failed(error) if *error == expected
        ));
    }
}

#[test]
fn local_presentation_commands_work_before_ready_and_harness_actions_stay_fenced() {
    use crate::commands::Command;
    let info = Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "s1".into(),
    };
    for connection in [
        Connection::Connecting,
        Connection::Resuming,
        Connection::Unattached,
        Connection::Lost,
    ] {
        let mut app = App::new(info.clone());
        app.connection = connection;
        assert_eq!(app.run_with(Command::Help, String::new()), None);
        assert!(matches!(app.modal, Some(Modal::Help)));
        app.modal = None;
        assert_eq!(app.run_with(Command::Theme, String::new()), None);
        assert!(matches!(
            app.modal,
            Some(Modal::Picker {
                kind: PickerKind::Themes { .. },
                ..
            })
        ));
        app.modal = None;
        assert_eq!(app.run_with(Command::Thinking, "full".into()), None);
        assert_eq!(app.thinking, Thinking::Full);
        assert_eq!(app.run_with(Command::Enter, "steer".into()), None);
        assert!(app.steer);
        assert_eq!(app.run_with(Command::History, String::new()), None);
        assert!(matches!(app.modal, Some(Modal::History { .. })));
        app.modal = None;
        assert_eq!(app.run_with(Command::Clear, String::new()), None);
        assert!(matches!(
            app.toast,
            Some((ref text, _, _)) if text.contains("Screen cleared")
        ));
        assert_eq!(app.run_with(Command::Status, String::new()), None);
        assert!(texts(&app).iter().any(|row| row.contains("session s1")));
        assert_eq!(app.run_with(Command::Queue, String::new()), None);
        assert!(matches!(
            app.toast,
            Some((ref text, _, _)) if text.contains("No queued prompts")
        ));
        for (command, argument) in [
            (Command::Model, ""),
            (Command::Providers, ""),
            (Command::Settings, ""),
            (Command::Work, ""),
            (Command::Cd, "/tmp"),
            (Command::Queue, "clear"),
            (Command::Detach, ""),
            (Command::Context, ""),
            (Command::Cache, ""),
            (Command::Skills, ""),
            (Command::Turns, ""),
            (Command::Older, ""),
            (Command::Session, ""),
            (Command::Usage, ""),
            (Command::Reasoning, ""),
            (Command::Image, "/tmp/x.png"),
            (Command::Attach, "/tmp/x"),
        ] {
            app.draft.set("keep");
            assert_eq!(
                app.run_with(command, argument.to_owned()),
                None,
                "{connection:?} {command:?} {argument}"
            );
            assert_eq!(app.draft.text(), "keep", "{connection:?} {command:?}");
            assert!(
                matches!(app.toast, Some((ref text, Tone::Warning, _)) if !text.is_empty()),
                "{connection:?} {command:?}"
            );
        }
    }
    // Unattached still allows explicit recovery; Connecting/Resuming/Lost do not.
    for connection in [
        Connection::Connecting,
        Connection::Resuming,
        Connection::Lost,
    ] {
        let mut app = App::new(info.clone());
        app.connection = connection;
        app.draft.set("keep");
        assert_eq!(app.run_with(Command::New, String::new()), None);
        assert_eq!(app.run_with(Command::Resume, "s2".into()), None);
        assert_eq!(app.run_with(Command::Sessions, String::new()), None);
        assert_eq!(app.draft.text(), "keep");
    }
    let mut unattached = App::new(info);
    unattached.connection = Connection::Unattached;
    assert_eq!(
        unattached.run_with(Command::New, String::new()),
        Some(Effect::NewSession)
    );
}

#[test]
fn early_draft_and_paste_survive_ready_without_auto_submitting() {
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "s1".into(),
    });
    type_text(&mut app, "early ");
    app.paste("pasted");
    assert_eq!(app.draft.text(), "early pasted");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.draft.text(), "early pasted");
    assert!(matches!(
        app.toast,
        Some((ref text, Tone::Warning, _)) if text.contains("Still connecting to Harness")
    ));
    app.apply(Update::Ready);
    assert_eq!(app.draft.text(), "early pasted");
    assert!(app.take_effects().is_empty());
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("early pasted".into()))
    );

    let mut resuming = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "s1".into(),
    });
    resuming.apply(Update::Resuming);
    resuming.paste("queued while reopening");
    assert_eq!(press(&mut resuming, KeyCode::Enter), None);
    assert_eq!(resuming.draft.text(), "queued while reopening");
    assert!(matches!(
        resuming.toast,
        Some((ref text, Tone::Warning, _))
            if text.contains("Waiting for Harness to reopen the session")
    ));

    let mut native = App::new(Info::default());
    type_text(&mut native, "/compact");
    assert_eq!(press(&mut native, KeyCode::Enter), None);
    assert_eq!(native.draft.text(), "/compact");
    assert!(matches!(
        native.toast,
        Some((ref text, Tone::Warning, _)) if text.contains("Still connecting to Harness")
    ));
}

#[test]
fn safe_text_fast_path_matches_the_character_filter() {
    let sanitize = |text: &str| -> String {
        text.chars()
            .map(|ch| {
                if ch != '\n' && crate::display::is_terminal_control(ch) {
                    '\u{fffd}'
                } else {
                    ch
                }
            })
            .collect()
    };
    for sample in [
        "plain ASCII\n",
        "tab\tand\x1b[31m red",
        "caf\u{e9} \u{1F600}",
        "bidi \u{202e} override\u{2066}",
        "line\r\nnext",
        "format \u{061c}\u{200b}\u{feff}\u{2028}\u{2029}",
    ] {
        assert_eq!(safe_text(sample), sanitize(sample), "{sample:?}");
        assert_eq!(
            safe_text_owned(sample.to_owned()),
            sanitize(sample),
            "{sample:?}"
        );
    }
}

#[test]
fn replay_prompt_recall_tracks_history_eviction_and_resets_with_a_session() {
    let mut app = App::new(Info::default());
    app.replaying = true;
    for index in 0..(HISTORY + 12) {
        app.apply(Update::HistoricalInput(format!("prompt {index}")));
    }
    assert_eq!(app.history.len(), HISTORY);
    assert_eq!(app.history[0], "prompt 12");
    let last = format!("prompt {}", HISTORY + 11);
    assert_eq!(app.history.last().map(Prompt::text), Some(last.as_str()));
    assert!(!app.history.iter().any(Prompt::is_known));
    // A prompt from this session evicts the oldest and keeps its own shape.
    app.remember_input(Prompt::new("plain".into(), Shape::default()));
    assert_eq!(app.history.len(), HISTORY);
    assert_eq!(app.history[0], "prompt 13");
    assert!(app.history.last().is_some_and(Prompt::is_known));
    app.session_started("s2".into());
    assert!(app.history.is_empty());
}

#[test]
fn todo_snapshots_replace_each_other_and_modes_update() {
    let mut app = app();
    let todo = |status| Todo {
        text: "x".into(),
        status,
    };
    app.apply(Update::Todos(vec![todo(TodoStatus::Pending)]));
    app.apply(Update::Todos(vec![
        todo(TodoStatus::Done),
        todo(TodoStatus::Active),
    ]));
    app.apply(Update::PlanMode(true));
    app.apply(Update::PermissionInvalidated);
    app.apply(Update::Title("Fix tests".into()));
    assert_eq!(texts(&app), ["todos:2", "notice:Plan mode on"]);
    assert!(app.plan_mode);
    assert_eq!(app.title, "Fix tests");
}

#[test]
fn approvals_only_answer_the_focused_ticket_and_preserve_composer() {
    use crate::transport::{Approval, Outcome};
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(Update::ToolCall {
        id: "focused-call".into(),
        name: "fixture-write".into(),
        arguments: r#"{"path":"draft.txt"}"#.into(),
    });
    app.draft.set("a saved draft");
    let image = Image {
        name: "draft.png".into(),
        mime: "image/png",
        bytes: 1,
        data: Default::default(),
        file: None,
    };
    app.staged.push(image.clone());
    let approval = |ticket| {
        Update::Approval(Approval {
            ticket,
            tool: "fixture-write".into(),
            call: Some("focused-call".into()),
            reason: None,
            child_session: None,
            arguments: None,
        })
    };
    let ctrl = |app: &mut App, ch| chord(app, KeyCode::Char(ch), KeyModifiers::CONTROL);

    app.modal = Some(Modal::Help);
    app.apply(approval(9));
    app.apply(approval(10));
    assert!(app.modal.is_none());
    assert!(app.decision_input_idle());
    for ch in "/history12 y".chars() {
        assert_eq!(press(&mut app, KeyCode::Char(ch)), None);
    }
    app.paste("1y\n/quit");
    assert_eq!(ctrl(&mut app, 'y'), None);
    assert_eq!(ctrl(&mut app, 'g'), None);
    assert_eq!(ctrl(&mut app, 'n'), None);
    for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
        assert_eq!(
            app.key(KeyEvent::new_with_kind(
                KeyCode::Enter,
                KeyModifiers::NONE,
                kind
            )),
            None
        );
    }
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Respond(9, Reply::Approval(Outcome::AllowOnce)))
    );
    assert_eq!(app.interactions.len(), 1);
    assert!(app.decision_input_idle());
    press(&mut app, KeyCode::Down);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Respond(10, Reply::Approval(Outcome::Reject)))
    );

    app.apply(approval(11));
    assert!(app.decision_input_idle());
    assert_eq!(
        press(&mut app, KeyCode::Esc),
        Some(Effect::Respond(11, Reply::Approval(Outcome::Cancel)))
    );
    app.apply(approval(12));
    assert_eq!(
        ctrl(&mut app, 'c'),
        Some(Effect::Respond(12, Reply::Approval(Outcome::Cancel)))
    );
    app.apply(approval(13));
    app.apply(Update::ApprovalSettled { ticket: 9 }); // Stale duplicate.
    assert_eq!(app.interactions.len(), 1);
    app.apply(Update::Running(false));
    assert!(app.interactions.is_empty());
    assert_eq!(app.draft.text(), "a saved draft");
    assert_eq!(app.staged, [image]);
}

fn plan_review_questions() -> crate::transport::Questions {
    use crate::transport::{Question, Questions};
    Questions {
        ticket: 4,
        request: "r1".into(),
        items: vec![Question {
            id: "plan-review".into(),
            header: Some("Plan review".into()),
            question: "Approve this plan?".into(),
            detail: Some("1. edit".into()),
            options: vec![("Approve".into(), None), ("Keep planning".into(), None)],
            multi: false,
            plan_review: true,
        }],
    }
}

#[test]
fn pending_question_allows_wheel_and_scroll_keys_without_answering() {
    let now = Instant::now();
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    app.apply(Update::Questions(plan_review_questions()));
    app.draft.set("keep this draft");
    assert_eq!(frame(&mut app, now), 30);

    // The panel stays up, the wheel moves the transcript, and the draft
    // is untouched.
    assert!(app.transcript_wheel(false, now));
    assert_eq!(frame(&mut app, now), 29);
    assert_eq!(app.interactions.len(), 1);
    assert_eq!(app.draft.text(), "keep this draft");

    // Shift+↑/↓ and Ctrl+Home/End are transcript shortcuts, not question
    // navigation; PgUp already worked and continues to.
    app.key_at(
        KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT),
        now + Duration::from_millis(1),
    );
    assert_eq!(frame(&mut app, now + Duration::from_millis(1)), 28);
    app.key_at(
        KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
        now + Duration::from_millis(2),
    );
    assert_eq!(
        frame(&mut app, now + Duration::from_millis(2) + GLIDE),
        19,
        "PgUp scrolls a page while the panel stays open"
    );
    app.key_at(
        KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL),
        now + Duration::from_millis(3) + GLIDE,
    );
    assert_eq!(
        frame(&mut app, now + Duration::from_millis(4) + GLIDE * 2),
        30
    );
    assert_eq!(app.interactions.len(), 1);

    // Up/Down still belongs to the question; Enter answers as before.
    assert!(app.decision_input_idle());
    app.key_at(
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        now + Duration::from_millis(5),
    );
    assert_eq!(frame(&mut app, now + Duration::from_millis(5)), 30);
    assert!(matches!(
        app.key_at(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            now + Duration::from_millis(6)
        ),
        Some(Effect::Respond(4, Reply::Answers(answers)))
            if answers[0].selected == ["Keep planning"]
    ));
    assert_eq!(app.draft.text(), "keep this draft");
}

#[test]
fn mouse_wheel_does_not_scroll_under_an_approval() {
    use crate::transport::Approval;
    let now = Instant::now();
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    app.apply(Update::Approval(Approval {
        ticket: 9,
        tool: "bash".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    assert_eq!(frame(&mut app, now), 30);
    assert!(!app.transcript_wheel(false, now));
    assert_eq!(frame(&mut app, now), 30);
    assert_eq!(app.interactions.len(), 1);
}

#[test]
fn questions_show_details_and_can_be_withdrawn() {
    let mut app = app();
    let set = plan_review_questions();
    app.apply(Update::Questions(set.clone()));
    assert_eq!(texts(&app), ["assistant:**Plan review**\n\n1. edit"]);
    assert!(app.decision_input_idle());
    let Some(Effect::Respond(4, Reply::Answers(answers))) = press(&mut app, KeyCode::Enter) else {
        panic!("expected an answer");
    };
    assert_eq!(answers[0].selected, ["Approve"]);
    app.apply(Update::Questions(set));
    app.apply(Update::QuestionsWithdrawn {
        request: "r1".into(),
    });
    assert!(app.interactions.is_empty());
    assert_eq!(
        texts(&app).last().unwrap(),
        "notice:Harness withdrew its question."
    );
}

#[test]
fn pending_questions_ignore_answers_but_escape_and_ctrl_c_dismiss() {
    let mut esc = app();
    let mut app = app();
    app.apply(Update::Questions(plan_review_questions()));
    assert!(app.decision_waiting_for_idle());
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(press(&mut app, KeyCode::Char('2')), None);
    assert_eq!(press(&mut app, KeyCode::Down), None);
    assert_eq!(app.interactions.len(), 1);
    assert_eq!(
        control(&mut app, 'c'),
        Some(Effect::Respond(4, Reply::Dismissed))
    );
    assert!(app.interactions.is_empty());

    esc.apply(Update::Questions(plan_review_questions()));
    assert_eq!(
        press(&mut esc, KeyCode::Esc),
        Some(Effect::Respond(4, Reply::Dismissed))
    );
    assert!(esc.interactions.is_empty());
}

#[test]
fn conflict_cancel_and_retry_preserve_draft_and_attachments() {
    let mut app = app();
    app.draft.set("unsent");
    app.staged.push(Image {
        name: "note.txt".into(),
        mime: "text/plain",
        bytes: 10,
        data: Default::default(),
        file: Some("{}".into()),
    });
    app.apply(Update::Resuming);
    app.apply(Update::ResumeConflict {
        session: "other".into(),
        message: "locked".into(),
        startup: false,
    });
    assert!(app.connection == Connection::Ready);
    assert!(matches!(app.modal, Some(Modal::Conflict { .. })));
    assert_eq!(press(&mut app, KeyCode::Char('c')), None);
    assert!(matches!(app.modal, Some(Modal::Conflict { .. })));
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(app.modal.is_none());
    app.apply(Update::ResumeConflict {
        session: "other".into(),
        message: "locked".into(),
        startup: false,
    });
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("other".into()))
    );
    app.apply(Update::SessionChanged {
        session: "other".into(),
        resumed: true,
    });
    assert_eq!(app.draft.text(), "unsent");
    assert_eq!(app.staged.len(), 1);
}

#[test]
fn rejected_resume_restores_previous_state_and_clears_stale_navigation() {
    let mut app = app();
    app.bridge = true;
    app.draft.set("unsent");
    app.staged.push(staged_image("note.png"));
    app.open_review(Review::search("keep this search".into()));
    assert_eq!(
        app.pick_session("target".into(), Some(42)),
        Some(Effect::Resume("target".into()))
    );
    assert!(app.draft.is_empty());
    assert!(app.staged.is_empty());
    assert!(app.pending_session_view.is_some());
    assert_eq!(
        app.pending_search_navigation,
        Some(("target".to_owned(), 42))
    );

    app.apply(Update::ResumeRejected(
        "Wait for Harness to finish opening the current session".into(),
    ));
    assert_eq!(app.connection, Connection::Ready);
    assert_eq!(app.draft.text(), "unsent");
    assert_eq!(app.staged.len(), 1);
    assert_eq!(app.staged[0].name, "note.png");
    assert!(matches!(app.modal, Some(Modal::Review(_))));
    assert!(app.pending_session_view.is_none());
    assert_eq!(app.pending_search_navigation, None);
    assert!(app.switch_stash.is_none());
    assert!(texts(&app).iter().any(|row| row.contains("finish opening")));
    // The rolled-back session stages a fresh switch cleanly.
    assert_eq!(
        app.pick_session("target".into(), None),
        Some(Effect::Resume("target".into()))
    );
    assert!(app.draft.is_empty());
}

#[test]
fn rejected_new_session_restores_draft_attachments_and_view() {
    let mut app = app();
    app.draft.set("keep-draft");
    app.staged.push(staged_image("note.png"));
    app.pending_session_view = Some(Modal::Help);
    app.pending_search_navigation = Some(("stale".to_owned(), 7));
    app.begin_switch_to(None);
    assert!(app.draft.is_empty());
    assert!(app.staged.is_empty());
    assert!(app.switch_stash.is_some());

    app.apply(Update::NewSessionRejected(
        "Harness is disconnected; restart to open a session".into(),
    ));
    assert_eq!(app.connection, Connection::Ready);
    assert_eq!(app.draft.text(), "keep-draft");
    assert_eq!(app.staged.len(), 1);
    assert_eq!(app.staged[0].name, "note.png");
    assert!(matches!(app.modal, Some(Modal::Help)));
    assert!(app.pending_session_view.is_none());
    assert_eq!(app.pending_search_navigation, None);
    assert!(app.switch_stash.is_none());
    assert!(texts(&app).iter().any(|row| row.contains("disconnected")));
}

#[test]
fn rejected_new_session_keeps_unattached_connection() {
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "missing".into(),
    });
    app.connection = Connection::Unattached;
    app.draft.set("keep");
    app.begin_switch_to(None);
    app.apply(Update::NewSessionRejected(
        "Harness is disconnected; restart to open a session".into(),
    ));
    assert_eq!(app.connection, Connection::Unattached);
    assert_eq!(app.draft.text(), "keep");
    assert!(app.switch_stash.is_none());
}

#[test]
fn new_command_rejection_rolls_back_after_late_unrelated_error() {
    let mut app = app();
    app.staged.push(staged_image("note.png"));
    app.pending_search_navigation = Some(("stale".to_owned(), 7));
    type_text(&mut app, "/new");
    assert_eq!(press(&mut app, KeyCode::Enter), Some(Effect::NewSession));
    assert!(app.staged.is_empty());
    assert!(app.switch_stash.is_some());

    // An unrelated failure while the staged transition is outstanding
    // must neither roll it back nor drop its pending search state.
    app.apply(Update::Failed("an unrelated asynchronous error".into()));
    assert!(app.switch_stash.is_some());
    assert!(app.staged.is_empty());
    assert_eq!(app.pending_search_navigation, Some(("stale".to_owned(), 7)));

    app.apply(Update::NewSessionRejected(
        "A session, directory or model change is in progress; try /new when it finishes".into(),
    ));
    assert_eq!(app.staged.len(), 1);
    assert_eq!(app.staged[0].name, "note.png");
    assert_eq!(app.info.session, "s1");
    assert_eq!(app.connection, Connection::Ready);
    assert!(app.modal.is_none());
    assert!(app.pending_session_view.is_none());
    assert_eq!(app.pending_search_navigation, None);
    assert!(app.switch_stash.is_none());
    assert!(texts(&app).iter().any(|row| row.contains("in progress")));
}

#[test]
fn unrelated_failure_does_not_cancel_a_queued_switch() {
    let mut app = app();
    app.bridge = true;
    app.draft.set("unsent");
    app.staged.push(staged_image("note.png"));
    app.open_review(Review::search("keep this search".into()));
    assert_eq!(
        app.pick_session("target".into(), Some(42)),
        Some(Effect::Resume("target".into()))
    );
    app.apply(Update::Resuming);
    app.apply(Update::Failed("an unrelated asynchronous error".into()));
    assert_eq!(app.connection, Connection::Resuming);
    assert!(app.switch_stash.is_some());
    assert!(app.pending_session_view.is_some());
    assert_eq!(
        app.pending_search_navigation,
        Some(("target".to_owned(), 42))
    );
    assert!(app.draft.is_empty());
    assert!(app.staged.is_empty());
    assert!(app.modal.is_none());

    // The genuine failure path still rolls everything back and keeps the
    // search hit for retry from the restored view.
    app.apply(Update::ResumeFailed("session missing".into()));
    assert_eq!(app.connection, Connection::Ready);
    assert_eq!(app.draft.text(), "unsent");
    assert_eq!(app.staged.len(), 1);
    assert!(matches!(app.modal, Some(Modal::Review(_))));
    assert!(app.pending_session_view.is_none());
    assert_eq!(
        app.pending_search_navigation,
        Some(("target".to_owned(), 42))
    );
    assert!(app.switch_stash.is_none());
}

#[test]
fn conflict_modal_captures_detected_herdr_pane() {
    let mut plain = app();
    assert!(!plain.herdr_pane);
    plain.apply(Update::Resuming);
    plain.apply(Update::ResumeConflict {
        session: "other".into(),
        message: "locked".into(),
        startup: false,
    });
    assert!(matches!(
        plain.modal,
        Some(Modal::Conflict {
            in_herdr: false,
            ..
        })
    ));
    press(&mut plain, KeyCode::Esc);

    let mut detected = app();
    detected.herdr_pane = true;
    detected.apply(Update::Resuming);
    detected.apply(Update::ResumeConflict {
        session: "other".into(),
        message: "locked".into(),
        startup: false,
    });
    assert!(matches!(
        detected.modal,
        Some(Modal::Conflict { in_herdr: true, .. })
    ));
    assert_eq!(
        press(&mut detected, KeyCode::Enter),
        Some(Effect::Resume("other".into()))
    );
    assert!(detected.modal.is_none());
}

#[test]
fn startup_conflict_cancel_stays_unattached_and_keeps_draft() {
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "old".into(),
    });
    app.draft.set("keep");
    app.apply(Update::Resuming);
    app.apply(Update::ResumeConflict {
        session: "old".into(),
        message: "locked".into(),
        startup: true,
    });
    assert_eq!(app.connection, Connection::Unattached);
    assert!(matches!(app.modal, Some(Modal::Conflict { .. })));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.connection, Connection::Unattached);
    assert_eq!(app.draft.text(), "keep");
    assert!(app.modal.is_none());
}

#[test]
fn failed_reopen_restores_initiating_search_without_consuming_draft() {
    let mut app = app();
    app.bridge = true;
    app.draft.set("unsent");
    app.open_review(Review::search("keep this search".into()));
    assert_eq!(
        app.pick_session("missing".into(), None),
        Some(Effect::Resume("missing".into()))
    );
    assert!(app.modal.is_none());
    app.apply(Update::Resuming);
    app.apply(Update::Failed("an unrelated asynchronous error".into()));
    assert!(app.pending_session_view.is_some());
    app.apply(Update::ResumeConflict {
        session: "missing".into(),
        message: "locked".into(),
        startup: false,
    });
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.modal, Some(Modal::Review(_))));
    assert_eq!(
        app.pick_session("missing".into(), None),
        Some(Effect::Resume("missing".into()))
    );
    app.apply(Update::Resuming);
    app.apply(Update::ResumeFailed("session missing".into()));
    assert!(matches!(app.modal, Some(Modal::Review(_))));
    assert!(app.pending_session_view.is_none());
    assert!(app.connection == Connection::Ready);
    assert_eq!(app.draft.text(), "unsent");
    assert!(
        texts(&app)
            .iter()
            .any(|row| row.contains("session missing"))
    );
}

#[test]
fn search_navigation_survives_failure_and_conflict_until_ready() {
    use crate::transport::{SearchHit, SearchPage};
    let mut app = app();
    app.bridge = true;
    let Some(Effect::Control(Control::SessionSearch { request_id, .. })) =
        app.open_review(Review::search("needle".into()))
    else {
        panic!("expected a search request");
    };
    app.apply(Update::SessionSearch {
        request_id,
        query: "needle".into(),
        cursor: None,
        result: Ok(SearchPage {
            hits: vec![SearchHit {
                session: SessionEntry {
                    id: "target".into(),
                    title: None,
                    opened_ms: 0,
                    cwd: None,
                    live: false,
                    delegated: false,
                    title_unavailable: false,
                    title_loaded: true,
                    resume_id: Some("target".into()),
                },
                seq: 42,
                snippet: "the needle".into(),
            }],
            next_cursor: None,
        }),
    });
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("target".into()))
    );
    assert_eq!(
        app.pending_search_navigation,
        Some(("target".to_owned(), 42))
    );
    // Ordinary failure restores the search view and keeps the seq.
    app.apply(Update::Resuming);
    app.apply(Update::ResumeFailed("session missing".into()));
    assert!(matches!(app.modal, Some(Modal::Review(_))));
    assert_eq!(
        app.pending_search_navigation,
        Some(("target".to_owned(), 42))
    );
    // Retry, then a writer conflict: cancelling back to the search
    // view still keeps the seq pending.
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("target".into()))
    );
    app.apply(Update::Resuming);
    app.apply(Update::ResumeConflict {
        session: "target".into(),
        message: "write lease held".into(),
        startup: false,
    });
    assert_eq!(
        app.pending_search_navigation,
        Some(("target".to_owned(), 42))
    );
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.modal, Some(Modal::Review(_))));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("target".into()))
    );
    // No navigation before Ready; SessionChanged alone does not fire.
    app.apply(Update::SessionChanged {
        session: "target".into(),
        resumed: true,
    });
    assert!(app.modal.is_none());
    app.apply(Update::Ready);
    assert_eq!(app.pending_search_navigation, None);
    assert!(
        app.take_effects().iter().any(|effect| matches!(
            effect,
            Effect::Control(Control::OlderHistory { read, .. })
                if read.before_seq == 43
        )),
        "navigation reads the page ending at the matched seq"
    );
    assert!(matches!(app.modal, Some(Modal::Review(_))));

    // Attaching to a different session abandons pending navigation,
    // and disconnect clears it too.
    app.pending_search_navigation = Some(("elsewhere".to_owned(), 7));
    app.apply(Update::SessionChanged {
        session: "third".into(),
        resumed: true,
    });
    assert_eq!(app.pending_search_navigation, None);
    app.pending_search_navigation = Some(("elsewhere".to_owned(), 7));
    app.apply(Update::Disconnected("gone".into()));
    assert_eq!(app.pending_search_navigation, None);
}

#[test]
fn resume_and_cd_take_arguments() {
    let mut app = app();
    type_text(&mut app, "/res");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.draft.text(), "/resume ");
    type_text(&mut app, "abc");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("abc".into()))
    );
    app.apply(Update::SessionChanged {
        session: "abc".into(),
        resumed: true,
    });
    assert_eq!(app.info.session, "abc");
    assert!(texts(&app)[0].starts_with("notice:Resumed this session"));
    app.apply(Update::Ready);
    type_text(&mut app, "/cd src");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Cd("src".into()))
    );
    app.apply(Update::Cwd("/work/src".into()));
    assert_eq!(app.info.cwd, "/work/src");
    app.apply(Update::Failed("Could not resume x: missing".into()));
    assert_eq!(
        texts(&app).last().unwrap(),
        "error:Could not resume x: missing"
    );
}

#[test]
fn required_local_arguments_complete_and_raw_remainders_stay_literal() {
    for (typed, completed) in [
        ("/cD", "/cd "),
        ("/IMAGE", "/image "),
        ("/ATTACH", "/attach "),
    ] {
        let mut app = app();
        type_text(&mut app, typed);
        assert_eq!(press(&mut app, KeyCode::Enter), None, "{typed}");
        assert_eq!(app.draft.text(), completed);
    }
    let remainder = "\"雪  two words/Case.GIF\"";
    for (name, effect) in [
        ("/RESUME", Effect::Resume(remainder.into())),
        ("/CD", Effect::Cd(remainder.into())),
        ("/IMAGE", Effect::Attach(remainder.into())),
        (
            "/ATTACH",
            Effect::Control(Control::AttachFile {
                path: remainder.into(),
            }),
        ),
    ] {
        let mut app = app();
        let line = format!("   {name}\u{2003}  {remainder}  ");
        type_text(&mut app, &line);
        assert_eq!(press(&mut app, KeyCode::Enter), Some(effect), "{line}");
    }
    let mut app = app();
    app.bridge = true;
    type_text(&mut app, "/SESSIONS   雪  two words  ");
    assert!(matches!(press(&mut app, KeyCode::Enter),
            Some(Effect::Control(Control::SessionSearch { query, .. })) if query == "雪  two words"));
}

#[test]
fn bare_resume_opens_the_sessions_picker_while_partial_res_still_completes() {
    // Partial `/res` + Enter completes to `/resume ` and does not open.
    let mut app = app();
    type_text(&mut app, "/res");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.draft.text(), "/resume ");
    assert!(app.modal.is_none());
    // Partial `/res` + Tab does the same.
    let mut app = fresh_app();
    type_text(&mut app, "/res");
    assert_eq!(press(&mut app, KeyCode::Tab), None);
    assert_eq!(app.draft.text(), "/resume ");
    assert!(app.modal.is_none());
    // Exact `/resume` + Tab adds the space without opening.
    for typed in ["/resume", "/ReSuMe"] {
        let mut app = fresh_app();
        type_text(&mut app, typed);
        assert_eq!(press(&mut app, KeyCode::Tab), None, "{typed}");
        assert_eq!(app.draft.text(), "/resume ", "{typed}");
        assert!(app.modal.is_none(), "{typed}");
    }
    // Exact bare `/resume` + Enter opens the picker and clears the draft.
    for typed in ["/resume", "/ReSuMe", "/resume "] {
        let mut app = fresh_app();
        app.bridge = true;
        type_text(&mut app, typed);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Effect::Control(Control::Sessions)),
            "{typed}"
        );
        assert_eq!(app.draft.text(), "", "{typed}");
        assert!(matches!(app.modal, Some(Modal::Sessions(_))), "{typed}");
    }
    // `/resume ` + Tab has no completion and opens nothing.
    let mut app = fresh_app();
    type_text(&mut app, "/resume ");
    assert_eq!(press(&mut app, KeyCode::Tab), None);
    assert_eq!(app.draft.text(), "/resume ");
    assert!(app.modal.is_none());
    // Exact bare `/resume` opens the same picker as `/sessions`.
    let mut app = fresh_app();
    type_text(&mut app, "/sessions");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Sessions))
    );
    assert!(matches!(app.modal, Some(Modal::Sessions(_))));
}

#[test]
fn cwd_pending_preserves_live_directory_and_unsent_draft() {
    let mut app = app();
    app.apply(Update::Cwd("/work/current".into()));
    app.apply(Update::Running(true));
    app.draft.set("/cd 雪 day");
    assert_eq!(app.submit(), None);
    assert_eq!(app.draft.text(), "/cd 雪 day");
    app.apply(Update::Settled { error: None });
    app.tick(Instant::now() + TOAST + Duration::from_millis(1));
    assert_eq!(app.submit(), Some(Effect::Cd("雪 day".into())));
    assert!(app.cwd_pending);
    // The static pending label is redrawn on input and SDK updates, not a timer.
    assert_eq!(app.deadline(Instant::now()), None);
    assert_eq!(app.info.cwd, "/work/current");
    app.draft.set("/cd another");
    assert_eq!(app.submit(), None);
    app.draft.set("/new");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.draft.text(), "/new");
    app.draft.set("follow-up");
    assert_eq!(app.submit(), None);
    assert_eq!(app.draft.text(), "follow-up");
    app.apply(Update::CwdFailed("Directory is missing; retry /cd".into()));
    assert!(!app.cwd_pending);
    assert_eq!(app.info.cwd, "/work/current");
    assert_eq!(
        texts(&app).last().unwrap(),
        "error:Directory is missing; retry /cd"
    );
    assert_eq!(app.submit(), Some(Effect::Submit("follow-up".into())));
}

#[test]
fn session_switch_refuses_input_until_ready_then_stashes_on_success() {
    let mut app = app();
    app.draft.set("unsent for old session");
    app.staged.push(Image {
        name: "old-workspace.txt".into(),
        mime: "text/plain",
        bytes: 10,
        data: Default::default(),
        file: Some("{}".into()),
    });
    app.apply(Update::Resuming);
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    app.apply(Update::Ready);
    app.apply(Update::Failed("Could not resume: occupied".into()));
    assert_eq!(app.draft.text(), "unsent for old session");
    assert_eq!(app.staged.len(), 1);

    assert_eq!(
        app.pick_session("other".into(), None),
        Some(Effect::Resume("other".into()))
    );
    app.apply(Update::Resuming);
    app.apply(Update::SessionChanged {
        session: "other".into(),
        resumed: true,
    });
    assert!(app.draft.is_empty());
    assert!(app.staged.is_empty());
    assert_eq!(app.info.session, "other");
    // Returning restores the stashed draft and staged file exactly.
    app.apply(Update::Ready);
    assert_eq!(
        app.pick_session("s1".into(), None),
        Some(Effect::Resume("s1".into()))
    );
    app.apply(Update::Resuming);
    app.apply(Update::SessionChanged {
        session: "s1".into(),
        resumed: true,
    });
    assert_eq!(app.draft.text(), "unsent for old session");
    assert_eq!(app.staged.len(), 1);
    assert_eq!(app.staged[0].name, "old-workspace.txt");
    // Unstage (empty-draft Backspace) before the native-command tail:
    // staged attachments legitimately refuse native commands.
    app.draft.clear();
    press(&mut app, KeyCode::Backspace);
    assert!(app.staged.is_empty());
    app.draft.set("/plan");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    app.apply(Update::HistoryEnd {
        complete: true,
        oldest_seq: Some(0),
    });
    app.apply(Update::Ready);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/plan".into()))
    );
}

#[test]
fn failed_startup_resume_requires_explicit_new_or_retry() {
    let mut app = App::new(Info::default());
    app.apply(Update::Resuming);
    app.apply(Update::StartupResumeFailed(
        "that session does not exist".into(),
    ));
    app.draft.set("must not be sent elsewhere");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.draft.text(), "must not be sent elsewhere");
    app.draft.set("/resume exact");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("exact".into()))
    );
    app.draft.set("/new");
    assert_eq!(press(&mut app, KeyCode::Enter), Some(Effect::NewSession));
}

#[test]
fn failed_resume_helpers_preserve_connection_rollback_and_notice_order() {
    // ResumeFailed rolls back and restores the initiating view, notifies
    // and pushes the same text as one error cell, without touching
    // pending search navigation.
    let mut app = app();
    app.bridge = true;
    app.draft.set("outgoing");
    app.open_review(Review::search("keep".into()));
    assert_eq!(
        app.pick_session("target".into(), Some(7)),
        Some(Effect::Resume("target".into()))
    );
    app.apply(Update::Resuming);
    app.apply(Update::ResumeFailed("missing".into()));
    assert_eq!(app.connection, Connection::Ready);
    assert_eq!(app.draft.text(), "outgoing");
    assert!(matches!(app.modal, Some(Modal::Review(_))));
    assert_eq!(app.pending_search_navigation, Some(("target".into(), 7)));
    assert_eq!(app.toast.as_ref().unwrap().0, "missing");
    assert_eq!(texts(&app).last().unwrap(), "error:missing");

    // StartupResumeFailed also rolls back, but leaves the connection
    // Unattached, pushes the retry notice after the error, and does not
    // overwrite the footer toast or pending search navigation.
    let mut app = fresh_app();
    app.bridge = true;
    app.draft.set("early");
    app.apply(Update::Resuming);
    app.pending_search_navigation = Some(("target".into(), 9));
    app.toast = Some(("unchanged".into(), Tone::Info, Instant::now()));
    app.apply(Update::StartupResumeFailed("missing".into()));
    assert_eq!(app.connection, Connection::Unattached);
    assert_eq!(app.draft.text(), "early");
    assert_eq!(app.pending_search_navigation, Some(("target".into(), 9)));
    assert_eq!(app.toast.as_ref().unwrap().0, "unchanged");
    assert_eq!(
        texts(&app),
        [
            "error:missing",
            "notice:Use /new to start a fresh session, or /resume to retry."
        ]
    );
}

#[test]
fn replay_restores_bounded_prompt_recall_without_echoing_it_twice() {
    let mut app = app();
    app.apply(Update::HistoryStart);
    for i in 0..HISTORY + 2 {
        app.apply(Update::HistoricalInput(format!("prompt {i}")));
    }
    app.apply(Update::HistoricalInput(format!("prompt {}", HISTORY + 1)));
    app.apply(Update::HistoricalInput(String::new()));
    app.apply(Update::HistoryEnd {
        complete: false,
        oldest_seq: Some(5),
    });
    app.apply(Update::HistoricalInput("unexpected late input".into()));
    assert_eq!(app.history.len(), HISTORY);
    assert_eq!(app.history[0], "prompt 2");
    assert_eq!(
        texts(&app),
        ["notice:Most recent history restored from Harness · new activity follows"]
    );
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), format!("prompt {}", HISTORY + 1));
}

#[test]
fn replay_recall_preserves_raw_input_as_an_opaque_prompt() {
    let mut app = app();
    app.apply(Update::HistoryStart);
    let raw = "hello\r\nworld\t\u{1b}  ";
    app.apply(Update::HistoricalInput(raw.into()));
    app.apply(Update::HistoryEnd {
        complete: true,
        oldest_seq: None,
    });
    app.recall(-1);
    assert_eq!(app.draft.text(), raw);
    assert!(app.draft.has_paste());
    assert_eq!(app.draft.collapsed_pastes().len(), 1);
    assert!(matches!(app.submit(), Some(Effect::Submit(ref text)) if text == raw));
}

#[test]
fn replay_recall_keeps_single_line_commands_visible_and_executable() {
    let mut app = app();
    app.apply(Update::HistoryStart);
    app.apply(Update::HistoricalInput("/plan".into()));
    app.apply(Update::HistoryEnd {
        complete: true,
        oldest_seq: None,
    });
    app.recall(-1);
    assert_eq!(app.draft.text(), "/plan");
    assert!(app.draft.collapsed_pastes().is_empty());
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/plan".into()))
    );
}

#[test]
fn staged_images_travel_with_the_next_prompt() {
    let image = |name: &str| Image {
        name: name.into(),
        mime: "image/png",
        bytes: 10,
        data: String::from("AA==").into(),
        file: None,
    };
    let mut app = app();
    type_text(&mut app, "/image shot.png");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Attach("shot.png".into()))
    );
    app.attached(Ok(image("shot.png")));
    app.attached(Err("missing.png: not found".into()));
    app.attached(Ok(image("two.png")));
    press(&mut app, KeyCode::Backspace);
    assert_eq!(app.staged.len(), 1);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit(String::new()))
    );
    app.attached(Ok(image("late.png")));
    app.apply(Update::Accepted);
    assert_eq!(app.staged, [image("late.png")]);
    type_text(&mut app, "/detach");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::DetachFiles))
    );
    assert!(app.staged.is_empty());
}

#[test]
fn staged_image_backing_survives_rejection_removal_and_switch_stash() {
    let mut app = app();
    let first = staged_image("first.gif");
    let first_data = first.data.downgrade();
    let second = staged_image("second.gif");
    let second_data = second.data.downgrade();
    app.attached(Ok(first));
    app.attached(Ok(second));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit(String::new()))
    );
    app.apply(Update::Rejected("not admitted".into()));
    assert_eq!(app.staged.len(), 2);
    assert!(first_data.upgrade().is_some() && second_data.upgrade().is_some());
    press(&mut app, KeyCode::Backspace);
    assert!(second_data.upgrade().is_none());
    // Switching away stashes the staged image without copying its
    // payload: the same shared backing survives the round trip.
    assert_eq!(
        app.pick_session("new".into(), None),
        Some(Effect::Resume("new".into()))
    );
    assert!(app.staged.is_empty());
    app.apply(Update::SessionChanged {
        session: "new".into(),
        resumed: true,
    });
    assert!(first_data.upgrade().is_some());
    app.apply(Update::Ready);
    assert_eq!(
        app.pick_session("s1".into(), None),
        Some(Effect::Resume("s1".into()))
    );
    app.apply(Update::SessionChanged {
        session: "s1".into(),
        resumed: true,
    });
    assert_eq!(app.staged.len(), 1);
    assert_eq!(app.staged[0].name, "first.gif");
    assert!(first_data.upgrade().is_some());
    press(&mut app, KeyCode::Backspace);
    assert!(first_data.upgrade().is_none());
}

#[test]
fn draft_cursor_paste_and_staged_round_trip_per_session() {
    let mut app = app();
    app.draft.set("hello a-session");
    assert!(app.draft.paste_collapsed(&"p".repeat(300)));
    for _ in 0..5 {
        press(&mut app, KeyCode::Left);
    }
    let cursor = app.draft.layout(80).cursor;
    app.stage(staged_image("a.gif"));
    let staged_ids = app.staged_ids.clone();

    assert_eq!(
        app.pick_session("other".into(), None),
        Some(Effect::Resume("other".into()))
    );
    app.apply(Update::Resuming);
    app.apply(Update::SessionChanged {
        session: "other".into(),
        resumed: true,
    });
    assert!(app.draft.is_empty() && app.staged.is_empty());
    app.draft.set("b-draft");
    app.apply(Update::Ready);

    assert_eq!(
        app.pick_session("s1".into(), None),
        Some(Effect::Resume("s1".into()))
    );
    app.apply(Update::SessionChanged {
        session: "s1".into(),
        resumed: true,
    });
    assert!(app.draft.text().starts_with("hello a-session"));
    assert!(app.draft.has_paste());
    assert_eq!(app.draft.layout(80).cursor, cursor);
    assert_eq!(app.staged_ids, staged_ids);
    assert_eq!(app.staged[0].name, "a.gif");

    // And B's draft is still there on its own return.
    app.apply(Update::Ready);
    assert_eq!(
        app.pick_session("other".into(), None),
        Some(Effect::Resume("other".into()))
    );
    assert_eq!(app.draft.text(), "b-draft");
}

#[test]
fn text_typed_while_reopening_belongs_to_target_and_survives_failure() {
    let mut app = app();
    app.draft.set("a-draft");
    assert_eq!(
        app.pick_session("target".into(), None),
        Some(Effect::Resume("target".into()))
    );
    app.apply(Update::Resuming);
    type_text(&mut app, "for-b");
    assert_eq!(app.draft.text(), "for-b");
    // Enter still refuses while reopening, and the toast is true:
    // the text is the target session's now.
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.draft.text(), "for-b");

    // Failure rolls back to A's visible draft; B's text is retained
    // in B's stash, not lost.
    app.apply(Update::ResumeFailed("session missing".into()));
    assert_eq!(app.draft.text(), "a-draft");
    assert_eq!(
        app.pick_session("target".into(), None),
        Some(Effect::Resume("target".into()))
    );
    assert_eq!(app.draft.text(), "for-b");
    app.apply(Update::Resuming);
    app.apply(Update::SessionChanged {
        session: "target".into(),
        resumed: true,
    });
    assert_eq!(app.draft.text(), "for-b");

    // Conflict-cancel rolls back the same way; retry keeps B's text.
    app.apply(Update::Ready);
    assert_eq!(
        app.pick_session("s1".into(), None),
        Some(Effect::Resume("s1".into()))
    );
    app.apply(Update::Resuming);
    type_text(&mut app, "-edited");
    app.apply(Update::ResumeConflict {
        session: "s1".into(),
        message: "write lease held".into(),
        startup: false,
    });
    press(&mut app, KeyCode::Esc);
    // Back in the target session view: its draft is restored, and
    // the text typed while reopening s1 waits in s1's stash.
    assert_eq!(app.draft.text(), "for-b");
    assert_eq!(
        app.pick_session("s1".into(), None),
        Some(Effect::Resume("s1".into()))
    );
    assert_eq!(app.draft.text(), "a-draft-edited");
}

#[test]
fn new_switch_stashes_the_outgoing_draft() {
    let mut app = app();
    app.draft.set("keep-for-s1");
    // The typed-/new arm calls exactly this before returning
    // Effect::NewSession (covered by the shortcut-recovery test).
    app.begin_switch_to(None);
    app.session_started("fresh".into());
    assert!(app.draft.is_empty());
    assert_eq!(
        app.pick_session("s1".into(), None),
        Some(Effect::Resume("s1".into()))
    );
    assert_eq!(app.draft.text(), "keep-for-s1");
}

#[test]
fn switch_parking_helpers_share_guards_and_clear_find_before_returning() {
    // Same-session switch and /new before attach both no-op the switch
    // but still clear find; find-pin ownership is left to the viewport.
    let mut app = app();
    app.open_find("needle");
    app.begin_switch_to(Some("s1"));
    assert!(app.find.is_none());
    assert!(app.switch_stash.is_none());
    assert!(app.draft.text().is_empty());

    let mut unattached = App::new(Info::default());
    unattached.open_find("needle");
    unattached.begin_switch_to(None);
    assert!(unattached.find.is_none());
    assert!(unattached.switch_stash.is_none());

    // A concurrent switch leaves the in-flight switch and live draft
    // untouched, but still clears find before its guard returns.
    let mut switching = fresh_app();
    switching.draft.set("outgoing");
    switching.begin_switch_to(Some("s2"));
    assert_eq!(
        switching.switch_stash,
        Some(("s1".to_owned(), "s2".to_owned()))
    );
    switching.draft.set("live-for-s2");
    switching.open_find("needle");
    switching.begin_switch_to(None);
    assert!(switching.find.is_none());
    assert_eq!(
        switching.switch_stash,
        Some(("s1".to_owned(), "s2".to_owned()))
    );
    assert_eq!(switching.draft.text(), "live-for-s2");

    // `/new` parks the outgoing draft with an empty target slot.
    let mut fresh = fresh_app();
    fresh.draft.set("park me");
    fresh.begin_switch_to(None);
    assert_eq!(fresh.switch_stash, Some(("s1".to_owned(), String::new())));
    assert!(fresh.draft.is_empty());
}

#[test]
fn stash_eviction_is_bounded_by_composer_limit_and_warned() {
    // Each draft fits the composer limit alone; two together exceed
    // the aggregate retention bound (which tracks `Composer::LIMIT`).
    let draft_len = crate::composer::LIMIT / 2 + 1;
    let mut app = app();
    app.draft.set(&"a".repeat(draft_len));
    assert_eq!(
        app.pick_session("sb".into(), None),
        Some(Effect::Resume("sb".into()))
    );
    app.apply(Update::SessionChanged {
        session: "sb".into(),
        resumed: true,
    });
    app.apply(Update::Ready);
    app.draft.set(&"b".repeat(draft_len));
    // Stashing B exceeds the aggregate bound: A's stash is
    // evicted, explicitly.
    assert_eq!(
        app.pick_session("sc".into(), None),
        Some(Effect::Resume("sc".into()))
    );
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(text, _, _)| text.contains("Discarded saved draft for s1")),
        "{:?}",
        app.toast
    );
    app.apply(Update::SessionChanged {
        session: "sc".into(),
        resumed: true,
    });
    app.apply(Update::Ready);
    assert_eq!(
        app.pick_session("s1".into(), None),
        Some(Effect::Resume("s1".into()))
    );
    assert!(app.draft.is_empty(), "evicted draft does not come back");
    app.apply(Update::SessionChanged {
        session: "s1".into(),
        resumed: true,
    });
    app.apply(Update::Ready);
    assert_eq!(
        app.pick_session("sb".into(), None),
        Some(Effect::Resume("sb".into()))
    );
    assert_eq!(app.draft.text(), "b".repeat(draft_len));
}

#[test]
fn no_argument_commands_reject_suffixes_without_effects() {
    for (line, usage) in [
        ("/HELP now", "/help"),
        ("/history search", "/history"),
        ("/NEW now", "/new"),
        (" /clear   old output ", "/clear"),
        ("/status now", "/status"),
        ("/detach  first.png", "/detach"),
        ("/quit later", "/quit or /exit"),
        ("/EXIT later", "/quit or /exit"),
        ("/providers add", "/providers"),
        ("/settings extra", "/settings"),
        ("/theme tide", "/theme"),
        ("/SESSION query", "/session"),
        ("/turns 2", "/turns"),
        ("/older 2", "/older"),
        ("/work 2", "/work"),
        ("/usage now", "/usage"),
        ("/context now", "/context"),
        ("/todos extra", "/todos"),
        ("/skills name", "/skills"),
    ] {
        let mut app = app();
        app.push(Cell::Notice("keep transcript".into()));
        app.staged.push(Image {
            name: "first.png".into(),
            mime: "image/png",
            bytes: 1,
            data: Default::default(),
            file: None,
        });
        app.draft.set(line);
        let original = app.draft.text().to_owned();
        assert_eq!(press(&mut app, KeyCode::Enter), None, "{line}");
        assert_eq!(app.draft.text(), original, "{line}");
        assert!(texts(&app).iter().any(|s| s == "notice:keep transcript"));
        assert_eq!(app.staged.len(), 1, "{line}");
        assert!(app.modal.is_none() && !app.admitting, "{line}");
        assert_eq!(app.toast.as_ref().unwrap().0, format!("Usage: {usage}"));
    }
}

#[test]
fn view_command_and_ctrl_o_switch_modes_without_touching_reasoning() {
    let mut app = app();
    type_text(&mut app, "/thinking full");
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "/view focus");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(
        (app.display, app.thinking),
        (Display::Focus, Thinking::Full)
    );
    assert!(app.toast.as_ref().unwrap().0.starts_with("View: focus"));
    // Ctrl-O opens Detailed and returns to the mode chosen before it.
    chord(&mut app, KeyCode::Char('o'), KeyModifiers::CONTROL);
    assert_eq!(
        (app.display, app.thinking),
        (Display::Detailed, Thinking::Full)
    );
    chord(&mut app, KeyCode::Char('o'), KeyModifiers::CONTROL);
    assert_eq!(app.display, Display::Focus);
    // Reasoning changes leave the display mode alone.
    type_text(&mut app, "/thinking hidden");
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        (app.display, app.thinking),
        (Display::Focus, Thinking::Hidden)
    );
    // The picker marks the current mode and applies a choice.
    type_text(&mut app, "/view");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.picker_kind(), Some(&PickerKind::DisplayModes));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none());
    assert_eq!(app.display, Display::Normal);
    // A mode is presentation only: the transcript cells are unchanged.
    app.apply(Update::ToolCall {
        id: "1".into(),
        name: "bash".into(),
        arguments: "{}".into(),
    });
    let before = texts(&app);
    for mode in ["focus", "detailed", "normal"] {
        type_text(&mut app, &format!("/view {mode}"));
        press(&mut app, KeyCode::Enter);
        assert_eq!(texts(&app), before, "{mode}");
    }
}

#[test]
fn diffs_command_toggles_and_rejects_unknown_arguments() {
    let mut app = app();
    assert!(app.diffs && app.transcript_view().diffs);
    for (line, diffs) in [
        ("/diffs", false),
        ("/diffs", true),
        ("/DIFFS off", false),
        ("/diffs off", false),
        ("/diffs on", true),
    ] {
        type_text(&mut app, line);
        assert_eq!(press(&mut app, KeyCode::Enter), None, "{line}");
        assert_eq!(app.diffs, diffs, "{line}");
        assert_eq!(app.transcript_view().diffs, diffs);
        let toast = &app.toast.as_ref().unwrap().0;
        assert!(
            toast.starts_with(if diffs { "Diffs: on" } else { "Diffs: off" }),
            "{toast}"
        );
        assert!(app.draft.text().is_empty());
    }
    // Presentation only: the display mode and reasoning are untouched.
    assert_eq!((app.display, app.thinking), Default::default());
}

#[test]
fn tool_results_carry_safe_applied_diffs_and_drop_them_on_failure() {
    use crate::transport::{AppliedDiffs, FileDiff};
    let diffs = || {
        Some(AppliedDiffs {
            hunks: vec![FileDiff {
                path: "a.rs\u{1b}[2J".into(),
                old: Some("keep\n\told".into()),
                new: "keep\n\tnew\u{1b}[31m".into(),
            }],
            omitted: 0,
        })
    };
    let mut app = app();
    app.apply(Update::TurnStarted);
    for (id, error) in [("ok", false), ("bad", true)] {
        app.apply(Update::ToolCall {
            id: id.into(),
            name: "edit".into(),
            arguments: r#"{"file_path":"a.rs"}"#.into(),
        });
        app.apply(Update::ToolResult {
            id: id.into(),
            output: "done".into(),
            error,
            diffs: diffs(),
        });
    }
    // A result whose call is not shown still keeps its diff.
    app.apply(Update::ToolResult {
        id: "orphan".into(),
        output: "done".into(),
        error: false,
        diffs: diffs(),
    });
    let tools: Vec<_> = app
        .transcript
        .cells()
        .filter_map(|cell| match cell {
            Cell::Tool(tool) => Some(tool),
            _ => None,
        })
        .collect();
    let applied = tools[0].diff.as_ref().unwrap();
    assert_eq!(applied.hunks[0].path, "a.rs�[2J");
    assert_eq!(
        applied.hunks[0].lines,
        [
            (crate::diff::Mark::Context, "keep".to_owned()),
            (crate::diff::Mark::Removed, "    old".to_owned()),
            (crate::diff::Mark::Added, "    new�[31m".to_owned()),
        ]
    );
    assert!(tools[1].diff.is_none());
    assert!(tools[2].diff.is_some());
}

#[test]
fn applied_diffs_compare_raw_text_before_sanitizing_rendered_lines() {
    use crate::transport::{AppliedDiffs, FileDiff};
    let mut app = app();
    app.apply(Update::TurnStarted);
    app.apply(Update::ToolCall {
        id: "e".into(),
        name: "edit".into(),
        arguments: r#"{"file_path":"a.rs"}"#.into(),
    });
    app.apply(Update::ToolResult {
        id: "e".into(),
        output: "done".into(),
        error: false,
        diffs: Some(AppliedDiffs {
            hunks: vec![
                FileDiff {
                    path: "a.rs".into(),
                    old: Some("old\ttab".into()),
                    new: "old    tab".into(),
                },
                FileDiff {
                    path: "a.rs".into(),
                    old: Some("x\u{1}y".into()),
                    new: "x\u{2}y".into(),
                },
            ],
            omitted: 0,
        }),
    });
    let tool = app
        .transcript
        .cells()
        .find_map(|cell| match cell {
            Cell::Tool(tool) if tool.id == "e" => Some(tool),
            _ => None,
        })
        .unwrap();
    let applied = tool.diff.as_ref().expect("applied diff");
    assert_eq!((applied.added, applied.removed), (2, 2));
    assert_eq!(
        applied.hunks[0].lines,
        [
            (crate::diff::Mark::Removed, "old    tab".to_owned()),
            (crate::diff::Mark::Added, "old    tab".to_owned()),
        ]
    );
    assert_eq!(
        applied.hunks[1].lines,
        [
            (crate::diff::Mark::Removed, "x�y".to_owned()),
            (crate::diff::Mark::Added, "x�y".to_owned()),
        ]
    );
}

#[test]
fn approval_wait_pauses_the_verb_clock_without_finishing_the_turn() {
    use crate::transport::{Approval, Stream};
    let mut app = app();
    let t0 = Instant::now();
    let at = |secs| t0 + Duration::from_secs(secs);
    app.apply_at(Update::TurnStarted, t0);
    app.apply_at(Update::Running(true), t0);
    app.apply_at(Update::Stream(Stream::Start), t0);
    app.apply_at(Update::Stream(Stream::Reasoning("plan".into())), t0);
    assert_eq!(app.working_verb(), Some(Verb::Thinking));
    app.apply_at(
        Update::Approval(Approval {
            ticket: 1,
            tool: "fixture-write".into(),
            call: None,
            reason: None,
            child_session: None,
            arguments: None,
        }),
        at(1),
    );
    assert_eq!(app.working_verb(), None);
    assert!(app.finished.is_none(), "no finished row mid-turn");
    // Updates while waiting must not finalize or count the wait.
    app.apply_at(Update::Running(true), at(30));
    assert!(app.finished.is_none(), "no finished row while waiting");
    app.apply_at(Update::ApprovalSettled { ticket: 1 }, at(61));
    assert_eq!(app.working_verb(), Some(Verb::Thinking));
    assert!(app.finished.is_none(), "no finished row before turn end");
    app.apply_at(Update::Running(false), at(62));
    let finished = app.finished.as_ref().expect("finished row");
    assert_eq!(finished.verb, Verb::Thinking);
    assert_eq!(finished.elapsed, Duration::from_secs(2));
}

#[test]
fn plan_review_and_question_waits_are_excluded_from_the_finished_turn() {
    use crate::transport::{Question, Questions, Stream};
    let mut planned = app();
    let t0 = Instant::now();
    let at = |secs| t0 + Duration::from_secs(secs);
    planned.apply_at(Update::TurnStarted, t0);
    planned.apply_at(Update::Running(true), t0);
    planned.apply_at(Update::Stream(Stream::Start), t0);
    planned.apply_at(Update::Stream(Stream::Reasoning("plan".into())), t0);
    let plan = plan_review_questions();
    planned.apply_at(Update::Questions(plan.clone()), at(1));
    assert_eq!(planned.working_verb(), None);
    assert!(planned.finished.is_none(), "no finished row mid-turn");
    planned.apply_at(Update::Running(true), at(30));
    assert!(planned.finished.is_none(), "no finished row while waiting");
    planned.apply_at(
        Update::QuestionsWithdrawn {
            request: plan.request,
        },
        at(61),
    );
    assert_eq!(planned.working_verb(), Some(Verb::Thinking));
    assert!(planned.finished.is_none());
    planned.apply_at(Update::Running(false), at(62));
    let finished = planned.finished.as_ref().expect("finished row");
    assert_eq!(finished.verb, Verb::Thinking);
    assert_eq!(finished.elapsed, Duration::from_secs(2));

    // An ordinary question pauses the same way.
    let mut asked = app();
    asked.apply_at(Update::TurnStarted, t0);
    asked.apply_at(Update::Running(true), t0);
    asked.apply_at(Update::Stream(Stream::Start), t0);
    asked.apply_at(Update::Stream(Stream::Reasoning("plan".into())), t0);
    let question = Questions {
        ticket: 9,
        request: "q".into(),
        items: vec![Question {
            id: "pick".into(),
            header: None,
            question: "Which?".into(),
            detail: None,
            options: vec![("A".into(), None)],
            multi: false,
            plan_review: false,
        }],
    };
    asked.apply_at(Update::Questions(question), at(1));
    assert_eq!(asked.working_verb(), None);
    assert!(asked.finished.is_none());
    asked.apply_at(
        Update::QuestionsWithdrawn {
            request: "q".into(),
        },
        at(61),
    );
    assert!(asked.finished.is_none());
    asked.apply_at(Update::Running(false), at(62));
    assert_eq!(
        asked.finished.as_ref().unwrap().elapsed,
        Duration::from_secs(2)
    );
}

#[test]
fn compaction_time_is_not_counted_toward_the_finished_turn() {
    use crate::transport::{Compaction, CompactionOutcome, Stream};
    let mut app = app();
    let t0 = Instant::now();
    let at = |secs| t0 + Duration::from_secs(secs);
    app.apply_at(Update::TurnStarted, t0);
    app.apply_at(Update::Running(true), t0);
    app.apply_at(Update::Stream(Stream::Start), t0);
    app.apply_at(Update::Stream(Stream::Reasoning("plan".into())), t0);
    app.apply_at(
        Update::Compaction(Compaction::Started {
            id: "a".into(),
            turn: Some(1),
        }),
        at(1),
    );
    assert_eq!(app.working_verb(), None);
    assert!(app.finished.is_none(), "no finished row mid-turn");
    app.apply_at(Update::Running(true), at(30));
    assert!(app.finished.is_none(), "no finished row while compacting");
    app.apply_at(
        Update::Compaction(Compaction::Ended {
            id: "a".into(),
            outcome: CompactionOutcome::Succeeded,
        }),
        at(61),
    );
    assert_eq!(app.working_verb(), Some(Verb::Thinking));
    assert!(app.finished.is_none());
    app.apply_at(Update::Running(false), at(62));
    let finished = app.finished.as_ref().expect("finished row");
    assert_eq!(finished.verb, Verb::Thinking);
    assert_eq!(finished.elapsed, Duration::from_secs(2));
}

#[test]
fn history_replay_pauses_the_verb_clock_without_finishing_the_turn() {
    use crate::transport::Stream;
    let mut app = app();
    let t0 = Instant::now();
    let at = |secs| t0 + Duration::from_secs(secs);
    app.apply_at(Update::TurnStarted, t0);
    app.apply_at(Update::Running(true), t0);
    app.apply_at(Update::Stream(Stream::Start), t0);
    app.apply_at(Update::Stream(Stream::Reasoning("plan".into())), t0);
    assert_eq!(app.working_verb(), Some(Verb::Thinking));

    // Two seconds of work, then a long history replay, then one more.
    app.apply_at(Update::HistoryStart, at(2));
    assert!(app.finished.is_none(), "no finished row during replay");
    app.apply_at(Update::Running(true), at(30));
    assert!(app.finished.is_none(), "no finished row mid-replay");
    app.apply_at(
        Update::HistoryEnd {
            complete: true,
            oldest_seq: None,
        },
        at(62),
    );
    assert!(app.finished.is_none(), "no finished row before turn end");
    app.apply_at(Update::Running(false), at(63));
    let finished = app.finished.as_ref().expect("finished row");
    assert_eq!(finished.verb, Verb::Thinking);
    assert_eq!(finished.elapsed, Duration::from_secs(3));
}

#[test]
fn a_subsecond_turn_clears_the_previous_finished_row_and_leaves_none() {
    use crate::transport::Stream;
    let mut app = app();
    let t0 = Instant::now();
    app.apply_at(Update::Running(true), t0);
    app.apply_at(Update::Running(false), t0 + Duration::from_secs(5));
    assert_eq!(
        app.finished.as_ref().expect("first finished row").elapsed,
        Duration::from_secs(5)
    );
    let t1 = t0 + Duration::from_secs(10);
    app.apply_at(Update::Running(true), t1);
    assert!(
        app.finished.is_none(),
        "starting a turn clears the previous finished row"
    );
    app.apply_at(Update::Stream(Stream::Start), t1);
    app.apply_at(Update::Stream(Stream::Reasoning("brief".into())), t1);
    app.apply_at(Update::Running(false), t1 + Duration::from_millis(400));
    assert!(
        app.finished.is_none(),
        "a sub-second turn leaves no finished row"
    );
}

#[test]
fn running_false_during_a_wait_does_not_emit_a_finished_row_mid_wait() {
    use crate::transport::{Compaction, CompactionOutcome, Stream};
    let t0 = Instant::now();
    let at = |secs| t0 + Duration::from_secs(secs);

    let mut waiting = app();
    waiting.apply_at(Update::TurnStarted, t0);
    waiting.apply_at(Update::Running(true), t0);
    waiting.apply_at(Update::Stream(Stream::Start), t0);
    waiting.apply_at(Update::Stream(Stream::Reasoning("plan".into())), t0);
    let plan = plan_review_questions();
    waiting.apply_at(Update::Questions(plan.clone()), at(1));
    waiting.apply_at(Update::Running(false), at(2));
    assert!(
        waiting.finished.is_none(),
        "no finished row while a plan review is still waiting"
    );
    waiting.apply_at(
        Update::QuestionsWithdrawn {
            request: plan.request,
        },
        at(30),
    );
    let finished = waiting.finished.as_ref().expect("finished row after wait");
    assert_eq!(finished.verb, Verb::Thinking);
    assert_eq!(finished.elapsed, Duration::from_secs(1));

    // Compaction still active at turn end defers finalization too.
    let mut compacting = app();
    compacting.apply_at(Update::TurnStarted, t0);
    compacting.apply_at(Update::Running(true), t0);
    compacting.apply_at(Update::Stream(Stream::Start), t0);
    compacting.apply_at(Update::Stream(Stream::Reasoning("plan".into())), t0);
    compacting.apply_at(
        Update::Compaction(Compaction::Started {
            id: "a".into(),
            turn: Some(1),
        }),
        at(1),
    );
    compacting.apply_at(Update::Running(false), at(2));
    assert!(
        compacting.finished.is_none(),
        "no finished row while compaction is still active"
    );
    compacting.apply_at(
        Update::Compaction(Compaction::Ended {
            id: "a".into(),
            outcome: CompactionOutcome::Succeeded,
        }),
        at(30),
    );
    let finished = compacting
        .finished
        .as_ref()
        .expect("finished row after compaction");
    assert_eq!(finished.verb, Verb::Thinking);
    assert_eq!(finished.elapsed, Duration::from_secs(1));
}

#[test]
fn invalid_local_enum_arguments_keep_drafts_and_valid_defaults_still_work() {
    for (line, usage) in [
        ("/THINKING hide", "/thinking [collapsed|full|hidden]"),
        ("/thinking full extra", "/thinking [collapsed|full|hidden]"),
        ("/enter Steer", "/enter [queue|steer]"),
        ("/ENTER queue extra", "/enter [queue|steer]"),
        // `/enter` sets a mode; it never manages admitted work.
        ("/enter queue clear", "/enter [queue|steer]"),
        ("/queue Clear", "/queue [clear]"),
        ("/QUEUE clear now", "/queue [clear]"),
        ("/queue all", "/queue [clear]"),
        ("/voice on extra", "/voice [on|off|status|tap]"),
        ("/VOICE toggle", "/voice [on|off|status|tap]"),
        ("/update-catalog check", "/update-catalog [rollback]"),
        ("/UPDATE-CATALOG rollback now", "/update-catalog [rollback]"),
        ("/view wide", "/view [focus|normal|detailed]"),
        ("/VIEW Focus", "/view [focus|normal|detailed]"),
        ("/diffs yes", "/diffs [on|off]"),
        ("/DIFFS on extra", "/diffs [on|off]"),
    ] {
        let mut app = app();
        let old = (app.thinking, app.steer, app.voice_mode, app.diffs);
        let display = app.display;
        type_text(&mut app, line);
        assert_eq!(press(&mut app, KeyCode::Enter), None, "{line}");
        assert_eq!(app.draft.text(), line);
        assert_eq!(app.toast.as_ref().unwrap().0, format!("Usage: {usage}"));
        assert!(app.modal.is_none() && !app.admitting, "{line}");
        assert_eq!((app.thinking, app.steer, app.voice_mode, app.diffs), old);
        assert_eq!(app.display, display);
    }
    for (line, kind) in [
        ("/THINKING", PickerKind::ThinkingModes),
        ("/VIEW", PickerKind::DisplayModes),
        ("/ENTER \u{2003}", PickerKind::EnterModes),
    ] {
        let mut app = app();
        type_text(&mut app, line);
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.picker_kind(), Some(&kind));
    }
    let mut app = app();
    for (line, rollback) in [
        ("/UPDATE-CATALOG", false),
        ("/Update-Catalog rollback", true),
    ] {
        type_text(&mut app, line);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Effect::UpdateCatalog { rollback })
        );
    }
    type_text(&mut app, "/VOICE");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.voice_mode, crate::voice::Mode::Hold);
    type_text(&mut app, "/VOICE off");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.voice_mode, crate::voice::Mode::Disabled);
}

#[test]
fn unsupported_native_forms_do_not_become_prompts() {
    let mut app = app();
    app.draft.set("/permission");
    assert_eq!(app.submit(), None);
    assert_eq!(app.draft.text(), "/permission");
    app.draft.set("/compact extra");
    assert_eq!(app.submit(), None);
    assert_eq!(app.draft.text(), "/compact extra");
    for text in [
        "/PERMISSION",
        "/权限",
        "/COMPACT extra",
        "/压缩 extra",
        "/FeEdBaCk private",
        "/反馈",
        "/EXPORT private",
        "/导出",
        "/COMPACT\u{feff}extra",
    ] {
        app.draft.set(text);
        assert_eq!(press(&mut app, KeyCode::Enter), None, "{text}");
        assert_eq!(app.draft.text(), text);
        assert!(!app.admitting);
        app.draft.clear();
    }
    app.draft.set("/compact");
    app.staged.push(Image {
        name: "test.png".into(),
        mime: "image/png",
        bytes: 1,
        data: Default::default(),
        file: None,
    });
    assert_eq!(app.submit(), None);
    app.staged.clear();
    app.steer = true;
    app.running = true;
    app.bridge = true;
    assert_eq!(app.submit(), Some(Effect::Submit("/compact".into())));
    app.apply(Update::Accepted);
    app.apply(Update::CommandDone {
        text: "Finished".into(),
        error: false,
    });
    assert!(
        texts(&app)
            .iter()
            .any(|s| s == "notice:Harness command · /compact")
    );
    assert!(!texts(&app).iter().any(|s| s == "user:/compact"));
}

#[test]
fn native_command_admission_normalizes_only_the_name_and_recalls_the_typed_text() {
    for (typed, sent) in [
        ("/COMPACT", "/compact"),
        ("  /PlAn  Off /KEEP  ", "  /plan  Off /KEEP  "),
        ("/PLAN off extra", "/plan off extra"),
        ("/GOAL  Keep \"雪\"", "/goal  Keep \"雪\""),
        ("/计划 off", "/计划 off"),
    ] {
        let mut app = app();
        app.steer = true;
        app.running = true;
        app.bridge = true;
        type_text(&mut app, typed);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Effect::Submit(sent.into())),
            "{typed}"
        );
        // Lifted out of the composer at once; Harness replies only once
        // the command has finished.
        assert!(app.draft.is_empty(), "{typed}");
        app.apply(Update::Accepted);
        assert!(app.draft.is_empty(), "{typed}");
        app.recall(-1);
        assert_eq!(app.draft.text(), typed.trim_end());
    }
}

#[test]
fn a_sent_native_command_closes_the_composer_and_its_popup() {
    let mut app = app();
    type_text(&mut app, "/compact");
    assert!(!app.suggestions().is_empty());
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/compact".into()))
    );
    // Still admitting: Harness has not replied, the command is running.
    assert!(app.busy());
    assert!(app.draft.is_empty());
    assert!(app.suggestions().is_empty());
    app.apply(Update::Accepted);
    app.apply(Update::CommandDone {
        text: "Compacted 4 history items".into(),
        error: false,
    });
    assert!(app.draft.is_empty());
    assert_eq!(app.history, ["/compact"]);
}

#[test]
fn a_lifted_native_command_returns_when_harness_does_not_take_it() {
    let sent = || {
        let mut app = app();
        type_text(&mut app, "/compact");
        press(&mut app, KeyCode::Enter);
        assert!(app.draft.is_empty());
        app
    };
    // Refused: the command comes back to the composer.
    let mut app = sent();
    app.apply(Update::Rejected("busy".into()));
    assert_eq!(app.draft.text(), "/compact");

    // A draft typed meanwhile is never overwritten.
    let mut app = sent();
    app.draft.set("next prompt");
    app.apply(Update::Rejected("busy".into()));
    assert_eq!(app.draft.text(), "next prompt");

    // Unconfirmed delivery keeps it, and a late receipt clears it again.
    let mut app = sent();
    app.apply(Update::AdmissionUncertain("deadline".into()));
    assert_eq!(app.draft.text(), "/compact");
    app.apply(Update::Accepted);
    assert!(app.draft.is_empty());
    assert_eq!(app.history, ["/compact"]);

    // A lost connection keeps it too.
    let mut app = sent();
    app.apply(Update::Disconnected("gone".into()));
    assert_eq!(app.draft.text(), "/compact");
}

#[test]
fn unknown_slash_names_and_prefixes_with_arguments_remain_prompts() {
    for input in [
        "/My-Custom-Skill  Keep \"雪\"",
        "/MODE fixture/fixture",
        "/mode ",
        "/SKILLS",
    ] {
        let mut app = app();
        type_text(&mut app, input);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Effect::Submit(input.trim_end().into())),
            "{input}"
        );
    }
}

#[test]
fn harness_commands_are_listed_but_sent_to_harness() {
    let mut app = app();
    type_text(&mut app, "/comp");
    assert_eq!(app.suggestions()[0].label, "/compact");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/compact".into()))
    );
    app.apply(Update::Rejected("x".into()));
    app.draft.clear();
    type_text(&mut app, "/perm");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.draft.text(), "/permissions");
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("need the Harness bridge")
    );
    assert_eq!(app.draft.text(), "/permissions");
}

fn permission_fixture() -> PermissionList {
    let option =
        |value: &str, name: &str, sandbox: &str, approval: &str, description| PermissionPreset {
            value: value.into(),
            name: name.into(),
            sandbox: sandbox.into(),
            approval: approval.into(),
            description,
        };
    PermissionList {
        revision: "fixture-revision".into(),
        current: "workspace-write".into(),
        options: vec![
            option(
                "read-only",
                "Read only",
                "read-only",
                "ask",
                Some("No writes.".into()),
            ),
            option(
                "workspace-write",
                "Workspace",
                "workspace-write",
                "ask",
                Some("Writes stay in the workspace.".into()),
            ),
            option(
                "outside",
                "Policy C",
                "danger-full-access",
                "ask",
                Some("Dangerous outside.".into()),
            ),
            option(
                "danger-full-access",
                "Full access",
                "danger-full-access",
                "never",
                Some("No sandbox.".into()),
            ),
        ],
    }
}

fn permission_request(app: &mut App, draft: &str) -> u64 {
    app.bridge = true;
    app.draft.set(draft);
    let Some(Effect::Control(Control::Permissions { request_id })) = press(app, KeyCode::Enter)
    else {
        panic!("permission catalog not requested: {draft}");
    };
    request_id
}

fn permission_cycle_request(app: &mut App) -> u64 {
    let Some(Effect::Control(Control::Permissions { request_id })) =
        chord(app, KeyCode::Char('p'), KeyModifiers::ALT)
    else {
        panic!("Alt+P did not request the live permission catalog");
    };
    request_id
}

fn permission_reply(app: &mut App, request_id: u64) {
    app.apply(Update::Permissions {
        request_id,
        result: Ok(permission_fixture()),
    });
}

fn permission_status_request(app: &mut App) -> u64 {
    let updates = app.take_effects();
    let [Effect::Control(Control::PermissionStatus { request_id })] = &updates[..] else {
        panic!("expected one status read: {updates:?}");
    };
    *request_id
}

fn permission_status_reply(app: &mut App, request_id: u64, current: Option<&str>) {
    app.apply(Update::SessionInfo {
        request_id,
        result: Ok(Box::new(SessionInfo {
            permission: current.map(str::to_owned),
            ..SessionInfo::default()
        })),
    });
}

fn applied_preset(effect: Option<Effect>) -> PermissionSelection {
    match effect {
        Some(Effect::Control(Control::ApplyPermission(preset))) => preset,
        other => panic!("expected one permission apply: {other:?}"),
    }
}

#[test]
fn permission_aliases_open_the_live_picker_and_one_enter_applies() {
    for command in ["/permissions", "/permission", "/权限"] {
        let mut app = app();
        let id = permission_request(&mut app, command);
        permission_reply(&mut app, id);
        let Some(Modal::Picker {
            picker,
            kind: PickerKind::Permissions { current, .. },
        }) = &app.modal
        else {
            panic!("expected the permission picker for {command}")
        };
        assert_eq!(current, "workspace-write");
        assert_eq!(picker.items.len(), 4);
        assert_eq!(picker.current().unwrap().value, "workspace-write");
        assert_eq!(
            picker.current().unwrap().badge,
            Some(("current".into(), Tone::Info))
        );
        assert_eq!(picker.items[2].label, "Policy C");
        assert_eq!(picker.items[2].detail, "unrestricted · Dangerous outside.");
        assert_eq!(picker.items[1].detail, "Writes stay in the workspace.");
        assert_eq!(app.take_effects(), []);
        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none());
        assert!(app.permission_change.is_none());
        assert_eq!(app.draft.text(), command);
        assert_eq!(app.take_effects(), []);
    }

    // The unrestricted row needs exactly one Enter: no confirmation dialog.
    let mut app = fresh_app();
    let id = permission_request(&mut app, "/permissions");
    permission_reply(&mut app, id);
    press(&mut app, KeyCode::Up);
    let preset = applied_preset(press(&mut app, KeyCode::Enter));
    assert_eq!(
        preset,
        PermissionSelection {
            value: "read-only".into(),
            sandbox: "read-only".into(),
            approval: "ask".into(),
            revision: "fixture-revision".into(),
        }
    );
    assert!(app.modal.is_none());
    assert!(!app.admitting);
    assert_eq!(app.draft.text(), "/permissions");
    app.apply(Update::PermissionApplied);
    assert!(
        app.draft.is_empty(),
        "a successful picker command is consumed"
    );
    assert!(matches!(
        &app.take_effects()[..],
        [Effect::Control(Control::PermissionStatus { .. })]
    ));

    let mut app = fresh_app();
    let id = permission_request(&mut app, "/permissions");
    permission_reply(&mut app, id);
    press(&mut app, KeyCode::Down);
    let preset = applied_preset(press(&mut app, KeyCode::Enter));
    assert_eq!(preset.value, "outside");
    assert_eq!(preset.sandbox, "danger-full-access");
    assert!(app.modal.is_none());
    app.apply(Update::PermissionApplied);
    assert!(app.draft.is_empty());
}

#[test]
fn selecting_the_effective_preset_is_a_no_op_and_esc_cancels() {
    let mut app = app();
    let id = permission_request(&mut app, "/permissions");
    permission_reply(&mut app, id);
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(app.modal.is_none());
    assert!(app.permission_change.is_none());
    assert_eq!(app.take_effects(), []);
    assert!(app.draft.is_empty(), "the completed command is consumed");
    assert!(app.toast.as_ref().unwrap().0.starts_with("Permissions: "));

    let id = permission_request(&mut app, "/permissions workspace-write");
    permission_reply(&mut app, id);
    assert_eq!(app.take_effects(), []);
    assert!(app.toast.as_ref().unwrap().0.starts_with("Permissions: "));
    assert!(
        app.draft.is_empty(),
        "selecting the active preset consumes the command"
    );

    let id = permission_request(&mut app, "/permissions");
    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
    assert!(app.permission_change.is_none());
    assert_eq!(app.draft.text(), "/permissions", "Escape keeps the draft");
    permission_reply(&mut app, id);
    assert_eq!(app.take_effects(), []);
    assert!(app.modal.is_none());
}

#[test]
fn successful_permission_commands_consume_only_the_original_command() {
    // Direct command: only the command text is consumed; the staged
    // attachment stays staged.
    let mut app = app();
    app.bridge = true;
    let image = staged_image("keep.gif");
    app.stage(image.clone());
    let id = permission_request(&mut app, "/permissions read-only  ");
    permission_reply(&mut app, id);
    let _ = applied_preset(app.take_effects().into_iter().next());
    app.apply(Update::PermissionApplied);
    assert!(app.draft.is_empty());
    assert_eq!(app.staged, std::slice::from_ref(&image));
    assert_eq!(app.history, ["/permissions read-only"]);
    assert!(!app.admitting);
    let status = permission_status_request(&mut app);
    permission_status_reply(&mut app, status, Some("read-only"));
    assert!(app.draft.is_empty());
    assert_eq!(app.staged, std::slice::from_ref(&image));

    // Picker command: same rule.
    let mut app = fresh_app();
    app.bridge = true;
    let image = staged_image("keep.gif");
    app.stage(image.clone());
    let id = permission_request(&mut app, "/permissions");
    permission_reply(&mut app, id);
    press(&mut app, KeyCode::Down);
    let _ = applied_preset(press(&mut app, KeyCode::Enter));
    app.apply(Update::PermissionApplied);
    assert!(app.draft.is_empty());
    assert_eq!(app.staged, std::slice::from_ref(&image));

    // A newer draft edit is never consumed, even when the command was
    // accepted; a late duplicate cannot consume it either.
    let mut app = fresh_app();
    app.bridge = true;
    let id = permission_request(&mut app, "/permissions read-only");
    permission_reply(&mut app, id);
    let _ = applied_preset(app.take_effects().into_iter().next());
    app.draft.set("/permissions read-only and more");
    app.draft.left();
    let cursor = app.draft.layout(80).cursor;
    app.apply(Update::PermissionApplied);
    assert_eq!(app.draft.text(), "/permissions read-only and more");
    assert_eq!(app.draft.layout(80).cursor, cursor);
    app.apply(Update::PermissionApplied);
    assert_eq!(app.draft.text(), "/permissions read-only and more");
}

#[test]
fn permission_changes_preserve_drafts_cursor_and_attachments() {
    let mut app = app();
    app.bridge = true;
    let image = staged_image("keep.gif");
    app.stage(image.clone());
    app.draft.set("unfinished prompt");
    app.draft.left();
    let layout = app.draft.layout(80).cursor;

    let id = permission_cycle_request(&mut app);
    permission_reply(&mut app, id);
    let preset = applied_preset(app.take_effects().into_iter().next());
    assert_eq!(preset.value, "outside");
    assert_eq!(app.draft.text(), "unfinished prompt");
    assert_eq!(app.draft.layout(80).cursor, layout);
    assert_eq!(app.staged, std::slice::from_ref(&image));
    assert!(!app.admitting);
    assert!(app.history.is_empty());

    // The mutation acknowledgement and its effective-status read own a
    // different path than prompt admission; neither consumes the draft.
    app.apply(Update::PermissionApplied);
    assert_eq!(app.draft.text(), "unfinished prompt");
    assert_eq!(app.draft.layout(80).cursor, layout);
    assert_eq!(app.staged, std::slice::from_ref(&image));
    assert!(!app.admitting);
    assert!(app.history.is_empty());
    let status = permission_status_request(&mut app);
    permission_status_reply(&mut app, status, Some("outside"));
    assert_eq!(app.permission, "outside");
    assert_eq!(app.draft.text(), "unfinished prompt");
    assert_eq!(app.draft.layout(80).cursor, layout);
    assert_eq!(app.staged, [image]);
    assert!(!app.admitting);
    assert!(app.history.is_empty());

    // A late duplicate cannot clear the newer prompt or attachment.
    app.apply(Update::PermissionApplied);
    app.apply(Update::Accepted);
    assert_eq!(app.draft.text(), "unfinished prompt");
    assert_eq!(app.staged.len(), 1);
    assert!(app.history.is_empty());
}

#[test]
fn permission_and_prompt_acknowledgements_keep_their_own_ownership() {
    let mut app = app();
    app.bridge = true;
    let id = permission_request(&mut app, "/permissions read-only");
    permission_reply(&mut app, id);
    assert!(matches!(
        &app.take_effects()[..],
        [Effect::Control(Control::ApplyPermission(_))]
    ));

    // A prompt submitted while the permission mutation is still in flight
    // keeps its own admission ownership.
    app.draft.set("follow-up");
    app.stage(staged_image("own.gif"));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("follow-up".into()))
    );
    assert!(app.admitting);
    app.apply(Update::PermissionApplied);
    assert!(
        app.admitting,
        "a permission acknowledgement must not settle prompt admission"
    );
    assert_eq!(app.draft.text(), "follow-up");
    assert_eq!(app.staged.len(), 1);
    let status = permission_status_request(&mut app);
    permission_status_reply(&mut app, status, Some("read-only"));
    assert_eq!(app.permission, "read-only");
    assert!(app.admitting);

    app.apply(Update::Accepted);
    assert!(!app.admitting);
    assert!(app.draft.is_empty(), "the prompt's own receipt consumes it");
    assert!(app.staged.is_empty());
    assert_eq!(app.history, ["follow-up"]);
    assert!(app.permission_change.is_none());
}

#[test]
fn backlog_cancels_only_unsent_permission_effects() {
    let mut app = app();
    app.bridge = true;
    app.draft.set("/permissions read-only");
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Permissions { .. }))
    ));
    let id = match app.permission_change {
        Some(PermissionChange::Reading(id)) => id,
        other => panic!("expected a pending catalog read: {other:?}"),
    };
    app.apply(Update::Permissions {
        request_id: id,
        result: Ok(permission_fixture()),
    });
    assert!(app.permission_change == Some(PermissionChange::Applying));
    assert!(matches!(
        &app.effects[..],
        [Effect::Control(Control::ApplyPermission(_))]
    ));
    app.cancel_unsent_permission_change();
    assert!(app.effects.is_empty());
    assert!(app.permission_change.is_none());
    assert_eq!(app.draft.text(), "/permissions read-only");
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("permission unchanged")
    );

    // An effect already taken by the loop is in flight; it must settle,
    // not disappear because later lifecycle updates are backlogged.
    let id = permission_request(&mut app, "/permissions read-only");
    permission_reply(&mut app, id);
    let _ = applied_preset(app.take_effects().into_iter().next());
    app.cancel_unsent_permission_change();
    assert!(app.permission_change == Some(PermissionChange::Applying));
    assert!(app.effects.is_empty());
}

#[test]
fn permission_reset_helper_clears_fields_and_preserves_invalidation_order() {
    // Bridge(false) checks invalidation after clearing the fields, so a
    // pending change alone no longer triggers it.
    let mut app = fresh_app();
    app.bridge = true;
    app.permission_change = Some(PermissionChange::Confirming);
    app.permission_origin = Some("/permissions".into());
    app.permission_failure = true;
    app.permission_announce = true;
    app.apply(Update::Bridge(false));
    assert!(app.permission_change.is_none());
    assert!(app.permission_origin.is_none());
    assert!(!app.permission_failure);
    assert!(!app.permission_announce);
    assert!(!app.permission_refresh);

    // Disconnected invalidates unconditionally after the reset.
    let mut app = fresh_app();
    app.bridge = true;
    app.permission = "workspace-write".into();
    app.permission_change = Some(PermissionChange::Confirming);
    app.permission_origin = Some("/permissions".into());
    app.permission_failure = true;
    app.permission_announce = true;
    app.apply(Update::Disconnected("gone".into()));
    assert!(app.permission_change.is_none());
    assert!(app.permission_origin.is_none());
    assert!(!app.permission_failure);
    assert!(!app.permission_announce);
    assert!(app.permission.is_empty());
    assert!(app.permission_refresh);

    // Session commit clears the fields and the refresh flag too.
    let mut app = fresh_app();
    app.bridge = true;
    app.permission = "workspace-write".into();
    app.permission_change = Some(PermissionChange::Confirming);
    app.permission_origin = Some("/permissions".into());
    app.permission_failure = true;
    app.permission_announce = true;
    app.permission_refresh = true;
    app.session_started("s2".into());
    assert!(app.permission.is_empty());
    assert!(app.permission_change.is_none());
    assert!(app.permission_origin.is_none());
    assert!(!app.permission_failure);
    assert!(!app.permission_announce);
    assert!(!app.permission_refresh);

    // Cancelling an unsent mutation clears the same fields.
    let mut app = fresh_app();
    app.bridge = true;
    app.draft.set("/permissions read-only");
    let Some(Effect::Control(Control::Permissions { request_id: id })) =
        press(&mut app, KeyCode::Enter)
    else {
        panic!("expected permission catalog read");
    };
    app.apply(Update::Permissions {
        request_id: id,
        result: Ok(permission_fixture()),
    });
    app.permission_origin = Some("/permissions read-only".into());
    app.permission_failure = true;
    app.permission_announce = true;
    app.cancel_unsent_permission_change();
    assert!(app.permission_change.is_none());
    assert!(app.permission_origin.is_none());
    assert!(!app.permission_failure);
    assert!(!app.permission_announce);
}

#[test]
fn permission_failures_keep_the_draft_and_still_reconcile_status() {
    for (outcome, expected) in [
        (
            Update::PermissionRejected("metadata changed".into()),
            Some("workspace-write"),
        ),
        (
            Update::PermissionUncertain("transport lost the reply".into()),
            None,
        ),
    ] {
        let mut app = app();
        app.draft.set("keep");
        let id = permission_request(&mut app, "/permissions read-only");
        permission_reply(&mut app, id);
        let _ = applied_preset(app.take_effects().into_iter().next());
        app.apply(Update::PermissionInvalidated);
        assert_eq!(
            app.take_effects(),
            [],
            "the post-outcome read waits for the settlement"
        );
        app.apply(outcome);
        assert!(app.permission.is_empty());
        assert_eq!(app.draft.text(), "/permissions read-only");
        assert!(!app.admitting);
        let status = permission_status_request(&mut app);
        permission_status_reply(&mut app, status, expected);
        assert_eq!(app.permission, expected.unwrap_or_default());
        assert_eq!(app.draft.text(), "/permissions read-only");
        let toast = &app.toast.as_ref().unwrap().0;
        match expected {
            Some(_) => assert!(
                toast.contains("change not confirmed"),
                "a failed mutation must be reported after status: {toast}"
            ),
            None => assert!(
                toast.contains("not verified") || toast.contains("unavailable"),
                "an unverified status must be reported: {toast}"
            ),
        }
    }
}

#[test]
fn permission_invalid_bridge_and_running_turn_handling() {
    let mut app = app();
    app.bridge = true;
    app.draft.set("/permissions not-configured");
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Permissions { .. }))
    ));
    let id = match app.permission_change {
        Some(PermissionChange::Reading(id)) => id,
        other => panic!("expected a pending catalog read: {other:?}"),
    };
    permission_reply(&mut app, id);
    assert_eq!(app.take_effects(), []);
    assert_eq!(app.draft.text(), "/permissions not-configured");
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("Unknown permission preset")
    );

    let mut app = fresh_app();
    app.bridge = true;
    app.paste("/permissions read-only");
    let Some(Effect::Control(Control::Permissions { request_id })) =
        press(&mut app, KeyCode::Enter)
    else {
        panic!("a pasted permission command did not request the live catalog");
    };
    assert_eq!(app.draft.text(), "/permissions read-only");
    assert!(matches!(app.modal, Some(Modal::PermissionRead { .. })));
    permission_reply(&mut app, request_id);
    let preset = applied_preset(app.take_effects().into_iter().next());
    assert_eq!(preset.value, "read-only");

    let mut app = fresh_app();
    app.bridge = true;
    app.apply(Update::Running(true));
    app.draft.set("/permissions read-only");
    let id = permission_request(&mut app, "/permissions read-only");
    permission_reply(&mut app, id);
    let preset = applied_preset(app.take_effects().into_iter().next());
    assert_eq!(preset.value, "read-only");
    assert!(
        !app.toast
            .as_ref()
            .is_some_and(|(text, _, _)| text.contains("running turn")),
        "a normally running turn is not a permission blocker"
    );
    app.apply(Update::PermissionApplied);
    assert!(app.draft.is_empty());

    let mut app = fresh_app();
    app.bridge = false;
    app.draft.set("/permissions");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.draft.text(), "/permissions");
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("need the Harness bridge")
    );
}

#[test]
fn permission_in_flight_changes_are_not_queued() {
    let mut app = app();
    app.bridge = true;
    let id = permission_cycle_request(&mut app);
    assert_eq!(chord(&mut app, KeyCode::Char('p'), KeyModifiers::ALT), None);
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("Reading permission presets")
    );
    permission_reply(&mut app, id);
    let preset = applied_preset(app.take_effects().into_iter().next());
    assert_eq!(preset.value, "outside");
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("Changing permissions")
    );
    app.draft.set("/permissions read-only");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(app.permission_change == Some(PermissionChange::Applying));
    app.apply(Update::PermissionApplied);
    assert!(app.permission_change == Some(PermissionChange::Confirming));
    assert_eq!(chord(&mut app, KeyCode::Char('p'), KeyModifiers::ALT), None);
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("Confirming permissions")
    );
    let status = permission_status_request(&mut app);
    permission_status_reply(&mut app, status, Some("outside"));
    assert!(app.permission_change.is_none());
}

#[test]
fn alt_p_cycles_the_live_catalog_in_order_and_wraps() {
    let mut app = app();
    app.bridge = true;
    app.draft.set("keep");
    let id = permission_cycle_request(&mut app);
    permission_reply(&mut app, id);
    assert_eq!(
        applied_preset(app.take_effects().into_iter().next()).value,
        "outside"
    );
    app.apply(Update::PermissionApplied);
    assert_eq!(
        app.draft.text(),
        "keep",
        "Alt+P preserves the entire unfinished draft"
    );
    let status = permission_status_request(&mut app);
    permission_status_reply(&mut app, status, Some("outside"));
    assert_eq!(app.draft.text(), "keep");

    // The last preset wraps to the first.
    let id = permission_cycle_request(&mut app);
    app.apply(Update::SessionChanged {
        session: "other".into(),
        resumed: false,
    });
    permission_reply(&mut app, id);
    assert_eq!(app.take_effects(), [], "a stale catalog reply is ignored");
    assert_eq!(app.permission, "");

    let id = permission_cycle_request(&mut app);
    permission_reply(&mut app, id);
    assert_eq!(
        applied_preset(app.take_effects().into_iter().next()).value,
        "outside"
    );
}

#[test]
fn alt_p_refuses_unverified_or_empty_catalogs_without_mutating() {
    for (current, options, message) in [
        ("custom", permission_fixture().options, "use /permissions"),
        ("workspace-write", Vec::new(), "No permission presets"),
    ] {
        let mut app = app();
        app.bridge = true;
        let id = permission_cycle_request(&mut app);
        app.apply(Update::Permissions {
            request_id: id,
            result: Ok(PermissionList {
                revision: "r".into(),
                current: current.into(),
                options,
            }),
        });
        assert_eq!(app.take_effects(), []);
        assert!(app.toast.as_ref().unwrap().0.contains(message));
        assert!(app.permission_change.is_none());
    }

    let mut app = app();
    app.bridge = true;
    let id = permission_cycle_request(&mut app);
    app.apply(Update::Permissions {
        request_id: id,
        result: Ok(PermissionList {
            revision: "r".into(),
            current: "only".into(),
            options: vec![PermissionPreset {
                value: "only".into(),
                name: "Only".into(),
                description: None,
                sandbox: "read-only".into(),
                approval: "ask".into(),
            }],
        }),
    });
    assert_eq!(app.take_effects(), []);
    assert!(app.toast.as_ref().unwrap().0.contains("Only one"));
    assert!(app.permission_change.is_none());
}

#[test]
fn alt_g_toggles_plan_mode_without_owning_the_composer() {
    let mut app = app();
    app.history = vec!["older prompt".into()];
    press(&mut app, KeyCode::Up);
    assert!(app.browsing.is_some());
    assert_eq!(app.draft.text(), "older prompt");
    let layout = app.draft.layout(80).cursor;
    let toggle = || KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT);

    let Some(Effect::Submit(text)) = app.key(toggle()) else {
        panic!("Alt+G did not request /plan");
    };
    assert_eq!(text, "/plan");
    assert!(!app.plan_mode, "the footer waits for Harness");
    assert_eq!(app.draft.text(), "older prompt");
    assert_eq!(app.draft.layout(80).cursor, layout);
    assert!(app.browsing.is_some());
    assert_eq!(app.history, ["older prompt"]);
    assert!(app.toast.as_ref().unwrap().0.contains("Entering plan mode"));

    // A rapid second press is not queued behind the first command.
    assert_eq!(app.key(toggle()), None);
    assert!(app.toast.as_ref().unwrap().0.contains("Changing plan mode"));
    assert!(!app.plan_mode);

    // Acceptance must not remember the command, clear history browsing
    // or consume the recalled draft.
    app.apply(Update::Accepted);
    assert_eq!(app.history, ["older prompt"]);
    assert_eq!(app.draft.text(), "older prompt");
    assert!(app.browsing.is_some());
    app.apply(Update::CommandDone {
        text: "Plan mode on. Use /plan off to leave.".into(),
        error: false,
    });
    assert!(!app.plan_mode, "the command result is not the mode event");
    app.apply(Update::PlanMode(true));
    assert!(app.plan_mode);

    let Some(Effect::Submit(text)) = app.key(toggle()) else {
        panic!("Alt+G did not request /plan off");
    };
    assert_eq!(text, "/plan off");
    assert!(app.plan_mode, "leaving also waits for Harness");
    assert_eq!(app.draft.text(), "older prompt");
    assert!(app.browsing.is_some());
    app.apply(Update::Accepted);
    app.apply(Update::CommandDone {
        text: "Plan mode off.".into(),
        error: false,
    });
    app.apply(Update::PlanMode(false));
    assert!(!app.plan_mode);
    assert_eq!(app.draft.text(), "older prompt");
    assert_eq!(app.history, ["older prompt"]);
    assert!(app.browsing.is_some());
}

#[test]
fn plan_mode_event_before_the_receipt_keeps_a_second_toggle_fresh() {
    let mut app = app();
    app.draft.set("keep");
    let toggle = || KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT);

    assert!(matches!(
        app.key(toggle()),
        Some(Effect::Submit(ref text)) if text == "/plan"
    ));
    // Pinned Harness appends plan/mode before command/done and before the
    // session/query response, so this is the order the app receives.
    app.apply(Update::PlanMode(true));
    assert!(app.plan_mode);

    // The admission is still open, so an early second press is ignored
    // rather than toggling on stale state.
    assert_eq!(app.key(toggle()), None);
    assert!(app.toast.as_ref().unwrap().0.contains("Changing plan mode"));

    app.apply(Update::Accepted);
    app.apply(Update::CommandDone {
        text: "Plan mode on. Use /plan off to leave.".into(),
        error: false,
    });
    assert!(matches!(
        app.key(toggle()),
        Some(Effect::Submit(ref text)) if text == "/plan off"
    ));
    assert_eq!(app.draft.text(), "keep");
}

#[test]
fn shortcut_acceptance_never_consumes_a_matching_draft_or_paste() {
    let mut typed = app();
    typed.draft.set("/plan ");
    let layout = typed.draft.layout(80).cursor;
    let Some(Effect::Submit(text)) =
        typed.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT))
    else {
        panic!("Alt+G did not request /plan");
    };
    assert_eq!(text, "/plan");
    typed.apply(Update::Accepted);
    assert_eq!(typed.draft.text(), "/plan ");
    assert_eq!(typed.draft.layout(80).cursor, layout);
    assert!(typed.history.is_empty(), "a shortcut is not prompt history");

    let mut pasted = app();
    assert!(pasted.draft.paste_collapsed("line one\nline two"));
    let layout = pasted.draft.layout(80).cursor;
    let Some(Effect::Submit(text)) =
        pasted.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT))
    else {
        panic!("Alt+G did not request /plan");
    };
    assert_eq!(text, "/plan");
    pasted.apply(Update::Accepted);
    pasted.apply(Update::CommandDone {
        text: "Plan mode on. Use /plan off to leave.".into(),
        error: false,
    });
    assert!(pasted.draft.has_paste());
    assert_eq!(pasted.draft.layout(80).cursor, layout);
    assert!(pasted.history.is_empty());
}

#[test]
fn alt_g_refuses_staged_attachments_without_mutating() {
    let mut app = app();
    app.staged.push(Image {
        name: "note.txt".into(),
        mime: "text/plain",
        bytes: 4,
        data: String::from("ZmlsZQ==").into(),
        file: None,
    });
    app.draft.set("keep");
    assert_eq!(
        app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT)),
        None
    );
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("Remove staged attachments")
    );
    assert!(!app.plan_mode);
    assert!(!app.admitting);
    assert!(!app.shortcut_submission);
    assert_eq!(app.draft.text(), "keep");
    assert_eq!(app.staged.len(), 1);
    assert!(app.take_effects().is_empty());
}

#[test]
fn plan_shortcut_rejection_and_transport_uncertainty_leave_the_composer_alone() {
    for update in [
        Update::Rejected("not supported here".into()),
        Update::SubmissionUncertain("broken pipe".into()),
    ] {
        let mut app = app();
        app.draft.set("/plan ");
        let Some(Effect::Submit(text)) =
            app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT))
        else {
            panic!("Alt+G did not request /plan");
        };
        assert_eq!(text, "/plan");
        app.apply(update);
        assert!(!app.plan_mode, "a failed command never changes the mode");
        assert!(!app.admitting);
        assert!(!app.shortcut_submission);
        assert!(
            app.uncertain_submission.is_none(),
            "only an admission timeout latches"
        );
        assert_eq!(app.draft.text(), "/plan ");
        assert!(app.history.is_empty());

        // A late receipt of either kind cannot consume the draft.
        app.apply(Update::Accepted);
        app.apply(Update::CommandDone {
            text: "late".into(),
            error: false,
        });
        assert_eq!(app.draft.text(), "/plan ");

        // The shortcut is usable again; nothing retried automatically.
        assert!(app.take_effects().is_empty());
        let Some(Effect::Submit(text)) =
            app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT))
        else {
            panic!("Alt+G did not request a retry");
        };
        assert_eq!(text, "/plan");
    }

    // A native command that settles with an error is not a mode change.
    let mut app = app();
    app.draft.set("keep");
    let Some(Effect::Submit(_)) = app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT))
    else {
        panic!("Alt+G did not request /plan");
    };
    app.apply(Update::Accepted);
    app.apply(Update::CommandDone {
        text: "Plan mode is unavailable".into(),
        error: true,
    });
    assert!(!app.plan_mode);
    assert!(!app.admitting);
    assert!(!app.shortcut_submission);
    assert_eq!(app.draft.text(), "keep");
}

#[test]
fn shortcut_uncertain_admission_latches_and_late_acceptance_keeps_the_composer() {
    let mut recalled = app();
    recalled.history = vec!["older prompt".into()];
    press(&mut recalled, KeyCode::Up);
    assert!(recalled.browsing.is_some());
    let layout = recalled.draft.layout(80).cursor;
    let Some(Effect::Submit(text)) =
        recalled.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT))
    else {
        panic!("Alt+G did not request /plan");
    };
    assert_eq!(text, "/plan");
    recalled.apply(Update::AdmissionUncertain("timed out".into()));

    let pending = recalled
        .uncertain_submission
        .as_ref()
        .expect("a shortcut timeout must keep the admission latch");
    assert!(pending.shortcut);
    assert_eq!(pending.text, "/plan");
    assert!(!recalled.admitting);
    assert!(!recalled.shortcut_submission);
    assert!(
        recalled.take_effects().is_empty(),
        "nothing may retry by itself"
    );
    assert!(
        recalled
            .toast
            .as_ref()
            .unwrap()
            .0
            .contains("Plan mode unconfirmed")
    );
    assert_eq!(recalled.draft.text(), "older prompt");
    assert_eq!(recalled.draft.layout(80).cursor, layout);
    assert!(recalled.browsing.is_some());
    assert_eq!(recalled.history, ["older prompt"]);

    // A newer staged attachment and a new submission wait for the reply.
    recalled.staged.push(Image {
        name: "note.txt".into(),
        mime: "text/plain",
        bytes: 4,
        data: String::from("ZmlsZQ==").into(),
        file: None,
    });
    assert_eq!(press(&mut recalled, KeyCode::Enter), None);
    assert!(
        recalled
            .toast
            .as_ref()
            .unwrap()
            .0
            .contains("earlier submission is still unconfirmed")
    );
    assert_eq!(recalled.draft.layout(80).cursor, layout);
    assert_eq!(recalled.draft.text(), "older prompt");
    assert!(recalled.browsing.is_some());
    assert_eq!(recalled.history, ["older prompt"]);
    assert_eq!(recalled.staged.len(), 1);
    assert!(recalled.take_effects().is_empty());

    // The late acknowledgement clears the latch without touching any of
    // that state, and keeps the original command attribution.
    recalled.apply(Update::Accepted);
    assert!(recalled.uncertain_submission.is_none());
    assert_eq!(recalled.late_command.as_deref(), Some("/plan"));
    assert_eq!(recalled.draft.layout(80).cursor, layout);
    assert_eq!(recalled.draft.text(), "older prompt");
    assert!(recalled.browsing.is_some());
    assert_eq!(recalled.history, ["older prompt"]);
    assert_eq!(recalled.staged.len(), 1);
    recalled.apply(Update::CommandDone {
        text: "Plan mode on. Use /plan off to leave.".into(),
        error: false,
    });
    assert!(
        texts(&recalled)
            .iter()
            .any(|line| line.contains("Harness command · /plan")),
        "{:?}",
        texts(&recalled)
    );
    assert_eq!(recalled.draft.text(), "older prompt");
    assert_eq!(recalled.history, ["older prompt"]);
    assert_eq!(recalled.staged.len(), 1);
    recalled.apply(Update::PlanMode(true));
    assert!(recalled.plan_mode);

    // The same latch must not consume a matching draft or a paste either.
    let mut typed = app();
    typed.draft.set("/plan ");
    let layout = typed.draft.layout(80).cursor;
    assert!(matches!(
        typed.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT)),
        Some(Effect::Submit(_))
    ));
    typed.apply(Update::AdmissionUncertain("timed out".into()));
    typed.apply(Update::Accepted);
    assert_eq!(typed.draft.text(), "/plan ");
    assert_eq!(typed.draft.layout(80).cursor, layout);
    assert!(typed.history.is_empty());

    let mut pasted = app();
    assert!(pasted.draft.paste_collapsed("line one\nline two"));
    let layout = pasted.draft.layout(80).cursor;
    assert!(matches!(
        pasted.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT)),
        Some(Effect::Submit(_))
    ));
    pasted.apply(Update::AdmissionUncertain("timed out".into()));
    pasted.apply(Update::Accepted);
    assert!(pasted.draft.has_paste());
    assert_eq!(pasted.draft.layout(80).cursor, layout);
    assert!(pasted.history.is_empty());

    // A command/done that arrives without the receipt still recovers the
    // latch and attributes the command, without consuming the draft.
    let mut late = app();
    late.draft.set("/plan ");
    assert!(matches!(
        late.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT)),
        Some(Effect::Submit(_))
    ));
    late.apply(Update::AdmissionUncertain("timed out".into()));
    late.apply(Update::CommandDone {
        text: "Plan mode on. Use /plan off to leave.".into(),
        error: false,
    });
    assert!(late.uncertain_submission.is_none());
    assert_eq!(late.draft.text(), "/plan ");
    assert!(late.history.is_empty());
    assert!(
        texts(&late)
            .iter()
            .any(|line| line.contains("Harness command · /plan")),
        "{:?}",
        texts(&late)
    );
}

#[test]
fn shortcut_uncertain_admission_late_rejection_and_new_recovery() {
    let mut app = app();
    app.draft.set("keep");
    let layout = app.draft.layout(80).cursor;
    assert!(matches!(
        app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT)),
        Some(Effect::Submit(_))
    ));
    app.apply(Update::AdmissionUncertain("timed out".into()));
    assert!(app.uncertain_submission.is_some());
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(app.uncertain_submission.is_some());

    // A late rejection keeps the original command attribution and is not
    // retried automatically.
    app.apply(Update::Rejected("withdrawn".into()));
    assert!(app.uncertain_submission.is_none());
    assert!(app.late_command.is_none());
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("Harness refused the command: withdrawn")
    );
    assert_eq!(app.draft.text(), "keep");
    assert_eq!(app.draft.layout(80).cursor, layout);
    assert!(app.take_effects().is_empty());

    // A manual retry may become uncertain again; /new still recovers.
    assert!(matches!(
        app.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT)),
        Some(Effect::Submit(_))
    ));
    app.apply(Update::AdmissionUncertain("timed out again".into()));
    assert!(app.uncertain_submission.is_some());
    // /new recovery goes through dispatch, which stashes the old
    // draft before the new session attaches.
    app.draft.set("/new");
    assert_eq!(press(&mut app, KeyCode::Enter), Some(Effect::NewSession));
    app.session_started("new".into());
    assert!(app.uncertain_submission.is_none());
    assert!(app.late_command.is_none());
    assert!(!app.admitting);
    assert!(!app.shortcut_submission);
    type_text(&mut app, "fresh prompt");
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit(text)) if text == "fresh prompt"
    ));
}

#[test]
fn shifted_letters_remain_text_and_shifted_alt_chords_do_nothing() {
    let mut app = app();
    app.key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
    app.key(KeyEvent::new(KeyCode::Char('P'), KeyModifiers::SHIFT));
    assert_eq!(app.draft.text(), "GP");
    assert!(!app.plan_mode);
    assert!(app.take_effects().is_empty());

    assert_eq!(
        app.key(KeyEvent::new(
            KeyCode::Char('G'),
            KeyModifiers::ALT | KeyModifiers::SHIFT
        )),
        None
    );
    assert_eq!(
        app.key(KeyEvent::new(
            KeyCode::Char('P'),
            KeyModifiers::ALT | KeyModifiers::SHIFT
        )),
        None
    );
    assert_eq!(app.draft.text(), "GP");
    assert!(!app.plan_mode);
}

#[test]
fn ctrl_shift_fallbacks_work_where_option_is_not_alt() {
    let mut plan = app();
    plan.draft.set("keep");
    let Some(Effect::Submit(text)) = plan.key(KeyEvent::new(
        KeyCode::Char('G'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    )) else {
        panic!("Ctrl+Shift+G did not request /plan");
    };
    assert_eq!(text, "/plan");
    assert_eq!(plan.draft.text(), "keep");

    let mut permission = app();
    permission.bridge = true;
    assert!(matches!(
        permission.key(KeyEvent::new(
            KeyCode::Char('P'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        )),
        Some(Effect::Control(Control::Permissions { .. }))
    ));
    assert_eq!(permission.draft.text(), "");

    // Plain Ctrl+G is not a plan chord and Ctrl+P still inspects pastes.
    let mut plain = app();
    assert_eq!(
        plain.key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)),
        Some(Effect::Editor)
    );
    assert!(!plain.plan_mode);
    assert!(plain.take_effects().is_empty());
}

#[test]
fn late_permission_acknowledgements_do_not_claim_a_newer_change() {
    let mut app = app();
    app.bridge = true;
    let id = permission_request(&mut app, "/permissions read-only");
    permission_reply(&mut app, id);
    let _ = applied_preset(app.take_effects().into_iter().next());
    app.session_started("new".into());
    app.draft.set("keep");
    assert!(app.permission_change.is_none());
    app.apply(Update::PermissionApplied);
    assert!(app.permission_change.is_none());
    assert_eq!(app.take_effects(), []);
    assert_eq!(app.draft.text(), "keep");
}

#[test]
fn esc_interrupts_only_with_the_bridge() {
    let mut app = app();
    app.apply(Update::Running(true));
    type_text(&mut app, "draft");
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(app.draft.is_empty());
    app.apply(Update::Bridge(true));
    type_text(&mut app, "keep");
    assert_eq!(press(&mut app, KeyCode::Esc), Some(Effect::Interrupt));
    assert_eq!(app.draft.text(), "keep");
    app.apply(Update::TurnEnded {
        problem: Some("Interrupted.".into()),
    });
    app.apply(Update::Running(false));
    assert_eq!(texts(&app).last().unwrap(), "error:Interrupted.");
}

#[test]
fn replayed_history_fills_the_transcript_quietly() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::SessionChanged {
        session: "old".into(),
        resumed: true,
    });
    app.apply(Update::HistoryStart);
    app.apply(Update::Inbox {
        start: 0,
        removed: 0,
        inserted: vec!["earlier".into()],
        canceled: false,
    });
    app.apply(Update::TurnStarted);
    app.apply(Update::Inbox {
        start: 0,
        removed: 1,
        inserted: vec![],
        canceled: false,
    });
    app.apply(Update::Echo("earlier".into()));
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Echo("/plan".into()));
    app.apply(Update::HistoryEnd {
        complete: true,
        oldest_seq: Some(1),
    });
    assert!(!app.busy());
    assert_eq!(
        texts(&app),
        [
            "notice:Resumed this session.",
            "user:earlier",
            "user:/plan",
            "notice:History restored from Harness · new activity follows"
        ]
    );
}

/// `layout_live` keeps extending its rows in place; they must always equal
/// a from-scratch render of the same live reply.
fn assert_live_matches(app: &mut App, width: usize, view: View, context: &str) {
    let now = Instant::now();
    app.layout_live(width, view, now);
    let expanded = app.live_thought_expanded;
    let placement = app.live_thought_placement(view, expanded);
    let want = app
        .live
        .as_mut()
        .map(|live| live.render(width, view, expanded, placement, now))
        .unwrap_or_default();
    assert!(
        app.live_rows.lines == want.lines
            && app.live_rows.copy == want.copy
            && app.live_rows.targets == want.targets,
        "{context} (width {width}, {view:?})"
    );
}

#[test]
fn a_full_thought_grows_in_place_and_matches_a_full_render() {
    let full = View {
        thinking: Thinking::Full,
        ..View::default()
    };
    let text = "\n\n  Plan the change \n\n\n- read the parser and whoever calls it, then 漢字漢字 \n\
                \tindented\n   \n\nand a much longer last line that has to wrap a few times.\n";
    crate::theme::with_test_palette("tide", || {
        for in_run in [false, true] {
            for size in [1, 3, 11] {
                let mut app = app();
                app.apply(Update::Running(true));
                app.apply(Update::TurnStarted);
                if in_run {
                    tool_call(&mut app, "a", "a.txt", Some("ok"), false);
                }
                app.apply(Update::Stream(Stream::Start));
                let mut resumed = 0;
                let chars: Vec<char> = text.repeat(4).chars().collect();
                for (step, piece) in chars.chunks(size).enumerate() {
                    app.apply(Update::Stream(Stream::Reasoning(piece.iter().collect())));
                    // Text below the thought moves with it.
                    if step == 40 {
                        app.apply(Update::Stream(Stream::Text("a reply".into())));
                    }
                    app.live_thought_expanded = step % 29 > 20;
                    let width = if step % 50 < 40 { 34 } else { 21 };
                    assert_live_matches(&mut app, width, full, &format!("{size}/{step}"));
                    let layout = app.live_layout.as_ref().unwrap();
                    resumed += usize::from(layout.thought_continues());
                }
                assert!(resumed > 0);
            }
        }
    });
}

#[test]
fn live_rows_match_a_full_render_through_reasoning_resizes_views_and_themes() {
    let views = [
        View::default(),
        View {
            display: Display::Normal,
            thinking: Thinking::Full,
            find: None,
            diffs: true,
        },
        View {
            display: Display::Detailed,
            thinking: Thinking::Collapsed,
            find: None,
            diffs: true,
        },
        View {
            display: Display::Normal,
            thinking: Thinking::Hidden,
            find: None,
            diffs: true,
        },
    ];
    let (mut steps, mut resumed) = (0, 0);
    crate::theme::with_test_palette("tide", || {
        for (index, doc) in crate::markdown::tests::streaming_corpus()
            .into_iter()
            .enumerate()
        {
            let mut app = app();
            app.apply(Update::Stream(Stream::Start));
            let mut width = 40 + index % 3 * 37;
            let mut view = views[index % views.len()];
            let chars: Vec<char> = doc.chars().collect();
            for (step, piece) in chars.chunks(1 + index % 7).enumerate() {
                let piece: String = piece.iter().collect();
                app.apply(Update::Stream(Stream::Text(piece)));
                if step % 5 == 0 {
                    app.apply(Update::Stream(Stream::Reasoning(format!(
                        "thought {step}\n"
                    ))));
                }
                match step % 97 {
                    31 => width = 12 + (width * 7) % 100,
                    53 => view = views[(step / 97 + index) % views.len()],
                    71 => assert!(crate::theme::set(if step % 2 == 0 {
                        "ember"
                    } else {
                        "paper"
                    })),
                    _ => {}
                }
                assert_live_matches(&mut app, width, view, &format!("doc {index} step {step}"));
                steps += 1;
                resumed += usize::from(app.live_layout.as_ref().unwrap().stable_len > 0);
            }
            crate::theme::set("tide");
        }
    });
    assert!(
        resumed * 3 > steps,
        "only {resumed} of {steps} layouts continued from stable rows"
    );
}

#[test]
fn live_rows_match_full_render_across_placements_with_text_reasoning_and_expansion() {
    crate::theme::with_test_palette("tide", || {
        let width = 34;
        let collapsed = View::default();
        let detailed = View {
            display: Display::Detailed,
            ..collapsed
        };
        let full = View {
            thinking: Thinking::Full,
            ..collapsed
        };
        let hidden = View {
            thinking: Thinking::Hidden,
            ..collapsed
        };
        let mut app = app();
        app.apply(Update::Stream(Stream::Start));
        app.apply(Update::Stream(Stream::Reasoning(
            "first thought\nsecond thought".into(),
        )));
        app.apply(Update::Stream(Stream::Text(
            "answer with **markdown** and a\n\nsecond paragraph".into(),
        )));

        // Standalone: spacer offset moves reasoning click targets down.
        assert_eq!(
            app.live_thought_placement(collapsed, app.live_thought_expanded),
            LiveThoughtPlacement::Standalone
        );
        assert_live_matches(&mut app, width, collapsed, "standalone");
        assert!(
            app.live_rows
                .targets
                .iter()
                .any(|hit| hit.row == 1 && hit.toggle == Toggle::Expand),
            "{:?}",
            app.live_rows.targets
        );
        app.live_thought_expanded = true;
        assert_live_matches(&mut app, width, collapsed, "standalone expanded");
        assert!(
            app.live_rows
                .targets
                .iter()
                .any(|hit| hit.row == 1 && hit.toggle == Toggle::Expand)
        );
        app.live_thought_expanded = false;
        assert_live_matches(&mut app, width, collapsed, "standalone collapsed");
        app.apply(Update::Stream(Stream::Reasoning("\nthird thought".into())));
        assert_live_matches(&mut app, width, collapsed, "standalone reasoning grows");

        // A live turn and tail run arrive while the attempt still streams:
        // the same rows move into Absorbed and then InRun on expansion.
        app.apply(Update::TurnStarted);
        app.apply(Update::Running(true));
        app.apply(Update::ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments: r#"{"command":"make"}"#.into(),
        });
        app.apply(Update::ToolResult {
            id: "1".into(),
            output: "ok".into(),
            error: false,
            diffs: None,
        });
        assert_eq!(
            app.live_thought_placement(collapsed, app.live_thought_expanded),
            LiveThoughtPlacement::Absorbed
        );
        assert_live_matches(&mut app, width, collapsed, "absorbed");
        assert!(app.live_rows.targets.is_empty());
        app.live_thought_expanded = true;
        assert_eq!(
            app.live_thought_placement(collapsed, app.live_thought_expanded),
            LiveThoughtPlacement::InRun
        );
        assert_live_matches(&mut app, width, collapsed, "folded run expanded");
        assert!(
            app.live_rows
                .targets
                .iter()
                .any(|hit| hit.row == 0 && hit.toggle == Toggle::Expand),
            "{:?}",
            app.live_rows.targets
        );
        app.live_thought_expanded = false;
        assert_live_matches(&mut app, width, collapsed, "absorbed again");

        // Detailed opens the run: in-run reasoning targets start at row 0,
        // and growing reasoning or text keeps them aligned.
        assert_eq!(
            app.live_thought_placement(detailed, app.live_thought_expanded),
            LiveThoughtPlacement::InRun
        );
        assert_live_matches(&mut app, width, detailed, "detailed in-run");
        assert!(
            app.live_rows
                .targets
                .iter()
                .any(|hit| hit.row == 0 && hit.toggle == Toggle::Expand)
        );
        app.apply(Update::Stream(Stream::Reasoning("\nfourth thought".into())));
        assert_live_matches(&mut app, width, detailed, "detailed reasoning grows");
        app.apply(Update::Stream(Stream::Text("\nextra tail".into())));
        assert_live_matches(&mut app, width, detailed, "detailed text grows");
        app.live_thought_expanded = true;
        assert_live_matches(&mut app, width, detailed, "detailed expanded");
        app.apply(Update::Stream(Stream::Reasoning("\nlast thought".into())));
        assert_live_matches(
            &mut app,
            width,
            detailed,
            "detailed expanded reasoning grows",
        );
        app.live_thought_expanded = false;
        assert_live_matches(&mut app, width, detailed, "detailed collapsed again");

        // Manually opening and folding the run in Normal switches InRun
        // and Absorbed while the stream keeps its rows aligned.
        let lead = app.transcript.runs(collapsed)[0].id;
        assert!(app.transcript.toggle_run(lead, collapsed));
        assert_eq!(
            app.live_thought_placement(collapsed, app.live_thought_expanded),
            LiveThoughtPlacement::InRun
        );
        assert_live_matches(&mut app, width, collapsed, "opened run");
        assert!(
            app.live_rows
                .targets
                .iter()
                .any(|hit| hit.row == 0 && hit.toggle == Toggle::Expand)
        );
        assert!(app.transcript.toggle_run(lead, collapsed));
        assert_eq!(
            app.live_thought_placement(collapsed, app.live_thought_expanded),
            LiveThoughtPlacement::Absorbed
        );
        assert_live_matches(&mut app, width, collapsed, "folded run again");

        // `/thinking full` shows full rows in a folded run and only gains
        // a click target when the thought is explicitly expanded.
        assert_eq!(
            app.live_thought_placement(full, app.live_thought_expanded),
            LiveThoughtPlacement::InRun
        );
        assert_live_matches(&mut app, width, full, "full in folded run");
        assert!(app.live_rows.targets.is_empty());
        app.live_thought_expanded = true;
        assert_live_matches(&mut app, width, full, "full expanded");
        assert!(
            app.live_rows
                .targets
                .iter()
                .any(|hit| hit.row == 0 && hit.toggle == Toggle::Expand)
        );
        app.live_thought_expanded = false;

        // Hidden reasoning has no rows or targets; the streamed text stays.
        assert_eq!(
            app.live_thought_placement(hidden, app.live_thought_expanded),
            LiveThoughtPlacement::Standalone
        );
        assert_live_matches(&mut app, width, hidden, "hidden reasoning");
        assert!(app.live_rows.targets.is_empty());
        assert_live_matches(&mut app, width, collapsed, "collapsed after hidden");
    });
}

#[test]
fn live_rows_restart_with_each_stream_and_clear_on_commit() {
    let doc =
        "First paragraph.\n\n## Heading\n\nSecond paragraph with more words.\n\n- a\n- b\n\nTail";
    let mut app = app();
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Text(doc.into())));
    assert_live_matches(&mut app, 50, View::default(), "first stream");
    let source = app.live_source;

    // A new stream replaces the old one, even with a shorter text.
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Text("New".into())));
    assert_live_matches(&mut app, 50, View::default(), "restarted stream");
    assert_ne!(
        app.live_source, source,
        "a new stream is a new selection source"
    );
    app.apply(Update::Stream(Stream::Text(
        " reply\n\nwith a second block\n\nand more".into(),
    )));
    assert_live_matches(&mut app, 50, View::default(), "restarted stream grows");

    // Committing ends the live reply; the transport scopes that clear to
    // the attempt, so App no longer infers it from every durable update.
    app.apply(Update::Stream(Stream::Clear));
    app.apply(Update::Reply(doc.into()));
    assert!(app.live.is_none());
    app.layout_live(50, View::default(), Instant::now());
    assert!(app.live_rows.lines.is_empty() && app.live_rows.copy.is_empty());

    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Text(
        "Next turn\n\nstreams again".into(),
    )));
    assert_live_matches(&mut app, 50, View::default(), "next turn");
}

#[test]
fn live_caret_moves_off_a_stable_row_when_the_rest_renders_nothing() {
    let mut app = app();
    app.apply(Update::Stream(Stream::Start));
    // An empty heading after a resume point renders no rows, so the caret
    // briefly sits on the last stable row and must leave it again.
    for piece in ["Para\n\n", "#\n", "\nafter\n\n", "more"] {
        app.apply(Update::Stream(Stream::Text(piece.into())));
        assert_live_matches(&mut app, 30, View::default(), piece);
        let layout = app.live_layout.as_ref().unwrap();
        assert_eq!(layout.caret_on_stable, piece == "#\n", "{piece:?}");
    }
    let carets = app
        .live_rows
        .lines
        .iter()
        .flat_map(|line| &line.spans)
        .filter(|span| span.content == "▍")
        .count();
    assert_eq!(carets, 1);
}

#[test]
fn fenced_live_stream_uses_a_checkpoint_and_matches_whole_render() {
    let mut app = app();
    app.apply(Update::Stream(Stream::Start));
    let mut fenced = false;
    let mut pieces: Vec<String> = vec!["Intro\n\n".into(), "```rust\n".into(), "fn a() {\n".into()];
    for _ in 0..40 {
        pieces.push("    let x = 1;\n".into());
    }
    pieces.extend([
        "\n".into(),
        "\n".into(),
        "    let y = 2;\n".into(),
        "}\n".into(),
        "```\n".into(),
        "\nAfter\n".into(),
    ]);
    let doc = pieces.concat();
    for piece in &pieces {
        let piece = piece.as_str();
        app.apply(Update::Stream(Stream::Text(piece.into())));
        assert_live_matches(&mut app, 40, View::default(), piece);
        let carets = app
            .live_rows
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .filter(|span| span.content == "▍")
            .count();
        assert_eq!(carets, 1, "{piece:?}");
        if matches!(
            app.live_layout.as_ref().unwrap().after,
            Some(crate::markdown::After::Fence(_))
        ) {
            fenced = true;
        }
    }
    assert!(fenced, "the fenced checkpoint was never used");

    // The close continues incrementally; the following paragraph matches a
    // whole render.
    app.layout_live(40, View::default(), Instant::now());
    assert_live_matches(&mut app, 40, View::default(), "after close");
    app.apply(Update::Stream(Stream::Clear));
    app.apply(Update::Reply(doc));
    assert!(app.live.is_none());
    app.layout_live(40, View::default(), Instant::now());
    assert!(app.live_rows.lines.is_empty() && app.live_rows.copy.is_empty());
}

#[test]
fn fenced_close_keeps_incomplete_following_whitespace_unstable() {
    let mut base = String::from("Intro\n\n```rust\n");
    for _ in 0..40 {
        base.push_str("    let x = 1;\n");
    }
    for tail in [
        "```\n    ",
        "```\n\n\n   ",
        "```\n    - item\n",
        "```\n\t> quote\n",
    ] {
        let mut app = app();
        app.apply(Update::Stream(Stream::Start));
        app.apply(Update::Stream(Stream::Text(base.clone())));
        app.apply(Update::Stream(Stream::Text(tail.into())));
        assert_live_matches(&mut app, 40, View::default(), tail);
        let layout = app.live_layout.as_ref().unwrap();
        let line_start =
            app.live.as_ref().unwrap().text.len() - tail.rsplit('\n').next().unwrap().len();
        assert!(
            layout.stable_len <= line_start,
            "{tail:?} advanced into the incomplete line"
        );
        app.apply(Update::Stream(Stream::Text(
            if tail.ends_with("   ") {
                "x\n"
            } else {
                "text\n"
            }
            .into(),
        )));
        assert_live_matches(&mut app, 40, View::default(), "completed following line");
        let carets = app
            .live_rows
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .filter(|span| span.content == "▍")
            .count();
        assert_eq!(carets, 1);
    }
}

#[test]
fn fenced_close_is_committed_only_after_a_definitive_boundary() {
    let mut app = app();
    app.apply(Update::Stream(Stream::Start));
    let mut base: Vec<String> = vec!["Intro\n\n".into(), "```rust\n".into()];
    for _ in 0..40 {
        base.push("    let x = 1;\n".into());
    }
    for piece in &base {
        app.apply(Update::Stream(Stream::Text(piece.clone())));
    }
    assert_live_matches(&mut app, 40, View::default(), "large fence");
    let first_close = base.concat().len();

    // A complete-looking close without a newline must not be committed.
    app.apply(Update::Stream(Stream::Text("```".into())));
    assert_live_matches(&mut app, 40, View::default(), "incomplete close");
    assert!(app.live_layout.as_ref().unwrap().stable_len <= first_close);

    // Text on the same line turns it back into code; a newline completes
    // that code line, which may then be stable.
    for piece in ["x", "\n"] {
        app.apply(Update::Stream(Stream::Text(piece.into())));
        assert_live_matches(&mut app, 40, View::default(), piece);
    }

    // A later close followed only by spaces and no newline is still
    // ambiguous and must not advance past its line.
    app.apply(Update::Stream(Stream::Text("more\n".into())));
    app.apply(Update::Stream(Stream::Text("```  ".into())));
    assert_live_matches(&mut app, 40, View::default(), "ambiguous later close");
    let second_close = app.live.as_ref().unwrap().text.len() - 5;
    assert!(app.live_layout.as_ref().unwrap().stable_len <= second_close);

    // The newline makes it permanent; the following paragraph matches a
    // whole render and the caret stays single.
    app.apply(Update::Stream(Stream::Text("\nAfter\n".into())));
    assert_live_matches(&mut app, 40, View::default(), "after definitive close");
    let carets = app
        .live_rows
        .lines
        .iter()
        .flat_map(|line| &line.spans)
        .filter(|span| span.content == "▍")
        .count();
    assert_eq!(carets, 1);
}

#[test]
fn stream_text_is_provisional_until_harness_commits() {
    let mut app = app();
    app.apply(Update::Stream(Stream::Text("ignored before start".into())));
    assert!(app.live.is_none());
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning("think".into())));
    app.apply(Update::Stream(Stream::Text("Hel".into())));
    app.apply(Update::Stream(Stream::Text("lo\x1b".into())));
    let live = app.live.as_ref().unwrap();
    assert_eq!(
        (live.reasoning.as_str(), live.text.as_str()),
        ("think", "Hello�")
    );
    app.apply(Update::Stream(Stream::Clear));
    app.apply(Update::Reasoning("think".into()));
    assert!(app.live.is_none());
    app.apply(Update::Stream(Stream::Text("late".into())));
    assert!(app.live.is_none());
    assert_eq!(texts(&app), ["thinking:think"]);
}

#[test]
fn thinking_mode_is_local_and_does_not_discard_reasoning() {
    let mut app = app();
    app.apply(Update::Effort(Some("high".into())));
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning("first".into())));
    type_text(&mut app, "/thinking hidden");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.thinking, Thinking::Hidden);
    assert_eq!(app.effort.as_deref(), Some("high"));
    assert_eq!(
        chord(&mut app, KeyCode::Char('o'), KeyModifiers::CONTROL),
        None
    );
    assert_eq!(app.display, Display::Detailed);
    assert_eq!(app.thinking, Thinking::Hidden);
    app.apply(Update::Stream(Stream::Reasoning("\nlast".into())));
    assert_eq!(app.live.as_ref().unwrap().reasoning, "first\nlast");
    assert!(texts(&app).is_empty());

    app.apply(Update::Stream(Stream::Clear));
    app.apply(Update::Reasoning("first\nlast".into()));
    app.apply(Update::Settled { error: None });
    assert!(app.live.is_none());
    assert_eq!(texts(&app), ["thinking:first\nlast"]);
    app.session_started("s2".into());
    assert_eq!(app.thinking, Thinking::Hidden);
    assert!(!app.bridge);
    type_text(&mut app, "/thinking full");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.thinking, Thinking::Full);
}

fn codex_row(state: &str) -> crate::transport::ProviderRow {
    crate::transport::ProviderRow {
        provider: "openai-codex".into(),
        display_name: "openai-codex".into(),
        state: state.into(),
        addressable: true,
        takes_key: true,
        key_ref: None,
        key_configured: None,
        key_shared_with: vec![],
        env_auth: vec![],
        sign_in: Some(crate::transport::SignIn {
            key: "llm-pi-ai/openai-codex".into(),
            label: "OpenAI Codex".into(),
            methods: vec![("oauth".into(), "OpenAI (ChatGPT Plus/Pro)".into())],
            signed_in: Some(false),
        }),
        base_url: None,
        custom: false,
        error: None,
    }
}

fn custom_effects(app: &mut App) -> Vec<(u64, crate::custom_wire::CustomCall)> {
    app.take_effects()
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Control(Control::Custom { request_id, call }) => Some((request_id, call)),
            _ => None,
        })
        .collect()
}

fn custom_caps(route: Option<crate::custom_wire::CustomRoute>) -> crate::custom_wire::CustomCaps {
    crate::custom_wire::CustomCaps {
        capable: true,
        revision: 1,
        protocols: vec!["openai-completions".into()],
        discovery: true,
        route,
        ..Default::default()
    }
}

#[test]
fn providers_offer_a_custom_editor_that_keeps_the_composer_and_reports_through_harness() {
    use crate::custom_wire::{CustomCall, CustomReply, SaveOutcome};
    let mut app = app();
    app.bridge = true;
    app.draft.set("half-written prompt");
    app.staged.push(Image {
        name: "kept.gif".into(),
        mime: "image/gif",
        bytes: 6,
        data: String::from("R0lGODlh").into(),
        file: None,
    });
    app.open_providers();
    let mut custom = codex_row("active");
    custom.provider = "gw".into();
    custom.custom = true;
    custom.sign_in = None;
    complete_provider_read(&mut app, Ok(vec![codex_row("active"), custom]));
    app.take_effects();
    let items = &provider_picker(&app).items;
    assert_eq!(items[0].label, "+ Add custom provider");
    assert!(
        items
            .iter()
            .any(|item| item.value == "gw" && item.detail.starts_with("custom"))
    );
    // Built-in rows keep their actions; custom rows go to the editor.
    let builtin = app.provider_actions("openai-codex");
    assert!(builtin.iter().all(|item| item.value != "edit-custom"));
    assert!(builtin.iter().any(|item| item.value == "deactivate"));
    let actions: Vec<_> = app
        .provider_actions("gw")
        .into_iter()
        .map(|item| item.value)
        .collect();
    assert_eq!(actions, ["edit-custom", "models"]);

    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.modal, Some(Modal::ProviderEditor(_))));
    let calls = custom_effects(&mut app);
    let [(describe, CustomCall::Describe { provider: None })] = calls[..] else {
        panic!("describe: {calls:?}")
    };
    app.apply(Update::Custom {
        request_id: describe,
        result: Ok(CustomReply::Described(custom_caps(None))),
    });
    type_text(&mut app, "route-x");
    app.paste("ignored-newline\n");
    press(&mut app, KeyCode::Esc);
    // Dirty: asks; choose discard.
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none());
    assert_eq!(app.draft.text(), "half-written prompt");
    assert_eq!(app.staged.len(), 1);

    // Edit, save, and close only when Harness acknowledges.
    let route = crate::custom_wire::CustomRoute {
        provider: "gw".into(),
        base_url: Some("http://gw/v1".into()),
        api: Some("openai-completions".into()),
        models: vec![crate::custom_wire::CustomModel {
            id: "m".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    app.open_provider_editor(Some("gw"));
    let calls = custom_effects(&mut app);
    app.apply(Update::Custom {
        request_id: calls[0].0,
        result: Ok(CustomReply::Described(custom_caps(Some(route)))),
    });
    // Edit opens on the display name (the ID is fixed).
    type_text(&mut app, "GW");
    // A running turn blocks the write but not the draft.
    app.running = true;
    assert_eq!(
        chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL),
        None
    );
    assert!(custom_effects(&mut app).is_empty());
    app.running = false;
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    let calls = custom_effects(&mut app);
    let (save, CustomCall::Save(request)) = &calls[0] else {
        panic!("save")
    };
    assert_eq!(request.display_name, Some(Some("GW".into())));
    app.apply(Update::Custom {
        request_id: *save,
        result: Ok(CustomReply::Saved(SaveOutcome::Saved {
            settings_applied: true,
            revision: 2,
            route: None,
            removed_routes: vec![],
        })),
    });
    assert!(matches!(app.picker_kind(), Some(PickerKind::Providers)));
    assert!(app.models.is_empty());
    assert!(
        app.transcript
            .cells()
            .any(|cell| matches!(cell, Cell::Notice(text) if text == "gw: saved"))
    );
    assert!(
        app.take_effects()
            .iter()
            .any(|effect| matches!(effect, Effect::Control(Control::Providers { .. })))
    );
    assert_eq!(app.draft.text(), "half-written prompt");
}

#[test]
fn a_custom_write_answered_after_its_editor_was_dismissed_is_still_reported() {
    use crate::custom_wire::{CustomError, CustomReply};
    let mut app = app();
    app.bridge = true;
    complete_provider_read(&mut app, Ok(vec![]));
    app.open_provider_editor(Some("gw"));
    let calls = custom_effects(&mut app);
    let route = crate::custom_wire::CustomRoute {
        provider: "gw".into(),
        models: vec![crate::custom_wire::CustomModel {
            id: "m".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    app.apply(Update::Custom {
        request_id: calls[0].0,
        result: Ok(CustomReply::Described(custom_caps(Some(route)))),
    });
    if let Some(Modal::ProviderEditor(editor)) = &mut app.modal {
        editor.paste("x");
    }
    press(&mut app, KeyCode::Down);
    type_text(&mut app, "Name");
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    let calls = custom_effects(&mut app);
    let save = calls[0].0;
    // Ctrl+C dismisses the editor while Harness is still answering.
    chord(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(app.modal.is_none());
    app.apply(Update::Custom {
        request_id: save,
        result: Err(CustomError {
            message: "Timed out".into(),
            unconfirmed: true,
        }),
    });
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(text, _, _)| text.contains("unconfirmed"))
    );
}

/// An editor for `fixture` (the test session's provider) with models
/// `fixture` and `other`, ready to save.
fn fixture_editor(app: &mut App) {
    app.bridge = true;
    complete_provider_read(app, Ok(vec![]));
    app.take_effects();
    app.open_provider_editor(Some("fixture"));
    let calls = custom_effects(app);
    let route = crate::custom_wire::CustomRoute {
        provider: "fixture".into(),
        base_url: Some("http://fixture/v1".into()),
        api: Some("openai-completions".into()),
        models: ["fixture", "other"]
            .map(|id| crate::custom_wire::CustomModel {
                id: id.into(),
                ..Default::default()
            })
            .to_vec(),
        ..Default::default()
    };
    app.apply(Update::Custom {
        request_id: calls[0].0,
        result: Ok(crate::custom_wire::CustomReply::Described(custom_caps(
            Some(route),
        ))),
    });
}

#[test]
fn ctrl_d_bulk_selects_discovery_instead_of_quitting() {
    use crate::custom_wire::{CustomCall, CustomModel, CustomReply, DiscoverOutcome};
    let mut app = app();
    fixture_editor(&mut app);
    for _ in 0..7 {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(press(&mut app, KeyCode::Enter), None, "fetch");
    let calls = custom_effects(&mut app);
    let (request_id, CustomCall::Discover(request)) = &calls[0] else {
        panic!("discovery: {calls:?}")
    };
    let generation = request.generation;
    app.apply(Update::Custom {
        request_id: *request_id,
        result: Ok(CustomReply::Discovered {
            generation,
            outcome: DiscoverOutcome::Found {
                candidates: ["fixture", "other"]
                    .map(|id| CustomModel {
                        id: id.into(),
                        ..CustomModel::default()
                    })
                    .to_vec(),
                truncated: false,
                total: 2,
            },
        }),
    });
    assert!(matches!(app.modal, Some(Modal::ProviderEditor(_))));
    // Both returned models started selected; Ctrl+D clears them and must
    // reach the picker rather than quitting the app.
    assert_eq!(
        chord(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL),
        None
    );
    assert!(matches!(app.modal, Some(Modal::ProviderEditor(_))));
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    let calls = custom_effects(&mut app);
    let Some((_, CustomCall::Save(save))) = calls.last() else {
        panic!("save: {calls:?}")
    };
    assert_eq!(save.models, Some(Vec::new()));
}

#[test]
fn ctrl_d_bulk_selects_only_filtered_discovery_matches() {
    use crate::custom_wire::{CustomCall, CustomModel, CustomReply, DiscoverOutcome};
    let mut app = app();
    fixture_editor(&mut app);
    for _ in 0..7 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    let calls = custom_effects(&mut app);
    let (request_id, CustomCall::Discover(request)) = &calls[0] else {
        panic!("discovery: {calls:?}")
    };
    let generation = request.generation;
    app.apply(Update::Custom {
        request_id: *request_id,
        result: Ok(CustomReply::Discovered {
            generation,
            outcome: DiscoverOutcome::Found {
                candidates: ["fixture", "other"]
                    .map(|id| CustomModel {
                        id: id.into(),
                        ..CustomModel::default()
                    })
                    .to_vec(),
                truncated: false,
                total: 2,
            },
        }),
    });
    // Clear the preselection first, then select only the filtered match.
    assert_eq!(
        chord(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL),
        None
    );
    for ch in "other".chars() {
        press(&mut app, KeyCode::Char(ch));
    }
    assert_eq!(
        chord(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL),
        None
    );
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    let calls = custom_effects(&mut app);
    let Some((_, CustomCall::Save(save))) = calls.last() else {
        panic!("save: {calls:?}")
    };
    let models = save.models.as_ref().expect("model changes");
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "other");
}

#[test]
fn discovery_ctrl_d_then_filter_then_ctrl_d_selects_the_rest() {
    use crate::custom_wire::{CustomCall, CustomModel, CustomReply, DiscoverOutcome};
    let mut app = app();
    app.bridge = true;
    complete_provider_read(&mut app, Ok(vec![]));
    app.take_effects();
    app.open_provider_editor(Some("gw"));
    let calls = custom_effects(&mut app);
    let route = crate::custom_wire::CustomRoute {
        provider: "gw".into(),
        base_url: Some("http://gw/v1".into()),
        api: Some("openai-completions".into()),
        models: vec![],
        ..Default::default()
    };
    app.apply(Update::Custom {
        request_id: calls[0].0,
        result: Ok(CustomReply::Described(custom_caps(Some(route)))),
    });
    for _ in 0..5 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    let calls = custom_effects(&mut app);
    let (request_id, CustomCall::Discover(request)) = &calls[0] else {
        panic!("discovery: {calls:?}")
    };
    let generation = request.generation;
    app.apply(Update::Custom {
        request_id: *request_id,
        result: Ok(CustomReply::Discovered {
            generation,
            outcome: DiscoverOutcome::Found {
                candidates: ["ns/alpha", "ns/beta"]
                    .map(|id| CustomModel {
                        id: id.into(),
                        ..CustomModel::default()
                    })
                    .to_vec(),
                truncated: false,
                total: 2,
            },
        }),
    });
    chord(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
    chord(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
    press(&mut app, KeyCode::Enter);
    for ch in "beta".chars() {
        press(&mut app, KeyCode::Char(ch));
    }
    chord(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    let calls = custom_effects(&mut app);
    let Some((_, CustomCall::Save(save))) = calls.last() else {
        panic!("save: {calls:?}")
    };
    let ids: Vec<_> = save
        .models
        .as_ref()
        .expect("models")
        .iter()
        .map(|edit| edit.id.as_str())
        .collect();
    assert_eq!(ids, ["ns/alpha", "ns/beta"]);
}

#[test]
fn removing_the_selected_model_fences_prompts_before_the_write_is_sent() {
    use crate::custom_wire::{CustomCall, CustomReply, SaveOutcome};
    let mut app = app();
    fixture_editor(&mut app);
    // Delete the selected model row (models follow Name, URL, Protocol, Key).
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Delete);
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    let effects = app.take_effects();
    let fence = effects
        .iter()
        .position(|e| *e == Effect::Control(Control::FenceModel { armed: true }))
        .expect("fence armed");
    let save = effects
        .iter()
        .position(|e| {
            matches!(
                e,
                Effect::Control(Control::Custom {
                    call: CustomCall::Save(_),
                    ..
                })
            )
        })
        .expect("save sent");
    assert!(fence < save, "the fence precedes the write: {effects:?}");
    let Effect::Control(Control::Custom { request_id, .. }) = &effects[save] else {
        unreachable!()
    };
    // Until Harness answers, and after it confirms the removal, prompts wait.
    app.draft.set("keep me");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.draft.text(), "keep me");
    app.apply(Update::Custom {
        request_id: *request_id,
        result: Ok(CustomReply::Saved(SaveOutcome::Saved {
            settings_applied: true,
            revision: 2,
            route: None,
            removed_routes: vec!["fixture/fixture".into()],
        })),
    });
    assert_eq!(app.model_fence.as_deref(), Some("fixture/fixture"));
    assert!(
        !app.take_effects()
            .contains(&Effect::Control(Control::FenceModel { armed: false }))
    );
    // The acknowledged save returns to /providers; leave it for the composer.
    press(&mut app, KeyCode::Esc);
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(text, _, _)| text.contains("/model"))
    );
    // /new keeps the fence; only an explicit, confirmed selection lifts it.
    app.session_started("s2".into());
    app.draft.set("after new");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.draft.text(), "after new");
    app.apply(Update::ModelChange(ModelChange::Stable));
    assert_eq!(app.model_fence, None);
}

#[test]
fn a_guarded_write_that_did_not_happen_lifts_its_fence_and_an_unknown_one_keeps_it() {
    use crate::custom_wire::{CustomError, CustomReply, SaveOutcome};
    for (result, lifted) in [
        (
            Ok(CustomReply::Saved(SaveOutcome::Conflict { revision: 3 })),
            true,
        ),
        (
            Err(CustomError {
                message: "refused".into(),
                unconfirmed: false,
            }),
            true,
        ),
        (
            Err(CustomError {
                message: "timed out".into(),
                unconfirmed: true,
            }),
            false,
        ),
    ] {
        let mut app = app();
        fixture_editor(&mut app);
        let calls = vec![(
            77,
            crate::custom_wire::CustomCall::Remove {
                provider: "fixture".into(),
                revision: 1,
            },
        )];
        app.arm_model_fence(&calls);
        assert!(
            app.take_effects()
                .contains(&Effect::Control(Control::FenceModel { armed: true }))
        );
        app.apply(Update::Custom {
            request_id: 77,
            result,
        });
        assert_eq!(app.model_fence.is_none(), lifted);
        assert_eq!(
            app.take_effects()
                .contains(&Effect::Control(Control::FenceModel { armed: false })),
            lifted
        );
    }
}

fn complete_provider_read(app: &mut App, result: Result<Vec<ProviderRow>, ProviderReadError>) {
    if !matches!(app.provider_read, ProviderRead::Loading(_)) {
        app.request_providers();
    }
    app.apply(Update::Providers {
        request_id: app.provider_request,
        result,
    });
}

fn provider_picker(app: &App) -> &Picker {
    match app.modal.as_ref().unwrap() {
        Modal::Picker { picker, .. } => picker,
        _ => panic!("expected provider picker"),
    }
}

#[test]
fn providers_distinguishes_loading_error_and_empty() {
    let mut app = app();
    type_text(&mut app, "/providers");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Providers { request_id: 1 }))
    );
    assert!(provider_picker(&app).empty.contains("Loading providers"));
    assert_eq!(press(&mut app, KeyCode::F(5)), None);
    app.apply(Update::Failed("unrelated failure".into()));
    assert!(provider_picker(&app).empty.contains("Loading providers"));
    complete_provider_read(&mut app, Err(ProviderReadError::BridgeUnavailable));
    assert!(provider_picker(&app).empty.contains("not connected"));
    assert!(!provider_picker(&app).empty.contains("no providers"));
    assert_eq!(
        press(&mut app, KeyCode::F(5)),
        Some(Effect::Control(Control::Providers { request_id: 2 }))
    );
    complete_provider_read(&mut app, Ok(vec![]));
    assert_eq!(
        provider_picker(&app).empty,
        "Harness advertised no providers"
    );
    // An authoritative empty directory still offers to add a provider.
    let items = &provider_picker(&app).items;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].value, ADD_CUSTOM_PROVIDER);
}

#[test]
fn provider_refresh_keeps_selection_and_filter_and_rejects_older_results() {
    let mut app = app();
    app.open_providers();
    let mut other = codex_row("dormant");
    other.provider = "other-codex".into();
    complete_provider_read(&mut app, Ok(vec![codex_row("active"), other.clone()]));
    type_text(&mut app, "codex");
    press(&mut app, KeyCode::Down);
    assert_eq!(
        provider_picker(&app).current().unwrap().value,
        "other-codex"
    );
    assert_eq!(
        press(&mut app, KeyCode::F(5)),
        Some(Effect::Control(Control::Providers { request_id: 2 }))
    );
    assert!(provider_picker(&app).hint.contains("Cached rows"));
    app.apply(Update::ActionDone("Action completed".into()));
    assert_eq!(
        app.take_effects(),
        [Effect::Control(Control::Providers { request_id: 3 })]
    );
    app.apply(Update::Providers {
        request_id: 2,
        result: Ok(vec![]),
    });
    assert_eq!(provider_picker(&app).items.len(), 3);
    complete_provider_read(&mut app, Err(ProviderReadError::TimedOut));
    assert!(provider_picker(&app).hint.contains("Stale cached rows"));
    assert!(provider_picker(&app).hint.contains("timed out"));
    assert_eq!(provider_picker(&app).query.text(), "codex");
    assert_eq!(
        provider_picker(&app).current().unwrap().value,
        "other-codex"
    );
    press(&mut app, KeyCode::F(5));
    other.state = "active".into();
    complete_provider_read(&mut app, Ok(vec![other, codex_row("configured")]));
    assert_eq!(provider_picker(&app).query.text(), "codex");
    assert_eq!(provider_picker(&app).items[0].value, ADD_CUSTOM_PROVIDER);
    assert_eq!(provider_picker(&app).items[1].value, "other-codex");
    assert_eq!(
        provider_picker(&app).current().unwrap().value,
        "other-codex"
    );
    assert!(!provider_picker(&app).hint.contains("cached"));
    press(&mut app, KeyCode::F(5));
    complete_provider_read(&mut app, Ok(vec![]));
    assert_eq!(provider_picker(&app).items.len(), 1);
    assert_eq!(
        provider_picker(&app).empty,
        "Harness advertised no providers"
    );
}

#[test]
fn provider_staleness_blocks_mutation_but_not_read_only_actions() {
    let mut app = app();
    app.open_providers();
    let mut row = codex_row("active");
    row.key_ref = Some("FIXTURE_REF".into());
    row.key_configured = Some(true);
    row.sign_in.as_mut().unwrap().signed_in = Some(true);
    complete_provider_read(&mut app, Ok(vec![row.clone()]));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let kind = app.picker_kind().unwrap().clone();
    assert!(
        provider_picker(&app)
            .items
            .iter()
            .any(|item| item.value == "deactivate")
    );
    press(&mut app, KeyCode::F(5));
    assert_eq!(provider_picker(&app).items.len(), 1);
    app.apply(Update::Bridge(false));
    assert!(provider_picker(&app).hint.contains("disconnected"));
    for value in [
        "activate",
        "deactivate",
        "setkey",
        "clearkey",
        "forget",
        "signin:oauth",
    ] {
        assert_eq!(app.picked(kind.clone(), value.into()), None);
    }
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Models))
    );
    app.open_providers();
    complete_provider_read(&mut app, Ok(vec![row]));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.picked(kind, "setkey".into()), None);
    assert!(matches!(app.modal, Some(Modal::Secret { .. })));
    app.apply(Update::Disconnected("SDK closed".into()));
    assert!(app.modal.is_none());
    assert_eq!(press(&mut app, KeyCode::Enter), None);
}

#[test]
fn providers_sign_in_activates_the_route() {
    use crate::transport::AuthPrompt;
    let mut app = app();
    type_text(&mut app, "/providers");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Providers { request_id: 1 }))
    );
    complete_provider_read(&mut app, Ok(vec![codex_row("dormant")]));
    type_text(&mut app, "codex");
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.picker_kind(),
        Some(&PickerKind::ProviderActions("openai-codex".into()))
    );
    let Some(Effect::Control(Control::SignIn {
        attempt,
        key,
        method,
    })) = press(&mut app, KeyCode::Enter)
    else {
        panic!("expected sign-in");
    };
    assert_eq!(
        (key.as_str(), method.as_deref()),
        ("llm-pi-ai/openai-codex", Some("oauth"))
    );
    app.apply(Update::AuthPrompt(AuthPrompt {
        attempt,
        prompt: 7,
        kind: "select".into(),
        message: "Select OpenAI Codex login method:".into(),
        placeholder: None,
        options: vec![
            ("browser".into(), "Browser login".into()),
            ("device_code".into(), "Device code login (headless)".into()),
        ],
    }));
    assert_eq!(
        press(&mut app, KeyCode::Char('2')),
        Some(Effect::Control(Control::Answer {
            attempt,
            prompt: 7,
            value: "device_code".into()
        }))
    );
    app.apply(Update::AuthNotice {
        attempt,
        message: "Open the page and enter the code".into(),
        url: Some("https://auth.example/device".into()),
        code: Some("ABCD-1234".into()),
    });
    app.apply(Update::SignInDone {
        attempt,
        result: Ok(SignInOutcome::Authorized),
    });
    assert_eq!(
        app.take_effects(),
        [
            Effect::Copy("https://auth.example/device".into()),
            Effect::Control(Control::Activate {
                provider: "openai-codex".into()
            }),
            Effect::Control(Control::Providers { request_id: 2 })
        ]
    );
    let shown = texts(&app);
    assert!(
        shown
            .iter()
            .any(|text| text.contains("ABCD-1234") && text.contains("auth.example"))
    );
    assert_eq!(shown.last().unwrap(), "notice:Signed in.");
}

fn start_auth(app: &mut App, provider: &str) -> u64 {
    let Some(Effect::Control(Control::SignIn { attempt, .. })) = app.picked(
        PickerKind::ProviderActions(provider.into()),
        "signin:oauth".into(),
    ) else {
        panic!("expected sign-in to {provider}");
    };
    attempt
}

fn auth_prompt(attempt: u64) -> Update {
    Update::AuthPrompt(crate::transport::AuthPrompt {
        attempt,
        prompt: 1,
        kind: "text".into(),
        message: "Fixture prompt".into(),
        placeholder: None,
        options: Vec::new(),
    })
}

fn auth_notice(attempt: u64, label: &str) -> Update {
    Update::AuthNotice {
        attempt,
        message: label.into(),
        url: Some(format!("https://example.invalid/{label}")),
        code: None,
    }
}

#[test]
fn provider_auth_does_not_auto_activate_from_a_stale_snapshot() {
    let mut app = app();
    complete_provider_read(&mut app, Ok(vec![codex_row("dormant")]));
    let attempt = start_auth(&mut app, "openai-codex");
    app.request_providers();
    complete_provider_read(&mut app, Err(ProviderReadError::TimedOut));
    app.apply(Update::SignInDone {
        attempt,
        result: Ok(SignInOutcome::Authorized),
    });
    assert_eq!(texts(&app).last().unwrap(), "notice:Signed in.");
    assert_eq!(
        app.take_effects(),
        [Effect::Control(Control::Providers { request_id: 3 })]
    );
}

#[test]
fn provider_auth_serializes_attempts_and_rejects_stale_events() {
    let mut app = app();
    let mut other = codex_row("dormant");
    other.provider = "other".into();
    other.sign_in.as_mut().unwrap().key = "fixture/other".into();
    complete_provider_read(&mut app, Ok(vec![codex_row("dormant"), other]));
    let first = start_auth(&mut app, "openai-codex");
    let other_actions = PickerKind::ProviderActions("other".into());
    assert_eq!(
        app.picked(other_actions.clone(), "signin:oauth".into()),
        None
    );
    assert_eq!(app.sign_in_status(), Some("Sign-in pending · Esc cancel"));

    app.draft.set("keep the draft");
    app.modal = Some(Modal::Help);
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(app.modal.is_none());
    app.viewport.follow_tail();
    app.apply(Update::Approval(crate::transport::Approval {
        ticket: 44,
        tool: "fixture-tool".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    assert!(app.decision_input_idle());
    assert_eq!(
        press(&mut app, KeyCode::Esc),
        Some(Effect::Respond(
            44,
            Reply::Approval(crate::transport::Outcome::Cancel)
        ))
    );
    // Before the first prompt, cancellation does not clear the draft.
    assert_eq!(
        press(&mut app, KeyCode::Esc),
        Some(Effect::Control(Control::CancelSignIn { attempt: first }))
    );
    assert_eq!(app.draft.text(), "keep the draft");
    assert_eq!(app.sign_in_status(), Some("Cancelling sign-in…"));
    assert_eq!(app.picked(other_actions, "signin:oauth".into()), None);
    app.apply(auth_notice(first, "cancelled-link"));
    app.apply(auth_prompt(first));
    assert!(app.take_effects().is_empty());
    assert!(app.interactions.is_empty());
    app.apply(Update::SignInDone {
        attempt: first,
        result: Ok(SignInOutcome::Cancelled),
    });
    assert_eq!(app.sign_in_status(), None);

    let second = start_auth(&mut app, "other");
    assert!(second > first);
    app.session_started("another-session".into());
    app.apply(auth_prompt(second));
    app.apply(auth_notice(first, "stale-link"));
    app.apply(auth_prompt(first));
    app.apply(Update::AuthPromptWithdrawn {
        attempt: first,
        prompt: 1,
    });
    app.apply(Update::SignInControlFailed {
        attempt: first,
        cancel: true,
        message: "stale-error".into(),
    });
    app.apply(Update::SignInDone {
        attempt: first,
        result: Ok(SignInOutcome::Authorized),
    });
    assert!(app.take_effects().is_empty());
    assert!(texts(&app).iter().all(|text| !text.contains("stale-")));
    assert_eq!(app.interactions.len(), 1);
    assert_eq!(app.interactions[0].auth_prompt(), Some((second, 1)));
    app.apply(Update::AuthPromptWithdrawn {
        attempt: second,
        prompt: 1,
    });
    assert!(app.interactions.is_empty());
    app.apply(Update::SignInDone {
        attempt: second,
        result: Ok(SignInOutcome::Authorized),
    });
    assert_eq!(
        app.take_effects(),
        [
            Effect::Control(Control::Activate {
                provider: "other".into()
            }),
            Effect::Control(Control::Providers { request_id: 2 }),
        ]
    );
}

#[test]
fn provider_auth_cancels_no_prompt_wait_and_reports_late_success() {
    let mut app = app();
    let provider = "openai-codex";
    complete_provider_read(&mut app, Ok(vec![codex_row("dormant")]));
    let attempt = start_auth(&mut app, provider);
    app.apply(auth_notice(attempt, "device"));
    assert_eq!(
        app.take_effects(),
        [Effect::Copy("https://example.invalid/device".into())]
    );
    assert!(
        app.provider_actions(provider)
            .iter()
            .any(|item| item.value == "cancel-signin")
    );
    assert_eq!(
        app.picked(
            PickerKind::ProviderActions(provider.into()),
            "cancel-signin".into()
        ),
        Some(Effect::Control(Control::CancelSignIn { attempt }))
    );
    app.apply(Update::SignInDone {
        attempt,
        result: Ok(SignInOutcome::Authorized),
    });
    assert_eq!(app.sign_in_status(), None);
    assert_eq!(
        app.take_effects(),
        [Effect::Control(Control::Providers { request_id: 2 })]
    );
    assert!(
        texts(&app)
            .last()
            .unwrap()
            .contains("completed before cancellation")
    );
}

#[test]
fn provider_auth_recovers_from_rpc_errors_and_disconnects() {
    let mut app = app();
    let provider = "openai-codex";
    complete_provider_read(&mut app, Ok(vec![codex_row("dormant")]));
    let attempt = start_auth(&mut app, provider);
    app.apply(Update::SignInDone {
        attempt,
        result: Err("unknown method".into()),
    });
    assert_eq!(app.sign_in_status(), None);
    assert!(texts(&app).last().unwrap().contains("unknown method"));

    let attempt = start_auth(&mut app, provider);
    app.apply(auth_prompt(attempt));
    app.apply(Update::SignInControlFailed {
        attempt,
        cancel: false,
        message: "answer rejected".into(),
    });
    assert_eq!(app.sign_in_status(), None);
    assert!(app.interactions.is_empty());
    assert_eq!(
        app.take_effects(),
        [Effect::Control(Control::CancelSignIn { attempt })]
    );

    let attempt = start_auth(&mut app, provider);
    app.apply(auth_prompt(attempt));
    assert_eq!(
        press(&mut app, KeyCode::Esc),
        Some(Effect::Control(Control::CancelSignIn { attempt }))
    );
    assert!(app.interactions.is_empty());
    app.apply(Update::SignInControlFailed {
        attempt,
        cancel: true,
        message: "not written".into(),
    });
    assert_eq!(app.sign_in_status(), None);
    assert!(
        texts(&app)
            .last()
            .unwrap()
            .contains("outcome unknown: not written")
    );

    for disconnected in [
        Update::Bridge(false),
        Update::Disconnected("SDK closed".into()),
    ] {
        complete_provider_read(&mut app, Ok(vec![codex_row("dormant")]));
        let attempt = start_auth(&mut app, provider);
        app.apply(auth_prompt(attempt));
        app.apply(disconnected);
        app.apply(Update::SignInDone {
            attempt,
            result: Ok(SignInOutcome::Authorized),
        });
        assert_eq!(app.sign_in_status(), None);
        assert!(app.interactions.is_empty());
        assert!(app.take_effects().is_empty());
    }
}

#[test]
fn a_shared_key_names_everyone_it_changes_for() {
    let mut app = app();
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "providers");
    press(&mut app, KeyCode::Enter);
    let mut row = codex_row("active");
    row.provider = "openai".into();
    row.sign_in = None;
    row.key_ref = Some("OPENAI_API_KEY".into());
    row.key_configured = Some(true);
    row.key_shared_with = vec!["gw".into()];
    complete_provider_read(&mut app, Ok(vec![row]));
    let labels: Vec<_> = app
        .provider_actions("openai")
        .into_iter()
        .map(|item| item.label)
        .collect();
    assert!(labels.contains(&"Set API key for openai, gw".into()));
    assert!(labels.contains(&"Clear API key for openai, gw".into()));

    let providers = |app: &mut App, value: &str| {
        app.picked(PickerKind::ProviderActions("openai".into()), value.into())
    };
    assert_eq!(
        providers(&mut app, "clearkey"),
        Some(Effect::Control(Control::ClearKey {
            provider: "openai".into(),
            shared_with: vec!["gw".into()],
        }))
    );
    assert_eq!(providers(&mut app, "setkey"), None);
    let shown = screen_rows(&mut app, 100, 24).join("\n");
    assert!(shown.contains("gw will use this key too"), "{shown}");
    app.paste("sk-123");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::SetKey {
            provider: "openai".into(),
            key: Secret::new("sk-123".into()),
            shared_with: vec!["gw".into()],
        }))
    );
}

#[test]
fn api_keys_are_typed_masked_and_sent_to_harness() {
    let mut app = app();
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "providers");
    press(&mut app, KeyCode::Enter);
    let mut row = codex_row("active");
    row.provider = "openai".into();
    row.sign_in = None;
    complete_provider_read(&mut app, Ok(vec![row]));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(&app.modal, Some(Modal::Secret { reference, .. }) if reference == "OPENAI_API_KEY")
    );
    app.paste(" sk-123 ");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::SetKey {
            provider: "openai".into(),
            key: Secret::new("sk-123".into()),
            shared_with: vec![],
        }))
    );
    app.apply(Update::ActionDone(
        "openai: key stored behind OPENAI_API_KEY".into(),
    ));
    assert_eq!(
        app.take_effects(),
        [Effect::Control(Control::Providers { request_id: 2 })]
    );
}

#[test]
fn failed_model_refresh_labels_cached_rows_stale() {
    let mut app = app();
    app.apply(Update::Models(Catalog::Ready(vec![
        crate::transport::ProviderModels {
            provider: "openai-codex".into(),
            models: vec![("gpt-6.1-sol".into(), "GPT-6.1 Sol".into())],
            error: None,
        },
    ])));
    // Reopen the picker, then fail a refresh: the cached rows stay
    // browsable with the staleness called out, like the provider picker.
    type_text(&mut app, "/models");
    press(&mut app, KeyCode::Enter);
    app.apply(Update::Models(Catalog::Failed("catalog timed out".into())));
    let Some(crate::modal::Modal::Picker { picker, .. }) = &app.modal else {
        panic!("the model picker is still open");
    };
    assert!(!picker.items.is_empty(), "cached rows survive the failure");
    assert!(
        picker.hint.contains("Stale cached rows") && picker.hint.contains("catalog timed out"),
        "hint: {}",
        picker.hint
    );
}

#[test]
fn model_command_switches_directly_or_through_the_picker() {
    let mut app = app();
    type_text(&mut app, "/model openai-codex/gpt-6.1-sol high");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::SelectModel {
            route: "openai-codex/gpt-6.1-sol".into(),
            effort: Some("high".into())
        }))
    );
    type_text(&mut app, "/model");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Models))
    );
    app.apply(Update::Models(Catalog::Ready(vec![
        crate::transport::ProviderModels {
            provider: "openai-codex".into(),
            models: vec![
                ("gpt-6.1-sol".into(), "GPT-6.1 Sol".into()),
                ("gpt-6-luna".into(), "GPT-6 Luna".into()),
            ],
            error: None,
        },
    ])));
    type_text(&mut app, "luna");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::SelectModel {
            route: "openai-codex/gpt-6-luna".into(),
            effort: None
        }))
    );
    app.apply(Update::Model("openai-codex/gpt-6-luna".into()));
    assert_eq!(app.info.model, "openai-codex/gpt-6-luna");
}

#[test]
fn model_transition_gates_delivery_and_keeps_command_and_prompt_drafts() {
    let mut app = app();
    app.bridge = true;
    app.running = true;
    app.steer = true;
    app.staged.push(Image {
        name: "saved.gif".into(),
        mime: "image/gif",
        bytes: 6,
        data: String::from("R0lGODlh").into(),
        file: None,
    });
    app.apply(Update::ModelChange(ModelChange::Pending));
    for input in [
        "a draft",
        "/new",
        "/resume saved-id",
        "/models fixture/other high",
    ] {
        app.draft.set(input);
        assert_eq!(press(&mut app, KeyCode::Enter), None, "{input}");
        assert_eq!(app.draft.text(), input);
    }
    assert!(!app.admitting);
    assert_eq!(app.staged.len(), 1);
    app.apply(Update::ModelChange(ModelChange::Unconfirmed));
    app.draft.set("a draft");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.draft.text(), "a draft");
    app.apply(Update::ModelChange(ModelChange::Stable));
    app.running = false;
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("a draft".into()))
    );
    assert_eq!(app.staged.len(), 1);
}

#[test]
fn model_arguments_preserve_namespaced_routes_and_reject_excess() {
    let mut app = app();
    for input in [
        "/model bad/",
        "/models /bad",
        "/model fixture/good low extra",
        "/reasoning low extra",
    ] {
        app.draft.set(input);
        assert_eq!(press(&mut app, KeyCode::Enter), None, "{input}");
        assert_eq!(app.draft.text(), input);
        assert!(app.toast.as_ref().unwrap().0.starts_with("Usage:"));
    }
    app.draft.set("  /models  fixture/lab/good   high ");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::SelectModel {
            route: "fixture/lab/good".into(),
            effort: Some("high".into()),
        }))
    );
}

#[test]
fn derived_references_match_dshline() {
    assert_eq!(
        derived_reference("openai-codex").as_deref(),
        Some("OPENAI_CODEX_API_KEY")
    );
    assert_eq!(
        derived_reference("foo--bar").as_deref(),
        Some("FOO_BAR_API_KEY")
    );
    assert_eq!(derived_reference("-x").as_deref(), Some("_X_API_KEY"));
    assert_eq!(derived_reference("9lives"), None);
}

fn request_info(app: &mut App, command: &str) -> u64 {
    type_text(app, command);
    let Some(Effect::Control(Control::SessionInfo {
        request_id,
        include_model,
    })) = press(app, KeyCode::Enter)
    else {
        panic!("{command} did not request session info");
    };
    assert_eq!(include_model, !matches!(command, "/usage" | "/todos"));
    request_id
}

fn finish_info(app: &mut App, request_id: u64, info: SessionInfo) {
    app.apply(Update::SessionInfo {
        request_id,
        result: Ok(Box::new(info)),
    });
}

fn panel_state(app: &App) -> &crate::inspection::State {
    match &app.modal {
        Some(Modal::Inspection(panel)) => panel.state(),
        _ => panic!("expected an open inspection panel"),
    }
}

fn close_panel(app: &mut App) {
    assert_eq!(press(app, KeyCode::Esc), None);
    assert!(app.modal.is_none(), "Esc must close the inspection panel");
}

fn request_context_dashboard(app: &mut App) -> u64 {
    type_text(app, "/context");
    assert_eq!(press(app, KeyCode::Enter), None);
    assert_eq!(app.picker_kind(), Some(&PickerKind::Context));
    press(app, KeyCode::Down);
    let Some(Effect::Control(Control::SessionInfo {
        request_id,
        include_model: true,
    })) = press(app, KeyCode::Enter)
    else {
        panic!("Dashboard did not request context");
    };
    request_id
}

/// One normal live turn on the current route, then the meter read its
/// settlement requests. A changed route is verified only by that turn.
fn request_meter_after_turn(app: &mut App) -> u64 {
    app.apply(Update::TurnStarted);
    // A normal turn spends a model call and produces assistant output.
    app.apply(Update::Reply("done".into()));
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Settled { error: None });
    take_meter_read(app)
}

/// The single background projection read the footer requests.
fn take_meter_read(app: &mut App) -> u64 {
    match app.take_effects().pop() {
        Some(Effect::Control(Control::SessionInfo {
            request_id,
            include_model: false,
        })) => request_id,
        other => panic!("expected a context meter read: {other:?}"),
    }
}

/// A provider usage event with prompt-side evidence from `route`.
fn prompt_usage(route: &str, prompt_tokens: u64, output: u64) -> Update {
    Update::Usage {
        input: prompt_tokens,
        output,
        prompt_tokens: Some(prompt_tokens),
        route: Some(route.into()),
    }
}

fn cache_usage(uncached_input: u64, cache_read: u64, cache_write: u64) -> SessionUsage {
    SessionUsage {
        uncached_input,
        cache_read,
        cache_write,
        output: 0,
    }
}

fn take_cache_read(app: &mut App) -> u64 {
    match app.take_effects().pop() {
        Some(Effect::Control(Control::SessionInfo {
            request_id,
            include_model: false,
        })) => request_id,
        other => panic!("expected a cache projection read: {other:?}"),
    }
}

#[test]
fn session_info_correlates_overlapping_commands_and_retires_old_session() {
    let mut app = app();
    // The first inspection opens a loading panel and its request id.
    let session = request_info(&mut app, "/session");
    assert_eq!(panel_state(&app), &crate::inspection::State::Loading);
    assert_eq!(app.info_for.len(), 1);
    // Opening another inspection replaces the panel and retires the old
    // read; the old reply must neither update the new panel nor leak.
    let before = texts(&app);
    let Some(Effect::Control(Control::SessionInfo {
        request_id: usage,
        include_model: false,
    })) = app.run_with(Command::Usage, String::new())
    else {
        panic!("/usage did not request session info");
    };
    assert_eq!(app.info_for.len(), 1);
    assert!(!app.info_for.contains_key(&session));
    finish_info(
        &mut app,
        session,
        SessionInfo {
            title: Some("Stale".into()),
            ..SessionInfo::default()
        },
    );
    assert_eq!(panel_state(&app), &crate::inspection::State::Loading);
    assert_eq!(texts(&app), before);
    app.apply(Update::SessionInfo {
        request_id: session,
        result: Err("stale failure".into()),
    });
    assert_eq!(panel_state(&app), &crate::inspection::State::Loading);
    assert_eq!(texts(&app), before);

    finish_info(
        &mut app,
        usage,
        SessionInfo {
            usage: Some(crate::transport::SessionUsage {
                uncached_input: 10,
                output: 2,
                ..Default::default()
            }),
            ..SessionInfo::default()
        },
    );
    assert!(matches!(
        panel_state(&app),
        crate::inspection::State::Lines(lines)
            if lines.iter().any(|line| line.contains("input 10 (uncached 10"))
                && lines.iter().any(|line| line.contains("total 12"))
    ));
    assert_eq!(texts(&app), before);
    assert!(app.info_for.is_empty());
    close_panel(&mut app);
    // Duplicate completion after close/consumption is ignored too.
    finish_info(&mut app, usage, SessionInfo::default());
    assert!(app.modal.is_none());
    assert_eq!(texts(&app), before);

    // A session switch closes the panel and retires its outstanding read.
    let old_session = request_info(&mut app, "/session");
    app.apply(Update::SessionChanged {
        session: "new".into(),
        resumed: false,
    });
    assert!(app.modal.is_none());
    assert!(app.info_for.is_empty());
    let before = texts(&app);
    finish_info(
        &mut app,
        old_session,
        SessionInfo {
            title: Some("Old".into()),
            ..SessionInfo::default()
        },
    );
    app.apply(Update::SessionInfo {
        request_id: old_session,
        result: Err("old failure".into()),
    });
    assert!(app.modal.is_none());
    assert_eq!(texts(&app), before);
    let new_session = request_info(&mut app, "/session");
    finish_info(
        &mut app,
        new_session,
        SessionInfo {
            title: Some("First".into()),
            ..SessionInfo::default()
        },
    );
    assert!(matches!(
        panel_state(&app),
        crate::inspection::State::Lines(lines)
            if lines.first().is_some_and(|line| line == "Session First")
                && lines.iter().any(|line| line == "id new")
    ));
    close_panel(&mut app);
    assert!(app.info_for.is_empty());

    // Reasoning reads still correlate and open their picker.
    let reasoning = request_info(&mut app, "/reasoning");
    app.apply(Update::Effort(Some("high".into())));
    finish_info(
        &mut app,
        reasoning,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            effort: Some("low".into()),
            efforts: vec![
                ("low".into(), "Low".into(), String::new()),
                ("high".into(), "High".into(), String::new()),
            ],
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.effort.as_deref(), Some("high"));
    assert_eq!(app.picker_kind(), Some(&PickerKind::Efforts));
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::SelectModel {
            route: "fixture/fixture".into(),
            effort: Some("high".into()),
        }))
    );
}

#[test]
fn todos_reads_authoritative_snapshot_without_overwriting_event_cache() {
    let mut app = app();
    let cached = Todo {
        text: "observed".into(),
        status: TodoStatus::Pending,
    };
    app.apply(Update::Todos(vec![cached.clone()]));
    app.apply(Update::Bridge(true));
    let now = Instant::now();
    frame(&mut app, now);
    key_at(&mut app, KeyCode::PageUp, now);
    assert!(app.viewport.away_from_tail());
    let intent = app.viewport.intent();
    let before = texts(&app);
    let todos = request_info(&mut app, "/todos");
    assert_eq!(panel_state(&app), &crate::inspection::State::Loading);
    assert_eq!(texts(&app), before, "loading adds no transcript cell");
    assert_eq!(app.viewport.intent(), intent);
    let authoritative = vec![Todo {
        text: "authoritative".into(),
        status: TodoStatus::Done,
    }];
    finish_info(
        &mut app,
        todos,
        SessionInfo {
            todos: Some(authoritative.clone()),
            ..SessionInfo::default()
        },
    );
    assert_eq!(
        panel_state(&app),
        &crate::inspection::State::Todos {
            todos: authoritative,
            observed: false,
        }
    );
    assert_eq!(texts(&app), before, "result adds no transcript cell");
    assert_eq!(
        app.viewport.intent(),
        intent,
        "inspection must preserve transcript scroll intent"
    );
    assert_eq!(app.observed_todos, Some(vec![cached]));
    close_panel(&mut app);

    for (snapshot, expected) in [
        (
            Some(Vec::new()),
            crate::inspection::State::Empty("Harness todo list is empty.".into()),
        ),
        (
            None,
            crate::inspection::State::Unavailable("Harness todo projection unavailable.".into()),
        ),
    ] {
        let id = request_info(&mut app, "/todos");
        finish_info(
            &mut app,
            id,
            SessionInfo {
                todos: snapshot,
                ..SessionInfo::default()
            },
        );
        assert_eq!(panel_state(&app), &expected);
        assert_eq!(texts(&app), before);
        assert_eq!(app.viewport.intent(), intent);
        close_panel(&mut app);
    }

    let usage = request_info(&mut app, "/usage");
    finish_info(&mut app, usage, SessionInfo::default());
    assert_eq!(
        panel_state(&app),
        &crate::inspection::State::Unavailable("Usage this session: unavailable".into())
    );
    assert_eq!(texts(&app), before);
    close_panel(&mut app);
    assert!(app.info_for.is_empty());
}

#[test]
fn todos_without_bridge_labels_observations_and_resets_on_turn_start() {
    let mut app = app();
    let run = |app: &mut App| {
        type_text(app, "/todos");
        assert_eq!(press(app, KeyCode::Enter), None);
        assert!(matches!(app.modal, Some(Modal::Inspection(_))));
    };
    let unavailable = crate::inspection::State::Unavailable(
        "No todo snapshot observed for the latest turn (no Harness bridge).".into(),
    );
    let before = texts(&app);
    run(&mut app);
    assert_eq!(panel_state(&app), &unavailable);
    assert_eq!(texts(&app), before);
    close_panel(&mut app);

    app.apply(Update::HistoryStart);
    app.apply(Update::Todos(vec![Todo {
        text: "prior list".into(),
        status: TodoStatus::Active,
    }]));
    app.apply(Update::TurnStarted);
    app.apply(Update::HistoryEnd {
        complete: true,
        oldest_seq: None,
    });
    let before = texts(&app);
    run(&mut app);
    assert_eq!(panel_state(&app), &unavailable);
    assert_eq!(texts(&app), before);
    close_panel(&mut app);

    app.apply(Update::TurnStarted);
    let latest = vec![Todo {
        text: "current list".into(),
        status: TodoStatus::Done,
    }];
    app.apply(Update::Todos(latest.clone()));
    app.apply(Update::Reply("done".into()));
    app.apply(Update::TurnEnded { problem: None });
    assert!(
        matches!(app.transcript.cells().last(), Some(Cell::Assistant(_))),
        "the live todo event cell must stay in the transcript before the reply"
    );
    assert!(
        app.transcript
            .cells()
            .any(|cell| matches!(cell, Cell::Todos(todos) if *todos == latest)),
        "live Update::Todos transcript cell must be preserved"
    );
    let now = Instant::now();
    frame(&mut app, now);
    key_at(&mut app, KeyCode::PageUp, now);
    assert!(app.viewport.away_from_tail());
    let intent = app.viewport.intent();
    let before = texts(&app);
    run(&mut app);
    assert_eq!(app.viewport.intent(), intent);
    assert_eq!(
        panel_state(&app),
        &crate::inspection::State::Todos {
            todos: latest.clone(),
            observed: true,
        }
    );
    assert_eq!(
        texts(&app),
        before,
        "observed panel adds no transcript cell"
    );
    assert!(
        matches!(app.transcript.cells().last(), Some(Cell::Assistant(_)))
            || app
                .transcript
                .cells()
                .any(|cell| matches!(cell, Cell::Todos(todos) if *todos == latest))
    );
    close_panel(&mut app);

    app.apply(Update::Todos(Vec::new()));
    let before = texts(&app);
    run(&mut app);
    assert_eq!(
        panel_state(&app),
        &crate::inspection::State::Empty(
            "Latest observed todo event was empty (no Harness bridge).".into()
        )
    );
    assert_eq!(texts(&app), before);
    close_panel(&mut app);

    app.apply(Update::TurnStarted);
    run(&mut app);
    assert_eq!(panel_state(&app), &unavailable);
    close_panel(&mut app);
}

#[test]
fn model_with_default_effort_sends_no_effort_id() {
    let mut app = app();
    type_text(&mut app, "/model fixture/other default");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::SelectModel {
            route: "fixture/other".into(),
            effort: None,
        })),
        "`default` means the provider default, not a literal effort id"
    );
}

#[test]
fn route_switch_closes_the_open_reasoning_picker() {
    let mut app = app();
    let request_id = request_info(&mut app, "/reasoning");
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            effort: Some("high".into()),
            efforts: vec![("high".into(), "High".into(), String::new())],
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.picker_kind(), Some(&PickerKind::Efforts));
    app.apply(Update::Model("fixture/other".into()));
    assert!(
        app.modal.is_none(),
        "the picker's rows and badge belonged to the previous route"
    );
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("/reasoning to reopen")
    );
    assert!(app.take_effects().is_empty(), "no stale effort applied");
    assert_eq!(app.info.model, "fixture/other");
}

#[test]
fn reasoning_lookup_failure_is_not_reported_as_no_levels() {
    let mut app = app();
    let request_id = request_info(&mut app, "/reasoning");
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            efforts: vec![],
            model_resolved: false,
            ..SessionInfo::default()
        },
    );
    assert!(app.modal.is_none());
    assert!(
        texts(&app).last().unwrap().contains("lookup failed"),
        "a failed lookup is not a capability statement: {:?}",
        texts(&app).last()
    );
    // A resolved model that advertises nothing keeps the honest notice.
    let request_id = request_info(&mut app, "/reasoning");
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            efforts: vec![],
            model_resolved: true,
            ..SessionInfo::default()
        },
    );
    assert!(
        texts(&app)
            .last()
            .unwrap()
            .contains("advertises no reasoning levels"),
        "{:?}",
        texts(&app).last()
    );
}

#[test]
fn reasoning_rows_show_current_and_default_together() {
    let mut app = app();
    app.apply(Update::Effort(Some("low".into())));
    let request_id = request_info(&mut app, "/reasoning");
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            effort: Some("low".into()),
            efforts: vec![
                ("low".into(), "Low".into(), String::new()),
                ("high".into(), "High".into(), String::new()),
            ],
            default_effort: Some("low".into()),
            ..SessionInfo::default()
        },
    );
    let Some(Modal::Picker { picker, .. }) = &app.modal else {
        panic!("the reasoning picker did not open");
    };
    let badge = |value: &str| {
        picker
            .items
            .iter()
            .find(|item| item.value == value)
            .unwrap()
            .badge
            .as_ref()
            .map(|(text, _)| text.clone())
    };
    assert_eq!(badge("low").as_deref(), Some("current · default"));
    assert_eq!(badge("high"), None);
    assert_eq!(badge("default").as_deref(), None);
}

#[test]
fn reasoning_cycle_starts_low_and_wraps_in_advertised_order() {
    let efforts = |ids: &[&str]| ids.iter().map(|id| (*id).into()).collect::<Vec<String>>();
    let cycle = |current: Option<&str>, ids: &[&str]| {
        next_effort(current, &efforts(ids))
            .as_deref()
            .map(str::to_owned)
    };

    assert_eq!(
        cycle(None, &["off", "low", "medium", "high"]).as_deref(),
        Some("low")
    );
    assert_eq!(
        cycle(Some("low"), &["off", "low", "medium", "high"]).as_deref(),
        Some("medium")
    );
    assert_eq!(
        cycle(Some("high"), &["off", "low", "medium", "high"]).as_deref(),
        Some("off")
    );
    assert_eq!(
        cycle(Some("off"), &["off", "low", "high"]).as_deref(),
        Some("low")
    );
    // No low: the first advertised active level, not off.
    assert_eq!(cycle(None, &["off", "high"]).as_deref(), Some("high"));
    assert_eq!(cycle(None, &["high", "medium"]).as_deref(), Some("high"));
    // Explicit off stays a real cycle position when advertised.
    assert_eq!(
        cycle(Some("high"), &["off", "high"]).as_deref(),
        Some("off")
    );
    assert_eq!(cycle(None, &["off"]).as_deref(), Some("off"));
    // A stale/unknown current value falls back like unset.
    assert_eq!(
        cycle(Some("gone"), &["low", "high"]).as_deref(),
        Some("low")
    );
    assert_eq!(cycle(None, &[]), None);
}

#[test]
fn shift_tab_cycles_only_after_harness_confirms() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.draft.set("keep this draft");
    app.draft.left();
    app.staged.push(Image {
        name: "note.txt".into(),
        mime: "text/plain",
        bytes: 4,
        data: String::from("ZmlsZQ==").into(),
        file: None,
    });
    let layout = app.draft.layout(80).cursor;
    let cycle = || KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE);

    let Some(Effect::Control(Control::SessionInfo {
        request_id,
        include_model: true,
    })) = app.key(cycle())
    else {
        panic!("Shift+Tab did not read reasoning metadata");
    };
    // A second press while that read is pending is safe and sends nothing.
    assert_eq!(app.key(cycle()), None);
    assert!(app.toast.is_none());
    assert_eq!(app.draft.layout(80).cursor, layout);
    assert_eq!(app.draft.text(), "keep this draft");

    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            effort: None,
            efforts: vec![
                ("off".into(), "Off".into(), String::new()),
                ("low".into(), "Low".into(), String::new()),
                ("high".into(), "High".into(), String::new()),
            ],
            default_effort: Some("low".into()),
            model_resolved: true,
            ..SessionInfo::default()
        },
    );
    assert_eq!(
        app.effort, None,
        "the label changes only after confirmation"
    );
    assert!(app.reasoning_flash.is_none());
    assert_eq!(
        app.take_effects(),
        [Effect::Control(Control::SelectModel {
            route: "fixture/fixture".into(),
            effort: Some("low".into()),
        })]
    );
    // A third press while the selection is outstanding is ignored.
    assert_eq!(app.key(cycle()), None);
    assert!(app.toast.is_none(), "only the confirmed level is shown");
    assert_eq!(app.draft.layout(80).cursor, layout);
    assert_eq!(app.draft.text(), "keep this draft");
    assert_eq!(app.staged.len(), 1);

    app.apply(Update::ModelChange(ModelChange::Stable));
    app.apply(Update::Model("fixture/fixture".into()));
    app.apply(Update::Effort(Some("low".into())));
    assert_eq!(app.effort.as_deref(), Some("low"));
    assert!(app.reasoning_flash.is_some());
    assert!(app.toast.as_ref().unwrap().0.contains("Reasoning: low"));
    assert_eq!(app.draft.layout(80).cursor, layout);
    assert_eq!(app.draft.text(), "keep this draft");
    assert_eq!(app.staged.len(), 1);

    let shown = app.reasoning_flash.unwrap();
    app.tick(shown + REASONING_FLASH - Duration::from_nanos(1));
    assert!(
        app.reasoning_flash.is_some(),
        "the tint is brief, not zero-time"
    );
    app.tick(shown + REASONING_FLASH);
    assert!(app.reasoning_flash.is_none());
}

#[test]
fn rejected_reasoning_cycle_keeps_the_prior_effort_and_never_flashes() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Effort(Some("low".into())));
    let Some(Effect::Control(Control::SessionInfo { request_id, .. })) =
        app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE))
    else {
        panic!("Shift+Tab did not read reasoning metadata");
    };
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            efforts: vec![
                ("low".into(), "Low".into(), String::new()),
                ("high".into(), "High".into(), String::new()),
            ],
            model_resolved: true,
            ..SessionInfo::default()
        },
    );
    assert!(matches!(
        app.take_effects().as_slice(),
        [Effect::Control(Control::SelectModel { effort: Some(effort), .. })]
            if effort == "high"
    ));

    // Effort-only failures report Stable, not Unconfirmed.
    app.apply(Update::ModelChange(ModelChange::Stable));
    app.apply(Update::Failed("Could not switch model: no".into()));
    assert_eq!(app.effort.as_deref(), Some("low"));
    assert!(app.reasoning_flash.is_none());
    assert!(app.reasoning_cycle.is_none());
    // A late event cannot flash a rejected request.
    app.apply(Update::Effort(Some("high".into())));
    assert!(app.reasoning_flash.is_none());
    // The rejected request must not wedge later presses.
    assert!(matches!(
        app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE)),
        Some(Effect::Control(Control::SessionInfo { .. }))
    ));
}

#[test]
fn reasoning_cycle_rejects_stale_models_and_empty_levels() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    let Some(Effect::Control(Control::SessionInfo { request_id, .. })) =
        app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE))
    else {
        panic!("Shift+Tab did not read reasoning metadata");
    };

    // A model change supersedes the in-flight read immediately.
    app.apply(Update::Model("fixture/other".into()));
    assert!(
        !app.info_for
            .values()
            .any(|purpose| *purpose == InfoFor::ReasoningCycle)
    );
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            efforts: vec![("low".into(), "Low".into(), String::new())],
            model_resolved: true,
            ..SessionInfo::default()
        },
    );
    assert!(
        !app.take_effects()
            .iter()
            .any(|effect| matches!(effect, Effect::Control(Control::SelectModel { .. })))
    );
    assert!(app.reasoning_flash.is_none());

    let Some(Effect::Control(Control::SessionInfo { request_id, .. })) =
        app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE))
    else {
        panic!("Shift+Tab did not read reasoning metadata");
    };
    // Even without a route-change event, a stale route result is dropped.
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            efforts: vec![("low".into(), "Low".into(), String::new())],
            model_resolved: true,
            ..SessionInfo::default()
        },
    );
    assert!(app.take_effects().is_empty());
    assert!(app.reasoning_flash.is_none());
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("Model changed while reading reasoning")
    );

    let Some(Effect::Control(Control::SessionInfo { request_id, .. })) =
        app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE))
    else {
        panic!("Shift+Tab did not read reasoning metadata");
    };
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("fixture/other".into()),
            model_resolved: true,
            ..SessionInfo::default()
        },
    );
    assert!(app.take_effects().is_empty());
    assert!(app.reasoning_flash.is_none());
    assert!(
        texts(&app)
            .last()
            .unwrap()
            .contains("advertises no reasoning levels")
    );
}

#[test]
fn reasoning_cycle_drops_a_read_after_a_new_selection_and_uses_reported_effort() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    let cycle = || KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE);
    let Some(Effect::Control(Control::SessionInfo { request_id, .. })) = app.key(cycle()) else {
        panic!("Shift+Tab did not read reasoning metadata");
    };
    app.apply(Update::ModelChange(ModelChange::Pending));
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            effort: Some("low".into()),
            efforts: vec![
                ("low".into(), "Low".into(), String::new()),
                ("high".into(), "High".into(), String::new()),
            ],
            model_resolved: true,
            ..SessionInfo::default()
        },
    );
    assert!(
        app.take_effects().is_empty(),
        "a read cannot start a selection while another model change is pending"
    );
    assert!(app.reasoning_cycle.is_none());

    app.apply(Update::ModelChange(ModelChange::Stable));
    let Some(Effect::Control(Control::SessionInfo { request_id, .. })) = app.key(cycle()) else {
        panic!("Shift+Tab did not read reasoning metadata again");
    };
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            // The session knows this effort even before a frontend event.
            effort: Some("low".into()),
            efforts: vec![
                ("low".into(), "Low".into(), String::new()),
                ("high".into(), "High".into(), String::new()),
            ],
            model_resolved: true,
            ..SessionInfo::default()
        },
    );
    assert!(matches!(
        app.take_effects().as_slice(),
        [Effect::Control(Control::SelectModel { effort: Some(effort), .. })]
            if effort == "high"
    ));
    assert_eq!(app.effort, None, "still waits for the confirmed event");
}

#[test]
fn acknowledged_cycle_without_event_releases_the_latch() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    let request = match app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE)) {
        Some(Effect::Control(Control::SessionInfo { request_id, .. })) => request_id,
        other => panic!("unexpected {other:?}"),
    };
    finish_info(
        &mut app,
        request,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            efforts: vec![
                ("low".into(), "Low".into(), String::new()),
                ("high".into(), "High".into(), String::new()),
            ],
            model_resolved: true,
            ..SessionInfo::default()
        },
    );
    assert!(matches!(
        app.take_effects().as_slice(),
        [Effect::Control(Control::SelectModel { effort: Some(effort), .. })]
            if effort == "low"
    ));

    // A successful bridge acknowledgement without model/selection must
    // release the latch after a short grace window, not wedge it.
    app.apply(Update::ModelChange(ModelChange::Stable));
    assert!(app.reasoning_cycle.is_some());
    let deadline = app.reasoning_cycle.as_ref().unwrap().confirm_by.unwrap();
    assert_eq!(app.deadline(deadline), Some(deadline));
    app.tick(deadline);
    assert!(app.reasoning_cycle.is_none());
    assert!(app.reasoning_flash.is_none());

    // A late event cannot flash a confirmation that never arrived in time.
    app.apply(Update::Effort(Some("low".into())));
    assert!(app.reasoning_flash.is_none());
    assert!(matches!(
        app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE)),
        Some(Effect::Control(Control::SessionInfo { .. }))
    ));
}

#[test]
fn manual_model_or_reasoning_choice_supersedes_a_cycle_read() {
    for command in ["/reasoning high", "/model fixture/fixture"] {
        let mut app = app();
        app.apply(Update::Bridge(true));
        let request = match app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE)) {
            Some(Effect::Control(Control::SessionInfo { request_id, .. })) => request_id,
            other => panic!("unexpected {other:?}"),
        };
        type_text(&mut app, command);
        assert!(
            matches!(
                press(&mut app, KeyCode::Enter),
                Some(Effect::Control(Control::SelectModel { .. }))
            ),
            "{command}"
        );
        // The old capability read returns after the manual choice.
        finish_info(
            &mut app,
            request,
            SessionInfo {
                route: Some("fixture/fixture".into()),
                efforts: vec![
                    ("low".into(), "Low".into(), String::new()),
                    ("high".into(), "High".into(), String::new()),
                ],
                model_resolved: true,
                ..SessionInfo::default()
            },
        );
        assert!(app.take_effects().is_empty(), "{command}");
        assert!(app.reasoning_cycle.is_none(), "{command}");
        app.apply(Update::Effort(Some("low".into())));
        assert!(app.reasoning_flash.is_none(), "{command}");
    }
}

#[test]
fn manual_choice_supersedes_an_outstanding_cycle_confirmation() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    let request = match app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE)) {
        Some(Effect::Control(Control::SessionInfo { request_id, .. })) => request_id,
        other => panic!("unexpected {other:?}"),
    };
    finish_info(
        &mut app,
        request,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            efforts: vec![
                ("low".into(), "Low".into(), String::new()),
                ("high".into(), "High".into(), String::new()),
            ],
            model_resolved: true,
            ..SessionInfo::default()
        },
    );
    assert!(matches!(
        app.take_effects().as_slice(),
        [Effect::Control(Control::SelectModel { effort: Some(effort), .. })]
            if effort == "low"
    ));
    app.apply(Update::ModelChange(ModelChange::Stable));

    // The user makes a newer manual choice before the old event arrives.
    type_text(&mut app, "/reasoning high");
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::SelectModel { effort: Some(effort), .. }))
            if effort == "high"
    ));
    // A late event from the superseded Shift+Tab must not flash success.
    app.apply(Update::Effort(Some("low".into())));
    assert!(app.reasoning_flash.is_none());
    assert!(app.reasoning_cycle.is_none());
}

#[test]
fn non_target_effort_event_cancels_a_pending_cycle_confirmation() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    let request = match app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE)) {
        Some(Effect::Control(Control::SessionInfo { request_id, .. })) => request_id,
        other => panic!("unexpected {other:?}"),
    };
    finish_info(
        &mut app,
        request,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            efforts: vec![
                ("low".into(), "Low".into(), String::new()),
                ("high".into(), "High".into(), String::new()),
            ],
            model_resolved: true,
            ..SessionInfo::default()
        },
    );
    assert!(matches!(
        app.take_effects().as_slice(),
        [Effect::Control(Control::SelectModel { effort: Some(effort), .. })]
            if effort == "low"
    ));
    // Another authoritative effort wins before the expected event.
    app.apply(Update::Effort(Some("high".into())));
    assert!(app.reasoning_cycle.is_none());
    assert!(app.reasoning_flash.is_none());
    // The stale target event cannot flash afterwards.
    app.apply(Update::Effort(Some("low".into())));
    assert!(app.reasoning_flash.is_none());
}

#[test]
fn shift_tab_never_cycles_under_completion_or_interactions() {
    let mut app = app();
    app.draft.set("/re");
    assert_eq!(
        app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE)),
        None
    );
    assert!(app.info_for.is_empty());
    app.draft.clear();
    app.apply(Update::Questions(plan_review_questions()));
    assert_eq!(
        app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE)),
        None
    );
    assert!(app.info_for.is_empty());
    app.apply(Update::QuestionsWithdrawn {
        request: "r1".into(),
    });
    app.modal = Some(Modal::Help);
    assert_eq!(
        app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE)),
        None
    );
    assert!(app.info_for.is_empty());
    app.modal = None;
    app.apply(Update::Approval(crate::transport::Approval {
        ticket: 5,
        tool: "bash".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    assert_eq!(
        app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE)),
        None
    );
    assert!(app.info_for.is_empty());
    assert_eq!(app.interactions.len(), 1);
}

#[test]
fn ctrl_r_still_opens_history_search() {
    let mut app = app();
    assert_eq!(
        chord(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL),
        None
    );
    assert!(matches!(app.modal, Some(Modal::History { .. })));
    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
}

#[test]
fn mode_shortcuts_require_the_normal_composer() {
    let mut app = app();
    app.bridge = true;
    app.draft.set("keep");
    let reasoning = || KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE);
    let plan = || KeyEvent::new(KeyCode::Char('g'), KeyModifiers::ALT);
    let plan_fallback = || {
        KeyEvent::new(
            KeyCode::Char('G'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        )
    };
    let permission = || KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT);
    let permission_fallback = || {
        KeyEvent::new(
            KeyCode::Char('P'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        )
    };
    let quiet = |app: &mut App| {
        assert!(app.permission_change.is_none());
        assert!(!app.plan_mode);
        assert!(app.take_effects().is_empty());
    };

    // Completion owns the keyboard.
    app.draft.set("/re");
    for key in [
        reasoning(),
        plan(),
        plan_fallback(),
        permission(),
        permission_fallback(),
    ] {
        assert_eq!(app.key(key), None);
        quiet(&mut app);
        assert_eq!(app.draft.text(), "/re");
    }
    app.draft.set("keep");

    // Reported repeats and releases never act.
    for key in [
        KeyEvent::new_with_kind(KeyCode::BackTab, KeyModifiers::NONE, KeyEventKind::Repeat),
        KeyEvent::new_with_kind(KeyCode::Char('g'), KeyModifiers::ALT, KeyEventKind::Repeat),
        KeyEvent::new_with_kind(KeyCode::Char('p'), KeyModifiers::ALT, KeyEventKind::Repeat),
        KeyEvent::new_with_kind(KeyCode::Char('g'), KeyModifiers::ALT, KeyEventKind::Release),
    ] {
        assert_eq!(app.key(key), None);
        quiet(&mut app);
        assert_eq!(app.draft.text(), "keep");
    }

    app.apply(Update::Questions(plan_review_questions()));
    for key in [
        reasoning(),
        plan(),
        plan_fallback(),
        permission(),
        permission_fallback(),
    ] {
        assert_eq!(app.key(key), None);
        quiet(&mut app);
        assert_eq!(app.draft.text(), "keep");
    }
    app.apply(Update::QuestionsWithdrawn {
        request: "r1".into(),
    });

    app.modal = Some(Modal::Help);
    for key in [
        reasoning(),
        plan(),
        plan_fallback(),
        permission(),
        permission_fallback(),
    ] {
        assert_eq!(app.key(key), None);
        quiet(&mut app);
        assert_eq!(app.draft.text(), "keep");
    }
    app.modal = None;

    app.apply(Update::Approval(crate::transport::Approval {
        ticket: 5,
        tool: "bash".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    for key in [
        reasoning(),
        plan(),
        plan_fallback(),
        permission(),
        permission_fallback(),
    ] {
        assert_eq!(app.key(key), None);
        quiet(&mut app);
        assert_eq!(app.draft.text(), "keep");
    }
}

#[test]
fn mode_shortcut_repeats_never_reach_editing() {
    let mut app = app();
    assert!(app.draft.paste_collapsed("line one\nline two"));
    assert!(app.draft.paste_at_cursor().is_some());
    let text = app.draft.text().to_owned();
    let layout = app.draft.layout(80).cursor;
    let repeats = [
        (KeyCode::BackTab, KeyModifiers::NONE),
        (KeyCode::Tab, KeyModifiers::SHIFT),
        (KeyCode::Char('g'), KeyModifiers::ALT),
        (KeyCode::Char('p'), KeyModifiers::ALT),
        (
            KeyCode::Char('g'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ),
        (
            KeyCode::Char('G'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ),
        (
            KeyCode::Char('p'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ),
        (
            KeyCode::Char('P'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ),
    ];
    for (code, modifiers) in repeats {
        assert_eq!(
            app.key(KeyEvent::new_with_kind(
                code,
                modifiers,
                KeyEventKind::Repeat
            )),
            None,
            "{code:?}+{modifiers:?}"
        );
        assert!(app.modal.is_none(), "a repeat opened the paste inspector");
        assert!(!app.plan_mode);
        assert!(app.permission_change.is_none());
        assert!(app.take_effects().is_empty());
        assert_eq!(app.draft.layout(80).cursor, layout);
        assert_eq!(app.draft.text(), text);
    }

    // The ordinary Ctrl+P path still opens the adjacent pasted block.
    assert_eq!(
        app.key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL)),
        None
    );
    assert!(matches!(app.modal, Some(Modal::PasteEditor)));
}

#[test]
fn dismissing_a_direct_permission_read_with_ctrl_c_cancels_the_late_reply() {
    let mut app = app();
    app.bridge = true;
    app.draft.set("/permissions read-only");
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Permissions { .. }))
    ));
    let id = match app.permission_change {
        Some(PermissionChange::Reading(id)) => id,
        other => panic!("expected a pending catalog read: {other:?}"),
    };
    assert_eq!(
        chord(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL),
        None
    );
    assert!(app.modal.is_none());
    assert!(app.permission_change.is_none());
    assert_eq!(app.draft.text(), "/permissions read-only");
    permission_reply(&mut app, id);
    assert_eq!(app.take_effects(), []);
    assert!(app.permission_change.is_none());
}

#[test]
fn session_info_does_not_offer_reasoning_for_an_old_model() {
    let mut app = app();
    let request_id = request_info(&mut app, "/reasoning");
    app.apply(Update::Model("fixture/new".into()));
    app.apply(Update::Effort(None));
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            effort: Some("low".into()),
            efforts: vec![("low".into(), "Low".into(), String::new())],
            ..SessionInfo::default()
        },
    );
    assert!(app.modal.is_none() && app.effort.is_none());
}

#[test]
fn reasoning_thinking_and_enter_modes() {
    use crate::transport::SessionInfo;
    let mut app = app();
    type_text(&mut app, "/reasoning max");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::SelectModel {
            route: "fixture/fixture".into(),
            effort: Some("max".into())
        }))
    );
    app.apply(Update::Effort(Some("high".into())));
    let request_id = request_info(&mut app, "/reasoning");
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            effort: Some("high".into()),
            efforts: vec![
                ("low".into(), "Low".into(), "fast".into()),
                ("high".into(), "High".into(), "balanced".into()),
            ],
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.picker_kind(), Some(&PickerKind::Efforts));
    press(&mut app, KeyCode::Up);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::SelectModel {
            route: "fixture/fixture".into(),
            effort: Some("low".into())
        }))
    );

    app.apply(Update::Reasoning("secret plan".into()));
    type_text(&mut app, "/thinking hidden");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.thinking, Thinking::Hidden);
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 30)).unwrap();
    terminal
        .draw(|frame| crate::view::render(&mut app, frame))
        .unwrap();
    let shown: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(!shown.contains("secret plan"));

    type_text(&mut app, "/enter steer");
    press(&mut app, KeyCode::Enter);
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    type_text(&mut app, "also check tests");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Steer {
            text: "also check tests".into()
        }))
    );
    // The pending steer row carries the single visible copy; the draft is
    // hidden in the composer while submitting.
    assert_eq!(app.draft.text(), "");
    app.apply(Update::Accepted);
    assert!(app.draft.is_empty());
}

#[test]
fn delegated_session_opens_root_and_concurrent_resume_is_refused() {
    // Open roots, Right into children, Enter opens the child's root only.
    let mut picker_app = fresh_app();
    picker_app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: vec![
            SessionEntry {
                id: "root".into(),
                title: Some("root task".into()),
                opened_ms: 1,
                cwd: None,
                live: false,
                delegated: false,
                title_unavailable: false,
                title_loaded: true,
                resume_id: Some("root".into()),
            },
            SessionEntry {
                id: "child".into(),
                title: Some("delegated task".into()),
                opened_ms: 2,
                cwd: None,
                live: false,
                delegated: true,
                title_unavailable: false,
                title_loaded: true,
                resume_id: Some("root".into()),
            },
        ],
        root_total: 1,
        delegated_total: 1,
    })));
    type_text(&mut picker_app, "/sessions");
    assert_eq!(
        press(&mut picker_app, KeyCode::Enter),
        Some(Effect::Control(Control::Sessions))
    );
    assert_eq!(press(&mut picker_app, KeyCode::Right), None);
    assert!(sessions_view(&picker_app).child.is_some());
    assert_eq!(
        press(&mut picker_app, KeyCode::Enter),
        Some(Effect::Resume("root".into()))
    );
    picker_app.apply(Update::Resuming);
    assert_eq!(picker_app.pick_session("child".into(), None), None);
    assert!(matches!(picker_app.connection, Connection::Resuming));
}

#[test]
fn sessions_picker_title_shows_caps_totals_and_opened_age() {
    fn entry(id: &str, delegated: bool, opened_ms: u64) -> SessionEntry {
        SessionEntry {
            id: id.into(),
            title: Some(format!("title {id}")),
            opened_ms,
            cwd: None,
            live: false,
            delegated,
            title_unavailable: false,
            title_loaded: true,
            resume_id: Some(id.into()),
        }
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let mut app = app();
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: vec![
            entry("r1", false, now.saturating_sub(2 * 3_600_000 + 5_000)),
            entry("r2", false, now.saturating_sub(120_000 + 5_000)),
            entry("c1", true, now),
        ],
        root_total: 205,
        delegated_total: 251,
    })));
    type_text(&mut app, "/sessions");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Sessions))
    );
    let picker = sessions_root_picker(&app);
    assert_eq!(
        picker.title,
        "Sessions · Showing 2 of 205 sessions · 1 of 251 subagents"
    );
    let ages: Vec<&str> = picker
        .items
        .iter()
        .map(|item| item.detail.split(" · ").next().unwrap_or_default())
        .collect();
    assert_eq!(ages, ["2h ago", "2m ago"], "{:?}", picker.items);
    assert!(
        picker.no_matches.contains("No match in the shown sessions"),
        "{}",
        picker.no_matches
    );
    assert!(picker.no_matches.contains("/sessions <text>"));
}

#[test]
fn sessions_picker_metadata_age_uses_last_opened_time() {
    let mut app = app();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: vec![SessionEntry {
            id: "session-old-title".into(),
            title: Some("old title".into()),
            opened_ms: now.saturating_sub(3 * 86_400_000 + 5_000),
            cwd: Some("/work/project".into()),
            live: false,
            delegated: false,
            title_unavailable: false,
            title_loaded: true,
            resume_id: Some("session-old-title".into()),
        }],
        root_total: 1,
        delegated_total: 0,
    })));
    type_text(&mut app, "/sessions");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Sessions))
    );
    let picker = sessions_root_picker(&app);
    let detail = &picker.items[0].detail;
    assert!(
        detail.starts_with("3d ago · project · session-"),
        "{detail}"
    );
}

#[test]
fn sessions_picker_title_truncation_and_loading_titles() {
    fn entry(id: &str, delegated: bool) -> SessionEntry {
        SessionEntry {
            id: id.into(),
            title: None,
            opened_ms: 0,
            cwd: None,
            live: false,
            delegated,
            title_unavailable: false,
            title_loaded: false,
            resume_id: Some(id.into()),
        }
    }
    // Totals arrive with the listing while the picker is open and titles
    // are still loading.
    let mut app = app();
    type_text(&mut app, "/sessions");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Sessions))
    );
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: vec![entry("only", false), entry("kid", true)],
        root_total: 9,
        delegated_total: 1,
    })));
    let picker = sessions_root_picker(&app);
    assert_eq!(
        picker.title,
        "Sessions · Showing 1 of 9 sessions · 1 subagent"
    );
    assert!(!picker.no_matches.is_empty());

    // A complete, untruncated listing still leaves a title-less row to lazy
    // hydration; the no-match copy says titles are loading until looked up.
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: vec![entry("only", false)],
        root_total: 1,
        delegated_total: 0,
    })));
    let picker = sessions_root_picker(&app);
    assert_eq!(picker.title, "Sessions · 1 root");
    assert_eq!(picker.no_matches, "Loading session titles…");
}

#[test]
fn sessions_picker_rows_summarize_metadata_and_keep_long_titles_readable() {
    let long_id = "019b2f4a-7c3d-7e2a-9b1c-1d2e3f4a5b6c";
    let other_id = "abcdef12-3456-7890-abcd-ef1234567890";
    let child_id = "child-019b2f4a-aaaa-bbbb-cccc-ddddeeeeffff";
    let long_title = "Investigate why /sessions dialog titles are cut to only a few words and make every session title readable";
    let long_cwd = "/Users/example/Documents/Projects/dshrs";
    let catalog = SessionCatalog {
        entries: vec![
            se(
                long_id,
                Some(long_title),
                false,
                Some(long_id),
                false,
                Some(long_cwd),
                0,
            ),
            se(
                other_id,
                Some("Review"),
                false,
                Some(other_id),
                false,
                Some("/work/other-repo"),
                0,
            ),
            se(
                child_id,
                Some("Check migration"),
                true,
                Some(long_id),
                false,
                Some("/work/child-repo"),
                0,
            ),
        ],
        root_total: 2,
        delegated_total: 1,
    };
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: long_id.into(),
    });
    app.apply(Update::Ready);
    app.apply(Update::Sessions(Ok(catalog.clone())));
    open_sessions_test(&mut app);

    let root = sessions_root_picker(&app);
    let item = root
        .items
        .iter()
        .find(|item| item.value == long_id)
        .unwrap();
    let shown_id = &long_id[..8];
    assert_eq!(shown_id, "019b2f4a");
    assert!(
        item.detail.contains(" ago · dshrs · 019b2f4a"),
        "{}",
        item.detail
    );
    assert!(!item.detail.contains("created "), "{}", item.detail);
    assert!(!item.detail.contains(long_id), "{}", item.detail);
    assert!(!item.detail.contains("/Users/example"), "{}", item.detail);
    assert!(item.search.contains(long_id), "{}", item.search);
    assert!(item.search.contains(long_cwd), "{}", item.search);

    // Wide terminals get a wider dialog and the full title on its own line.
    let rows = render_modal(&mut app, 140, 30);
    let rendered = rows.join("\n");
    assert!(rendered.contains(long_title), "{rendered}");
    assert!(rendered.contains("ago · dshrs · 019b2f4a"), "{rendered}");
    assert!(rendered.contains("019b2f4a"), "{rendered}");
    assert!(rendered.contains("current"), "{rendered}");
    let top = rows.iter().find(|row| row.contains("╭")).unwrap();
    assert!(top.trim().chars().count() > 96, "{top}");

    // Narrow terminals still truncate the title, but keep metadata and badge.
    let narrow = render_modal(&mut app, 80, 24);
    let rendered = narrow.join("\n");
    assert!(
        narrow.iter().all(|row| row.chars().count() <= 80),
        "{narrow:#?}"
    );
    assert!(rendered.contains("Investigate why /sessions"), "{rendered}");
    assert!(rendered.contains("ago · dshrs · 019b2f4a"), "{rendered}");
    assert!(rendered.contains("current"), "{rendered}");

    // Child rows use the same compact summary; the parent remains in the
    // hidden search text and the Enter-opens-root contract stays in the hint.
    press(&mut app, KeyCode::Up);
    assert_eq!(sessions_root_picker(&app).current().unwrap().value, long_id);
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    let child = sessions_active_picker(&app);
    let item = child
        .items
        .iter()
        .find(|item| item.value == child_id)
        .unwrap();
    assert!(
        item.detail.contains(&format!(
            "ago · child-repo · child-01 · Enter opens root {long_id}"
        )),
        "{}",
        item.detail
    );
    assert!(!item.detail.contains(child_id), "{}", item.detail);
    assert!(item.search.contains(child_id), "{}", item.search);
    assert!(item.search.contains("/work/child-repo"), "{}", item.search);
    assert!(item.search.contains(long_id), "{}", item.search);
    assert!(child.hint.contains("Enter opens root"), "{}", child.hint);

    // Full IDs and directories still filter even though the row is short.
    for (query, expected) in [
        ("7c3d-7e2a", long_id),
        ("Projects/dshrs", long_id),
        ("ef1234567890", other_id),
    ] {
        let mut filtered = App::new(Info {
            model: "fixture/fixture".into(),
            cwd: "~".into(),
            session: long_id.into(),
        });
        filtered.apply(Update::Ready);
        filtered.apply(Update::Sessions(Ok(catalog.clone())));
        open_sessions_test(&mut filtered);
        type_text(&mut filtered, query);
        let root = sessions_root_picker(&filtered);
        let matched: Vec<_> = root.matching_indices().collect();
        assert_eq!(
            matched,
            [root
                .items
                .iter()
                .position(|item| item.value == expected)
                .unwrap()],
            "{query}"
        );
        assert_eq!(root.current().unwrap().value, expected, "{query}");
    }
}

#[test]
fn sessions_picker_filters_roots_only_and_navigates_its_child_view() {
    let mut app = app_with_catalog(session_fixture());
    assert_eq!(
        open_sessions_test(&mut app),
        Some(Effect::Control(Control::Sessions))
    );
    let root = sessions_root_picker(&app);
    let values: Vec<_> = root.items.iter().map(|item| item.value.as_str()).collect();
    assert_eq!(values, ["root-a", "root-b"]);
    assert_eq!(root.current().unwrap().value, "root-a");

    // Queries matching only delegated metadata yield zero roots.
    for query in [
        "Check migration",
        "child-a",
        "/work/child-a",
        "Orphan child",
        "cycle-a",
    ] {
        let mut app = app_with_catalog(session_fixture());
        open_sessions_test(&mut app);
        type_text(&mut app, query);
        let root = sessions_root_picker(&app);
        assert_eq!(root.matching_indices().count(), 0, "{query}");
        assert!(root.current().is_none(), "{query}");
    }

    // Ctrl+S opens the flat descendants of A: child, grandchild, no B
    // child, orphan or cycle.
    let mut app = app_with_catalog(session_fixture());
    open_sessions_test(&mut app);
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    let view = sessions_view(&app);
    let child = view.child.as_ref().expect("child view is open");
    assert_eq!(child.root_id, "root-a");
    let child_values: Vec<_> = child
        .picker
        .items
        .iter()
        .map(|item| item.value.as_str())
        .collect();
    assert_eq!(child_values, ["child-a", "grand-a"]);
    assert!(child.picker.title.contains("Review"));
    assert!(child.picker.title.contains("root-a"));
    assert!(child.picker.title.contains("2 shown"));
    assert!(child.picker.hint.contains("Enter opens root"));
    assert!(child.picker.query.text().is_empty());
    for item in &child.picker.items {
        assert!(item.detail.contains(" ago · "), "{}", item.detail);
        assert!(!item.detail.contains("created "), "{}", item.detail);
        assert!(
            item.detail.contains("Enter opens root root-a"),
            "{}",
            item.detail
        );
        assert!(item.search.contains("root-a"), "{}", item.search);
        assert_eq!(
            item.badge.as_ref().map(|badge| badge.0.as_str()),
            Some("subagent")
        );
    }

    // Returning restores the exact root filter and selection.
    let mut app = app_with_catalog(session_fixture());
    open_sessions_test(&mut app);
    type_text(&mut app, "Review");
    assert_eq!(
        sessions_root_picker(&app).current().unwrap().value,
        "root-a"
    );
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert!(sessions_active_picker(&app).query.text().is_empty());
    type_text(&mut app, "Check tests");
    assert_eq!(
        sessions_active_picker(&app).current().unwrap().value,
        "grand-a"
    );
    press(&mut app, KeyCode::Esc);
    assert!(sessions_view(&app).child.is_none());
    assert_eq!(sessions_root_picker(&app).query.text(), "Review");
    assert_eq!(
        sessions_root_picker(&app).current().unwrap().value,
        "root-a"
    );
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("root-a".into()))
    );

    // Right is the fallback opener; Left, Esc and Ctrl+S return. Only
    // exact Press events toggle.
    let mut app = app_with_catalog(session_fixture());
    open_sessions_test(&mut app);
    let key = |code, modifiers, kind| KeyEvent::new_with_kind(code, modifiers, kind);
    app.key(key(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
    ));
    assert!(sessions_view(&app).child.is_none());
    app.key(key(
        KeyCode::Right,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    ));
    assert!(sessions_view(&app).child.is_none());
    app.key(key(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
        KeyEventKind::Release,
    ));
    assert!(sessions_view(&app).child.is_none());
    app.key(key(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    ));
    assert!(sessions_view(&app).child.is_some());
    app.key(key(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
    ));
    assert!(sessions_view(&app).child.is_some());
    app.key(key(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
        KeyEventKind::Release,
    ));
    assert!(sessions_view(&app).child.is_some());
    app.key(key(KeyCode::Left, KeyModifiers::NONE, KeyEventKind::Repeat));
    assert!(sessions_view(&app).child.is_some());
    press(&mut app, KeyCode::Left);
    assert!(sessions_view(&app).child.is_none());
    press(&mut app, KeyCode::Right);
    assert!(sessions_view(&app).child.is_some());
    app.key(key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Repeat));
    assert!(sessions_view(&app).child.is_some());
    app.key(key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Release));
    assert!(sessions_view(&app).child.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(sessions_view(&app).child.is_none());
    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());

    // Plain `s` and spaces still filter; Tab still moves.
    let mut app = app_with_catalog(session_fixture());
    open_sessions_test(&mut app);
    press(&mut app, KeyCode::Char('s'));
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(sessions_root_picker(&app).query.text(), "s ");
    let mut app = app_with_catalog(session_fixture());
    open_sessions_test(&mut app);
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        sessions_root_picker(&app).current().unwrap().value,
        "root-b"
    );
    press(&mut app, KeyCode::Right);
    let view = sessions_view(&app);
    let child = view.child.as_ref().unwrap();
    assert_eq!(child.root_id, "root-b");
    assert_eq!(child.picker.items.len(), 1);
    assert_eq!(child.picker.items[0].value, "child-b");
}

#[test]
fn sessions_picker_keeps_selection_on_failed_refresh_and_invalidates_on_complete() {
    let mut app = app_with_catalog(session_fixture());
    open_sessions_test(&mut app);
    assert_eq!(
        sessions_root_picker(&app).current().unwrap().value,
        "root-a"
    );
    app.apply(Update::Sessions(Err("bridge hiccup".into())));
    let root = sessions_root_picker(&app);
    assert_eq!(root.current().unwrap().value, "root-a");
    assert_eq!(root.items.len(), 2);
    assert!(root.hint.contains("bridge hiccup"));
    assert!(root.hint.contains("/resume <ID>"));

    let mut refreshed = session_fixture();
    refreshed.entries[0].title = Some("Review".into());
    refreshed.entries[1].title = Some("Implementation 2".into());
    app.apply(Update::Sessions(Ok(refreshed)));
    assert!(app.sessions_complete);
    assert_eq!(
        sessions_root_picker(&app).current().unwrap().value,
        "root-a"
    );
    assert_eq!(
        sessions_root_picker(&app)
            .items
            .iter()
            .find(|item| item.value == "root-b")
            .unwrap()
            .label,
        "Implementation 2"
    );

    // A complete listing that drops a deliberately selected root
    // invalidates it and requires a fresh explicit selection; Enter is
    // inert until then. A provisional highlight that the user never
    // touched may follow refreshed data instead.
    let mut app = app_with_catalog(session_fixture());
    open_sessions_test(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Up);
    let mut only_b = session_fixture();
    only_b.entries.retain(|entry| entry.id == "root-b");
    only_b.root_total = 1;
    only_b.delegated_total = 1;
    app.apply(Update::Sessions(Ok(only_b)));
    let root = sessions_root_picker(&app);
    assert!(root.selection_lost());
    assert!(root.current().is_none());
    assert!(app.toast.as_ref().unwrap().0.contains("no longer listed"));
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(matches!(app.modal, Some(Modal::Sessions(_))));
    press(&mut app, KeyCode::Down);
    assert_eq!(
        sessions_root_picker(&app).current().unwrap().value,
        "root-b"
    );
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("root-b".into()))
    );

    // A complete refresh that reparents a selected child removes it from
    // the old root's view: Enter must not open either root.
    let mut app = app_with_catalog(session_fixture());
    open_sessions_test(&mut app);
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert_eq!(
        sessions_active_picker(&app).current().unwrap().value,
        "child-a"
    );
    let mut reparented = session_fixture();
    reparented
        .entries
        .iter_mut()
        .find(|entry| entry.id == "child-a")
        .unwrap()
        .resume_id = Some("root-b".into());
    app.apply(Update::Sessions(Ok(reparented)));
    let child = sessions_view(&app).child.as_ref().unwrap();
    assert!(child.picker.selection_lost());
    assert!(child.picker.current().is_none());
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(matches!(app.modal, Some(Modal::Sessions(_))));

    // A complete refresh that drops the drilled-in root returns to roots
    // with a notice and no valid selection.
    let mut app = app_with_catalog(session_fixture());
    open_sessions_test(&mut app);
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    let mut no_a = session_fixture();
    no_a.entries
        .retain(|entry| entry.id == "root-b" || entry.id == "child-b");
    no_a.root_total = 1;
    no_a.delegated_total = 1;
    app.apply(Update::Sessions(Ok(no_a)));
    let view = sessions_view(&app);
    assert!(view.child.is_none());
    assert!(view.root.selection_lost());
    assert!(view.root.current().is_none());
    assert!(app.toast.as_ref().unwrap().0.contains("no longer listed"));
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(matches!(app.modal, Some(Modal::Sessions(_))));

    // A selected row hidden by its own title change does not let Enter
    // act on a different root.
    let mut app = app_with_catalog(session_fixture());
    open_sessions_test(&mut app);
    type_text(&mut app, "Review");
    assert_eq!(
        sessions_root_picker(&app).visible_current().unwrap().value,
        "root-a"
    );
    let mut renamed = session_fixture();
    renamed.entries[0].title = Some("Renamed".into());
    app.apply(Update::Sessions(Ok(renamed)));
    let root = sessions_root_picker(&app);
    assert!(!root.selection_lost());
    assert_eq!(root.current().unwrap().value, "root-a");
    assert!(root.visible_current().is_none());
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(matches!(app.modal, Some(Modal::Sessions(_))));
    for _ in 0.."Review".len() {
        press(&mut app, KeyCode::Backspace);
    }
    assert_eq!(
        sessions_root_picker(&app).visible_current().unwrap().value,
        "root-a"
    );
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("root-a".into()))
    );
}

#[test]
fn sessions_picker_conflict_restore_reconciles_filters_and_child_revalidation() {
    // Rollback restores both filters and the child selection exactly.
    let mut app = app_with_catalog(session_fixture());
    open_sessions_test(&mut app);
    type_text(&mut app, "Review");
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    type_text(&mut app, "Check migration");
    assert_eq!(
        sessions_active_picker(&app)
            .visible_current()
            .unwrap()
            .value,
        "child-a"
    );
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("root-a".into()))
    );
    app.apply(Update::Resuming);
    app.apply(Update::ResumeConflict {
        session: "root-a".into(),
        message: "locked".into(),
        startup: false,
    });
    assert!(matches!(app.modal, Some(Modal::Conflict { .. })));
    press(&mut app, KeyCode::Enter);
    app.apply(Update::ResumeFailed("gone".into()));
    let view = sessions_view(&app);
    assert_eq!(view.root.query.text(), "Review");
    assert_eq!(view.root.current().unwrap().value, "root-a");
    let child = view.child.as_ref().expect("child view survives rollback");
    assert_eq!(child.root_id, "root-a");
    assert_eq!(child.picker.query.text(), "Check migration");
    assert_eq!(child.picker.current().unwrap().value, "child-a");

    // A normal retry-conflict restore also preserves the child view.
    let mut app = app_with_catalog(session_fixture());
    open_sessions_test(&mut app);
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    press(&mut app, KeyCode::Enter);
    app.apply(Update::Resuming);
    app.apply(Update::ResumeConflict {
        session: "root-a".into(),
        message: "locked".into(),
        startup: false,
    });
    press(&mut app, KeyCode::Esc);
    assert!(sessions_view(&app).child.is_some());
    assert_eq!(
        sessions_active_picker(&app).current().unwrap().value,
        "child-a"
    );

    // Revalidation before pick_session: a child reparented while conflict
    // was open must not open either root after returning.
    let mut app = app_with_catalog(session_fixture());
    open_sessions_test(&mut app);
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("root-a".into()))
    );
    app.apply(Update::Resuming);
    app.apply(Update::ResumeConflict {
        session: "root-a".into(),
        message: "locked".into(),
        startup: false,
    });
    let mut reparented = session_fixture();
    reparented
        .entries
        .iter_mut()
        .find(|entry| entry.id == "child-a")
        .unwrap()
        .resume_id = Some("root-b".into());
    app.apply(Update::Sessions(Ok(reparented)));
    press(&mut app, KeyCode::Esc);
    assert!(sessions_view(&app).child.is_some());
    assert!(sessions_active_picker(&app).selection_lost());
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(matches!(app.modal, Some(Modal::Sessions(_))));

    // A root that vanished while conflict was open returns to roots with
    // a notice and requires fresh selection.
    let mut app = app_with_catalog(session_fixture());
    open_sessions_test(&mut app);
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    press(&mut app, KeyCode::Enter);
    app.apply(Update::Resuming);
    app.apply(Update::ResumeConflict {
        session: "root-a".into(),
        message: "locked".into(),
        startup: false,
    });
    let mut no_a = session_fixture();
    no_a.entries
        .retain(|entry| entry.id == "root-b" || entry.id == "child-b");
    no_a.root_total = 1;
    no_a.delegated_total = 1;
    app.apply(Update::Sessions(Ok(no_a)));
    press(&mut app, KeyCode::Esc);
    let view = sessions_view(&app);
    assert!(view.child.is_none());
    assert!(view.root.selection_lost());
    assert!(view.root.current().is_none());
    assert!(app.toast.as_ref().unwrap().0.contains("no longer listed"));
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(matches!(app.modal, Some(Modal::Sessions(_))));
}

#[test]
fn unattached_picker_retries_current_and_restores_view_after_failure() {
    fn unattached(session: &str, catalog: SessionCatalog) -> App {
        let mut app = App::new(Info {
            model: "fixture/fixture".into(),
            cwd: "~".into(),
            session: session.into(),
        });
        app.connection = Connection::Unattached;
        app.apply(Update::Sessions(Ok(catalog)));
        app
    }
    let root_a = SessionCatalog {
        entries: vec![se(
            "root-a",
            Some("Review"),
            false,
            Some("root-a"),
            false,
            None,
            100,
        )],
        root_total: 1,
        delegated_total: 0,
    };

    // The failed startup target is not "current": Enter must retry it.
    let mut app = unattached("root-a", root_a.clone());
    app.open_sessions_picker();
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("root-a".into()))
    );

    // The same applies after drilling into the unattached target's children.
    let mut with_child = root_a.clone();
    with_child.entries.push(se(
        "child-a",
        Some("Check migration"),
        true,
        Some("root-a"),
        false,
        None,
        80,
    ));
    with_child.delegated_total = 1;
    let mut app = unattached("root-a", with_child);
    app.open_sessions_picker();
    press(&mut app, KeyCode::Right);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("root-a".into()))
    );

    // A retry from an in-app picker that fails restores draft, staging and
    // the picker while the frontend remains unattached.
    let mut app = unattached("failed-startup", root_a);
    app.draft.set("keep-this-draft");
    app.staged.push(staged_image("note.png"));
    app.open_sessions_picker();
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("root-a".into()))
    );
    assert!(app.draft.is_empty());
    app.apply(Update::Resuming);
    app.apply(Update::StartupResumeFailed("session missing".into()));
    assert_eq!(app.connection, Connection::Unattached);
    assert_eq!(app.draft.text(), "keep-this-draft");
    assert_eq!(app.staged.len(), 1);
    assert!(matches!(app.modal, Some(Modal::Sessions(_))));
    assert!(matches!(app.sessions_feed, SessionsFeed::Ready));
}

#[test]
fn sessions_picker_accepts_new_child_rows_on_complete_refresh() {
    let first = SessionCatalog {
        entries: vec![
            se(
                "root-a",
                Some("Review"),
                false,
                Some("root-a"),
                false,
                None,
                100,
            ),
            se(
                "root-b",
                Some("Implementation"),
                false,
                Some("root-b"),
                false,
                None,
                90,
            ),
            se(
                "child-a",
                Some("Check migration"),
                true,
                Some("root-a"),
                false,
                None,
                80,
            ),
        ],
        root_total: 2,
        delegated_total: 1,
    };
    let mut app = app_with_catalog(first.clone());
    app.open_sessions_picker();
    assert_eq!(
        sessions_root_picker(&app).visible_current().unwrap().value,
        "root-a"
    );
    press(&mut app, KeyCode::Right);
    let mut refreshed = first;
    refreshed.entries.push(se(
        "child-a2",
        Some("Check tests"),
        true,
        Some("root-a"),
        false,
        None,
        70,
    ));
    refreshed.delegated_total = 2;
    app.apply(Update::Sessions(Ok(refreshed)));
    assert!(matches!(app.sessions_feed, SessionsFeed::Ready));
    assert!(
        sessions_active_picker(&app)
            .items
            .iter()
            .any(|item| item.value == "child-a2")
    );
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        sessions_active_picker(&app)
            .visible_current()
            .unwrap()
            .value,
        "child-a2"
    );
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("root-a".into()))
    );
}

#[test]
fn unrelated_failure_does_not_replace_sessions_catalog_error() {
    let mut app = fresh_app();
    app.bridge = true;
    app.sessions = SessionCatalog::default();
    app.sessions_complete = false;
    app.open_sessions_picker();
    assert!(matches!(app.sessions_feed, SessionsFeed::Loading));
    app.apply(Update::Failed("Could not switch model: unavailable".into()));
    assert!(matches!(app.sessions_feed, SessionsFeed::Loading));
    assert!(matches!(app.modal, Some(Modal::Sessions(_))));
    assert!(
        sessions_root_picker(&app)
            .empty
            .contains("Loading sessions from Harness")
    );
    assert!(
        texts(&app)
            .iter()
            .any(|row| row.contains("Could not switch model: unavailable"))
    );
}

#[test]
fn failed_switch_keeps_the_previous_session_highlight() {
    let mut app = app_with_catalog(session_fixture());
    app.session_started("root-a".into());
    app.session_started("root-b".into());
    assert_eq!(app.previous_session.as_deref(), Some("root-a"));
    app.open_sessions_picker();
    assert_eq!(
        sessions_root_picker(&app).visible_current().unwrap().value,
        "root-a"
    );
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("root-a".into()))
    );
    app.apply(Update::Resuming);
    app.apply(Update::ResumeFailed("session missing".into()));
    assert_eq!(app.info.session, "root-b");
    assert_eq!(app.previous_session.as_deref(), Some("root-a"));
}

#[test]
fn sessions_picker_reconsiders_provisional_previous_until_user_acts() {
    let cached = SessionCatalog {
        entries: vec![
            se(
                "unrelated",
                Some("Unrelated"),
                false,
                Some("unrelated"),
                false,
                None,
                110,
            ),
            se(
                "review",
                Some("Review"),
                false,
                Some("review"),
                false,
                None,
                100,
            ),
        ],
        root_total: 2,
        delegated_total: 0,
    };
    fn attached_to(app: &mut App, session: &str) {
        app.session_started(session.into());
    }
    let mut app = app_with_catalog(cached.clone());
    attached_to(&mut app, "implementation");
    attached_to(&mut app, "review");
    assert_eq!(app.previous_session.as_deref(), Some("implementation"));
    app.open_sessions_picker();
    // The cached catalog predates Implementation, so the provisional
    // highlight starts on another visible root.
    assert_eq!(
        sessions_root_picker(&app).visible_current().unwrap().value,
        "unrelated"
    );
    let mut refreshed = SessionCatalog {
        entries: vec![se(
            "implementation",
            Some("Implementation"),
            false,
            Some("implementation"),
            false,
            None,
            120,
        )],
        root_total: 3,
        delegated_total: 0,
    };
    refreshed.entries.push(se(
        "unrelated",
        Some("Unrelated"),
        false,
        Some("unrelated"),
        false,
        None,
        110,
    ));
    refreshed.entries.push(se(
        "review",
        Some("Review"),
        false,
        Some("review"),
        false,
        None,
        100,
    ));
    app.apply(Update::Sessions(Ok(refreshed.clone())));
    // Refreshed data resolves the preferred previous session while the
    // user has not touched the picker.
    assert_eq!(
        sessions_root_picker(&app).visible_current().unwrap().value,
        "implementation"
    );
    // Once the user moves, later refreshes cannot steal the selection.
    let mut app = app_with_catalog(cached);
    attached_to(&mut app, "implementation");
    attached_to(&mut app, "review");
    app.open_sessions_picker();
    press(&mut app, KeyCode::Down);
    let moved = sessions_root_picker(&app)
        .visible_current()
        .unwrap()
        .value
        .clone();
    refreshed.root_total = 4;
    app.apply(Update::Sessions(Ok(refreshed)));
    assert_eq!(
        sessions_root_picker(&app).visible_current().unwrap().value,
        moved
    );
    assert_ne!(moved, "implementation");
}

#[test]
fn sessions_picker_ignored_key_keeps_provisional_highlight_live() {
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "startup".into(),
    });
    app.apply(Update::Ready);
    app.session_started("implementation".into());
    app.session_started("review".into());
    app.open_sessions_picker();
    assert!(sessions_root_picker(&app).items.is_empty());
    // Down on an empty/loading picker does not move or filter anything.
    press(&mut app, KeyCode::Down);
    assert!(!sessions_view(&app).root_touched);
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: vec![
            se(
                "review",
                Some("Review"),
                false,
                Some("review"),
                false,
                None,
                100,
            ),
            se(
                "implementation",
                Some("Implementation"),
                false,
                Some("implementation"),
                false,
                None,
                120,
            ),
            se(
                "unrelated",
                Some("Unrelated"),
                false,
                Some("unrelated"),
                false,
                None,
                110,
            ),
        ],
        root_total: 3,
        delegated_total: 0,
    })));
    assert_eq!(
        sessions_root_picker(&app).visible_current().unwrap().value,
        "implementation"
    );
}

#[test]
fn disconnected_picker_drops_current_badge_and_shortcut() {
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "root-a".into(),
    });
    app.apply(Update::Ready);
    app.apply(Update::Sessions(Ok(session_fixture())));
    app.open_sessions_picker();
    assert_eq!(
        sessions_root_picker(&app)
            .items
            .iter()
            .find(|item| item.value == "root-a")
            .unwrap()
            .badge
            .as_ref()
            .map(|badge| badge.0.as_str()),
        Some("current")
    );
    app.apply(Update::Disconnected("Harness child exited".into()));
    assert_eq!(app.connection, Connection::Lost);
    assert!(matches!(app.modal, Some(Modal::Sessions(_))));
    assert!(
        sessions_root_picker(&app)
            .items
            .iter()
            .all(|item| item.badge.as_ref().is_none_or(|badge| badge.0 != "current"))
    );
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.connection, Connection::Lost);
    assert!(matches!(app.modal, Some(Modal::Sessions(_))));
}

#[test]
fn unattached_failed_startup_is_not_current_and_focuses_retry() {
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "owned".into(),
    });
    app.connection = Connection::Unattached;
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: vec![
            se(
                "owned",
                Some("Owned session"),
                false,
                Some("owned"),
                true,
                None,
                100,
            ),
            se(
                "other",
                Some("Other session"),
                false,
                Some("other"),
                false,
                None,
                90,
            ),
        ],
        root_total: 2,
        delegated_total: 0,
    })));
    app.open_sessions_picker();
    let picker = sessions_root_picker(&app);
    assert_eq!(
        picker
            .items
            .iter()
            .find(|item| item.value == "owned")
            .unwrap()
            .badge
            .as_ref()
            .map(|badge| badge.0.as_str()),
        Some("open here")
    );
    assert!(
        picker
            .items
            .iter()
            .all(|item| item.badge.as_ref().is_none_or(|badge| badge.0 != "current"))
    );
    assert_eq!(picker.visible_current().unwrap().value, "owned");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("owned".into()))
    );
}

#[test]
fn sessions_picker_lineage_change_invalidates_child_selection() {
    let mut app = app_with_catalog(session_fixture());
    open_sessions_test(&mut app);
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert_eq!(
        sessions_active_picker(&app)
            .visible_current()
            .unwrap()
            .value,
        "child-a"
    );
    let mut refreshed = session_fixture();
    refreshed
        .entries
        .iter_mut()
        .find(|entry| entry.id == "child-a")
        .unwrap()
        .resume_id = Some("root-b".into());
    app.apply(Update::Sessions(Ok(refreshed)));
    let child = sessions_view(&app).child.as_ref().unwrap();
    assert!(child.picker.selection_lost());
    assert!(child.picker.visible_current().is_none());
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(matches!(app.modal, Some(Modal::Sessions(_))));
}

#[test]
fn sessions_picker_refresh_stays_bounded_and_reports_totals() {
    fn children_catalog(entries: Vec<SessionEntry>, total: usize) -> SessionCatalog {
        let roots = entries.iter().filter(|entry| !entry.delegated).count();
        SessionCatalog {
            entries,
            root_total: roots.max(1),
            delegated_total: total,
        }
    }
    let root = se(
        "root-a",
        Some("Review"),
        false,
        Some("root-a"),
        false,
        None,
        10_000,
    );
    let child = |index: u32, opened_ms: u64| {
        se(
            &format!("child-{index}"),
            Some(&format!("Child {index}")),
            true,
            Some("root-a"),
            false,
            None,
            opened_ms,
        )
    };
    let cached_children: Vec<_> = (0..200)
        .map(|index| child(index, 1_000 - u64::from(index)))
        .collect();
    let cached = children_catalog(
        std::iter::once(root.clone())
            .chain(cached_children.clone())
            .collect(),
        200,
    );
    let mut app = app_with_catalog(cached);
    app.open_sessions_picker();
    press(&mut app, KeyCode::Right);
    assert_eq!(sessions_active_picker(&app).items.len(), 200);
    for _ in 0..199 {
        press(&mut app, KeyCode::Tab);
    }
    assert_eq!(
        sessions_active_picker(&app)
            .visible_current()
            .unwrap()
            .value,
        "child-199"
    );

    // The next complete listing has 200 newest children: one new child
    // displaces the oldest cached child and reports 201 total.
    let mut refreshed_children = vec![child(999, 2_000)];
    refreshed_children.extend(cached_children.into_iter().take(199));
    let refreshed = children_catalog(
        std::iter::once(root).chain(refreshed_children).collect(),
        201,
    );
    app.apply(Update::Sessions(Ok(refreshed)));
    let active = sessions_active_picker(&app);
    assert_eq!(
        active.items.len(),
        200,
        "displayed window grew past the cap"
    );
    assert!(active.title.contains("200 shown"), "{}", active.title);
    assert!(
        active.title.contains("200 of 201 in list"),
        "{}",
        active.title
    );
    assert!(
        active.title.contains("subagent list limited"),
        "{}",
        active.title
    );
    assert!(
        active.selection_lost(),
        "displaced selection must not slide"
    );
    assert_eq!(press(&mut app, KeyCode::Enter), None);

    // Failed refreshes keep the bounded view; a complete listing with
    // another new child still stays at 200 and reports the new total.
    app.apply(Update::Sessions(Err("bridge hiccup".into())));
    assert_eq!(sessions_active_picker(&app).items.len(), 200);
    let root = se(
        "root-a",
        Some("Review"),
        false,
        Some("root-a"),
        false,
        None,
        10_000,
    );
    let mut ready_children = vec![child(1_000, 3_000)];
    ready_children.extend((0..200).map(|index| child(index, 1_000 - u64::from(index))));
    let ready = children_catalog(std::iter::once(root).chain(ready_children).collect(), 202);
    app.apply(Update::Sessions(Ok(ready)));
    assert_eq!(sessions_active_picker(&app).items.len(), 200);
    assert!(
        sessions_active_picker(&app)
            .title
            .contains("200 of 202 in list")
    );
}

#[test]
fn sessions_picker_caps_the_root_window() {
    let entries: Vec<_> = (0..205)
        .map(|index| {
            se(
                &format!("root-{index}"),
                Some(&format!("Root {index}")),
                false,
                Some(&format!("root-{index}")),
                false,
                None,
                10_000 - index,
            )
        })
        .collect();
    let mut app = app_with_catalog(SessionCatalog {
        entries,
        root_total: 205,
        delegated_total: 0,
    });
    app.open_sessions_picker();
    assert_eq!(sessions_root_picker(&app).items.len(), 200);
    assert_eq!(
        sessions_root_picker(&app).title,
        "Sessions · Showing 200 of 205 sessions"
    );
    assert_eq!(
        sessions_root_picker(&app).visible_current().unwrap().value,
        "root-0"
    );
}

#[test]
fn sessions_picker_demands_only_rendered_titles_and_patches_rows_in_place() {
    fn unloaded(id: &str, delegated: bool, resume_id: &str, opened_ms: u64) -> SessionEntry {
        let mut entry = se(id, None, delegated, Some(resume_id), false, None, opened_ms);
        entry.title_loaded = false;
        entry
    }
    let mut app = fresh_app();
    app.bridge = true;
    let entries = (0..30)
        .map(|index| {
            let id = format!("root-{index}");
            unloaded(&id, false, &id, 1000 - index)
        })
        .collect();
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries,
        root_total: 30,
        delegated_total: 0,
    })));
    open_sessions_test(&mut app);
    app.sessions_refreshing = false;
    let rows = render_modal(&mut app, 120, 40);
    assert!(rows.iter().any(|row| row.contains("(loading title)")));
    let rendered = sessions_root_picker(&app).rendered_values();
    assert!(!rendered.is_empty() && rendered.len() < 30);
    let (request_id, ids) = match app.demand_visible_session_titles() {
        Some(Effect::Control(Control::SessionTitles { request_id, ids })) => (request_id, ids),
        other => panic!("expected a title request, got {other:?}"),
    };
    assert_eq!(ids, rendered);
    assert!(
        app.demand_visible_session_titles().is_none(),
        "one title batch may be in flight"
    );
    let selected = sessions_root_picker(&app)
        .current()
        .map(|item| item.value.clone());
    let answer = ids
        .iter()
        .enumerate()
        .map(|(index, id)| SessionTitle {
            id: id.clone(),
            title: (index == 0).then(|| format!("Title {index}")),
            unavailable: index == 1,
        })
        .collect();
    app.apply(Update::SessionTitles {
        request_id,
        result: Ok(answer),
    });
    let root = sessions_root_picker(&app);
    assert_eq!(
        root.current().map(|item| item.value.clone()),
        selected,
        "a title patch must not move the selection"
    );
    let label = |id: &str| {
        root.items
            .iter()
            .find(|item| item.value == id)
            .unwrap()
            .label
            .clone()
    };
    assert_eq!(label(&ids[0]), "Title 0");
    assert_eq!(label(&ids[1]), "(title unavailable)");
    assert_eq!(label(&ids[2]), "(untitled)");
    assert_eq!(
        app.sessions
            .entries
            .iter()
            .filter(|entry| entry.title_loaded)
            .count(),
        ids.len(),
        "only requested rows became loaded"
    );
    assert!(app.sessions_complete && matches!(app.sessions_feed, SessionsFeed::Ready));

    render_modal(&mut app, 120, 40);
    assert!(
        app.demand_visible_session_titles().is_none(),
        "loaded visible rows need no further request"
    );
}

#[test]
fn sessions_picker_filter_hydrates_all_unloaded_active_rows_in_batches() {
    fn unloaded(index: u32) -> SessionEntry {
        let id = format!("root-{index}");
        let mut entry = se(
            &id,
            None,
            false,
            Some(&id),
            false,
            None,
            1000 - u64::from(index),
        );
        entry.title_loaded = false;
        entry
    }
    let mut app = fresh_app();
    app.bridge = true;
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: (0..45).map(unloaded).collect(),
        root_total: 45,
        delegated_total: 0,
    })));
    open_sessions_test(&mut app);
    app.sessions_refreshing = false;
    type_text(&mut app, "z");
    let mut batch_sizes = Vec::new();
    while let Some(effect) = app.demand_visible_session_titles() {
        let Effect::Control(Control::SessionTitles { request_id, ids }) = effect else {
            panic!("expected a title request");
        };
        batch_sizes.push(ids.len());
        app.apply(Update::SessionTitles {
            request_id,
            result: Ok(ids
                .iter()
                .map(|id| SessionTitle {
                    id: id.clone(),
                    title: Some(format!("Title {id}")),
                    unavailable: false,
                })
                .collect()),
        });
    }
    assert_eq!(batch_sizes, [20, 20, 5]);
    assert!(app.sessions.entries.iter().all(|entry| entry.title_loaded));
    assert!(sessions_root_picker(&app).no_matches.is_empty());
}

#[test]
fn sessions_picker_child_view_demands_child_titles_not_root_titles() {
    fn unloaded_child(root: &str, index: u32) -> SessionEntry {
        let id = format!("child-{index}");
        let mut entry = se(
            &id,
            None,
            true,
            Some(root),
            false,
            None,
            100 - u64::from(index),
        );
        entry.title_loaded = false;
        entry
    }
    let mut app = fresh_app();
    app.bridge = true;
    let mut entries = vec![se(
        "root-a",
        Some("Root"),
        false,
        Some("root-a"),
        false,
        None,
        200,
    )];
    entries.extend((0..25).map(|index| unloaded_child("root-a", index)));
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries,
        root_total: 1,
        delegated_total: 25,
    })));
    open_sessions_test(&mut app);
    app.sessions_refreshing = false;
    press(&mut app, KeyCode::Right);
    assert!(sessions_view(&app).child.is_some());
    render_modal(&mut app, 120, 40);
    let rendered = sessions_active_picker(&app).rendered_values();
    assert!(!rendered.is_empty());
    assert!(rendered.iter().all(|id| id.starts_with("child-")));
    let Some(Effect::Control(Control::SessionTitles { ids, .. })) =
        app.demand_visible_session_titles()
    else {
        panic!("expected a child title request");
    };
    assert_eq!(ids, rendered);
}

#[test]
fn session_ready_preserves_cached_titles_and_live_title_changes_patch_rows() {
    let mut app = app_with_catalog(SessionCatalog {
        entries: vec![
            se(
                "root-a",
                Some("Cached A"),
                false,
                Some("root-a"),
                false,
                None,
                100,
            ),
            se(
                "root-b",
                Some("Old B"),
                false,
                Some("root-b"),
                false,
                None,
                90,
            ),
        ],
        root_total: 2,
        delegated_total: 0,
    });
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: vec![
            se("root-a", None, false, Some("root-a"), false, None, 200),
            se(
                "root-b",
                Some("Fresh B"),
                false,
                Some("root-b"),
                false,
                None,
                190,
            ),
            se(
                "root-c",
                Some("New C"),
                false,
                Some("root-c"),
                false,
                None,
                180,
            ),
        ],
        root_total: 3,
        delegated_total: 0,
    })));
    let entry = |id: &str| {
        app.sessions
            .entries
            .iter()
            .find(|entry| entry.id == id)
            .unwrap()
    };
    assert_eq!(entry("root-a").title.as_deref(), Some("Cached A"));
    assert!(entry("root-a").title_loaded);
    assert_eq!(entry("root-b").title.as_deref(), Some("Fresh B"));
    assert_eq!(entry("root-c").title.as_deref(), Some("New C"));

    let mut app = app_with_catalog(SessionCatalog {
        entries: vec![se("s1", None, false, Some("s1"), false, None, 100)],
        root_total: 1,
        delegated_total: 0,
    });
    open_sessions_test(&mut app);
    app.apply(Update::Title("Renamed live".into()));
    assert_eq!(
        app.sessions.entries[0].title.as_deref(),
        Some("Renamed live")
    );
    assert!(app.sessions.entries[0].title_loaded);
    assert_eq!(
        sessions_root_picker(&app).items[0].label,
        "Renamed live",
        "an open picker follows a live title change"
    );
    app.replaying = true;
    app.apply(Update::Title("Historical title".into()));
    assert_eq!(
        app.sessions.entries[0].title.as_deref(),
        Some("Renamed live"),
        "replayed title events must not overwrite the live catalog"
    );
    app.replaying = false;
    app.apply(Update::Title(String::new()));
    assert_eq!(
        app.sessions.entries[0].title.as_deref(),
        Some("Renamed live"),
        "an empty title event must not clear the cached title"
    );
}

#[test]
fn session_refresh_explicit_title_failure_supersedes_cached_title() {
    let mut unavailable = se("root-a", None, false, Some("root-a"), false, None, 100);
    unavailable.title_unavailable = true;
    let previous = SessionCatalog {
        entries: vec![se(
            "root-a",
            Some("Cached A"),
            false,
            Some("root-a"),
            false,
            None,
            100,
        )],
        root_total: 1,
        delegated_total: 0,
    };
    let mut app = app_with_catalog(previous);
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: vec![unavailable],
        root_total: 1,
        delegated_total: 0,
    })));
    let entry = &app.sessions.entries[0];
    assert_eq!(entry.title, None);
    assert!(entry.title_unavailable);
    assert!(entry.title_loaded);
}

#[test]
fn sessions_picker_close_reopen_drops_stale_title_reply_and_surfaces_failure() {
    fn unloaded(index: u32) -> SessionEntry {
        let id = format!("root-{index}");
        let mut entry = se(
            &id,
            None,
            false,
            Some(&id),
            false,
            None,
            100 - u64::from(index),
        );
        entry.title_loaded = false;
        entry
    }
    let mut app = fresh_app();
    app.bridge = true;
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: (0..8).map(unloaded).collect(),
        root_total: 8,
        delegated_total: 0,
    })));
    open_sessions_test(&mut app);
    app.sessions_refreshing = false;
    render_modal(&mut app, 120, 40);
    let Some(Effect::Control(Control::SessionTitles {
        request_id: old_id,
        ids: old_ids,
    })) = app.demand_visible_session_titles()
    else {
        panic!("expected an initial title request");
    };

    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
    open_sessions_test(&mut app);
    app.sessions_refreshing = false;
    // The old reply belongs to the closed picker's request and is ignored.
    app.apply(Update::SessionTitles {
        request_id: old_id,
        result: Ok(old_ids
            .iter()
            .map(|id| SessionTitle {
                id: id.clone(),
                title: Some("Stale title".into()),
                unavailable: false,
            })
            .collect()),
    });
    assert!(
        app.sessions.entries.iter().all(|entry| !entry.title_loaded),
        "a late title reply from before reopen must not patch rows"
    );

    render_modal(&mut app, 120, 40);
    let Some(Effect::Control(Control::SessionTitles {
        request_id: new_id,
        ids: new_ids,
    })) = app.demand_visible_session_titles()
    else {
        panic!("expected a new title request after reopen");
    };
    assert_ne!(new_id, old_id);
    app.apply(Update::SessionTitles {
        request_id: new_id,
        result: Err("bridge hiccup".into()),
    });
    assert!(app.sessions_titles_pending.is_none());
    for id in new_ids {
        let entry = app
            .sessions
            .entries
            .iter()
            .find(|entry| entry.id == id)
            .unwrap();
        assert_eq!(entry.title, None);
        assert!(entry.title_unavailable);
        assert!(entry.title_loaded);
    }
}

fn unloaded_root(id: &str, opened_ms: u64) -> SessionEntry {
    let mut entry = se(id, None, false, Some(id), false, None, opened_ms);
    entry.title_loaded = false;
    entry
}

#[test]
fn cached_sessions_open_demands_visible_titles_while_refreshing() {
    let mut app = fresh_app();
    app.bridge = true;
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: (0..8)
            .map(|index| unloaded_root(&format!("root-{index}"), 100 - index))
            .collect(),
        root_total: 8,
        delegated_total: 0,
    })));
    assert!(app.sessions_complete);
    assert_eq!(
        open_sessions_test(&mut app),
        Some(Effect::Control(Control::Sessions))
    );
    assert!(
        app.sessions_refreshing,
        "cached open refreshes in background"
    );
    render_modal(&mut app, 120, 40);
    let rendered = sessions_root_picker(&app).rendered_values();
    assert!(!rendered.is_empty());
    let Some(Effect::Control(Control::SessionTitles { request_id, ids })) =
        app.demand_visible_session_titles()
    else {
        panic!("visible cached rows must request titles during refresh");
    };
    assert_eq!(ids, rendered);
    assert_eq!(app.sessions_titles_pending, Some((request_id, ids)));
    assert!(app.demand_visible_session_titles().is_none());
}

#[test]
fn title_reply_before_listing_ready_is_preserved_by_ready() {
    let mut app = fresh_app();
    app.bridge = true;
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: (0..4)
            .map(|index| unloaded_root(&format!("root-{index}"), 100 - index))
            .collect(),
        root_total: 4,
        delegated_total: 0,
    })));
    open_sessions_test(&mut app);
    render_modal(&mut app, 120, 40);
    let Some(Effect::Control(Control::SessionTitles { request_id, ids })) =
        app.demand_visible_session_titles()
    else {
        panic!("expected a title request");
    };
    app.apply(Update::SessionTitles {
        request_id,
        result: Ok(ids
            .iter()
            .map(|id| SessionTitle {
                id: id.clone(),
                title: Some(format!("Hydrated {id}")),
                unavailable: false,
            })
            .collect()),
    });
    assert!(app.sessions_titles_pending.is_none());
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: (0..4)
            .map(|index| unloaded_root(&format!("root-{index}"), 200 - index))
            .collect(),
        root_total: 4,
        delegated_total: 0,
    })));
    assert!(!app.sessions_refreshing);
    assert!(app.sessions_titles_pending.is_none());
    for id in &ids {
        let entry = app
            .sessions
            .entries
            .iter()
            .find(|entry| entry.id == *id)
            .unwrap();
        let expected = format!("Hydrated {id}");
        assert_eq!(entry.title.as_deref(), Some(expected.as_str()));
        assert!(entry.title_loaded);
    }
}

#[test]
fn title_reply_after_listing_ready_is_applied() {
    let mut app = fresh_app();
    app.bridge = true;
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: (0..8)
            .map(|index| unloaded_root(&format!("root-{index}"), 100 - index))
            .collect(),
        root_total: 8,
        delegated_total: 0,
    })));
    open_sessions_test(&mut app);
    render_modal(&mut app, 120, 40);
    let Some(Effect::Control(Control::SessionTitles { request_id, ids })) =
        app.demand_visible_session_titles()
    else {
        panic!("expected a title request");
    };
    let pending = (request_id, ids.clone());
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: (0..8)
            .map(|index| unloaded_root(&format!("root-{index}"), 200 - index))
            .collect(),
        root_total: 8,
        delegated_total: 0,
    })));
    assert!(!app.sessions_refreshing);
    assert_eq!(app.sessions_titles_pending, Some(pending));
    app.apply(Update::SessionTitles {
        request_id,
        result: Ok(ids
            .iter()
            .enumerate()
            .map(|(index, id)| SessionTitle {
                id: id.clone(),
                title: Some(format!("Late {index}")),
                unavailable: false,
            })
            .collect()),
    });
    assert!(app.sessions_titles_pending.is_none());
    for (index, id) in ids.iter().enumerate() {
        let entry = app
            .sessions
            .entries
            .iter()
            .find(|entry| entry.id == *id)
            .unwrap();
        let expected = format!("Late {index}");
        assert_eq!(entry.title.as_deref(), Some(expected.as_str()));
        assert!(entry.title_loaded);
        let label = sessions_root_picker(&app)
            .items
            .iter()
            .find(|item| item.value == *id)
            .unwrap()
            .label
            .clone();
        assert_eq!(label, expected);
    }
}

#[test]
fn reopening_while_listing_pending_keeps_pending_title_request() {
    let mut app = fresh_app();
    app.bridge = true;
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: (0..8)
            .map(|index| unloaded_root(&format!("root-{index}"), 100 - index))
            .collect(),
        root_total: 8,
        delegated_total: 0,
    })));
    assert_eq!(
        open_sessions_test(&mut app),
        Some(Effect::Control(Control::Sessions))
    );
    render_modal(&mut app, 120, 40);
    let Some(Effect::Control(Control::SessionTitles { request_id, ids })) =
        app.demand_visible_session_titles()
    else {
        panic!("expected a title request");
    };
    let pending = (request_id, ids.clone());
    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
    assert!(app.sessions_refreshing);

    assert_eq!(
        open_sessions_test(&mut app),
        Some(Effect::Control(Control::Sessions))
    );
    assert!(app.sessions_refreshing);
    assert_eq!(app.sessions_titles_pending, Some(pending));
    assert!(app.demand_visible_session_titles().is_none());
    app.apply(Update::SessionTitles {
        request_id,
        result: Ok(ids
            .iter()
            .map(|id| SessionTitle {
                id: id.clone(),
                title: Some(format!("Kept {id}")),
                unavailable: false,
            })
            .collect()),
    });
    assert!(app.sessions_titles_pending.is_none());
    for id in &ids {
        let entry = app
            .sessions
            .entries
            .iter()
            .find(|entry| entry.id == *id)
            .unwrap();
        let expected = format!("Kept {id}");
        assert_eq!(entry.title.as_deref(), Some(expected.as_str()));
        assert!(entry.title_loaded);
    }
}

/// Another window can retitle a session: each open rereads what it shows, with
/// the cached title on screen meanwhile and after a failed read.
#[test]
fn reopening_sessions_rereads_cached_titles_once() {
    fn demand(app: &mut App) -> Option<(u64, Vec<String>)> {
        render_modal(app, 120, 40);
        match app.demand_visible_session_titles()? {
            Effect::Control(Control::SessionTitles { request_id, ids }) => Some((request_id, ids)),
            effect => panic!("unexpected effect: {effect:?}"),
        }
    }
    let listing = || {
        Update::Sessions(Ok(SessionCatalog {
            entries: vec![unloaded_root("a", 2), unloaded_root("b", 1)],
            root_total: 2,
            delegated_total: 0,
        }))
    };
    let answer = |id: &str, title: Option<&str>| SessionTitle {
        id: id.into(),
        title: title.map(Into::into),
        unavailable: title.is_none(),
    };
    let labels = |app: &App| -> Vec<String> {
        let items = &sessions_root_picker(app).items;
        items.iter().map(|item| item.label.clone()).collect()
    };
    let mut app = fresh_app();
    app.bridge = true;
    open_sessions_test(&mut app);
    app.apply(listing());
    let (request_id, _) = demand(&mut app).expect("cold titles are read");
    app.apply(Update::SessionTitles {
        request_id,
        result: Ok(vec![answer("a", Some("Old A")), answer("b", Some("Old B"))]),
    });
    press(&mut app, KeyCode::Esc);

    open_sessions_test(&mut app);
    assert_eq!(labels(&app), ["Old A", "Old B"]);
    let (request_id, ids) = demand(&mut app).expect("cached titles are read again");
    assert_eq!(ids, ["a", "b"]);
    app.apply(Update::SessionTitles {
        request_id,
        result: Ok(vec![answer("a", Some("New A")), answer("b", None)]),
    });
    assert_eq!(labels(&app), ["New A", "Old B"]);
    app.apply(listing());
    assert_eq!(labels(&app), ["New A", "Old B"]);
    assert_eq!(demand(&mut app), None, "one read per open");
    press(&mut app, KeyCode::Esc);

    open_sessions_test(&mut app);
    let (request_id, _) = demand(&mut app).expect("the next open reads again");
    app.apply(Update::SessionTitles {
        request_id,
        result: Err("bridge hiccup".into()),
    });
    assert_eq!(labels(&app), ["New A", "Old B"]);
}

/// The transport drops a listing at a switch, so the next open is a new one.
#[test]
fn attaching_a_session_ends_the_refresh_it_retired() {
    let mut app = fresh_app();
    app.bridge = true;
    open_sessions_test(&mut app);
    assert!(app.sessions_refreshing);
    app.session_started("next".into());
    assert!(!app.sessions_refreshing);
}

#[test]
fn listing_failure_keeps_cached_rows_and_pending_title_batch() {
    let mut app = fresh_app();
    app.bridge = true;
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: (0..4)
            .map(|index| unloaded_root(&format!("root-{index}"), 100 - index))
            .collect(),
        root_total: 4,
        delegated_total: 0,
    })));
    open_sessions_test(&mut app);
    render_modal(&mut app, 120, 40);
    let Some(Effect::Control(Control::SessionTitles { request_id, ids })) =
        app.demand_visible_session_titles()
    else {
        panic!("expected a title request");
    };
    app.apply(Update::Sessions(Err("listing failed".into())));
    assert_eq!(app.sessions.entries.len(), 4, "cached rows survive failure");
    assert!(matches!(app.sessions_feed, SessionsFeed::Failed(_)));
    assert!(!app.sessions_refreshing);
    assert_eq!(app.sessions_titles_pending, Some((request_id, ids.clone())));
    app.apply(Update::SessionTitles {
        request_id,
        result: Ok(ids
            .iter()
            .map(|id| SessionTitle {
                id: id.clone(),
                title: Some(format!("After failure {id}")),
                unavailable: false,
            })
            .collect()),
    });
    assert!(app.sessions_titles_pending.is_none());
    for id in &ids {
        let entry = app
            .sessions
            .entries
            .iter()
            .find(|entry| entry.id == *id)
            .unwrap();
        let expected = format!("After failure {id}");
        assert_eq!(entry.title.as_deref(), Some(expected.as_str()));
        assert!(entry.title_loaded);
    }
}

#[test]
fn bridge_disconnect_clears_pending_title_request() {
    let mut app = fresh_app();
    app.bridge = true;
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: (0..4)
            .map(|index| unloaded_root(&format!("root-{index}"), 100 - index))
            .collect(),
        root_total: 4,
        delegated_total: 0,
    })));
    open_sessions_test(&mut app);
    render_modal(&mut app, 120, 40);
    assert!(matches!(
        app.demand_visible_session_titles(),
        Some(Effect::Control(Control::SessionTitles { .. }))
    ));
    assert!(app.sessions_titles_pending.is_some());
    app.apply(Update::Bridge(false));
    assert!(app.sessions_titles_pending.is_none());
    assert!(!app.sessions_refreshing);
    assert!(matches!(app.sessions_feed, SessionsFeed::Unavailable));
    assert!(app.sessions.entries.is_empty());
}

#[test]
fn sessions_picker_blocks_rapid_enter_until_refresh_or_explicit_navigation() {
    let cached = SessionCatalog {
        entries: vec![
            se(
                "review",
                Some("Review"),
                false,
                Some("review"),
                false,
                None,
                110,
            ),
            se(
                "unrelated",
                Some("Unrelated"),
                false,
                Some("unrelated"),
                false,
                None,
                100,
            ),
        ],
        root_total: 2,
        delegated_total: 0,
    };
    fn app_with_previous(cached: SessionCatalog) -> App {
        let mut app = app_with_catalog(cached);
        app.session_started("implementation".into());
        app.session_started("review".into());
        assert_eq!(app.previous_session.as_deref(), Some("implementation"));
        app
    }

    let mut app = app_with_previous(cached.clone());
    app.open_sessions_picker();
    assert!(app.sessions_refreshing);
    assert_eq!(
        sessions_root_picker(&app).hint,
        SESSION_REFRESH_HINT,
        "cached fallback must show that a refresh is pending"
    );
    assert_eq!(
        sessions_root_picker(&app).visible_current().unwrap().value,
        "unrelated"
    );
    // Untouched Enter must wait for the refresh that can find Implementation.
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(matches!(app.modal, Some(Modal::Sessions(_))));
    assert!(app.sessions_refreshing);
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(text, _, _)| text.contains("Refreshing sessions"))
    );

    // Explicit filtering makes the choice deliberate and immediately usable.
    type_text(&mut app, "u");
    assert!(sessions_view(&app).root_touched);
    assert_eq!(
        sessions_root_picker(&app).visible_current().unwrap().value,
        "unrelated"
    );
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("unrelated".into()))
    );

    // Once the refresh resolves, the provisional highlight is actionable.
    let mut app = app_with_previous(cached);
    app.open_sessions_picker();
    let mut refreshed = SessionCatalog {
        entries: vec![se(
            "implementation",
            Some("Implementation"),
            false,
            Some("implementation"),
            false,
            None,
            120,
        )],
        root_total: 3,
        delegated_total: 0,
    };
    refreshed
        .entries
        .extend(app.sessions.entries.iter().cloned());
    app.apply(Update::Sessions(Ok(refreshed)));
    assert!(!app.sessions_refreshing);
    assert_eq!(
        sessions_root_picker(&app).visible_current().unwrap().value,
        "implementation"
    );
    assert_eq!(sessions_root_picker(&app).hint, SESSION_PICKER_HINT);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("implementation".into()))
    );
}

#[test]
fn sessions_picker_blocks_rapid_enter_when_only_current_root_cached() {
    fn app_with_cached_current() -> App {
        let mut app = app_with_catalog(SessionCatalog {
            entries: vec![se(
                "review",
                Some("Review"),
                false,
                Some("review"),
                false,
                None,
                100,
            )],
            root_total: 1,
            delegated_total: 0,
        });
        app.session_started("implementation".into());
        app.session_started("review".into());
        assert_eq!(app.previous_session.as_deref(), Some("implementation"));
        app
    }

    // Only the attached current root is cached; its previous root exists
    // only after the pending refresh. Untouched Enter must wait, not close
    // with "That is the current session".
    let mut app = app_with_cached_current();
    app.open_sessions_picker();
    assert_eq!(
        sessions_root_picker(&app).hint,
        SESSION_REFRESH_WAIT_HINT,
        "one cached row must not advertise a no-op Down choice"
    );
    assert_eq!(
        sessions_root_picker(&app).visible_current().unwrap().value,
        "review"
    );
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(matches!(app.modal, Some(Modal::Sessions(_))));
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(text, _, _)| text.contains("Refreshing sessions"))
    );
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: vec![
            se(
                "implementation",
                Some("Implementation"),
                false,
                Some("implementation"),
                false,
                None,
                120,
            ),
            se(
                "review",
                Some("Review"),
                false,
                Some("review"),
                false,
                None,
                100,
            ),
        ],
        root_total: 2,
        delegated_total: 0,
    })));
    assert_eq!(
        sessions_root_picker(&app).visible_current().unwrap().value,
        "implementation"
    );
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("implementation".into()))
    );

    // Deliberate filtering preserves the current-session shortcut.
    let mut app = app_with_cached_current();
    app.open_sessions_picker();
    type_text(&mut app, "r");
    assert!(sessions_view(&app).root_touched);
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(app.modal.is_none());
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(text, _, _)| text.contains("current session"))
    );
}

#[test]
fn conflict_cancel_preserves_attempted_provisional_selection() {
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "current-c".into(),
    });
    app.apply(Update::Ready);
    let initial = SessionCatalog {
        entries: vec![
            se(
                "review-a",
                Some("Review A"),
                false,
                Some("review-a"),
                false,
                None,
                100,
            ),
            se(
                "current-c",
                Some("Current C"),
                false,
                Some("current-c"),
                false,
                None,
                90,
            ),
        ],
        root_total: 2,
        delegated_total: 0,
    };
    app.apply(Update::Sessions(Ok(initial.clone())));
    app.open_sessions_picker();
    assert_eq!(
        sessions_root_picker(&app).visible_current().unwrap().value,
        "review-a"
    );
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("review-a".into()))
    );
    assert!(sessions_view_for_pending(&app).root_touched);
    app.apply(Update::Resuming);
    app.apply(Update::ResumeConflict {
        session: "review-a".into(),
        message: "owned elsewhere".into(),
        startup: false,
    });
    // A refresh during the conflict introduces a row that would otherwise
    // replace an untouched provisional highlight.
    let mut refreshed = initial;
    refreshed.entries.insert(
        0,
        se(
            "preferred-b",
            Some("Preferred B"),
            false,
            Some("preferred-b"),
            false,
            None,
            110,
        ),
    );
    refreshed.root_total = 3;
    app.apply(Update::Sessions(Ok(refreshed)));
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.modal, Some(Modal::Sessions(_))));
    assert_eq!(
        sessions_root_picker(&app).visible_current().unwrap().value,
        "review-a"
    );
    assert_eq!(app.info.session, "current-c");
}

fn sessions_view_for_pending(app: &App) -> &SessionsModal {
    match app
        .pending_session_view
        .as_ref()
        .expect("pending picker view")
    {
        Modal::Sessions(view) => view,
        _ => panic!("pending view is not a Sessions modal"),
    }
}

#[test]
fn ready_root_eviction_drops_child_view() {
    let previous = SessionCatalog {
        entries: vec![
            se(
                "root-a",
                Some("Review"),
                false,
                Some("root-a"),
                false,
                None,
                1000,
            ),
            se(
                "child-a",
                Some("Child A"),
                true,
                Some("root-a"),
                false,
                None,
                900,
            ),
        ],
        root_total: 1,
        delegated_total: 1,
    };
    let incoming: Vec<_> = (0..200)
        .map(|index| {
            se(
                &format!("new-root-{index}"),
                Some(&format!("New root {index}")),
                false,
                Some(&format!("new-root-{index}")),
                false,
                None,
                2000 + index,
            )
        })
        .collect();
    let refreshed = SessionCatalog {
        entries: incoming,
        root_total: 250,
        delegated_total: 0,
    };
    let mut app = app_with_catalog(previous);
    app.open_sessions_picker();
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert!(sessions_view(&app).child.is_some());
    app.apply(Update::Sessions(Ok(refreshed)));
    assert!(sessions_view(&app).child.is_none());
    assert_eq!(app.sessions.shown_roots(), 200);
    assert_eq!(app.sessions.shown_delegated(), 0);
    assert_eq!(app.sessions.root_total, 250);
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(text, _, _)| text.contains("no longer listed"))
    );
}

#[test]
fn child_truncation_warning_precedes_long_root_name() {
    let mut app = app_with_catalog(SessionCatalog {
        entries: vec![
            se(
                "root-a",
                Some("A review session with a deliberately very long descriptive title"),
                false,
                Some("root-a"),
                false,
                None,
                100,
            ),
            se(
                "child-a",
                Some("Child"),
                true,
                Some("root-a"),
                false,
                None,
                90,
            ),
        ],
        root_total: 1,
        delegated_total: 251,
    });
    app.open_sessions_picker();
    press(&mut app, KeyCode::Right);
    let rows = render_modal(&mut app, 80, 12);
    assert!(
        rows.iter().all(|row| row.chars().count() <= 80),
        "{rows:#?}"
    );
    let all = rows.join("\n");
    assert!(all.contains("1 shown"), "{all}");
    assert!(all.contains("subagent list limited"), "{all}");
    assert!(all.contains("1 of 251 in list"), "{all}");
}

#[test]
fn sessions_picker_initial_highlight_toggles_previous_and_never_steals_focus() {
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "root-a".into(),
    });
    app.apply(Update::Ready);
    app.apply(Update::Sessions(Ok(session_fixture())));
    // Previous none: first listed non-current root.
    open_sessions_test(&mut app);
    assert_eq!(
        sessions_root_picker(&app).current().unwrap().value,
        "root-b"
    );
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("root-b".into()))
    );
    app.apply(Update::Resuming);
    app.apply(Update::SessionChanged {
        session: "root-b".into(),
        resumed: true,
    });
    app.apply(Update::Ready);
    assert_eq!(app.previous_session.as_deref(), Some("root-a"));
    // `/sessions` + Enter toggles back to the previous real session.
    open_sessions_test(&mut app);
    assert_eq!(
        sessions_root_picker(&app).current().unwrap().value,
        "root-a"
    );
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("root-a".into()))
    );
    app.apply(Update::Resuming);
    app.apply(Update::SessionChanged {
        session: "root-a".into(),
        resumed: true,
    });
    app.apply(Update::Ready);
    assert_eq!(app.previous_session.as_deref(), Some("root-b"));
    open_sessions_test(&mut app);
    assert_eq!(
        sessions_root_picker(&app).current().unwrap().value,
        "root-b"
    );

    // Current root: Enter closes with a no-switch notice and no RPC.
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "root-a".into(),
    });
    app.apply(Update::Ready);
    let mut only_current = session_fixture();
    only_current.entries.retain(|entry| entry.id == "root-a");
    only_current.root_total = 1;
    only_current.delegated_total = 2;
    app.apply(Update::Sessions(Ok(only_current)));
    open_sessions_test(&mut app);
    assert_eq!(
        sessions_root_picker(&app).current().unwrap().value,
        "root-a"
    );
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(app.modal.is_none());
    assert!(app.toast.as_ref().unwrap().0.contains("current session"));
    assert!(app.take_effects().is_empty());

    // Never steal focus after the user moved or typed.
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "root-a".into(),
    });
    app.apply(Update::Ready);
    app.apply(Update::Sessions(Ok(session_fixture())));
    open_sessions_test(&mut app);
    // Initial highlight is root-b (first non-current); move to root-a.
    assert_eq!(
        sessions_root_picker(&app).current().unwrap().value,
        "root-b"
    );
    press(&mut app, KeyCode::Up);
    assert_eq!(
        sessions_root_picker(&app).current().unwrap().value,
        "root-a"
    );
    let mut refreshed = session_fixture();
    refreshed.entries[0].title = Some("Review updated".into());
    refreshed.entries.insert(
        0,
        se(
            "root-c",
            Some("Newest"),
            false,
            Some("root-c"),
            false,
            None,
            200,
        ),
    );
    refreshed.root_total = 3;
    app.apply(Update::Sessions(Ok(refreshed)));
    assert_eq!(
        sessions_root_picker(&app).current().unwrap().value,
        "root-a"
    );

    // Failed/conflicted attempts do not overwrite the remembered ID.
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "root-a".into(),
    });
    app.apply(Update::Ready);
    app.apply(Update::Sessions(Ok(session_fixture())));
    open_sessions_test(&mut app);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("root-b".into()))
    );
    app.apply(Update::Resuming);
    app.apply(Update::ResumeFailed("no such session".into()));
    assert_eq!(app.previous_session, None);
    assert_eq!(app.info.session, "root-a");
}

#[test]
fn sessions_picker_badges_truncation_copy_and_narrow_rendering() {
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "root-b".into(),
    });
    app.apply(Update::Ready);
    let catalog = SessionCatalog {
        entries: vec![
            se(
                "root-a",
                Some("Review"),
                false,
                Some("root-a"),
                true,
                None,
                100,
            ),
            se(
                "root-b",
                Some("Implementation"),
                false,
                Some("root-b"),
                true,
                None,
                90,
            ),
            se(
                "root-c",
                Some("Third"),
                false,
                Some("root-c"),
                false,
                None,
                80,
            ),
            se(
                "child-a",
                Some("Check migration"),
                true,
                Some("root-a"),
                false,
                Some("/work/child-a"),
                70,
            ),
        ],
        root_total: 3,
        delegated_total: 251,
    };
    app.apply(Update::Sessions(Ok(catalog)));
    open_sessions_test(&mut app);
    let root = sessions_root_picker(&app);
    assert_eq!(
        root.items
            .iter()
            .find(|item| item.value == "root-a")
            .unwrap()
            .badge
            .as_ref()
            .map(|badge| badge.0.as_str()),
        Some("open here")
    );
    assert_eq!(
        root.items
            .iter()
            .find(|item| item.value == "root-b")
            .unwrap()
            .badge
            .as_ref()
            .map(|badge| badge.0.as_str()),
        Some("current")
    );
    assert!(
        root.items
            .iter()
            .find(|item| item.value == "root-c")
            .unwrap()
            .badge
            .is_none()
    );
    assert_eq!(root.title, "Sessions · 3 roots · 1 of 251 subagents");
    assert!(root.no_matches.is_empty());
    assert!(!root.items.iter().any(|item| {
        item.badge
            .as_ref()
            .is_some_and(|badge| badge.0 == "locked elsewhere")
    }));

    // Truncated delegated list: root copy is independent, child copy is
    // honest including a zero shown count.
    chord(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
    let child = sessions_active_picker(&app);
    assert!(child.title.contains("1 shown"));
    assert!(child.title.contains("subagent list limited"));
    assert!(child.title.contains("Review"));
    assert!(child.title.contains("root-a"));
    assert!(!child.title.contains("No subagents"));

    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "root-b".into(),
    });
    app.apply(Update::Ready);
    let zero_catalog = SessionCatalog {
        entries: vec![
            se(
                "root-a",
                Some("Review"),
                false,
                Some("root-a"),
                false,
                None,
                100,
            ),
            se(
                "root-b",
                Some("Implementation"),
                false,
                Some("root-b"),
                false,
                None,
                90,
            ),
            se(
                "child-a",
                Some("Check migration"),
                true,
                Some("root-a"),
                false,
                None,
                70,
            ),
        ],
        root_total: 2,
        delegated_total: 251,
    };
    app.apply(Update::Sessions(Ok(zero_catalog)));
    open_sessions_test(&mut app);
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        sessions_root_picker(&app).current().unwrap().value,
        "root-b"
    );
    press(&mut app, KeyCode::Right);
    let view = sessions_view(&app);
    let child = view.child.as_ref().unwrap();
    assert!(child.picker.title.contains("0 shown"));
    assert!(child.picker.title.contains("subagent list limited"));
    assert!(child.picker.title.contains("Implementation"));
    assert!(
        child
            .picker
            .empty
            .contains("0 shown · subagent list limited")
    );
    assert!(!child.picker.empty.contains("No subagents"));

    // Narrow dialog keeps the truncation note, controls and widths.
    let rows = render_modal(&mut app, 40, 12);
    assert!(
        rows.iter().all(|row| row.chars().count() <= 40),
        "{rows:#?}"
    );
    let all = rows.join("\n");
    assert!(all.contains("subagent list limited"), "{all}");
    assert!(all.contains("esc back"), "{all}");
    assert!(all.contains("root-b"), "{all}");

    // Narrow root view also stays usable and keeps close/confirm hints.
    let mut app = app_with_catalog(session_fixture());
    open_sessions_test(&mut app);
    let rows = render_modal(&mut app, 40, 12);
    assert!(
        rows.iter().all(|row| row.chars().count() <= 40),
        "{rows:#?}"
    );
    let all = rows.join("\n");
    assert!(all.contains("Review"), "{all}");
    assert!(all.contains("Implementation"), "{all}");
    assert!(all.contains("esc close"), "{all}");
}

#[test]
fn bare_resume_unavailable_bridge_gives_exact_id_guidance() {
    let mut app = fresh_app();
    type_text(&mut app, "/resume");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Sessions))
    );
    let picker = sessions_active_picker(&app);
    assert!(picker.hint.contains("/resume <ID>"), "{}", picker.hint);
    assert!(picker.hint.contains("Unavailable"), "{}", picker.hint);
    assert!(
        picker.empty.contains("Sessions need the Harness bridge"),
        "{}",
        picker.empty
    );
    assert!(picker.empty.contains("/resume <ID>"), "{}", picker.empty);
    assert!(
        !picker.empty.contains("Loading sessions"),
        "{}",
        picker.empty
    );

    app.apply(Update::Sessions(Err(
        "Harness bridge is not connected".into()
    )));
    let picker = sessions_active_picker(&app);
    assert!(picker.hint.contains("/resume <ID>"), "{}", picker.hint);
    assert!(
        picker.empty.contains("Reopen by exact ID"),
        "{}",
        picker.empty
    );
    assert!(!picker.empty.contains("Loading sessions"));

    // `/resume <id>` stays exact, preserving raw case and whitespace.
    let mut app = fresh_app();
    type_text(&mut app, "/resume  MiXeD  Case ");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("MiXeD  Case".into()))
    );
}

#[test]
fn cache_rate_formats_prompt_cache_share_without_overclaiming() {
    // No cache activity is not a 0% hit rate: providers that don't report
    // caching would otherwise look like total misses.
    assert_eq!(cache_rate(&cache_usage(1_000, 0, 0)), None);
    assert_eq!(cache_rate(&cache_usage(0, 0, 0)), None);
    // A reported cache write with no reads is a real 0% and stays visible.
    assert_eq!(cache_rate(&cache_usage(0, 0, 100)).as_deref(), Some("0.0%"));
    assert_eq!(cache_rate(&cache_usage(1, 1, 1)).as_deref(), Some("33.3%"));
    assert_eq!(
        cache_rate(&cache_usage(4, 996, 0)).as_deref(),
        Some("99.6%")
    );
    // Rounding never calls a miss 100%.
    assert_eq!(
        cache_rate(&cache_usage(4, 9996, 0)).as_deref(),
        Some("99.9%")
    );
    assert_eq!(
        cache_rate(&cache_usage(0, 1000, 0)).as_deref(),
        Some("100%")
    );
    // Output is not prompt input; cache writes are.
    assert_eq!(
        cache_rate(&SessionUsage {
            uncached_input: 50,
            cache_read: 900,
            cache_write: 50,
            output: 900_000,
        })
        .as_deref(),
        Some("90.0%")
    );
}

#[test]
fn cache_view_explains_activity_absence_and_cumulative_rate() {
    let view = cache_view(&cache_usage(50, 900, 50)).text();
    assert!(view.contains("Cache hit rate 90.0%"), "{view}");
    assert!(view.contains("Cache reads 900 tokens"), "{view}");
    assert!(view.contains("Cache writes 50 tokens"), "{view}");
    assert!(view.contains("Uncached input 50 tokens"), "{view}");
    assert!(
        view.contains("Cumulative provider-reported usage"),
        "{view}"
    );
    assert!(view.contains("cache reads ÷"), "{view}");
    assert!(
        view.contains("not context occupancy or cache warmth"),
        "{view}"
    );

    let no_cache = cache_view(&cache_usage(1_000, 0, 0)).text();
    assert!(
        no_cache.contains("Cache hit rate no cache activity reported"),
        "{no_cache}"
    );
    assert!(
        no_cache.contains("has not reported prompt-cache activity"),
        "{no_cache}"
    );

    let empty = cache_view(&SessionUsage::default()).text();
    assert!(empty.contains("Cache hit rate unavailable"), "{empty}");
    assert!(
        empty.contains("No prompt token usage has been recorded"),
        "{empty}"
    );

    assert!(
        cache_usage_unavailable()
            .text()
            .contains("unavailable · token usage is not exposed")
    );
}

#[test]
fn cache_picker_toggles_footer_and_dashboard_updates_live() {
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "s1".into(),
    });
    app.skills.read_live = Some(true);
    assert!(app.cache_meter, "the cache rate is on by default");
    app.apply(Update::Ready);
    app.context_meter = false;
    app.set_cache_sample(Some(cache_usage(50, 900, 50)));
    assert_eq!(app.cache_footer().as_deref(), Some("CH90.0%"));
    app.cache_meter = false;
    assert!(app.cache_footer().is_none());
    app.cache_meter = true;
    assert_eq!(
        app.cache_footer().as_deref(),
        Some("CH90.0%"),
        "toggling off retains the confirmed sample"
    );

    // `/cache` opens its picker locally; only its actions read or toggle.
    type_text(&mut app, "/cache");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.picker_kind(), Some(&PickerKind::Cache));
    assert!(app.info_for.is_empty());
    let Some(Modal::Picker { picker, .. }) = &app.modal else {
        panic!("the cache picker did not open");
    };
    assert_eq!(picker.items[0].label, "Toggle CH");
    assert_eq!(
        picker.items[0]
            .badge
            .as_ref()
            .map(|(text, _)| text.as_str()),
        Some("On")
    );
    assert_eq!(picker.items[1].label, "Dashboard");
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(app.modal.is_none());

    // Turning it off is local and suspends background reads.
    app.draft.clear();
    app.apply(Update::Bridge(true));
    app.session_live = true;
    type_text(&mut app, "/cache");
    press(&mut app, KeyCode::Enter);
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(!app.cache_meter);
    assert_eq!(app.toast.as_ref().unwrap().0, "Cache meter off");
    assert!(app.cache_footer().is_none());
    app.apply(Update::Usage {
        input: 100,
        output: 1,
        prompt_tokens: Some(100),
        route: Some("fixture/fixture".into()),
    });
    assert!(
        app.take_effects().is_empty(),
        "disabled cache meter must not read"
    );

    // Turning it back on requests the projection.
    app.draft.clear();
    type_text(&mut app, "/cache");
    press(&mut app, KeyCode::Enter);
    let request =
        match press(&mut app, KeyCode::Enter).expect("enabling the cache meter did not read") {
            Effect::Control(Control::SessionInfo {
                request_id,
                include_model: false,
            }) => request_id,
            other => panic!("unexpected {other:?}"),
        };
    assert!(app.cache_meter);
    finish_info(
        &mut app,
        request,
        SessionInfo {
            usage: Some(cache_usage(50, 900, 50)),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.cache_footer().as_deref(), Some("CH90.0%"));
    assert!(app.take_effects().is_empty());

    // The dashboard opens with cached rows and refreshes in place.
    app.toast = None;
    type_text(&mut app, "/cache");
    press(&mut app, KeyCode::Enter);
    app.draft.set("keep");
    press(&mut app, KeyCode::Down);
    let request =
        match press(&mut app, KeyCode::Enter).expect("opening the cache dashboard did not read") {
            Effect::Control(Control::SessionInfo {
                request_id,
                include_model: false,
            }) => request_id,
            other => panic!("unexpected {other:?}"),
        };
    let Some(Modal::Cache { view, .. }) = &app.modal else {
        panic!("the cache dashboard did not open");
    };
    assert!(
        view.text().contains("Cache hit rate 90.0%"),
        "{}",
        view.text()
    );
    assert!(view.text().contains("Refreshing cache…"), "{}", view.text());
    assert!(
        view.text().contains("Cache reads 900 tokens"),
        "{}",
        view.text()
    );
    assert!(
        view.text().contains("Cache writes 50 tokens"),
        "{}",
        view.text()
    );
    assert!(
        view.text().contains("Uncached input 50 tokens"),
        "{}",
        view.text()
    );
    finish_info(
        &mut app,
        request,
        SessionInfo {
            usage: Some(cache_usage(4, 996, 0)),
            ..SessionInfo::default()
        },
    );
    let Some(Modal::Cache { view, .. }) = &app.modal else {
        panic!("the cache dashboard closed after its refresh");
    };
    assert!(
        view.text().contains("Cache hit rate 99.6%"),
        "{}",
        view.text()
    );
    assert!(
        !view.text().contains("Refreshing cache…"),
        "{}",
        view.text()
    );
    assert_eq!(app.cache_footer().as_deref(), Some("CH99.6%"));

    // Each live response refreshes both the dashboard and the footer.
    app.apply(Update::Usage {
        input: 1_000,
        output: 12,
        prompt_tokens: Some(1_000),
        route: Some("fixture/fixture".into()),
    });
    let live = take_cache_read(&mut app);
    finish_info(
        &mut app,
        live,
        SessionInfo {
            usage: Some(cache_usage(0, 1_000, 0)),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.cache_footer().as_deref(), Some("CH100%"));
    let Some(Modal::Cache { view, .. }) = &app.modal else {
        panic!("the cache dashboard closed after live usage");
    };
    assert!(
        view.text().contains("Cache hit rate 100%"),
        "{}",
        view.text()
    );

    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
    assert_eq!(app.draft.text(), "keep");
}

#[test]
fn cache_piggybacks_on_context_reads_and_orders_live_generations() {
    let mut app = app();
    app.cache_meter = true;
    app.session_live = true;
    app.apply(Update::Bridge(true));
    // The context meter is on: one context read also fills the cache rate.
    let shared = take_cache_read(&mut app);
    finish_info(
        &mut app,
        shared,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(30_000),
            context_window: Some(100_000),
            usage: Some(cache_usage(50, 900, 50)),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~30%"));
    assert_eq!(app.cache_footer().as_deref(), Some("CH90.0%"));
    assert!(app.take_effects().is_empty());

    // A verified route refreshes cache usage on each response without a
    // context read.
    app.apply(Update::Usage {
        input: 1_000,
        output: 5,
        prompt_tokens: Some(1_000),
        route: Some("fixture/fixture".into()),
    });
    let live = take_cache_read(&mut app);
    finish_info(
        &mut app,
        live,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            usage: Some(cache_usage(4, 996, 0)),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.cache_footer().as_deref(), Some("CH99.6%"));
    assert!(app.take_effects().is_empty());

    // A newer context read supersedes an older cache read.
    app.context_meter = false;
    app.apply(Update::Usage {
        input: 500,
        output: 2,
        prompt_tokens: Some(500),
        route: Some("fixture/fixture".into()),
    });
    let stale = take_cache_read(&mut app);
    let Some(Effect::Control(Control::SessionInfo {
        request_id: context_read,
        include_model: true,
    })) = app.open_context_dashboard()
    else {
        panic!("context dashboard did not request a read");
    };
    finish_info(
        &mut app,
        stale,
        SessionInfo {
            usage: Some(cache_usage(0, 1_000, 0)),
            ..SessionInfo::default()
        },
    );
    assert_eq!(
        app.cache_footer().as_deref(),
        Some("CH99.6%"),
        "a superseded cache reply must not overwrite the sample"
    );
    finish_info(
        &mut app,
        context_read,
        SessionInfo {
            usage: Some(cache_usage(40, 960, 0)),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.cache_footer().as_deref(), Some("CH96.0%"));
    press(&mut app, KeyCode::Esc);
}

#[test]
fn cache_dashboard_updates_live_with_the_footer_rate_off() {
    let mut app = app();
    app.cache_meter = false;
    app.context_meter = false;
    app.apply(Update::Bridge(true));
    app.session_live = true;
    assert!(app.take_effects().is_empty(), "off meter must not read");

    // `/cache` takes no arguments, matching `/context`.
    app.draft.set("/cache on");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.toast.as_ref().unwrap().0, "Usage: /cache");
    assert_eq!(app.draft.text(), "/cache on");
    assert!(app.modal.is_none());
    app.draft.clear();

    // The dashboard still reads when the footer rate is off.
    type_text(&mut app, "/cache");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Down);
    let request = match press(&mut app, KeyCode::Enter)
        .expect("the dashboard must read with the footer rate off")
    {
        Effect::Control(Control::SessionInfo {
            request_id,
            include_model: false,
        }) => request_id,
        other => panic!("unexpected {other:?}"),
    };
    let Some(Modal::Cache { view, .. }) = &app.modal else {
        panic!("the cache dashboard did not open");
    };
    assert!(
        view.text().contains("Reading cache usage from Harness…"),
        "{}",
        view.text()
    );
    finish_info(
        &mut app,
        request,
        SessionInfo {
            usage: Some(cache_usage(50, 900, 50)),
            ..SessionInfo::default()
        },
    );
    assert!(app.cache_footer().is_none());
    assert!(app.modal.as_ref().is_some_and(
            |modal| matches!(modal, Modal::Cache { view, .. } if view.text().contains("Cache hit rate 90.0%"))
        ));

    // Live responses keep the open dashboard current even while the
    // footer toggle stays off.
    app.apply(Update::Usage {
        input: 500,
        output: 2,
        prompt_tokens: Some(500),
        route: Some("fixture/fixture".into()),
    });
    let live = take_cache_read(&mut app);
    finish_info(
        &mut app,
        live,
        SessionInfo {
            usage: Some(cache_usage(4, 996, 0)),
            ..SessionInfo::default()
        },
    );
    let Some(Modal::Cache { view, .. }) = &app.modal else {
        panic!("the cache dashboard closed after live usage");
    };
    assert!(
        view.text().contains("Cache hit rate 99.6%"),
        "{}",
        view.text()
    );
    assert!(app.cache_footer().is_none());

    // Settlement requests another projection even without a new usage
    // event, and updates the open dashboard in place.
    app.apply(Update::Settled { error: None });
    let settled = take_cache_read(&mut app);
    finish_info(
        &mut app,
        settled,
        SessionInfo {
            usage: Some(cache_usage(0, 1_000, 0)),
            ..SessionInfo::default()
        },
    );
    let Some(Modal::Cache { view, .. }) = &app.modal else {
        panic!("the cache dashboard closed after settlement");
    };
    assert!(
        view.text().contains("Cache hit rate 100%"),
        "{}",
        view.text()
    );
    assert!(app.cache_footer().is_none());
    press(&mut app, KeyCode::Esc);

    // Without the bridge the dashboard opens in an explicit unavailable
    // state and makes no request.
    let mut offline = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "s1".into(),
    });
    offline.apply(Update::Ready);
    offline.context_meter = false;
    type_text(&mut offline, "/cache");
    press(&mut offline, KeyCode::Enter);
    press(&mut offline, KeyCode::Down);
    assert_eq!(press(&mut offline, KeyCode::Enter), None);
    let Some(Modal::Cache { view, .. }) = &offline.modal else {
        panic!("the offline cache dashboard did not open");
    };
    assert!(
        view.text()
            .contains("unavailable · Harness bridge is not connected."),
        "{}",
        view.text()
    );
}

#[test]
fn settlement_coalesces_cache_with_a_pending_context_read() {
    let mut app = app();
    app.cache_meter = true;
    app.session_live = true;
    app.apply(Update::Bridge(true));
    let context_read = take_cache_read(&mut app);
    app.apply(Update::Settled { error: None });
    assert!(
        app.take_effects().is_empty(),
        "a pending context read already carries the cache projection"
    );
    assert!(app.context_refresh_after);
    finish_info(
        &mut app,
        context_read,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(20_000),
            context_window: Some(100_000),
            usage: Some(cache_usage(50, 900, 50)),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.cache_footer().as_deref(), Some("CH90.0%"));
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~20%"));

    let follow_up = take_cache_read(&mut app);
    finish_info(
        &mut app,
        follow_up,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(20_000),
            context_window: Some(100_000),
            usage: Some(cache_usage(4, 996, 0)),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.cache_footer().as_deref(), Some("CH99.6%"));
    assert!(app.take_effects().is_empty());
}

#[test]
fn shared_context_read_failure_resolves_an_open_cache_dashboard() {
    let mut app = app();
    app.cache_meter = true;
    app.session_live = true;
    app.apply(Update::Bridge(true));
    let initial = take_cache_read(&mut app);
    finish_info(
        &mut app,
        initial,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(20_000),
            context_window: Some(100_000),
            usage: Some(cache_usage(40, 960, 0)),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.cache_footer().as_deref(), Some("CH96.0%"));

    type_text(&mut app, "/cache");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Down);
    let dashboard_read = match press(&mut app, KeyCode::Enter)
        .expect("the dashboard did not request its projection")
    {
        Effect::Control(Control::SessionInfo {
            request_id,
            include_model: false,
        }) => request_id,
        other => panic!("unexpected {other:?}"),
    };

    // Settlement starts a context read that becomes the newest cache
    // generation while the dashboard's own read is still pending.
    app.apply(Update::Settled { error: None });
    let context_read = take_cache_read(&mut app);
    app.apply(Update::SessionInfo {
        request_id: context_read,
        result: Err("projection timed out".into()),
    });
    let Some(Modal::Cache { view, .. }) = &app.modal else {
        panic!("the cache dashboard closed after a failed refresh");
    };
    assert!(
        view.text().contains("Cache hit rate 96.0%"),
        "{}",
        view.text()
    );
    assert!(
        view.text()
            .contains("Refresh failed · projection timed out · showing the last sample."),
        "{}",
        view.text()
    );
    assert_eq!(app.cache_footer().as_deref(), Some("CH96.0%"));
    assert!(app.take_effects().is_empty());

    // The older dashboard reply no longer owns the cache generation.
    finish_info(
        &mut app,
        dashboard_read,
        SessionInfo {
            usage: Some(cache_usage(0, 1_000, 0)),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.cache_footer().as_deref(), Some("CH96.0%"));
    assert!(app.take_effects().is_empty());
}

#[test]
fn cache_dashboard_reads_when_opened_during_replay() {
    let mut app = app();
    app.cache_meter = true;
    app.context_meter = false;
    app.apply(Update::Bridge(true));
    app.apply(Update::HistoryStart);

    type_text(&mut app, "/cache");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Down);
    let request = match press(&mut app, KeyCode::Enter)
        .expect("the dashboard must read while opened during replay")
    {
        Effect::Control(Control::SessionInfo {
            request_id,
            include_model: false,
        }) => request_id,
        other => panic!("unexpected {other:?}"),
    };
    finish_info(
        &mut app,
        request,
        SessionInfo {
            usage: Some(cache_usage(500, 500, 0)),
            ..SessionInfo::default()
        },
    );
    let Some(Modal::Cache { view, .. }) = &app.modal else {
        panic!("the cache dashboard closed during replay");
    };
    assert!(
        view.text().contains("Cache hit rate 50.0%"),
        "{}",
        view.text()
    );
    assert_eq!(app.cache_footer().as_deref(), Some("CH50.0%"));
}

#[test]
fn disabling_cache_meter_retains_a_pending_reply_without_a_follow_up() {
    let mut app = app();
    app.cache_meter = true;
    app.context_meter = false;
    app.session_live = true;
    app.apply(Update::Bridge(true));
    let pending = take_cache_read(&mut app);

    type_text(&mut app, "/cache");
    press(&mut app, KeyCode::Enter);
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(!app.cache_meter);
    assert!(app.take_effects().is_empty());
    finish_info(
        &mut app,
        pending,
        SessionInfo {
            usage: Some(cache_usage(0, 1_000, 0)),
            ..SessionInfo::default()
        },
    );
    assert!(app.cache_footer().is_none());
    assert!(
        app.take_effects().is_empty(),
        "a disabled cache meter must not schedule a follow-up read"
    );

    // Re-enabling shows the retained sample immediately and refreshes.
    type_text(&mut app, "/cache");
    press(&mut app, KeyCode::Enter);
    let refresh = match press(&mut app, KeyCode::Enter).expect("re-enabling did not read") {
        Effect::Control(Control::SessionInfo {
            request_id,
            include_model: false,
        }) => request_id,
        other => panic!("unexpected {other:?}"),
    };
    assert!(app.cache_meter);
    assert_eq!(app.cache_footer().as_deref(), Some("CH100%"));
    finish_info(
        &mut app,
        refresh,
        SessionInfo {
            usage: Some(cache_usage(0, 1_000, 0)),
            ..SessionInfo::default()
        },
    );
    assert!(app.take_effects().is_empty());
}

#[test]
fn failed_cache_refresh_keeps_the_last_sample_and_session_switch_ignores_late_replies() {
    let mut app = app();
    app.cache_meter = true;
    app.context_meter = false;
    app.session_live = true;
    app.apply(Update::Bridge(true));
    let initial = take_cache_read(&mut app);
    finish_info(
        &mut app,
        initial,
        SessionInfo {
            usage: Some(cache_usage(40, 960, 0)),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.cache_footer().as_deref(), Some("CH96.0%"));

    // A failed background refresh leaves the confirmed footer sample.
    app.apply(Update::Usage {
        input: 100,
        output: 1,
        prompt_tokens: Some(100),
        route: Some("fixture/fixture".into()),
    });
    let failed = take_cache_read(&mut app);
    app.apply(Update::SessionInfo {
        request_id: failed,
        result: Err("projection timed out".into()),
    });
    assert_eq!(app.cache_footer().as_deref(), Some("CH96.0%"));
    assert!(app.take_effects().is_empty());

    // The dashboard reports refresh failure over its last cached rows.
    type_text(&mut app, "/cache");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Down);
    let dashboard = match press(&mut app, KeyCode::Enter).expect("cache dashboard read") {
        Effect::Control(Control::SessionInfo {
            request_id,
            include_model: false,
        }) => request_id,
        other => panic!("unexpected {other:?}"),
    };
    app.apply(Update::SessionInfo {
        request_id: dashboard,
        result: Err("projection timed out".into()),
    });
    let Some(Modal::Cache { view, .. }) = &app.modal else {
        panic!("the cache dashboard closed on failure");
    };
    assert!(
        view.text().contains("Cache hit rate 96.0%"),
        "{}",
        view.text()
    );
    assert!(
        view.text()
            .contains("Refresh failed · projection timed out · showing the last sample."),
        "{}",
        view.text()
    );
    assert_eq!(app.cache_footer().as_deref(), Some("CH96.0%"));

    // A successful reply without a usage projection is unavailable, not 0%.
    press(&mut app, KeyCode::Esc);
    app.apply(Update::Usage {
        input: 100,
        output: 1,
        prompt_tokens: Some(100),
        route: Some("fixture/fixture".into()),
    });
    let unavailable = take_cache_read(&mut app);
    finish_info(&mut app, unavailable, SessionInfo::default());
    assert!(app.cache_footer().is_none());

    // Switching sessions clears state and discards a late reply.
    app.apply(Update::Usage {
        input: 100,
        output: 1,
        prompt_tokens: Some(100),
        route: Some("fixture/fixture".into()),
    });
    let late = take_cache_read(&mut app);
    app.apply(Update::SessionChanged {
        session: "s2".into(),
        resumed: true,
    });
    assert!(app.cache_footer().is_none());
    finish_info(
        &mut app,
        late,
        SessionInfo {
            usage: Some(cache_usage(0, 1_000, 0)),
            ..SessionInfo::default()
        },
    );
    assert!(app.cache_footer().is_none());
}

#[test]
fn context_meter_uses_projection_and_compacts_in_the_footer() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Usage {
        input: 999_000,
        output: 999_000,
        prompt_tokens: None,
        route: None,
    });
    assert!(
        app.context_footer(120).is_none(),
        "cumulative usage is not occupancy"
    );

    // The picker and Toggle meter are local; only Dashboard reads.
    type_text(&mut app, "/context");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.picker_kind(), Some(&PickerKind::Context));
    assert!(app.info_for.is_empty());
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(app.modal.is_none());

    let request = request_context_dashboard(&mut app);
    app.draft.set("keep");
    let Some(Modal::Context { view: ctx, .. }) = &app.modal else {
        panic!("Dashboard did not open");
    };
    assert!(
        ctx.text().contains("Reading context from Harness…"),
        "{}",
        ctx.text()
    );
    finish_info(
        &mut app,
        request,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(709_000),
            measured: Some(709_000),
            context_window: Some(1_000_000),
            system_tokens: Some(1_200),
            tools_tokens: Some(7_400),
            message_tokens: Some(683_800),
            ..SessionInfo::default()
        },
    );
    let Some(Modal::Context { view: ctx, .. }) = &app.modal else {
        panic!("Dashboard did not stay open");
    };
    assert!(
        ctx.text().contains("709.0k of 1.00M (70%)"),
        "{}",
        ctx.text()
    );
    assert!(
        ctx.text().contains("Last measured prompt 709.0k tokens"),
        "{}",
        ctx.text()
    );
    assert!(
        ctx.text().contains("Approximate composition"),
        "{}",
        ctx.text()
    );
    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
    assert_eq!(app.draft.text(), "keep");

    assert_eq!(app.context_footer(59), None);
    assert_eq!(app.context_footer(60).as_deref(), Some("ctx ~70%"));
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~70%"));
    let wide = app.context_footer(100).unwrap();
    assert!(wide.contains("━━━━━━━━━━━━━━━─────"), "{wide}");
    assert!(wide.contains("709.0k of 1.00M (70%)"), "{wide}");

    // Toggle off is local and immediate; toggling on asks for a refresh.
    app.draft.clear();
    type_text(&mut app, "/context");
    press(&mut app, KeyCode::Enter);
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(!app.context_meter);
    assert!(app.context_footer(120).is_none());

    app.session_live = true;
    app.draft.clear();
    type_text(&mut app, "/context");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::SessionInfo {
            include_model: false,
            ..
        }))
    ));
    assert!(app.context_meter);
}

#[test]
fn cached_context_dashboard_shows_refreshing_status_on_the_first_frame() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = app();
    let read = resume_ready(&mut app);
    finish_info(
        &mut app,
        read,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(709_000),
            measured: Some(709_000),
            context_window: Some(1_000_000),
            model_window: Some(2_000_000),
            system_tokens: Some(1_200),
            tools_tokens: Some(7_400),
            message_tokens: Some(683_800),
            ..SessionInfo::default()
        },
    );
    app.take_effects();
    app.toast = None;
    let request = request_context_dashboard(&mut app);
    // At 80x10 the four cached rows overflow the body; the refresh status
    // must still be visible on the first frame above them.
    let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
    terminal
        .draw(|frame| crate::view::render(&mut app, frame))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let frame: String = (0..10)
        .map(|y| {
            (0..80)
                .map(|x| buffer[(x, y)].symbol().to_owned())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(frame.contains("Refreshing context…"), "{frame}");
    assert!(frame.contains("709.0k of 1.00M (70%)"), "{frame}");
    let Some(Modal::Context { view, .. }) = &app.modal else {
        panic!("Dashboard did not open");
    };
    assert!(
        view.text().contains("Refreshing context…"),
        "{}",
        view.text()
    );

    finish_info(&mut app, request, occupancy("fixture/fixture", 60_000));
    let Some(Modal::Context { view, .. }) = &app.modal else {
        panic!("Dashboard closed after refresh");
    };
    assert!(
        view.text().contains("60.0k of 100.0k (60%)"),
        "{}",
        view.text()
    );
    assert!(
        !view.text().contains("Refreshing context…"),
        "{}",
        view.text()
    );
}

/// A reopened session's route, read once it is ready, replaces
/// the launch route on display without announcing a switch, and the
/// context meter recovers instead of rejecting every read as stale.
#[test]
fn resumed_route_correction_updates_the_footer_silently() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.take_effects();
    app.apply(Update::SessionChanged {
        session: "old".into(),
        resumed: true,
    });
    app.take_effects();
    app.apply(Update::Ready);
    let Some(Effect::Control(Control::SessionInfo {
        request_id: launch_read,
        ..
    })) = app.take_effects().pop()
    else {
        panic!("Ready did not read the context projection");
    };
    assert_eq!(app.info.model, "fixture/fixture");
    let resumed = |projected| SessionInfo {
        route: Some("deepseek/v4".into()),
        projected: Some(projected),
        context_window: Some(100_000),
        ..SessionInfo::default()
    };
    // Before the correction, the session's own projection looks stale.
    finish_info(&mut app, launch_read, resumed(10_000));
    assert_eq!(app.context_footer(80), None);

    app.toast = None;
    app.apply(Update::RouteCorrected {
        route: "deepseek/v4".into(),
        effort: Some("high".into()),
    });
    assert_eq!(app.info.model, "deepseek/v4");
    assert_eq!(app.effort.as_deref(), Some("high"));
    assert!(app.toast.is_none(), "{:?}", app.toast);
    assert!(app.context_verified, "recorded occupancy stays valid");
    let Some(Effect::Control(Control::SessionInfo { request_id, .. })) = app.take_effects().pop()
    else {
        panic!("the correction did not refresh the context meter");
    };
    finish_info(&mut app, request_id, resumed(40_000));
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~40%"));

    // An agreeing read changes nothing and reads nothing.
    app.apply(Update::RouteCorrected {
        route: "deepseek/v4".into(),
        effort: Some("high".into()),
    });
    assert!(app.take_effects().is_empty());
    assert!(app.toast.is_none());
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~40%"));
}

/// Resumes `old` with the bridge and returns the `Ready` context read.
fn resume_ready(app: &mut App) -> u64 {
    app.apply(Update::Bridge(true));
    app.apply(Update::SessionChanged {
        session: "old".into(),
        resumed: true,
    });
    app.take_effects();
    app.apply(Update::Ready);
    let Some(Effect::Control(Control::SessionInfo { request_id, .. })) = app
        .take_effects()
        .into_iter()
        .find(|effect| matches!(effect, Effect::Control(Control::SessionInfo { .. })))
    else {
        panic!("Ready did not read the context projection");
    };
    request_id
}

fn occupancy(route: &str, projected: u64) -> SessionInfo {
    SessionInfo {
        route: Some(route.into()),
        projected: Some(projected),
        context_window: Some(100_000),
        ..SessionInfo::default()
    }
}

#[test]
fn resumed_route_correction_keeps_reads_and_occupancy() {
    let mut app = app();
    let ready_read = resume_ready(&mut app);
    app.toast = None;
    // The correction lands while the Ready read is in flight: that read
    // is for this session and now matches, so it is kept, and one more
    // read is scheduled after it rather than wiping anything.
    app.apply(Update::RouteCorrected {
        route: "deepseek/v4".into(),
        effort: None,
    });
    assert!(app.toast.is_none(), "{:?}", app.toast);
    assert!(
        app.take_effects().is_empty(),
        "the in-flight read is reused"
    );
    finish_info(&mut app, ready_read, occupancy("deepseek/v4", 25_000));
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~25%"));
    assert!(
        matches!(
            app.take_effects().pop(),
            Some(Effect::Control(Control::SessionInfo { .. }))
        ),
        "the marked refresh did not follow"
    );
    // While that re-read is outstanding the sample stays on display.
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~25%"));

    // With a sample and an open dashboard, a correction keeps both and
    // only marks a refresh.
    let mut app = app_with_sample();
    let dashboard = request_context_dashboard(&mut app);
    app.apply(Update::RouteCorrected {
        route: "other/route".into(),
        effort: None,
    });
    assert!(matches!(app.modal, Some(Modal::Context { .. })));
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~30%"));
    assert!(app.info_for.contains_key(&dashboard));
    assert!(app.context_refresh_after);
    assert!(app.toast.is_none(), "{:?}", app.toast);
}

#[test]
fn route_correction_rereads_an_open_dashboard_with_the_meter_off() {
    let mut app = app_with_sample();
    app.context_meter = false;
    let first = request_context_dashboard(&mut app);
    finish_info(&mut app, first, occupancy("fixture/fixture", 30_000));
    app.take_effects();
    app.apply(Update::RouteCorrected {
        route: "deepseek/v4".into(),
        effort: None,
    });
    assert!(app.toast.is_none(), "{:?}", app.toast);
    assert!(matches!(app.modal, Some(Modal::Context { .. })));
    let effects = app.take_effects();
    let [Effect::Control(Control::SessionInfo { request_id, .. })] = effects.as_slice() else {
        panic!("expected one dashboard re-read, got {effects:?}");
    };
    finish_info(&mut app, *request_id, occupancy("deepseek/v4", 60_000));
    let Some(Modal::Context { view: ctx, .. }) = &app.modal else {
        panic!("the dashboard closed");
    };
    assert!(
        ctx.text().contains("60.0k of 100.0k (60%)"),
        "{}",
        ctx.text()
    );
    assert!(app.take_effects().is_empty(), "the meter is off");
}

fn app_with_sample() -> App {
    let mut app = app();
    let read = resume_ready(&mut app);
    finish_info(&mut app, read, occupancy("fixture/fixture", 30_000));
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~30%"));
    app.take_effects();
    app.toast = None;
    app
}

fn open_efforts(app: &mut App, route: &str) {
    let request = request_info(app, "/reasoning");
    finish_info(
        app,
        request,
        SessionInfo {
            route: Some(route.into()),
            efforts: vec![
                ("low".into(), "Low".into(), String::new()),
                ("high".into(), "High".into(), String::new()),
            ],
            default_effort: Some("low".into()),
            model_resolved: true,
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.picker_kind(), Some(&PickerKind::Efforts));
}

fn effort_badges(app: &App) -> Vec<(String, Option<String>)> {
    let Some(Modal::Picker { picker, .. }) = &app.modal else {
        panic!("no picker");
    };
    picker
        .items
        .iter()
        .map(|item| (item.value.clone(), item.badge.clone().map(|(text, _)| text)))
        .collect()
}

#[test]
fn effort_only_correction_moves_the_open_pickers_badge_silently() {
    let mut app = app_with_sample();
    app.skills.read_live = Some(true);
    open_efforts(&mut app, "fixture/fixture");
    assert_eq!(
        effort_badges(&app),
        [
            ("low".into(), Some("default".into())),
            ("high".into(), None),
            ("default".into(), Some("current".into())),
        ]
    );
    app.apply(Update::RouteCorrected {
        route: "fixture/fixture".into(),
        effort: Some("high".into()),
    });
    assert_eq!(app.effort.as_deref(), Some("high"));
    assert!(app.toast.is_none(), "{:?}", app.toast);
    assert_eq!(app.picker_kind(), Some(&PickerKind::Efforts));
    assert_eq!(
        effort_badges(&app),
        [
            ("low".into(), Some("default".into())),
            ("high".into(), Some("current".into())),
            ("default".into(), None),
        ]
    );
    assert!(app.take_effects().is_empty(), "same route: nothing to read");
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~30%"));
}

#[test]
fn route_correction_refreshes_the_open_reasoning_picker_in_place() {
    let mut app = app_with_sample();
    open_efforts(&mut app, "fixture/fixture");
    app.apply(Update::RouteCorrected {
        route: "deepseek/v4".into(),
        effort: Some("max".into()),
    });
    assert!(app.toast.is_none(), "{:?}", app.toast);
    assert_eq!(app.picker_kind(), Some(&PickerKind::Efforts));
    let refresh = app
        .take_effects()
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Control(Control::SessionInfo {
                request_id,
                include_model: true,
            }) => Some(request_id),
            _ => None,
        })
        .expect("the picker's rows are re-read for the corrected route");
    finish_info(
        &mut app,
        refresh,
        SessionInfo {
            route: Some("deepseek/v4".into()),
            efforts: vec![("max".into(), "Max".into(), String::new())],
            model_resolved: true,
            ..SessionInfo::default()
        },
    );
    assert_eq!(
        effort_badges(&app),
        [
            ("max".into(), Some("current".into())),
            ("default".into(), None),
        ]
    );
    assert!(app.toast.is_none());
    // A refresh landing after the picker closed opens nothing.
    let late = app.ask_info(InfoFor::ReasoningRefresh);
    let Some(Effect::Control(Control::SessionInfo { request_id, .. })) = late else {
        panic!("no refresh read");
    };
    press(&mut app, KeyCode::Esc);
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("deepseek/v4".into()),
            efforts: vec![("max".into(), "Max".into(), String::new())],
            ..SessionInfo::default()
        },
    );
    assert!(app.modal.is_none());
}

#[test]
fn search_hit_resume_is_corrected_without_disturbing_its_navigation() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::SessionChanged {
        session: "old".into(),
        resumed: true,
    });
    app.pending_search_navigation = Some(("old".into(), 42));
    app.take_effects();
    app.apply(Update::Ready);
    let effects = app.take_effects();
    assert!(app.pending_search_navigation.is_none());
    assert!(matches!(app.modal, Some(Modal::Review(_))), "{effects:?}");
    app.toast = None;
    app.apply(Update::RouteCorrected {
        route: "deepseek/v4".into(),
        effort: Some("high".into()),
    });
    assert_eq!(app.info.model, "deepseek/v4");
    assert!(matches!(app.modal, Some(Modal::Review(_))));
    assert!(app.toast.is_none(), "{:?}", app.toast);
}

#[test]
fn context_refresh_is_change_driven_and_drops_stale_routes() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    // A fresh session that has never run a turn must not be materialized
    // by a startup context read.
    assert!(app.take_effects().is_empty());
    app.apply(Update::TurnStarted);
    app.apply(Update::Settled { error: None });
    let Some(Effect::Control(Control::SessionInfo {
        request_id,
        include_model: false,
    })) = app.take_effects().pop()
    else {
        panic!("settlement did not request the context projection");
    };

    // Settlement and compaction during that read are not lost; they
    // schedule one more read after the current result.
    app.apply(Update::Settled { error: None });
    assert!(app.take_effects().is_empty());
    app.apply(Update::Compaction(Compaction::Ended {
        id: "a".into(),
        outcome: CompactionOutcome::Succeeded,
    }));
    assert_eq!(texts(&app).last().unwrap(), "notice:✓ Context compacted");
    assert!(app.take_effects().is_empty());
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(20_000),
            context_window: Some(100_000),
            ..SessionInfo::default()
        },
    );
    let Some(Effect::Control(Control::SessionInfo { request_id, .. })) = app.take_effects().pop()
    else {
        panic!("pending refresh was lost");
    };
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(30_000),
            context_window: Some(100_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~30%"));

    // A manual Dashboard read supersedes an older in-flight background
    // read; the older result must not overwrite the newer sample.
    app.apply(Update::Settled { error: None });
    let old_request = match app.take_effects().pop() {
        Some(Effect::Control(Control::SessionInfo { request_id, .. })) => request_id,
        other => panic!("unexpected {other:?}"),
    };
    app.apply(Update::TurnStarted);
    let new_request = request_context_dashboard(&mut app);
    finish_info(
        &mut app,
        old_request,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(90_000),
            context_window: Some(100_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~30%"));
    finish_info(
        &mut app,
        new_request,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(50_000),
            context_window: Some(100_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~50%"));
    press(&mut app, KeyCode::Esc);

    // A live model switch retires the old read, closes the dashboard, and
    // starts no new read: until the new route's own request is recorded,
    // any reply still carries the previous route's capacity.
    app.apply(Update::Settled { error: None });
    let old_request = match app.take_effects().pop() {
        Some(Effect::Control(Control::SessionInfo { request_id, .. })) => request_id,
        other => panic!("unexpected {other:?}"),
    };
    request_context_dashboard(&mut app);
    app.draft.set("keep");
    app.apply(Update::Model("fixture/other".into()));
    assert!(app.modal.is_none(), "stale dashboard must close");
    assert!(app.context_footer(80).is_none());
    assert!(
        app.take_effects().is_empty(),
        "an unverified read would only return the retired pair"
    );
    // The old read is retired, so its late reply cannot win.
    finish_info(
        &mut app,
        old_request,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(80_000),
            context_window: Some(100_000),
            ..SessionInfo::default()
        },
    );
    assert!(app.context_footer(80).is_none());

    // The dashboard still shows the independent observations, marked as
    // predating the selected route, but cannot feed the footer.
    app.draft.clear();
    let stale = request_context_dashboard(&mut app);
    finish_info(
        &mut app,
        stale,
        SessionInfo {
            route: Some("fixture/other".into()),
            projected: Some(50_000),
            context_window: Some(100_000),
            model_window: Some(200_000),
            ..SessionInfo::default()
        },
    );
    assert!(app.context_footer(80).is_none());
    let Some(Modal::Context { view: ctx, .. }) = &app.modal else {
        panic!("the dashboard must stay visible");
    };
    assert!(
        ctx.text().contains("Selected model window 200.0k"),
        "{}",
        ctx.text()
    );
    assert!(ctx.text().contains("not yet verified"), "{}", ctx.text());
    press(&mut app, KeyCode::Esc);

    // A normal turn on the selected route establishes a fresh sample.
    let request_id = request_meter_after_turn(&mut app);
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("fixture/other".into()),
            projected: Some(50_000),
            context_window: Some(100_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~50%"));
    assert!(app.modal.is_none());
}

#[test]
fn stale_route_capacity_after_a_model_switch_never_restores_the_meter() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    let sample = request_meter_after_turn(&mut app);
    finish_info(
        &mut app,
        sample,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(90_000),
            context_window: Some(200_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~45%"));

    app.apply(Update::Model("fixture/large".into()));
    assert!(app.context_footer(80).is_none());
    assert!(
        app.take_effects().is_empty(),
        "a read now can only return the retired route's pair"
    );

    // The pinned Harness reply after selection: the current route with the
    // previous route's recorded capacity and projected pressure.
    let stale = request_context_dashboard(&mut app);
    finish_info(
        &mut app,
        stale,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(90_000),
            context_window: Some(200_000),
            model_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert!(app.context_footer(80).is_none());
    let Some(Modal::Context { view: ctx, .. }) = &app.modal else {
        panic!("the dashboard must stay visible");
    };
    assert!(
        ctx.text().contains("90.0k of 200.0k (45%)"),
        "{}",
        ctx.text()
    );
    assert!(
        ctx.text().contains("Selected model window 1.00M"),
        "{}",
        ctx.text()
    );
    assert!(ctx.text().contains("not yet verified"), "{}", ctx.text());
    press(&mut app, KeyCode::Esc);

    // A normal turn on the selected route establishes a fresh sample.
    let fresh = request_meter_after_turn(&mut app);
    finish_info(
        &mut app,
        fresh,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(150_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~15%"));
}

#[test]
fn smaller_capacity_transition_also_waits_for_a_fresh_sample() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    let sample = request_meter_after_turn(&mut app);
    finish_info(
        &mut app,
        sample,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(500_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~50%"));

    app.apply(Update::Model("fixture/small".into()));
    assert!(app.context_footer(80).is_none());
    assert!(app.take_effects().is_empty());

    let stale = request_context_dashboard(&mut app);
    finish_info(
        &mut app,
        stale,
        SessionInfo {
            route: Some("fixture/small".into()),
            projected: Some(500_000),
            context_window: Some(1_000_000),
            model_window: Some(200_000),
            ..SessionInfo::default()
        },
    );
    assert!(app.context_footer(80).is_none());
    let Some(Modal::Context { view: ctx, .. }) = &app.modal else {
        panic!("the dashboard must stay visible");
    };
    assert!(
        ctx.text().contains("500.0k of 1.00M (50%)"),
        "{}",
        ctx.text()
    );
    assert!(
        ctx.text().contains("Selected model window 200.0k"),
        "{}",
        ctx.text()
    );
    assert!(ctx.text().contains("not yet verified"), "{}", ctx.text());
    press(&mut app, KeyCode::Esc);

    // A turn that ends with a problem did not establish a fresh sample.
    app.apply(Update::TurnStarted);
    app.apply(Update::TurnEnded {
        problem: Some("Interrupted.".into()),
    });
    app.apply(Update::Settled { error: None });
    assert!(app.take_effects().is_empty());
    assert!(app.context_footer(80).is_none());

    let fresh = request_meter_after_turn(&mut app);
    finish_info(
        &mut app,
        fresh,
        SessionInfo {
            route: Some("fixture/small".into()),
            projected: Some(40_000),
            context_window: Some(200_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~20%"));
}

#[test]
fn an_unverified_read_in_flight_cannot_restore_the_meter() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    let sample = request_meter_after_turn(&mut app);
    finish_info(
        &mut app,
        sample,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(90_000),
            context_window: Some(200_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~45%"));

    app.apply(Update::Model("fixture/large".into()));
    assert!(app.take_effects().is_empty());

    // Opened while unverified, so this reply is not proof for the route.
    let dashboard = request_context_dashboard(&mut app);

    // The turn completes while that read is still in flight; its
    // settlement refresh queues behind the open read.
    app.apply(Update::TurnStarted);
    app.apply(Update::Reply("done".into()));
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Settled { error: None });
    assert!(app.take_effects().is_empty());

    finish_info(
        &mut app,
        dashboard,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(150_000),
            context_window: Some(1_000_000),
            model_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert!(app.context_footer(80).is_none());
    let Some(Modal::Context { view: ctx, .. }) = &app.modal else {
        panic!("the dashboard must stay visible");
    };
    assert!(ctx.text().contains("not yet verified"), "{}", ctx.text());

    // The queued settlement read was not lost behind the stale reply.
    let Some(Effect::Control(Control::SessionInfo { request_id, .. })) = app.take_effects().pop()
    else {
        panic!("the queued meter read was lost");
    };
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(160_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~16%"));
}

#[test]
fn a_turn_started_before_the_model_change_cannot_verify_the_new_route() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::TurnStarted);
    app.apply(Update::Model("fixture/large".into()));
    assert!(app.context_footer(80).is_none());
    assert!(app.take_effects().is_empty());

    // The old turn's usage and normal settlement belong to the old route.
    // Even a sample naming the new route cannot count for a turn that
    // started before the selection changed.
    app.apply(prompt_usage("fixture/fixture", 1_000, 10));
    assert!(app.take_effects().is_empty());
    app.apply(prompt_usage("fixture/large", 1_000, 10));
    assert!(app.take_effects().is_empty());
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Settled { error: None });
    assert!(app.take_effects().is_empty());
    assert!(app.context_footer(80).is_none());

    // Only the next live turn's usage can verify the new route.
    app.apply(Update::TurnStarted);
    app.apply(prompt_usage("fixture/large", 1_000, 10));
    let fresh = take_meter_read(&mut app);
    finish_info(
        &mut app,
        fresh,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(200_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~20%"));
}

#[test]
fn first_usage_after_a_model_switch_restores_the_meter_before_turn_end() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    let sample = request_meter_after_turn(&mut app);
    finish_info(
        &mut app,
        sample,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(90_000),
            context_window: Some(200_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~45%"));

    app.apply(Update::Model("fixture/large".into()));
    assert!(app.context_footer(80).is_none());
    assert!(app.take_effects().is_empty());

    app.apply(Update::TurnStarted);
    assert!(app.busy(), "the turn is running");
    app.apply(prompt_usage("fixture/large", 40_000, 100));
    let usage_read = take_meter_read(&mut app);
    assert!(
        app.take_effects().is_empty(),
        "the first usage must request exactly one read"
    );
    assert!(app.busy(), "the read is issued while the turn is running");
    finish_info(
        &mut app,
        usage_read,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(150_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~15%"));
    assert!(
        app.busy(),
        "the meter is restored before the turn completes"
    );

    // The ordinary settlement refresh still captures the final surface.
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Settled { error: None });
    let settlement = take_meter_read(&mut app);
    finish_info(
        &mut app,
        settlement,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(160_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~16%"));
}

#[test]
fn additional_usage_in_the_same_turn_requests_no_more_reads() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Model("fixture/large".into()));
    assert!(app.take_effects().is_empty());
    app.apply(Update::TurnStarted);
    app.apply(prompt_usage("fixture/large", 1_000, 10));
    let read = take_meter_read(&mut app);
    assert!(app.take_effects().is_empty());

    // Later assistant messages and their usage are already covered by the
    // first read; they must not issue further reads or re-open the route.
    app.apply(prompt_usage("fixture/large", 2_000, 20));
    app.apply(Update::Reply("more".into()));
    app.apply(Update::ToolResult {
        id: "tool".into(),
        output: "ok".into(),
        error: false,
        diffs: None,
    });
    app.apply(prompt_usage("fixture/large", 3_000, 30));
    assert!(app.take_effects().is_empty());
    finish_info(
        &mut app,
        read,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(50_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~5%"));
}

#[test]
fn providers_without_usage_recover_at_turn_completion() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Model("fixture/large".into()));
    assert!(app.take_effects().is_empty());
    app.apply(Update::TurnStarted);
    // The provider reported no usage sample, but the turn ran a
    // model call and produced assistant output.
    app.apply(Update::Reply("done".into()));
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Settled { error: None });
    let read = take_meter_read(&mut app);
    finish_info(
        &mut app,
        read,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(200_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~20%"));
}

#[test]
fn a_second_model_switch_drops_the_pending_usage_read() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Model("fixture/large".into()));
    app.apply(Update::TurnStarted);
    app.apply(prompt_usage("fixture/large", 1_000, 10));
    let first = take_meter_read(&mut app);

    // The turn is still running; another live selection retires the read.
    app.apply(Update::Model("fixture/small".into()));
    assert!(app.context_footer(80).is_none());
    assert!(app.take_effects().is_empty());
    // The turn started before this selection, so even a matching sample
    // from the new route cannot verify it.
    app.apply(prompt_usage("fixture/small", 1_000, 10));
    assert!(app.take_effects().is_empty());
    finish_info(
        &mut app,
        first,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(100_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert!(app.context_footer(80).is_none());

    // The old turn's failure is not evidence for the new route either.
    app.apply(Update::TurnEnded {
        problem: Some("Interrupted.".into()),
    });
    app.apply(Update::Settled { error: None });
    assert!(app.take_effects().is_empty());
    assert!(app.context_footer(80).is_none());

    // Only the new route's own usage verifies it.
    app.apply(Update::TurnStarted);
    app.apply(prompt_usage("fixture/small", 1_000, 10));
    let second = take_meter_read(&mut app);
    finish_info(
        &mut app,
        second,
        SessionInfo {
            route: Some("fixture/small".into()),
            projected: Some(40_000),
            context_window: Some(200_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~20%"));
}

#[test]
fn replayed_usage_cannot_verify_a_route() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Model("fixture/large".into()));
    assert!(app.take_effects().is_empty());

    app.apply(Update::HistoryStart);
    app.apply(Update::TurnStarted);
    app.apply(prompt_usage("fixture/large", 1_000, 10));
    app.apply(Update::HistoryEnd {
        complete: true,
        oldest_seq: None,
    });
    assert!(
        app.take_effects().is_empty(),
        "historical usage must not verify a route"
    );
    assert!(app.context_footer(80).is_none());

    // A live turn still verifies through its own usage.
    app.apply(Update::TurnStarted);
    app.apply(prompt_usage("fixture/large", 1_000, 10));
    let read = take_meter_read(&mut app);
    finish_info(
        &mut app,
        read,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(60_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~6%"));
}

#[test]
fn usage_evidence_requires_prompt_side_counts() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Model("fixture/large".into()));
    assert!(app.take_effects().is_empty());
    app.apply(Update::TurnStarted);

    // An empty usage object still updates the cumulative tally but proves
    // nothing about a prompt-side provider sample.
    app.apply(Update::Usage {
        input: 0,
        output: 0,
        prompt_tokens: None,
        route: Some("fixture/large".into()),
    });
    assert!(app.take_effects().is_empty());
    assert!(app.context_footer(80).is_none());

    // Output-only usage is not prompt evidence.
    app.apply(Update::Usage {
        input: 0,
        output: 42,
        prompt_tokens: None,
        route: Some("fixture/large".into()),
    });
    assert!(app.take_effects().is_empty());

    // A present but zero prompt-side count is not meaningful either.
    app.apply(Update::Usage {
        input: 0,
        output: 5,
        prompt_tokens: Some(0),
        route: Some("fixture/large".into()),
    });
    assert!(app.take_effects().is_empty());

    // The ineligible events did not consume the turn's eligibility: a
    // later cache-only prompt sample on the selected route still verifies.
    app.apply(Update::Usage {
        input: 0,
        output: 5,
        prompt_tokens: Some(1_500),
        route: Some("fixture/large".into()),
    });
    let read = take_meter_read(&mut app);
    assert!(app.take_effects().is_empty());
    finish_info(
        &mut app,
        read,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(120_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~12%"));
}

#[test]
fn usage_from_another_route_cannot_verify_the_selected_route() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Model("fixture/large".into()));
    app.apply(Update::TurnStarted);

    // A sample produced by another route, and one with no reported route,
    // are not evidence for the selected route.
    app.apply(Update::Usage {
        input: 1_000,
        output: 10,
        prompt_tokens: Some(1_000),
        route: Some("fixture/small".into()),
    });
    assert!(app.take_effects().is_empty());
    app.apply(Update::Usage {
        input: 1_000,
        output: 10,
        prompt_tokens: Some(1_000),
        route: None,
    });
    assert!(app.take_effects().is_empty());
    assert!(app.context_footer(80).is_none());

    // The selected route's own prompt sample still verifies.
    app.apply(prompt_usage("fixture/large", 1_000, 10));
    let read = take_meter_read(&mut app);
    finish_info(
        &mut app,
        read,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(200_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~20%"));
}

#[test]
fn output_only_usage_does_not_block_turn_end_fallback() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Model("fixture/large".into()));
    app.apply(Update::TurnStarted);
    app.apply(Update::Usage {
        input: 0,
        output: 10,
        prompt_tokens: None,
        route: Some("fixture/large".into()),
    });
    assert!(app.take_effects().is_empty());

    // The normal turn end still verifies the route and refreshes.
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Settled { error: None });
    let read = take_meter_read(&mut app);
    finish_info(
        &mut app,
        read,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(300_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~30%"));
}

#[test]
fn a_zero_projection_cannot_replace_verified_occupancy() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Model("fixture/large".into()));
    app.apply(Update::TurnStarted);
    app.apply(prompt_usage("fixture/large", 1_000, 10));
    let usage_read = take_meter_read(&mut app);
    finish_info(
        &mut app,
        usage_read,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(150_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~15%"));

    // A later step fails. Harness last-wins pressure becomes zero, but a
    // zero projection must not replace the verified footer sample.
    app.apply(Update::TurnEnded {
        problem: Some("Turn failed: provider error".into()),
    });
    app.apply(Update::Settled {
        error: Some("provider error".into()),
    });
    let settlement = take_meter_read(&mut app);
    finish_info(
        &mut app,
        settlement,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(0),
            measured: Some(0),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~15%"));

    // The dashboard still shows the zero observation and explains it.
    let dashboard = request_context_dashboard(&mut app);
    finish_info(
        &mut app,
        dashboard,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(0),
            measured: Some(0),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~15%"));
    let Some(Modal::Context { view: ctx, .. }) = &app.modal else {
        panic!("the dashboard must stay visible");
    };
    assert!(ctx.text().contains("0 of 1.00M (0%)"), "{}", ctx.text());
    assert!(
        ctx.text()
            .contains("the newest recorded projection is zero"),
        "{}",
        ctx.text(),
    );
    press(&mut app, KeyCode::Esc);

    // A later non-zero verified sample still replaces it normally.
    let fresh = request_meter_after_turn(&mut app);
    finish_info(
        &mut app,
        fresh,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(200_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~20%"));
}

#[test]
fn a_zero_projection_with_a_nonzero_prompt_sample_is_authoritative() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Model("fixture/large".into()));
    app.apply(Update::TurnStarted);
    app.apply(prompt_usage("fixture/large", 1_000, 10));
    let sample = take_meter_read(&mut app);
    finish_info(
        &mut app,
        sample,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(150_000),
            measured: Some(1_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~15%"));

    // A successful compaction can clamp the projection to zero while the
    // last prompt sample remains nonzero. That is a legitimate zero.
    app.apply(Update::Settled { error: None });
    let compaction = take_meter_read(&mut app);
    finish_info(
        &mut app,
        compaction,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(0),
            measured: Some(1_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~0%"));

    // The dashboard shows the same authoritative zero without the
    // failed-attempt caveat.
    let dashboard = request_context_dashboard(&mut app);
    finish_info(
        &mut app,
        dashboard,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(0),
            measured: Some(1_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~0%"));
    let Some(Modal::Context { view: ctx, .. }) = &app.modal else {
        panic!("the dashboard must stay visible");
    };
    assert!(ctx.text().contains("0 of 1.00M (0%)"), "{}", ctx.text());
    assert!(
        !ctx.text().contains("newest recorded projection is zero"),
        "{}",
        ctx.text(),
    );
    press(&mut app, KeyCode::Esc);
}

#[test]
fn a_zero_projection_from_a_failed_turn_leaves_the_meter_hidden() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Model("fixture/large".into()));
    app.apply(Update::TurnStarted);
    app.apply(prompt_usage("fixture/large", 1_000, 10));
    let usage_read = take_meter_read(&mut app);
    // The read races the failing second step and sees the zero sample.
    finish_info(
        &mut app,
        usage_read,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(0),
            measured: Some(0),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert!(app.context_footer(80).is_none());

    // Rejecting the zero re-arms verification, so the failed turn's
    // settlement does not issue another read of the zero projection.
    assert!(!app.context_verified);
    app.apply(Update::TurnEnded {
        problem: Some("Turn failed: provider error".into()),
    });
    app.apply(Update::Settled {
        error: Some("provider error".into()),
    });
    assert!(app.take_effects().is_empty());
    assert!(app.context_footer(80).is_none());

    // A later provider-backed sample restores the meter.
    app.apply(Update::TurnStarted);
    app.apply(prompt_usage("fixture/large", 1_000, 10));
    let read = take_meter_read(&mut app);
    finish_info(
        &mut app,
        read,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(200_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~20%"));
}

#[test]
fn late_usage_after_a_failed_turn_cannot_verify_the_route() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Model("fixture/large".into()));
    app.apply(Update::TurnStarted);
    app.apply(Update::TurnEnded {
        problem: Some("Interrupted.".into()),
    });
    app.apply(Update::Settled { error: None });
    assert!(app.take_effects().is_empty());
    assert!(app.context_footer(80).is_none());

    // A prompt-bearing, same-route sample that arrives after the turn
    // ended cannot verify the next turn or open a read.
    app.apply(prompt_usage("fixture/large", 1_000, 10));
    assert!(app.take_effects().is_empty());
    assert!(app.context_footer(80).is_none());

    // The next live turn can still verify through its own usage.
    app.apply(Update::TurnStarted);
    app.apply(prompt_usage("fixture/large", 1_000, 10));
    let read = take_meter_read(&mut app);
    finish_info(
        &mut app,
        read,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(200_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~20%"));
}

#[test]
fn completed_turn_without_any_model_activity_cannot_verify_the_route() {
    // Adversarial: the pinned agent loop can end a turn `completed`
    // without spending a model call (empty first decision), so
    // completion alone is not evidence a request on the new route
    // recorded a fresh request/context pair.
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Model("fixture/large".into()));
    app.apply(Update::TurnStarted);
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Settled { error: None });
    assert!(app.take_effects().is_empty());
    assert!(!app.context_verified);
    assert!(app.context_footer(80).is_none());

    // A following ordinary turn with real assistant activity (but no
    // prompt-side usage) still recovers via the completion fallback.
    app.apply(Update::TurnStarted);
    app.apply(Update::Reply("done".into()));
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Settled { error: None });
    let read = take_meter_read(&mut app);
    finish_info(
        &mut app,
        read,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(200_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~20%"));
}

#[test]
fn route_switch_mid_turn_discards_activity_from_the_old_route() {
    // Adversarial: activity earned on unverified route A must not
    // verify route B when the turn later completes on B without a
    // request ever being dispatched on B.
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Model("fixture/large".into()));
    app.apply(Update::TurnStarted);
    app.apply(Update::Reply("output from a".into()));
    assert!(app.context_turn_started);
    assert!(app.context_turn_saw_activity);

    app.apply(Update::Model("fixture/other".into()));
    assert!(!app.context_turn_started, "switch unscopes the turn");
    assert!(!app.context_turn_saw_activity, "switch discards A activity");

    // Same-turn evidence on B after the switch cannot verify either:
    // the turn started before B was selected.
    app.apply(prompt_usage("fixture/other", 1_000, 10));
    assert!(app.take_effects().is_empty());
    app.apply(Update::Reply("output from b".into()));
    assert!(!app.context_turn_saw_activity);
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Settled { error: None });
    assert!(app.take_effects().is_empty());
    assert!(!app.context_verified);
    assert!(app.context_footer(80).is_none());

    // Recovery: the next turn on B verifies through its own activity.
    app.apply(Update::TurnStarted);
    app.apply(Update::Reply("done on b".into()));
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Settled { error: None });
    let read = take_meter_read(&mut app);
    finish_info(
        &mut app,
        read,
        SessionInfo {
            route: Some("fixture/other".into()),
            projected: Some(200_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~20%"));
}

#[test]
fn repeated_route_switches_cannot_carry_activity_into_verification() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Model("fixture/large".into()));
    app.apply(Update::TurnStarted);
    app.apply(Update::Reply("output from large".into()));
    assert!(app.context_turn_saw_activity);

    // A -> B -> A within one turn: every switch rescopes, and
    // activity after returning to A belongs to a turn that started
    // before A was reselected.
    app.apply(Update::Model("fixture/other".into()));
    app.apply(Update::Model("fixture/large".into()));
    assert!(!app.context_turn_started);
    assert!(!app.context_turn_saw_activity);
    app.apply(Update::Reply("more output".into()));
    app.apply(prompt_usage("fixture/large", 1_000, 10));
    assert!(app.take_effects().is_empty());
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Settled { error: None });
    assert!(app.take_effects().is_empty());
    assert!(!app.context_verified);
    assert!(app.context_footer(80).is_none());

    // The next turn on the route verifies normally.
    app.apply(Update::TurnStarted);
    app.apply(prompt_usage("fixture/large", 1_000, 10));
    let read = take_meter_read(&mut app);
    finish_info(
        &mut app,
        read,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(200_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~20%"));
}

#[test]
fn zero_projection_rearm_does_not_lose_turn_eligibility() {
    // Adversarial: early usage verifies and its read returns the
    // zero projection, which re-arms verification. The same turn's
    // later qualifying usage (or its normal completion) must still
    // be able to verify; consuming eligibility at first verify
    // would strand the route until a later turn.
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Model("fixture/large".into()));
    app.apply(Update::TurnStarted);
    app.apply(prompt_usage("fixture/large", 1_000, 10));
    let first = take_meter_read(&mut app);
    finish_info(
        &mut app,
        first,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(0),
            measured: Some(0),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert!(!app.context_verified);
    assert!(app.context_footer(80).is_none());

    app.apply(prompt_usage("fixture/large", 2_000, 20));
    let second = take_meter_read(&mut app);
    finish_info(
        &mut app,
        second,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(150_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~15%"));
}

#[test]
fn cumulative_usage_tally_saturates_on_malformed_provider_counts() {
    let mut app = app();
    for _ in 0..2 {
        app.apply(Update::Usage {
            input: u64::MAX,
            output: u64::MAX,
            prompt_tokens: Some(u64::MAX),
            route: Some("fixture/fixture".into()),
        });
    }
    assert_eq!(app.usage, (u64::MAX, u64::MAX));
}

#[test]
fn usage_before_a_failed_turn_keeps_the_verified_sample() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Model("fixture/large".into()));
    app.apply(Update::TurnStarted);
    app.apply(prompt_usage("fixture/large", 1_000, 10));
    let usage_read = take_meter_read(&mut app);
    finish_info(
        &mut app,
        usage_read,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(150_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~15%"));

    // The turn then fails, but the usage sample was already fresh. The
    // settlement refresh still captures the final surface.
    app.apply(Update::TurnEnded {
        problem: Some("Turn failed: provider error".into()),
    });
    app.apply(Update::Settled {
        error: Some("provider error".into()),
    });
    let settlement = take_meter_read(&mut app);
    finish_info(
        &mut app,
        settlement,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(160_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~16%"));
}

#[test]
fn a_failed_turn_falls_back_to_the_next_normal_completion() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Model("fixture/large".into()));
    app.apply(Update::TurnStarted);
    // The failed attempt reports no assistant/message usage.
    app.apply(Update::TurnEnded {
        problem: Some("Turn failed: provider error".into()),
    });
    app.apply(Update::Settled {
        error: Some("provider error".into()),
    });
    assert!(app.take_effects().is_empty());
    assert!(app.context_footer(80).is_none());

    // A later normally completed turn without provider usage uses the
    // settlement fallback.
    app.apply(Update::TurnStarted);
    app.apply(Update::Reply("done".into()));
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Settled { error: None });
    let read = take_meter_read(&mut app);
    finish_info(
        &mut app,
        read,
        SessionInfo {
            route: Some("fixture/large".into()),
            projected: Some(300_000),
            context_window: Some(1_000_000),
            ..SessionInfo::default()
        },
    );
    assert_eq!(app.context_footer(80).as_deref(), Some("ctx ~30%"));
}

#[test]
fn context_startup_order_and_meter_toggle_control_reads() {
    use crate::transcript::Info;
    let mut bridge_first = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~/work".into(),
        session: "s1".into(),
    });
    bridge_first.apply(Update::Bridge(true));
    assert!(bridge_first.take_effects().is_empty());
    bridge_first.apply(Update::SessionChanged {
        session: "s1".into(),
        resumed: true,
    });
    assert!(bridge_first.take_effects().is_empty());
    bridge_first.apply(Update::Ready);
    assert!(matches!(
        bridge_first.take_effects().as_slice(),
        [Effect::Control(Control::SessionInfo {
            include_model: false,
            ..
        })]
    ));

    let mut ready_first = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~/work".into(),
        session: "s2".into(),
    });
    ready_first.apply(Update::SessionChanged {
        session: "s2".into(),
        resumed: true,
    });
    ready_first.apply(Update::Ready);
    assert!(ready_first.take_effects().is_empty());
    ready_first.apply(Update::Bridge(true));
    assert!(matches!(
        ready_first.take_effects().as_slice(),
        [Effect::Control(Control::SessionInfo {
            include_model: false,
            ..
        })]
    ));

    // A fresh session stays lazy until it has run something.
    let mut fresh = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~/work".into(),
        session: "s3".into(),
    });
    fresh.apply(Update::Ready);
    fresh.apply(Update::Bridge(true));
    fresh.apply(Update::HistoryEnd {
        complete: true,
        oldest_seq: None,
    });
    assert!(fresh.take_effects().is_empty());
    assert!(!fresh.session_live);

    // Disabled meter: no automatic reads; re-enabling starts one.
    let mut disabled = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~/work".into(),
        session: "s4".into(),
    });
    disabled.apply(Update::SessionChanged {
        session: "s4".into(),
        resumed: true,
    });
    disabled.cache_meter = false;
    disabled.apply(Update::Ready);
    disabled.apply(Update::Bridge(true));
    let request = match disabled.take_effects().pop() {
        Some(Effect::Control(Control::SessionInfo { request_id, .. })) => request_id,
        other => panic!("unexpected {other:?}"),
    };
    finish_info(
        &mut disabled,
        request,
        SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(10_000),
            context_window: Some(100_000),
            ..SessionInfo::default()
        },
    );
    disabled.context_meter = false;
    assert!(disabled.take_effects().is_empty());
    disabled.apply(Update::Settled { error: None });
    assert!(disabled.take_effects().is_empty());
    disabled.context_meter = true;
    let effect = disabled.request_context_refresh();
    assert!(matches!(
        effect,
        Some(Effect::Control(Control::SessionInfo {
            include_model: false,
            ..
        }))
    ));
}

#[test]
fn context_never_uses_session_usage_as_occupancy() {
    use crate::transport::SessionUsage;
    let mut info = SessionInfo {
        usage: Some(SessionUsage {
            uncached_input: 150_000,
            ..Default::default()
        }),
        context_window: Some(100_000),
        model_window: Some(200_000),
        ..SessionInfo::default()
    };
    let cold = context_summary(&info);
    assert!(cold.starts_with("estimate unavailable"));
    assert!(!cold.contains("150") && !cold.contains('%'));
    info.measured = Some(100);
    assert!(context_summary(&info).contains("last measured prompt: 100 tokens"));
    info.projected = Some(40_000);
    let projected = context_summary(&info);
    assert!(projected.starts_with("estimate") && projected.contains("(40%)"));
    assert!(projected.contains("selected model window 200.0k"));
    info.context_window = None;
    assert!(!context_summary(&info).contains('%'));
}

#[test]
fn sessions_usage_and_skills() {
    use crate::transport::{SessionEntry, SessionInfo, SessionUsage};
    let mut app = app();
    type_text(&mut app, "/sessions");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Sessions))
    );
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: vec![
            SessionEntry {
                id: "s1".into(),
                title: Some("current one".into()),
                opened_ms: 0,
                cwd: None,
                live: true,
                delegated: false,
                title_unavailable: false,
                title_loaded: true,
                resume_id: Some("s1".into()),
            },
            SessionEntry {
                id: "old".into(),
                title: Some("Fix the tests".into()),
                opened_ms: 0,
                cwd: Some("/w".into()),
                live: false,
                delegated: false,
                title_unavailable: false,
                title_loaded: true,
                resume_id: Some("old".into()),
            },
        ],
        root_total: 2,
        delegated_total: 0,
    })));
    type_text(&mut app, "fix");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Resume("old".into()))
    );

    let transcript_before = texts(&app);
    let request_id = request_info(&mut app, "/usage");
    assert_eq!(panel_state(&app), &crate::inspection::State::Loading);
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            usage: Some(SessionUsage {
                uncached_input: 1500,
                cache_read: 500,
                cache_write: 0,
                output: 120,
            }),
            context_window: Some(128_000),
            ..SessionInfo::default()
        },
    );
    let crate::inspection::State::Lines(lines) = panel_state(&app) else {
        panic!("expected usage lines in the panel");
    };
    assert_eq!(lines[0], "Usage this session");
    assert!(
        lines[1].contains("input 2.0k (uncached 1.5k • cache read 500"),
        "{lines:?}"
    );
    assert!(lines.iter().any(|line| line == "output 120"), "{lines:?}");
    assert!(lines.iter().any(|line| line == "total 2.1k"), "{lines:?}");
    assert_eq!(
        texts(&app),
        transcript_before,
        "usage stays out of the transcript"
    );
    close_panel(&mut app);
    app.apply(Update::Bridge(true));
    let request_id = request_context_dashboard(&mut app);
    finish_info(
        &mut app,
        request_id,
        SessionInfo {
            projected: Some(64_000),
            context_window: Some(128_000),
            system_tokens: Some(1),
            tools_tokens: Some(2),
            message_tokens: Some(3),
            ..SessionInfo::default()
        },
    );
    let Some(Modal::Context { view: ctx, .. }) = &app.modal else {
        panic!("Dashboard did not open");
    };
    assert!(
        ctx.text().contains("64.0k of 128.0k (50%)"),
        "{}",
        ctx.text()
    );
    press(&mut app, KeyCode::Esc);

    type_text(&mut app, "/skills");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::Skills))
    );
    app.apply(Update::Skills(vec![(
        "autoreview".into(),
        "Review code".into(),
    )]));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.draft.text(), "/autoreview ");
}

#[test]
fn a_dynamic_skill_never_shadows_a_static_command() {
    let mut app = app();
    app.apply(Update::Skills(vec![
        ("usage".into(), "Colliding skill".into()),
        ("autoreview".into(), "Harmless skill".into()),
    ]));
    // Completion stays static: the colliding skill is not a suggestion,
    // and the real command is.
    type_text(&mut app, "/usa");
    assert!(
        app.suggestions()
            .iter()
            .any(|row| row.accept == Accept::Command(commands::Command::Usage)),
        "the static command is suggested"
    );
    assert_eq!(app.suggestions().len(), 1, "no dynamic row shadows it");
    app.draft = crate::composer::Composer::default();
    // Typing the colliding name exactly dispatches the static command.
    type_text(&mut app, "/usage");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::SessionInfo {
            request_id: 1,
            include_model: false
        })),
        "the static /usage command wins over the colliding skill"
    );
    assert!(matches!(app.modal, Some(Modal::Inspection(_))));
    close_panel(&mut app);
    // The skills picker drafts the colliding name, which then dispatches
    // as the static command: the collision is documented behavior.
    app.draft = crate::composer::Composer::default();
    assert_eq!(app.picked(PickerKind::Skills, "usage".into()), None);
    assert_eq!(app.draft.text(), "/usage ");
    assert!(matches!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::SessionInfo { .. }))
    ));
}

#[test]
fn attached_files_travel_like_images() {
    let mut app = app();
    type_text(&mut app, "/attach notes.txt");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::AttachFile {
            path: "notes.txt".into()
        }))
    );
    app.apply(Update::Attached(Image {
        name: "notes.txt".into(),
        mime: "",
        bytes: 11,
        data: Default::default(),
        file: Some(r#"{"attachmentId":"sha256:x"}"#.into()),
    }));
    assert!(app.staged[0].is_file());
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit(String::new()))
    );
    app.apply(Update::Accepted);
    assert!(app.staged.is_empty());
}

#[test]
fn slash_popup_completes_and_runs_frontend_commands() {
    let mut app = app();
    type_text(&mut app, "/st");
    assert_eq!(app.suggestions()[0].label, "/status");
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.draft.text(), "/status");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(texts(&app)[0].starts_with("notice:model fixture/fixture"));
    type_text(&mut app, "/ne");
    assert_eq!(press(&mut app, KeyCode::Enter), Some(Effect::NewSession));
    app.session_started("s2".into());
    assert!(texts(&app).is_empty());
    assert_eq!(app.info.session, "s2");

    type_text(&mut app, "/SeSsIoN");
    assert_eq!(app.suggestions()[0].label, "/session");
    assert_eq!(app.suggestions()[1].label, "/sessions");
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Tab), None);
    assert_eq!(app.draft.text(), "/sessions");
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(app.draft.is_empty() && app.modal.is_none());
}

#[test]
fn work_is_advertised_and_opens_from_the_slash_menu() {
    let mut app = app();
    app.bridge = true;
    type_text(&mut app, "/wo");
    assert_eq!(app.suggestions()[0].label, "/work");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(matches!(app.modal, Some(Modal::Work(_))));
    let effects = app.take_effects();
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::Control(Control::Work(WorkCall::Watch { active: true }))
    )));
}

#[test]
fn history_recall_with_arrows_restores_the_draft() {
    let mut app = app();
    for prompt in ["one", "two"] {
        type_text(&mut app, prompt);
        press(&mut app, KeyCode::Enter);
        harness_turn(&mut app, prompt, vec![]);
    }
    type_text(&mut app, "draft");
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), "two");
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), "one");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.draft.text(), "draft");
}

#[test]
fn up_walks_wrapped_rows_before_recalling_history() {
    let mut app = app();
    type_text(&mut app, "earlier");
    press(&mut app, KeyCode::Enter);
    harness_turn(&mut app, "earlier", vec![]);
    // Three visual rows at 10 columns: "the quick" / "brown fox" / "jumps".
    app.composer_width = 10;
    type_text(&mut app, "the quick brown fox jumps");
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    assert_eq!(
        app.draft.text(),
        "the quick brown fox jumps",
        "still editing"
    );
    assert_eq!(app.draft.layout(10).cursor, (0, 5));
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), "earlier", "history from the first row");
    press(&mut app, KeyCode::Down);
    assert_eq!(
        app.draft.text(),
        "the quick brown fox jumps",
        "draft restored"
    );
}

#[test]
fn adjacent_duplicate_prompts_are_recorded_once() {
    let mut app = app();
    for _ in 0..2 {
        type_text(&mut app, "same");
        press(&mut app, KeyCode::Enter);
        harness_turn(&mut app, "same", vec![]);
    }
    assert_eq!(app.history, ["same"]);
}

#[test]
fn sent_prompts_outlive_clear_and_the_session() {
    let mut app = app();
    type_text(&mut app, "kept");
    press(&mut app, KeyCode::Enter);
    harness_turn(&mut app, "kept", vec![]);
    type_text(&mut app, "/clear");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.history, ["kept", "/clear"], "/clear keeps history");
    app.session_started("s2".into());
    assert_eq!(app.history, ["kept", "/clear"], "so does a new session");
}

#[test]
fn history_with_a_suffix_shows_usage_and_opens_nothing() {
    let mut app = app();
    type_text(&mut app, "/history filter");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.toast.as_ref().unwrap().0, "Usage: /history");
    assert!(app.modal.is_none());
}

#[test]
fn busy_new_and_resume_are_refused_without_effects() {
    let clear = |app: &mut App| chord(app, KeyCode::Char('u'), KeyModifiers::CONTROL);
    let mut app = app();
    app.apply(Update::Running(true));
    type_text(&mut app, "/new");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(
        app.toast.as_ref().unwrap().0.contains("before /new"),
        "busy /new is refused with a warning"
    );
    assert_eq!(app.draft.text(), "/new", "a refused command stays");
    clear(&mut app);
    type_text(&mut app, "/resume s0");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(
        app.toast.as_ref().unwrap().0.contains("before /resume"),
        "busy /resume is refused with a warning"
    );
    assert_eq!(app.draft.text(), "/resume s0");
    assert!(app.history.is_empty());
    assert!(app.take_unsaved_prompts().is_empty());
    clear(&mut app);
    app.apply(Update::Running(false));

    // With a model selection still in flight, the same typed command
    // goes through the highlighted popup and is refused at dispatch.
    app.model_change = ModelChange::Pending;
    type_text(&mut app, "/new");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(
        app.toast.as_ref().unwrap().0,
        "Wait for the current model selection"
    );
    assert!(app.modal.is_none());
    assert_eq!(
        app.run_with(commands::Command::Resume, "s0".into()),
        None,
        "model-pending /resume is refused"
    );
    assert_eq!(
        app.toast.as_ref().unwrap().0,
        "Wait for the current model selection"
    );
}

#[test]
fn ctrl_c_clears_then_asks_before_quitting() {
    let mut app = app();
    type_text(&mut app, "text");
    let ctrl_c = |app: &mut App| chord(app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(ctrl_c(&mut app), None);
    assert!(app.draft.is_empty());
    assert_eq!(ctrl_c(&mut app), None);
    assert_eq!(ctrl_c(&mut app), Some(Effect::Quit));
}

#[test]
fn harness_text_cannot_inject_terminal_controls() {
    let mut app = app();
    app.apply(Update::Reply("a\x1b[2Jb\u{202e}c\nd".into()));
    assert_eq!(texts(&app), ["assistant:a�[2Jb�c\nd"]);
}

#[test]
fn raw_model_route_round_trips_to_select_model_while_display_is_sanitized() {
    let raw = "provider/\u{202e}route\u{2028}seg";
    let raw_effort = "hi\u{202e}gh\u{2028}";
    let mut app = app();
    app.apply(Update::Model(raw.into()));
    assert_eq!(app.info.model, raw, "route stored raw");
    // The model-switch toast is sanitized at the display boundary.
    let toast = &app.toast.as_ref().unwrap().0;
    assert!(toast.starts_with("Model: provider/"), "{toast:?}");
    assert!(
        !toast.chars().any(crate::display::is_terminal_control),
        "{toast:?}"
    );
    assert!(toast.contains('\u{fffd}'), "{toast:?}");
    app.toast = None;

    app.apply(Update::RouteCorrected {
        route: raw.into(),
        effort: Some(raw_effort.into()),
    });
    assert_eq!(app.info.model, raw, "corrected route stored raw");
    assert_eq!(app.effort.as_deref(), Some(raw_effort), "effort stored raw");
    assert!(app.toast.is_none(), "route correction is silent");

    // Composer title and every other drawn occurrence are sanitized.
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
    terminal
        .draw(|frame| crate::view::render(&mut app, frame))
        .unwrap();
    let drawn: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    for ch in ['\u{202e}', '\u{2028}'] {
        assert!(!drawn.contains(ch), "{ch:?} reached the frame: {drawn:?}");
    }
    assert!(drawn.contains('\u{fffd}'), "{drawn:?}");

    // A manual reasoning change sends the raw route back unchanged.
    type_text(&mut app, "/reasoning high");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Control(Control::SelectModel {
            route: raw.into(),
            effort: Some("high".into()),
        }))
    );
    assert_eq!(app.info.model, raw);
}

#[cfg(feature = "voice")]
#[test]
fn voice_events_update_meter_partials_and_commit_once_without_submitting() {
    let mut app = app();
    type_text(&mut app, "/voice tap");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.voice_mode, crate::voice::Mode::Tap);
    type_text(&mut app, "typed ");
    app.draft.left();
    let mut gate = crate::voice::KeyGate::default();
    let now = Instant::now();
    let space = |kind| KeyEvent {
        code: KeyCode::Char(' '),
        modifiers: KeyModifiers::NONE,
        kind,
        state: crossterm::event::KeyEventState::NONE,
    };
    assert_eq!(
        gate.event(space(KeyEventKind::Press), app.voice_mode, now),
        crate::voice::Action::Start
    );
    let generation = app.voice_start();
    let (mock_tx, mock_rx) = std::sync::mpsc::sync_channel(8);
    for event in [
        crate::voice::VoiceEvent::Level(0.025),
        crate::voice::VoiceEvent::Partial("hello".into()),
    ] {
        mock_tx
            .send(crate::voice::VoiceEvent::Tagged {
                generation,
                event: Box::new(event),
            })
            .unwrap();
    }
    for event in mock_rx.try_iter() {
        if let crate::voice::VoiceEvent::Tagged { generation, event } = event {
            app.voice_event(generation, *event);
        }
    }
    assert_eq!(app.voice_level, 0.4);
    assert_eq!(app.voice_partial, "hello");
    assert_eq!(
        gate.event(space(KeyEventKind::Press), app.voice_mode, now),
        crate::voice::Action::Stop
    );
    app.voice_stop();
    mock_tx
        .send(crate::voice::VoiceEvent::Tagged {
            generation,
            event: Box::new(crate::voice::VoiceEvent::Final("世界".into())),
        })
        .unwrap();
    mock_tx
        .send(crate::voice::VoiceEvent::Tagged {
            generation,
            event: Box::new(crate::voice::VoiceEvent::Final("世界".into())),
        })
        .unwrap();
    mock_tx
        .send(crate::voice::VoiceEvent::Tagged {
            generation,
            event: Box::new(crate::voice::VoiceEvent::Stopped),
        })
        .unwrap();
    for event in mock_rx.try_iter() {
        if let crate::voice::VoiceEvent::Tagged { generation, event } = event {
            app.voice_event(generation, *event);
        }
    }
    assert_eq!(app.draft.text(), "typed世界  ");
    assert!(app.take_effects().is_empty());
    let next = app.voice_start();
    assert!(!app.voice_event(generation, crate::voice::VoiceEvent::Final("stale".into())));
    assert_eq!(app.draft.text(), "typed世界  ");
    app.voice_event(next, crate::voice::VoiceEvent::Error("mock failure".into()));
    assert_eq!(app.voice_state, crate::voice::State::Error);
}

#[cfg(feature = "voice")]
#[test]
fn levels_do_not_animate_a_finalizing_row_or_a_replacement_recording() {
    use crate::voice::{Mode, VoiceEvent};
    let mut app = app();
    app.voice_set_mode(Mode::Tap);
    let generation = app.voice_start();
    assert!(app.voice_event(generation, VoiceEvent::Level(0.025)));
    assert_eq!(app.voice_level, 0.4);

    app.voice_stop();
    assert_eq!(app.voice_level, 0.0);
    assert!(!app.voice_event(generation, VoiceEvent::Level(1.0)));
    assert_eq!(app.voice_level, 0.0);

    let replacement = app.voice_start();
    assert!(!app.voice_event(generation, VoiceEvent::Level(1.0)));
    assert_eq!(app.voice_level, 0.0);
    assert!(app.voice_event(replacement, VoiceEvent::Level(0.025)));
    assert_eq!(app.voice_level, 0.4);
}

/// Draws one frame of a 40-row transcript in a 10-row page (bottom 30).
fn frame(app: &mut App, now: Instant) -> usize {
    app.viewport.frame(
        Geometry {
            width: 80,
            page: 10,
            total: 40,
        },
        now,
    )
}

fn key_at(app: &mut App, code: KeyCode, now: Instant) -> Option<Effect> {
    app.key_at(KeyEvent::new(code, KeyModifiers::NONE), now)
}

#[test]
fn voice_gestures_cannot_leak_from_old_mode_or_modal() {
    use crate::voice::{Action, HOLD_THRESHOLD, Mode};
    let mut app = app();
    let now = Instant::now();
    let space = |kind| KeyEvent::new_with_kind(KeyCode::Char(' '), KeyModifiers::NONE, kind);
    app.voice_set_mode(Mode::Hold);
    assert_eq!(
        app.voice_key(space(KeyEventKind::Press), now),
        Action::Pending
    );
    app.voice_set_mode(Mode::Tap);
    assert_eq!(
        app.voice_key(space(KeyEventKind::Release), now + HOLD_THRESHOLD),
        Action::None
    );
    assert_eq!(
        app.voice_key(space(KeyEventKind::Press), now),
        Action::Start
    );
    app.modal = Some(Modal::Help);
    app.voice_sync_focus();
    assert_eq!(app.voice_key(space(KeyEventKind::Press), now), Action::None);
    app.modal = None;
    assert_eq!(
        app.voice_key(space(KeyEventKind::Press), now),
        Action::Start
    );
    app.draft.set("/voice");
    assert_eq!(app.voice_key(space(KeyEventKind::Press), now), Action::None);
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(app.draft.text(), "/voice ");
    // A pasted but visible command is still a command draft for voice.
    app.draft.clear();
    app.paste("/voice");
    assert_eq!(app.voice_key(space(KeyEventKind::Press), now), Action::None);
    // A concealed pasted block is not a visible command draft.
    app.draft.clear();
    app.paste("/voice\n");
    assert_eq!(
        app.voice_key(space(KeyEventKind::Press), now),
        Action::Start
    );
}

#[cfg(feature = "voice")]
#[test]
fn late_voice_events_cannot_modify_replaced_composer() {
    use crate::voice::{Mode, VoiceEvent};
    let mut app = app();
    app.voice_set_mode(Mode::Tap);
    let generation = app.voice_start();
    app.voice_stop();
    app.voice_set_mode(Mode::Hold);
    assert!(!app.voice_event(generation, VoiceEvent::Final("stale mode".into())));
    let generation = app.voice_start();
    app.apply(Update::Resuming);
    assert!(!app.voice_event(generation, VoiceEvent::Final("stale transition".into())));
    app.session_started("next".into());
    app.draft.set("keep this draft");
    assert!(!app.voice_event(generation, VoiceEvent::Final("stale session".into())));
    assert_eq!(app.draft.text(), "keep this draft");
}

#[test]
fn paging_glides_while_rows_and_escape_move_at_once() {
    let mut app = app();
    let now = Instant::now();
    frame(&mut app, now);
    key_at(&mut app, KeyCode::PageUp, now);
    assert_eq!(app.viewport.intent(), Intent::Row(21));
    assert!(app.viewport.animating());
    assert_eq!(frame(&mut app, now + GLIDE), 21);
    key_at(&mut app, KeyCode::PageDown, now + GLIDE);
    assert_eq!(app.viewport.intent(), Intent::Tail);
    frame(&mut app, now + GLIDE * 2);
    app.key_at(
        KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT),
        now + GLIDE * 2,
    );
    assert!(!app.viewport.animating());
    assert_eq!(frame(&mut app, now + GLIDE * 2), 29);
    app.key_at(
        KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL),
        now + GLIDE * 2,
    );
    assert_eq!(frame(&mut app, now + GLIDE * 3), 0);
    assert_eq!(key_at(&mut app, KeyCode::Esc, now + GLIDE * 3), None);
    assert_eq!(app.viewport.displayed_top(), 30);
    assert!(!app.viewport.animating());
}

#[test]
fn repeated_escape_after_returning_to_the_tail_is_absorbed() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    type_text(&mut app, "keep this draft");
    let now = Instant::now();
    frame(&mut app, now);
    key_at(&mut app, KeyCode::PageUp, now);
    frame(&mut app, now + GLIDE);
    // Ctrl+End glides home; Escape mid-glide finishes it and nothing else.
    app.key_at(
        KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL),
        now + GLIDE,
    );
    frame(&mut app, now + GLIDE + Duration::from_millis(20));
    let escaped = now + GLIDE + Duration::from_millis(30);
    assert_eq!(key_at(&mut app, KeyCode::Esc, escaped), None);
    assert_eq!(
        key_at(&mut app, KeyCode::Esc, escaped + ESCAPE_GUARD / 2),
        None
    );
    assert_eq!(app.draft.text(), "keep this draft");
    // Once the guard lapses, Escape interrupts as usual.
    assert_eq!(
        key_at(&mut app, KeyCode::Esc, escaped + ESCAPE_GUARD),
        Some(Effect::Interrupt)
    );
    app.apply(Update::Running(false));
    key_at(&mut app, KeyCode::Esc, escaped + ESCAPE_GUARD * 2);
    key_at(&mut app, KeyCode::Esc, escaped + ESCAPE_GUARD * 3);
    assert!(app.draft.is_empty(), "idle Escape twice clears the draft");
}

fn escape_event(kind: crossterm::event::KeyEventKind) -> KeyEvent {
    KeyEvent {
        code: KeyCode::Esc,
        modifiers: KeyModifiers::NONE,
        kind,
        state: crossterm::event::KeyEventState::NONE,
    }
}

/// A running turn with an unsent draft, scrolled into history.
fn reading_history_while_running(now: Instant) -> App {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    type_text(&mut app, "keep this draft");
    frame(&mut app, now);
    key_at(&mut app, KeyCode::PageUp, now);
    frame(&mut app, now + GLIDE);
    app
}

/// Escape pressed at `at`, then held: the first reported repeat after
/// `delay`, then repeats every 33 ms for a second. Every event's effect.
fn hold_escape(app: &mut App, at: Instant, delay: u64) -> Vec<Option<Effect>> {
    use crossterm::event::KeyEventKind;
    let mut effects = vec![app.key_at(escape_event(KeyEventKind::Press), at)];
    effects.extend((0..30).map(|tick| {
        let when = at + Duration::from_millis(delay + 33 * tick);
        app.key_at(escape_event(KeyEventKind::Repeat), when)
    }));
    effects
}

#[test]
fn late_repeats_of_a_consumed_escape_never_answer_interrupt_or_clear() {
    use crate::transport::Approval;
    use crossterm::event::KeyEventKind;
    for delay in [500, 1000] {
        let now = Instant::now();
        let mut app = reading_history_while_running(now);
        app.apply(Update::Approval(Approval {
            ticket: 3,
            tool: "bash".into(),
            call: None,
            reason: None,
            child_session: None,
            arguments: None,
        }));
        // The approval's notice brought the view home; read history again.
        key_at(&mut app, KeyCode::PageUp, now + GLIDE);
        frame(&mut app, now + GLIDE * 2);
        let pressed = now + GLIDE * 2;
        let effects = hold_escape(&mut app, pressed, delay);
        assert!(
            effects.iter().all(Option::is_none),
            "{delay} ms: {effects:?}"
        );
        assert_eq!(app.draft.text(), "keep this draft");
        assert_eq!(app.interactions.len(), 1, "the approval is still pending");
        assert!(app.running);
        // Released; once the loop has seen input go idle (a new
        // approval ignores keys until then), a deliberate press gets it.
        let end = pressed + Duration::from_millis(delay + 33 * 30);
        app.key_at(escape_event(KeyEventKind::Release), end);
        assert!(app.decision_input_idle());
        assert!(matches!(
            key_at(&mut app, KeyCode::Esc, end + ESCAPE_GUARD),
            Some(Effect::Respond(3, Reply::Approval(_)))
        ));
    }
}

#[test]
fn after_a_late_held_escape_fresh_presses_still_interrupt_and_clear() {
    use crossterm::event::KeyEventKind;
    for delay in [500, 1000] {
        let now = Instant::now();
        let mut app = reading_history_while_running(now);
        let effects = hold_escape(&mut app, now + GLIDE, delay);
        assert!(
            effects.iter().all(Option::is_none),
            "{delay} ms: {effects:?}"
        );
        assert_eq!(app.draft.text(), "keep this draft");
        let end = now + GLIDE + Duration::from_millis(delay + 33 * 30);
        app.key_at(escape_event(KeyEventKind::Release), end);
        assert_eq!(
            key_at(&mut app, KeyCode::Esc, end + ESCAPE_GUARD),
            Some(Effect::Interrupt)
        );
        app.apply(Update::Running(false));
        key_at(&mut app, KeyCode::Esc, end + ESCAPE_GUARD * 2);
        assert_eq!(app.draft.text(), "keep this draft", "one press only arms");
        key_at(&mut app, KeyCode::Esc, end + ESCAPE_GUARD * 3);
        assert!(
            app.draft.is_empty(),
            "a second idle Escape clears the draft"
        );
    }
}

#[test]
fn holding_escape_after_returning_neither_interrupts_nor_clears() {
    use crossterm::event::{KeyEventKind, KeyEventState};
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    type_text(&mut app, "keep this draft");
    let now = Instant::now();
    frame(&mut app, now);
    app.key_at(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT), now);
    frame(&mut app, now);
    assert_eq!(key_at(&mut app, KeyCode::Esc, now), None);
    let repeat = KeyEvent {
        code: KeyCode::Esc,
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Repeat,
        state: KeyEventState::NONE,
    };
    for tick in 1..=40 {
        let at = now + Duration::from_millis(30 * tick);
        assert_eq!(app.key_at(repeat, at), None, "repeat {tick}");
    }
    assert_eq!(app.draft.text(), "keep this draft");
    // Released and pressed again later: the usual interrupt.
    let later = now + Duration::from_millis(30 * 40) + ESCAPE_GUARD;
    assert_eq!(
        key_at(&mut app, KeyCode::Esc, later),
        Some(Effect::Interrupt)
    );
}

#[test]
fn escape_returning_to_the_tail_never_answers_an_approval() {
    use crate::transport::Approval;
    let mut app = app();
    let now = Instant::now();
    frame(&mut app, now);
    key_at(&mut app, KeyCode::PageUp, now);
    frame(&mut app, now + GLIDE);
    app.apply(Update::Approval(Approval {
        ticket: 3,
        tool: "bash".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    // The approval's notice snapped the view home; Escape right after
    // the return is still absorbed rather than answering the request.
    app.viewport.page(-1, now + GLIDE);
    frame(&mut app, now + GLIDE * 2);
    assert_eq!(key_at(&mut app, KeyCode::Esc, now + GLIDE * 2), None);
    assert_eq!(
        key_at(&mut app, KeyCode::Esc, now + GLIDE * 2 + ESCAPE_GUARD / 2),
        None
    );
    assert_eq!(app.interactions.len(), 1);
}

#[test]
fn output_the_user_caused_and_resets_snap_to_the_tail() {
    let mut app = app();
    let now = Instant::now();
    frame(&mut app, now);
    key_at(&mut app, KeyCode::PageUp, now);
    assert!(app.viewport.animating());
    // Harness notices leave the reader where they are...
    app.apply(Update::Notice("from harness".into()));
    assert_eq!(app.viewport.intent(), Intent::Row(21));
    // ...feedback about the user's own action brings them home.
    app.apply(Update::Failed("could not do that".into()));
    assert_eq!(app.viewport.intent(), Intent::Tail);
    assert!(!app.viewport.animating());
    key_at(&mut app, KeyCode::PageUp, now);
    frame(&mut app, now + GLIDE);
    type_text(&mut app, "/clear");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.viewport.intent(), Intent::Tail);
    assert!(!app.viewport.animating());
}

#[test]
fn work_open_and_close_preserve_composer_staging_queue_and_transcript() {
    let mut app = app();
    app.bridge = true;
    app.draft.set("a draft that is not /work");
    app.staged.push(Image {
        name: "diagram.png".into(),
        mime: "image/png",
        bytes: 3,
        data: String::from("abc").into(),
        file: None,
    });
    app.queue.push(Queued {
        text: "later".into(),
        user: true,
    });
    app.viewport.page(-1, Instant::now());
    let intent = app.viewport.intent();
    let now = Instant::now();
    assert!(app.open_work(now).is_none());
    assert!(matches!(app.modal, Some(Modal::Work(_))));
    assert_eq!(app.draft.text(), "a draft that is not /work");
    assert_eq!(app.staged.len(), 1);
    assert_eq!(app.queue.len(), 1);
    assert_eq!(app.viewport.intent(), intent);
    app.tick(now);
    let calls = app.take_effects();
    let watch = calls.iter().position(|effect| {
        matches!(
            effect,
            Effect::Control(Control::Work(WorkCall::Watch { active: true }))
        )
    });
    let snapshot = calls.iter().position(|effect| {
        matches!(
            effect,
            Effect::Control(Control::Work(WorkCall::Snapshot { .. }))
        )
    });
    assert!(
        matches!((watch, snapshot), (Some(watch), Some(snapshot)) if watch < snapshot),
        "watch must precede snapshot: {calls:?}"
    );
    assert!(
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .is_none()
    );
    assert!(app.modal.is_none());
    assert_eq!(app.draft.text(), "a draft that is not /work");
    assert_eq!(app.staged.len(), 1);
    assert_eq!(app.queue.len(), 1);
    assert_eq!(app.viewport.intent(), intent);
    assert!(app.take_effects().iter().any(|effect| matches!(
        effect,
        Effect::Control(Control::Work(WorkCall::Watch { active: false }))
    )));
}

#[test]
fn ctrl_c_closes_work_without_interrupting_the_parent_turn() {
    let mut app = app();
    app.bridge = true;
    app.apply(Update::Running(true));
    app.open_work(Instant::now());
    app.take_effects();
    let effect = app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(effect.is_none(), "{effect:?}");
    assert!(app.modal.is_none());
    assert!(app.running, "the parent turn must keep running");
    let effects = app.take_effects();
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Interrupt))
    );
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::Control(Control::Work(WorkCall::Watch { active: false }))
    )));
}

#[test]
fn close_work_releases_job_output_before_watch_false() {
    use crate::work::model::WorkCall;
    let mut app = app();
    app.bridge = true;
    app.open_work(Instant::now());
    app.tick(Instant::now());
    let request_id = app
        .take_effects()
        .iter()
        .find_map(|effect| match effect {
            Effect::Control(Control::Work(WorkCall::Snapshot { request_id, .. })) => {
                Some(*request_id)
            }
            _ => None,
        })
        .expect("work snapshot request");
    let value = serde_json::json!({
        "sessionId": "s1", "revision": 1, "now": 1000, "available": true,
        "capabilities": {"jobs": true, "subagents": false, "workflows": false,
                         "interrupt": false, "jobStop": true},
        "counts": {"workflows": 0, "subagents": 0, "jobs": 1},
        "workflows": [], "subagents": [],
        "jobs": [{"id": "bash-1", "kind": "bash", "label": "cargo test",
                  "state": "running", "startedAt": 0, "progress": "42s",
                  "ownership": "this-session"}]
    });
    let event = crate::work::model::complete(
        WorkCall::Snapshot {
            request_id,
            since: None,
            costs: true,
            whole_workflows: Vec::new(),
        },
        &value,
        None,
        "s1",
    )
    .unwrap();
    app.apply(Update::Work(event));
    let effects = app.take_effects();
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::Control(Control::Work(WorkCall::JobOutput { active: true, .. }))
        )),
        "{effects:?}"
    );
    assert!(
        app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))
            .is_none()
    );
    let effects = app.take_effects();
    assert_eq!(effects.len(), 2, "{effects:?}");
    assert!(matches!(
        &effects[0],
        Effect::Control(Control::Work(WorkCall::JobOutput { job_id, active: false }))
            if job_id == "bash-1"
    ));
    assert!(matches!(
        &effects[1],
        Effect::Control(Control::Work(WorkCall::Watch { active: false }))
    ));
}

#[test]
fn work_key_action_call_is_returned_not_queued_twice() {
    use crate::work::model::WorkCall;
    let mut app = app();
    app.bridge = true;
    app.open_work(Instant::now());
    app.tick(Instant::now());
    let request_id = app
        .take_effects()
        .iter()
        .find_map(|effect| match effect {
            Effect::Control(Control::Work(WorkCall::Snapshot { request_id, .. })) => {
                Some(*request_id)
            }
            _ => None,
        })
        .expect("work snapshot request");
    let value = serde_json::json!({
        "sessionId": "s1", "revision": 1, "now": 1000, "available": true,
        "capabilities": {"jobs": false, "subagents": true, "workflows": false,
                         "interrupt": true, "jobStop": false},
        "counts": {"workflows": 0, "subagents": 1, "jobs": 0},
        "workflows": [], "jobs": [],
        "subagents": [{"id": "child", "runId": "epoch-1", "backend": "spawn",
                       "label": "Architect", "local": true, "startedAt": 0,
                       "busy": true, "interruptible": true}]
    });
    let event = crate::work::model::complete(
        WorkCall::Snapshot {
            request_id,
            since: None,
            costs: true,
            whole_workflows: Vec::new(),
        },
        &value,
        None,
        "s1",
    )
    .unwrap();
    app.apply(Update::Work(event));
    app.take_effects();
    assert_eq!(press(&mut app, KeyCode::Char('x')), None);
    release(&mut app, 'x');
    let effect = press(&mut app, KeyCode::Char('x'));
    assert!(
        matches!(
            &effect,
            Some(Effect::Control(Control::Work(WorkCall::Interrupt { run_id, .. })))
                if run_id.as_str() == "epoch-1"
        ),
        "{effect:?}"
    );
    assert!(app.take_effects().is_empty());
}

#[test]
fn work_summary_updates_while_closed_and_clears_with_the_session() {
    use crate::work::model::{WorkCapabilities, WorkCounts, WorkEvent};
    let mut app = app();
    app.apply(Update::Work(WorkEvent::Changed {
        session: "s1".into(),
        revision: 4,
        available: true,
        capabilities: WorkCapabilities {
            jobs: true,
            subagents: true,
            workflows: true,
            interrupt: true,
            job_stop: true,
            conversations: false,
            facts: false,
            select_model: false,
            message: false,
            schedules: true,
        },
        counts: WorkCounts {
            workflows: 1,
            subagents: 3,
            jobs: 2,
            schedules: 0,
        },
        activity: false,
    }));
    assert_eq!(app.work.summary.counts.subagents, 3);
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
    terminal
        .draw(|frame| crate::view::render(&mut app, frame))
        .unwrap();
    let shown: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(shown.contains("1 workflow · 3 subagents · 2 jobs"));
    assert!(shown.contains("/work"));
    app.apply(Update::SessionChanged {
        session: "s2".into(),
        resumed: false,
    });
    assert_eq!(app.work.summary, Default::default());
}

#[test]
fn work_highlight_stays_beside_a_pending_sign_in() {
    use crate::work::model::{WorkCounts, WorkEvent};
    crate::theme::with_test_palette("tide", || {
        let mut app = app();
        app.apply(Update::Work(WorkEvent::Watch {
            session: "s1".into(),
            revision: 1,
            available: true,
            capabilities: Default::default(),
            counts: WorkCounts {
                workflows: 0,
                subagents: 0,
                jobs: 1,
                schedules: 0,
            },
        }));
        app.signing_in = Some(AuthAttempt {
            id: 1,
            provider: "fixture".into(),
            cancelling: false,
        });
        let footer = |app: &mut App, width: u16| {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 20)).unwrap();
            terminal
                .draw(|frame| crate::view::render(app, frame))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let cells: Vec<_> = (0..width).map(|x| buffer[(x, 19)].clone()).collect();
            let row: String = cells.iter().map(|cell| cell.symbol()).collect();
            (row, cells)
        };
        let t = crate::theme::get();
        let (row, cells) = footer(&mut app, 100);
        assert!(
            row.starts_with("  ● ready ◆ 1 job · /work • Sign-in pending · Esc cancel"),
            "{row}"
        );
        let count = &cells["  ● ready ◆ ".chars().count()];
        assert_eq!(count.fg, t.accent);
        assert!(count.modifier.contains(ratatui::style::Modifier::BOLD));
        let auth = &cells[row[..row.find("Sign-in").unwrap()].chars().count()];
        assert_eq!(auth.symbol(), "S");
        assert!(!auth.modifier.contains(ratatui::style::Modifier::BOLD));
        // On a narrow row the transient status keeps its room.
        let (row, _) = footer(&mut app, 40);
        assert!(row.starts_with("  ● ready • Sign-in pending"), "{row}");
        app.signing_in = None;
        let (row, _) = footer(&mut app, 40);
        assert!(row.starts_with("  ● ready ◆ 1 • Enter send"), "{row}");
    });
}

#[test]
fn work_snapshot_renders_authoritative_roster_in_the_modal() {
    use crate::work::model::WorkCall;
    let mut app = app();
    app.bridge = true;
    app.open_work(Instant::now());
    app.tick(Instant::now());
    let effects = app.take_effects();
    let request_id = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::Control(Control::Work(WorkCall::Snapshot { request_id, .. })) => {
                Some(*request_id)
            }
            _ => None,
        })
        .expect("work snapshot request");
    let value = serde_json::json!({
        "sessionId": "s1", "revision": 1, "now": 1000, "available": true,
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
    });
    let event = crate::work::model::complete(
        WorkCall::Snapshot {
            request_id,
            since: None,
            costs: true,
            whole_workflows: Vec::new(),
        },
        &value,
        None,
        "s1",
    )
    .unwrap();
    app.apply(Update::Work(event));
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(96, 30)).unwrap();
    terminal
        .draw(|frame| crate::view::render(&mut app, frame))
        .unwrap();
    let shown: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(shown.contains("Running "));
    assert!(shown.contains("3 running"));
    assert!(shown.contains("Architect"));
    assert!(shown.contains("Reading"));
    assert!(shown.contains("Implementation"));
    assert!(shown.contains("esc close"));
}

#[cfg(feature = "voice")]
#[test]
fn opening_work_cancels_capture_instead_of_recording_hidden() {
    use crate::voice::Mode;
    let mut app = app();
    app.bridge = true;
    app.voice_set_mode(Mode::Tap);
    app.voice_start();
    assert_eq!(app.voice_state, crate::voice::State::Recording);
    app.open_work(Instant::now());
    assert_ne!(app.voice_state, crate::voice::State::Recording);
}

#[test]
fn approval_takes_priority_and_tears_work_down() {
    let mut app = app();
    app.bridge = true;
    app.apply(Update::Running(true));
    app.open_work(Instant::now());
    app.take_effects();
    app.apply(Update::Approval(crate::transport::Approval {
        ticket: 7,
        tool: "fixture-write".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    assert!(app.modal.is_none(), "approval owns the keyboard");
    assert!(app.approval_active());
    let effects = app.take_effects();
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::Control(Control::Work(WorkCall::Watch { active: false }))
    )));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Interrupt))
    );
}

#[test]
fn esc_closes_work_instead_of_scrolling_the_transcript_or_interrupting() {
    let mut app = app();
    app.bridge = true;
    app.apply(Update::Running(true));
    app.viewport.page(-1, Instant::now());
    let intent = app.viewport.intent();
    app.open_work(Instant::now());
    app.take_effects();
    assert!(
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .is_none()
    );
    assert!(app.modal.is_none());
    assert_eq!(app.viewport.intent(), intent);
    assert!(app.running);
    let effects = app.take_effects();
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Interrupt))
    );
}

#[test]
fn work_without_a_bridge_is_explicit_and_makes_no_requests() {
    let mut app = app();
    app.bridge = false;
    app.open_work(Instant::now());
    assert!(matches!(app.modal, Some(Modal::Work(_))));
    assert!(app.take_effects().is_empty());
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| crate::view::render(&mut app, frame))
        .unwrap();
    let shown: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(shown.contains("Harness bridge"));
}

/// An outcome Harness never confirmed is shown, never resent: no
/// update about an uncertain mutation raises a follow-up effect.
#[test]
fn uncertain_outcomes_raise_no_follow_up_mutation() {
    let mut app = app();
    app.apply(Update::Ready);
    app.apply(Update::Bridge(true));
    app.admitting = true;
    for update in [
        Update::SubmissionUncertain("Timed out waiting for the steer receipt".into()),
        Update::Failed(
            "Timed out waiting for the Harness bridge · the change may not have been \
                 applied; reopen /providers to check"
                .into(),
        ),
        Update::Failed(
            "Interrupt not confirmed: Timed out waiting for the Harness bridge. \
                 It may already have been applied."
                .into(),
        ),
        Update::ModelChange(ModelChange::Unconfirmed),
    ] {
        app.apply(update);
    }
    assert!(!app.admitting);
    assert!(app.take_effects().is_empty());
}

fn compaction_started(app: &mut App, id: &str, turn: Option<u64>) {
    app.apply(Update::Compaction(Compaction::Started {
        id: id.into(),
        turn,
    }));
}

fn compaction_ended(app: &mut App, id: &str, outcome: CompactionOutcome) {
    app.apply(Update::Compaction(Compaction::Ended {
        id: id.into(),
        outcome,
    }));
}

#[test]
fn automatic_compaction_is_a_checkpoint_inside_its_turn() {
    let mut app = app();
    app.apply(Update::TurnStarted);
    app.apply(Update::Running(true));
    let turn_clock = app.started;
    assert!(turn_clock.is_some());
    compaction_started(&mut app, "a", Some(1));
    assert_eq!(app.compacting.as_deref(), Some("a"));
    // A late end of another attempt does not settle this one.
    compaction_ended(&mut app, "old", CompactionOutcome::Abandoned);
    assert_eq!(app.compacting.as_deref(), Some("a"));
    compaction_ended(&mut app, "a", CompactionOutcome::Succeeded);
    assert!(app.compacting.is_none());
    // The turn keeps running on its own clock.
    assert!(app.running && app.busy());
    assert_eq!(app.started, turn_clock);
    assert_eq!(
        texts(&app)
            .iter()
            .filter(|text| text.contains("Context compacted"))
            .count(),
        1
    );
}

/// Harness runs a manual `/compact` as idle maintenance, so the
/// session never reports running; Esc must still cancel it.
#[test]
fn esc_cancels_an_own_compaction_through_the_bridge_and_shows_one_result() {
    let cancel = |id: &str| Some(Effect::Control(Control::CancelCompaction { id: id.into() }));
    let mut app = app();
    app.apply(Update::Bridge(true));
    type_text(&mut app, "/compact");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/compact".into()))
    );
    // Before the attempt opens there is nothing to cancel.
    assert_eq!(app.cancellable_compaction(), None);
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    compaction_started(&mut app, "m", None);
    assert!(!app.running);
    assert_eq!(app.cancellable_compaction(), Some("m"));
    assert_eq!(press(&mut app, KeyCode::Esc), cancel("m"));
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("Cancelling compaction")
    );
    // Best effort: a repeat asks again rather than being swallowed.
    assert_eq!(press(&mut app, KeyCode::Esc), cancel("m"));
    // Ctrl-C on an empty prompt cancels too; with a draft it clears it first.
    let ctrl_c = |app: &mut App| chord(app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    type_text(&mut app, "next");
    assert_eq!(ctrl_c(&mut app), None);
    assert!(app.draft.is_empty());
    assert_eq!(ctrl_c(&mut app), cancel("m"));
    assert!(app.quit_armed.is_none(), "cancelling never arms quit");

    // Harness's own result is the one outcome shown; the tracker
    // reports the held end as `Reported`.
    compaction_ended(&mut app, "m", CompactionOutcome::Reported);
    assert_eq!(app.cancellable_compaction(), None);
    app.apply(Update::Accepted);
    app.apply(Update::CommandDone {
        text: "Compaction cancelled.".into(),
        error: true,
    });
    app.apply(Update::Settled { error: None });
    assert_eq!(
        texts(&app),
        [
            "notice:Harness command · /compact",
            "error:Compaction cancelled."
        ]
    );
    assert!(!app.busy() && app.compacting.is_none());
    // Afterwards Esc is ordinary again.
    type_text(&mut app, "draft");
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(app.draft.is_empty());
}

#[test]
fn esc_never_cancels_compaction_without_the_bridge_or_inside_a_turn() {
    // No bridge: Esc keeps its ordinary meaning and nothing is sent.
    let mut idle = app();
    compaction_started(&mut idle, "m", None);
    assert_eq!(idle.cancellable_compaction(), None);
    type_text(&mut idle, "draft");
    assert_eq!(press(&mut idle, KeyCode::Esc), None);
    assert_eq!(press(&mut idle, KeyCode::Esc), None);
    assert!(idle.draft.is_empty());
    assert!(idle.take_effects().is_empty());

    // Inside a turn the turn's own interrupt stops it.
    let mut turn = app();
    turn.apply(Update::Bridge(true));
    turn.apply(Update::TurnStarted);
    turn.apply(Update::Running(true));
    compaction_started(&mut turn, "a", Some(1));
    assert_eq!(turn.cancellable_compaction(), None);
    assert_eq!(press(&mut turn, KeyCode::Esc), Some(Effect::Interrupt));
}

#[test]
fn idle_compaction_runs_the_activity_clock_without_a_turn() {
    let mut app = app();
    assert!(app.started.is_none());
    compaction_started(&mut app, "m", None);
    assert!(app.started.is_some() && !app.busy() && !app.running);
    compaction_ended(
        &mut app,
        "m",
        CompactionOutcome::Failed("summarizer: timeout".into()),
    );
    assert!(app.started.is_none() && app.compacting.is_none());
    assert_eq!(
        texts(&app).last().unwrap(),
        "error:Compaction failed: summarizer: timeout"
    );

    // Outcomes that claim nothing leave the transcript alone.
    let before = texts(&app).len();
    for outcome in [CompactionOutcome::Reported, CompactionOutcome::Abandoned] {
        compaction_started(&mut app, "n", None);
        compaction_ended(&mut app, "n", outcome);
        assert!(app.compacting.is_none() && app.started.is_none());
    }
    assert_eq!(texts(&app).len(), before);
    compaction_started(&mut app, "u", None);
    compaction_ended(&mut app, "u", CompactionOutcome::Unconfirmed);
    assert_eq!(
        texts(&app).last().unwrap(),
        "notice:Compaction ended without a recorded summary"
    );
    assert!(!texts(&app).iter().any(|text| text.contains('✓')));
}

#[test]
fn compaction_status_does_not_survive_a_lost_or_replaced_session() {
    let mut app = app();
    compaction_started(&mut app, "a", None);
    app.apply(Update::Disconnected("gone".into()));
    assert!(app.compacting.is_none());

    let mut app = self::app();
    compaction_started(&mut app, "a", None);
    app.session_started("s2".into());
    assert!(app.compacting.is_none() && app.started.is_none());
}

#[test]
fn compaction_notices_keep_a_scrolled_viewport_and_the_draft() {
    let mut app = app();
    let now = Instant::now();
    frame(&mut app, now);
    key_at(&mut app, KeyCode::PageUp, now);
    assert_eq!(app.viewport.intent(), Intent::Row(21));
    app.draft.set("half-written");
    compaction_started(&mut app, "a", None);
    compaction_ended(&mut app, "a", CompactionOutcome::Succeeded);
    assert_eq!(app.viewport.intent(), Intent::Row(21));
    assert_eq!(app.draft.text(), "half-written");
}

#[test]
fn only_observed_compaction_outcomes_mark_the_session_and_refresh_context() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    assert!(!app.session_live && app.take_effects().is_empty());
    // Reported and abandoned ends assert nothing about history: the
    // command's or turn's settlement does the refresh instead.
    for outcome in [CompactionOutcome::Reported, CompactionOutcome::Abandoned] {
        compaction_ended(&mut app, "x", outcome);
        assert!(!app.session_live);
        assert!(app.take_effects().is_empty());
    }
    // An observed end refreshes even without a live status for its id
    // (a history attempt that ends live).
    compaction_ended(&mut app, "y", CompactionOutcome::Failed("boom".into()));
    assert!(app.session_live);
    assert!(matches!(
        app.take_effects().as_slice(),
        [Effect::Control(Control::SessionInfo {
            include_model: false,
            ..
        })]
    ));
}

#[test]
fn the_activity_clock_follows_connection_and_compaction_together() {
    let mut app = app();
    compaction_started(&mut app, "m", None);
    let clock = app.started;
    assert!(clock.is_some());
    // A failed resume leaves the old session, and its attempt, attached.
    app.apply(Update::Resuming);
    assert!(app.started.is_some());
    app.apply(Update::ResumeFailed("fixture failure".into()));
    assert_eq!(app.compacting.as_deref(), Some("m"));
    assert!(app.started.is_some());
    // An unattached session runs no clock, whatever was open.
    app.apply(Update::StartupResumeFailed("fixture failure".into()));
    assert!(app.started.is_none());
    app.apply(Update::Disconnected("gone".into()));
    assert!(app.started.is_none() && app.compacting.is_none());
}

#[test]
fn startup_resume_failure_settles_the_token_display() {
    let mut app = app();
    let start = Instant::now();
    app.apply_at(Update::TurnStarted, start);
    app.apply_at(
        Update::Usage {
            input: 10,
            output: 240,
            prompt_tokens: None,
            route: None,
        },
        start,
    );
    assert!(app.token_display.animating());
    assert_eq!(app.output_tokens_shown(), 0);
    app.apply_at(Update::StartupResumeFailed("fixture failure".into()), start);
    assert!(app.started.is_none());
    assert!(!app.token_display.animating());
    assert_eq!(app.output_tokens_shown(), 240);
}

fn find_fixture() -> App {
    let mut app = app();
    app.apply(Update::TurnStarted);
    app.push(Cell::User("prompt alpha".into()));
    app.apply(Update::ToolCall {
        id: "call-1".into(),
        name: "bash".into(),
        arguments: r#"{"command":"cargo check"}"#.into(),
    });
    app.apply(Update::ToolResult {
        id: "call-1".into(),
        output: "line 1\nline 2 E0425 folded\nline 3".into(),
        error: false,
        diffs: None,
    });
    app.apply(Update::Reply("later reply E0425".into()));
    app.apply(Update::TurnEnded { problem: None });
    app
}

#[test]
fn find_command_and_ctrl_f_open_without_touching_draft_cursor_or_attachments() {
    let mut app = find_fixture();

    // Explicit slash command dispatch.
    type_text(&mut app, "/find E0425");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    let find = app.find.as_ref().expect("find opened by /find");
    assert_eq!(find.query.text(), "E0425");
    assert_eq!(find.position(), Some((1, 2)));
    assert_eq!(
        find.current_match().unwrap().field,
        crate::transcript::FindField::ToolResult
    );
    assert!(app.draft.is_empty());
    press(&mut app, KeyCode::Esc);
    assert!(app.find.is_none());

    // Ctrl-F with a draft and attachments: only the find query changes.
    let mut app = find_fixture();
    app.draft.set("half draft");
    app.draft.left();
    app.draft.left();
    let cursor = app.draft.layout(40).cursor;
    app.staged.push(staged_image("keep.png"));
    app.staged_ids.push(7);
    let staged_ids = app.staged_ids.clone();
    assert_eq!(
        chord(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL),
        None
    );
    assert!(app.find.is_some());
    assert_eq!(app.draft.text(), "half draft");
    type_text(&mut app, "e0425");
    assert_eq!(app.find.as_ref().unwrap().query.text(), "e0425");
    assert_eq!(app.find.as_ref().unwrap().position(), Some((1, 2)));
    assert_eq!(app.draft.text(), "half draft");
    assert_eq!(app.draft.layout(40).cursor, cursor);
    assert_eq!(app.staged.len(), 1);
    assert_eq!(app.staged_ids, staged_ids);

    // Enter / Shift-Enter and Ctrl-N / Ctrl-P step and wrap.
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.find.as_ref().unwrap().position(), Some((2, 2)));
    assert!(!app.find.as_ref().unwrap().wrapped);
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.find.as_ref().unwrap().position(), Some((1, 2)));
    assert!(app.find.as_ref().unwrap().wrapped);
    assert_eq!(
        chord(&mut app, KeyCode::Char('n'), KeyModifiers::CONTROL),
        None
    );
    assert_eq!(app.find.as_ref().unwrap().position(), Some((2, 2)));
    assert!(!app.find.as_ref().unwrap().wrapped);
    assert_eq!(
        chord(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL),
        None
    );
    assert_eq!(app.find.as_ref().unwrap().position(), Some((1, 2)));
    assert_eq!(
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
        None
    );
    assert_eq!(app.find.as_ref().unwrap().position(), Some((2, 2)));
    assert!(app.find.as_ref().unwrap().wrapped);

    // Editing the query still leaves the draft and its cursor untouched.
    press(&mut app, KeyCode::Backspace);
    assert_eq!(app.find.as_ref().unwrap().query.text(), "e042");
    assert_eq!(app.draft.text(), "half draft");
    assert_eq!(app.draft.layout(40).cursor, cursor);
    app.paste("chec\nk");
    assert_eq!(app.find.as_ref().unwrap().query.text(), "e042chec k");
    assert_eq!(app.draft.text(), "half draft");
    assert_eq!(app.staged_ids, staged_ids);

    // Esc cancels and preserves the draft, cursor and attachments.
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(app.find.is_none());
    assert_eq!(app.draft.text(), "half draft");
    assert_eq!(app.draft.layout(40).cursor, cursor);
    assert_eq!(app.staged.len(), 1);
    assert_eq!(app.staged_ids, staged_ids);
}

#[test]
fn find_empty_query_no_hits_and_shortcut_keeps_slash_commands() {
    let mut bare = app();
    type_text(&mut bare, "/find");
    assert_eq!(press(&mut bare, KeyCode::Enter), None);
    let find = bare.find.as_ref().expect("bare /find opens");
    assert_eq!(find.query.text(), "");
    assert!(find.is_empty());
    assert_eq!(find.position(), None);
    type_text(&mut bare, "missing");
    let find = bare.find.as_ref().unwrap();
    assert_eq!(find.query.text(), "missing");
    assert!(find.is_empty());
    assert_eq!(find.position(), None);
    assert_eq!(press(&mut bare, KeyCode::Enter), None);
    assert!(bare.find.as_ref().unwrap().is_empty());
    press(&mut bare, KeyCode::Esc);

    // '/' still completes in the composer; Ctrl-F with that draft keeps
    // it and hides completion while find owns typing.
    let mut composer = app();
    press(&mut composer, KeyCode::Char('/'));
    assert_eq!(composer.draft.text(), "/");
    assert!(!composer.suggestions().is_empty());
    assert_eq!(
        chord(&mut composer, KeyCode::Char('f'), KeyModifiers::CONTROL),
        None
    );
    assert!(composer.find.is_some());
    assert_eq!(composer.draft.text(), "/");
    assert!(composer.suggestions().is_empty());
    press(&mut composer, KeyCode::Esc);
    assert!(composer.find.is_none());
    assert_eq!(composer.draft.text(), "/");
    assert!(!composer.suggestions().is_empty());
    // The closing Escape owns its guard; a later press clears the draft.
    let later = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(
        composer.key_at(later, Instant::now() + Duration::from_secs(1)),
        None
    );
    assert!(composer.draft.is_empty());
    assert_eq!(
        chord(&mut composer, KeyCode::Char('r'), KeyModifiers::CONTROL),
        None
    );
    assert!(matches!(composer.modal, Some(Modal::History { .. })));
    assert!(composer.draft.is_empty());
}

#[test]
fn find_origin_and_counts_survive_incoming_replies_without_stealing_focus() {
    let mut app = find_fixture();
    app.draft.set("draft");
    assert_eq!(
        chord(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL),
        None
    );
    type_text(&mut app, "e0425");
    let before = app.find.as_ref().unwrap().current_match().unwrap();
    assert!(app.find.as_ref().unwrap().origin.tail);
    app.apply(Update::Reply("an unrelated arrival".into()));
    app.sync_find();
    let find = app.find.as_ref().unwrap();
    assert_eq!(find.query.text(), "e0425");
    assert_eq!(find.current_match(), Some(before));
    assert_eq!(find.position(), Some((1, 2)));
    assert!(find.origin.tail);
    assert_eq!(app.draft.text(), "draft");
    assert!(app.modal.is_none());
    // Typing still edits the query, not the draft.
    type_text(&mut app, "x");
    assert_eq!(app.find.as_ref().unwrap().query.text(), "e0425x");
    assert_eq!(app.draft.text(), "draft");
    press(&mut app, KeyCode::Backspace);
    // A new matching reply updates the total while the current match stays.
    app.apply(Update::Reply("another E0425 reply".into()));
    app.sync_find();
    let find = app.find.as_ref().unwrap();
    assert_eq!(find.current_match(), Some(before));
    assert_eq!(find.position(), Some((1, 3)));
    assert_eq!(app.draft.text(), "draft");
}

#[test]
fn find_session_switch_clears_the_search() {
    let mut app = find_fixture();
    assert_eq!(
        chord(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL),
        None
    );
    type_text(&mut app, "E0425");
    assert!(app.find.is_some());
    app.apply(Update::SessionChanged {
        session: "s2".into(),
        resumed: false,
    });
    assert!(app.find.is_none());
    assert!(app.draft.is_empty());
}

#[test]
fn find_eviction_refreshes_counts_selects_surviving_match_and_anchor() {
    let mut app = app();
    app.transcript.push(Cell::Assistant("old E0425".into()));
    for n in 0..509 {
        app.transcript.push(Cell::Notice(format!("notice {n}")));
    }
    app.transcript.push(Cell::Notice("fill".into()));
    assert_eq!(app.transcript.cells().count(), 512);
    assert_eq!(
        chord(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL),
        None
    );
    type_text(&mut app, "e0425");
    assert_eq!(app.find.as_ref().unwrap().position(), Some((1, 1)));
    let old_match = app.find.as_ref().unwrap().current_match().unwrap();
    assert_eq!(old_match.cell, 1);
    // Pretend find was opened while reading history at the old cell and
    // the first navigation scroll was consumed by a frame.
    app.find.as_mut().unwrap().origin = crate::find::FindOrigin {
        tail: false,
        anchor: Some((1, 0)),
        live_anchor: None,
    };
    app.find.as_mut().unwrap().scroll_pending = false;

    // A new match arrives; the old cell still survives, so current stays.
    app.transcript.push(Cell::Assistant("fresh E0425".into()));
    app.sync_find();
    let find = app.find.as_ref().unwrap();
    assert_eq!(find.position(), Some((1, 2)));
    assert_eq!(find.current_match(), Some(old_match));
    assert!(!find.scroll_pending);

    // Next push evicts the old match's cell: choose the surviving match.
    app.transcript.push(Cell::Notice("one more".into()));
    app.sync_find();
    let find = app.find.as_ref().unwrap();
    assert_eq!(find.position(), Some((1, 1)));
    let survivor = find.current_match().unwrap();
    assert!(survivor.cell > old_match.cell);
    assert_eq!(survivor.field, crate::transcript::FindField::Reply);
    assert!(find.scroll_pending);
    // Closing relocates the evicted origin anchor to the next surviving
    // cell instead of a stale row.
    app.close_find();
    assert!(app.find.is_none());
    assert_eq!(app.anchor, Some((2, 0)));
}

#[test]
fn find_typing_keys_are_owned_by_find_not_composer_history_or_view() {
    let mut app = find_fixture();
    app.draft.set("independent draft");
    assert_eq!(
        chord(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL),
        None
    );
    type_text(&mut app, "E0425");
    // Digits/letters and navigation keys edit the find query, not modes.
    assert_eq!(app.display, Display::Normal);
    assert!(app.modal.is_none());
    assert_eq!(app.draft.text(), "independent draft");
    let query = app.find.as_ref().unwrap().query.text().to_owned();
    assert_eq!(query, "E0425");
    // Alt-F / arrows move the find query cursor, not the draft's.
    chord(&mut app, KeyCode::Char('f'), KeyModifiers::ALT);
    assert_eq!(app.draft.text(), "independent draft");
}

#[test]
fn find_pin_survives_view_and_diffs_relayouts_and_arrivals() {
    let mut app = app();
    for n in 0..30 {
        let text = match n {
            27 => "last E0425 target".to_owned(),
            _ => format!("relayout filler {n}"),
        };
        app.transcript.push(Cell::Assistant(text));
    }
    assert_eq!(
        chord(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL),
        None
    );
    type_text(&mut app, "E0425");
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 16)).unwrap();
    let mut draw = |app: &mut App| {
        terminal
            .draw(|frame| crate::view::render(app, frame))
            .unwrap();
    };
    draw(&mut app);
    let m = app.find.as_ref().unwrap().current_match().unwrap();
    let check = |app: &App, context: &str| {
        let view = app.selection.view().unwrap();
        let row = app.transcript.find_row(&m).unwrap();
        assert!(
            view.top <= row && row < view.top + view.page,
            "{context}: match row {row} outside {}..{}",
            view.top,
            view.top + view.page
        );
        assert!(
            app.viewport.find_pinned(),
            "{context}: find pin was dropped"
        );
    };
    check(&app, "opened");
    app.set_display(Display::Detailed);
    draw(&mut app);
    check(&app, "after /view switch");
    app.apply(Update::Reply("late after view switch".into()));
    draw(&mut app);
    check(&app, "after arrival following /view");
    app.set_diffs("off");
    draw(&mut app);
    check(&app, "after /diffs switch");
    app.apply(Update::Reply("late after diffs switch".into()));
    draw(&mut app);
    check(&app, "after arrival following /diffs");
    // Explicit browsing still releases the pin.
    app.viewport.wheel(false, Instant::now());
    draw(&mut app);
    assert!(!app.viewport.find_pinned());
}

fn tool_call(app: &mut App, id: &str, path: &str, output: Option<&str>, error: bool) {
    app.apply(Update::ToolCall {
        id: id.into(),
        name: "read_file".into(),
        arguments: format!(r#"{{"path":"{path}"}}"#),
    });
    if let Some(output) = output {
        app.apply(Update::ToolResult {
            id: id.into(),
            output: output.into(),
            error,
            diffs: None,
        });
    }
}

fn three_run_app() -> App {
    let mut app = app();
    app.apply(Update::Bridge(true));
    for (turn, (first, second)) in [
        (("a", "alpha.txt"), ("b", "beta.txt")),
        (("c", "gamma.txt"), ("d", "delta.txt")),
        (("e", "epsilon.txt"), ("f", "zeta.txt")),
    ]
    .into_iter()
    .enumerate()
    {
        app.apply(Update::TurnStarted);
        tool_call(
            &mut app,
            first.0,
            first.1,
            Some(&format!("{}-1\n{}-2", first.0, first.0)),
            false,
        );
        tool_call(
            &mut app,
            second.0,
            second.1,
            Some(&format!("{}-1\n{}-2", second.0, second.0)),
            false,
        );
        app.apply(Update::Reply(format!("reply {turn}")));
        app.apply(Update::TurnEnded { problem: None });
        app.apply(Update::Running(false));
    }
    app
}

fn picker_items(app: &App) -> Vec<Item> {
    match &app.modal {
        Some(Modal::Picker { picker, .. }) => picker.items.clone(),
        _ => panic!("expected an open picker"),
    }
}

fn picker_hint(app: &App) -> String {
    match &app.modal {
        Some(Modal::Picker { picker, .. }) => picker.hint.clone(),
        _ => panic!("expected an open picker"),
    }
}

fn picker_current(app: &App) -> Option<Item> {
    match &app.modal {
        Some(Modal::Picker { picker, .. }) => picker.current().cloned(),
        _ => None,
    }
}

#[test]
fn keyboard_run_inspector_opens_inspects_and_folds_one_run_across_modes() {
    let ctrl_t = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    for display in [Display::Focus, Display::Normal, Display::Detailed] {
        let mut app = three_run_app();
        app.set_display(display);
        app.paste("keep draft");
        let staged = staged_image("shot one.png");
        app.staged.push(staged.clone());
        let before = app.transcript.runs(app.transcript_view());
        assert_eq!(before.len(), 3, "{display:?}");
        assert_eq!(
            before.iter().map(|run| run.ordinal).collect::<Vec<_>>(),
            [1, 1, 1]
        );
        assert_eq!(before[1].calls[0].context, "gamma.txt");

        // Ctrl-T opens completed results first, preserving its existing
        // title/Enter behavior, then toggles to every run.
        assert_eq!(app.key(ctrl_t), None);
        assert_eq!(app.picker_kind(), Some(&PickerKind::ToolOutputs));
        assert!(picker_hint(&app).contains("ctrl+t runs"));
        assert_eq!(app.key(ctrl_t), None);
        assert_eq!(app.picker_kind(), Some(&PickerKind::ToolRuns));
        assert!(picker_hint(&app).contains("ctrl+t results"));
        let items = picker_items(&app);
        assert_eq!(items.len(), 3, "{display:?}");
        assert!(items.iter().all(|item| item.value.starts_with("run:")));
        assert!(
            items
                .iter()
                .any(|item| item.label.contains("▸ closed") || item.label.contains("▾ open")),
            "{items:#?}"
        );
        assert!(items.iter().any(|item| item.detail.contains("gamma.txt")));

        // Select run 2 (items are newest first) and toggle only that run.
        press(&mut app, KeyCode::Down);
        assert_eq!(app.key(enter), None);
        assert!(app.modal.is_none());
        assert_eq!(app.display, display);
        assert_eq!(app.draft.text(), "keep draft");
        assert_eq!(app.staged, vec![staged.clone()]);
        let after = app.transcript.runs(app.transcript_view());
        let changed: Vec<_> = after
            .iter()
            .filter(|run| {
                before
                    .iter()
                    .find(|old| old.id == run.id)
                    .is_some_and(|old| old.open != run.open)
            })
            .collect();
        assert_eq!(changed.len(), 1, "{display:?}: {after:#?}");
        assert_eq!(changed[0].ordinal, 1, "{display:?}");
        assert!(
            changed[0]
                .calls
                .iter()
                .any(|call| call.context == "delta.txt")
        );

        // The same inspector preserves result selection and Enter, and
        // Esc returns to the intact draft without changing the mode.
        assert_eq!(app.key(ctrl_t), None);
        assert_eq!(app.picker_kind(), Some(&PickerKind::ToolOutputs));
        app.paste("gamma");
        assert!(
            picker_current(&app).is_some_and(|item| item.detail.contains("gamma.txt")),
            "{display:?}"
        );
        assert_eq!(app.key(enter), None);
        assert!(app.modal.is_none());
        let expanded: Vec<_> = app
            .transcript
            .tool_outputs()
            .filter(|(_, pinned)| *pinned)
            .map(|(tool, _)| tool.id.clone())
            .collect();
        assert_eq!(expanded, ["c"]);
        assert_eq!(app.display, display);

        // Fold that run again from the keyboard.
        assert_eq!(app.key(ctrl_t), None);
        assert_eq!(app.key(ctrl_t), None);
        app.paste("gamma");
        assert!(
            picker_current(&app).is_some_and(|item| item.detail.contains("gamma.txt")),
            "{display:?}"
        );
        assert_eq!(app.key(enter), None);
        let folded = app.transcript.runs(app.transcript_view());
        let run = folded
            .iter()
            .find(|run| run.calls.iter().any(|call| call.context == "gamma.txt"))
            .unwrap();
        assert_eq!(
            run.open,
            before.iter().find(|old| old.id == run.id).unwrap().open
        );
        assert_eq!(app.draft.text(), "keep draft");
        assert_eq!(app.staged, [staged]);
        assert_eq!(app.display, display);

        // Esc closes the inspector first and never interrupts or clears.
        assert_eq!(app.key(ctrl_t), None);
        assert_eq!(app.key(esc), None);
        assert!(app.modal.is_none());
        assert_eq!(app.draft.text(), "keep draft");
        assert!(app.take_effects().is_empty());
    }
}

#[test]
fn keyboard_run_inspector_keeps_its_target_when_results_arrive_and_loses_it_on_eviction() {
    let ctrl_t = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let mut app = app();
    app.apply(Update::TurnStarted);
    app.apply(Update::Running(true));
    tool_call(&mut app, "running", "late.txt", None, false);
    app.apply(Update::Reply("between".into()));
    tool_call(&mut app, "done", "done.txt", Some("ok"), false);

    // Open the run inspector on the pending call; the result arrives while
    // it is focused. The target keeps its identity and can be toggled.
    assert_eq!(app.key(ctrl_t), None);
    assert_eq!(app.key(ctrl_t), None);
    assert_eq!(app.picker_kind(), Some(&PickerKind::ToolRuns));
    let before = app.transcript.runs(app.transcript_view());
    let pending = before
        .iter()
        .find(|run| run.calls.iter().any(|call| call.running))
        .unwrap();
    let focused = picker_items(&app)
        .iter()
        .find(|item| item.label.contains("…"))
        .unwrap()
        .value
        .clone();
    assert_eq!(focused, format!("run:{}", pending.id), "{before:#?}");
    app.paste("late.txt");
    assert!(
        picker_current(&app).is_some_and(|item| item.detail.contains("late.txt")),
        "{before:#?}"
    );
    let _ = app
        .transcript
        .update_tool("running", "late result", false, None);
    app.sync_tool_inspector();
    assert!(!picker_hint(&app).contains("left transcript"));
    assert_eq!(
        picker_items(&app)
            .iter()
            .find(|item| item.label.contains("…")),
        None,
        "the running label should refresh after the result"
    );
    assert_eq!(app.key(enter), None);
    let after = app.transcript.runs(app.transcript_view());
    assert!(after.iter().any(|run| run.id == pending.id && run.open));

    // Evicting a run's first call re-heads it with a new id. The old
    // target disappears instead of sliding onto the new run; Enter is
    // inert until the user explicitly moves to the surviving run.
    let mut app = self::app();
    tool_call(&mut app, "a", "a.txt", Some("a"), false);
    tool_call(&mut app, "b", "b.txt", Some("b"), false);
    let old = app.transcript.runs(app.transcript_view())[0].id;
    assert_eq!(app.key(ctrl_t), None);
    assert_eq!(app.key(ctrl_t), None);
    // Add enough retained cells to evict the old lead once 512 cells exist.
    for index in 0..511 {
        app.transcript.push(Cell::Notice(format!("n{index}")));
    }
    app.sync_tool_inspector();
    let runs = app.transcript.runs(app.transcript_view());
    assert_eq!(runs.len(), 1);
    assert_ne!(runs[0].id, old);
    assert!(
        picker_hint(&app).contains("left transcript"),
        "{}",
        picker_hint(&app)
    );
    assert_eq!(app.key(enter), None);
    assert!(app.modal.is_some());
    assert!(!app.transcript.runs(app.transcript_view())[0].open);
    // Moving explicitly selects the surviving run and toggles only it.
    press(&mut app, KeyCode::Down);
    assert!(
        !picker_hint(&app).contains("left transcript"),
        "{}",
        picker_hint(&app)
    );
    assert_eq!(app.key(enter), None);
    assert!(app.transcript.runs(app.transcript_view())[0].open);

    // A session switch clears the inspector and stale run targets.
    let mut app = three_run_app();
    assert_eq!(app.key(ctrl_t), None);
    assert_eq!(app.key(ctrl_t), None);
    app.run_jump = Some(123);
    app.apply(Update::SessionChanged {
        session: "s2".into(),
        resumed: false,
    });
    assert!(app.modal.is_none());
    assert!(app.run_jump.is_none());
}

#[test]
fn keyboard_run_inspector_keeps_focus_when_a_result_hides_it_under_filter() {
    let ctrl_t = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let mut app = app();
    app.apply(Update::TurnStarted);
    app.apply(Update::Running(true));
    tool_call(&mut app, "running", "late.txt", None, false);
    assert_eq!(app.key(ctrl_t), None);
    assert_eq!(app.key(ctrl_t), None);
    assert_eq!(app.picker_kind(), Some(&PickerKind::ToolRuns));
    let focused = picker_items(&app)[0].value.clone();
    assert_eq!(focused, "run:1");
    app.paste("running");
    assert_eq!(picker_current(&app).unwrap().value, focused);
    let _ = app
        .transcript
        .update_tool("running", "late result", false, None);
    app.sync_tool_inspector();
    // Its detail no longer says "(running)", so the filter hides the row;
    // the run itself is still there and remains the target.
    assert!(
        !picker_items(&app)
            .iter()
            .any(|item| item.label.contains("Reading") || item.detail.contains("running"))
    );
    assert!(
        !picker_hint(&app).contains("left transcript"),
        "{}",
        picker_hint(&app)
    );
    assert_eq!(picker_current(&app).unwrap().value, focused);
    assert_eq!(app.key(enter), None);
    assert!(app.modal.is_none());
    let after = app.transcript.runs(app.transcript_view());
    assert_eq!(after.len(), 1);
    assert!(after[0].open, "Enter acts on the still-present target");
}

#[test]
fn keyboard_run_inspector_does_not_resurrect_previous_turn_calls() {
    let ctrl_t = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
    let mut app = app();
    app.apply(Update::TurnStarted);
    tool_call(&mut app, "old", "old.txt", None, false);
    assert_eq!(app.key(ctrl_t), None);
    assert_eq!(app.key(ctrl_t), None);
    assert_eq!(app.picker_kind(), Some(&PickerKind::ToolRuns));
    let items = picker_items(&app);
    assert_eq!(items.len(), 1);
    assert!(items[0].label.contains("Reading 1 file…"), "{items:#?}");
    assert!(items[0].detail.contains("old.txt (running)"), "{items:#?}");

    // Begin a new live turn while the old call still has no result. The
    // open inspector refreshes promptly and the old call is no result.
    app.apply(Update::TurnStarted);
    let items = picker_items(&app);
    assert!(
        !items[0].label.contains('…') && !items[0].label.contains("Reading"),
        "{items:#?}"
    );
    assert!(items[0].label.contains("Read 1 file"), "{items:#?}");
    assert!(items[0].label.contains("no result"), "{items:#?}");
    assert!(
        items[0].detail.contains("old.txt (no result)"),
        "{items:#?}"
    );
    assert!(!items[0].detail.contains("(running)"), "{items:#?}");
    let view = app.transcript_view();
    let runs = app.transcript.runs(view);
    assert_eq!(runs.len(), 1);
    assert_eq!((runs[0].running, runs[0].no_result), (0, 1));
    assert_eq!(runs[0].phrase, "Read 1 file");
    let rows: Vec<String> = app
        .transcript
        .lines_in(80, view)
        .iter()
        .map(|line| line.to_string().trim_end().to_owned())
        .collect();
    assert!(rows.iter().any(|row| row == "◇ Read 1 file"), "{rows:#?}");
    assert!(
        !rows.iter().any(|row| row.starts_with("  ⎿ old.txt")),
        "old run still draws a live hint: {rows:#?}"
    );

    // A new live call in turn 2 runs; the old call stays history in both
    // the summary and the inspector rows.
    tool_call(&mut app, "new", "new.txt", None, false);
    let items = picker_items(&app);
    assert_eq!(items.len(), 2);
    assert!(items[0].label.contains("Reading 1 file…"), "{items:#?}");
    assert!(items[0].detail.contains("new.txt (running)"), "{items:#?}");
    assert!(items[1].label.contains("Read 1 file"), "{items:#?}");
    assert!(items[1].label.contains("no result"), "{items:#?}");
    assert!(
        items[1].detail.contains("old.txt (no result)"),
        "{items:#?}"
    );
    let view = app.transcript_view();
    let runs = app.transcript.runs(view);
    assert_eq!(runs.len(), 2);
    assert_eq!(
        (
            runs[0].turn,
            runs[0].ordinal,
            runs[0].running,
            runs[0].no_result,
            runs[0].phrase.as_str()
        ),
        (1, 1, 0, 1, "Read 1 file")
    );
    assert_eq!(
        (
            runs[1].turn,
            runs[1].ordinal,
            runs[1].running,
            runs[1].no_result,
            runs[1].phrase.as_str()
        ),
        (2, 1, 1, 0, "Reading 1 file…")
    );
    let rows: Vec<String> = app
        .transcript
        .lines_in(80, view)
        .iter()
        .map(|line| line.to_string().trim_end().to_owned())
        .collect();
    assert_eq!(
        rows.iter()
            .filter(|row| row.as_str() == "  ⎿ new.txt")
            .count(),
        1,
        "{rows:#?}"
    );
    assert!(
        !rows.iter().any(|row| row.as_str() == "  ⎿ old.txt"),
        "{rows:#?}"
    );
}

#[test]
fn tool_inspector_rebuilds_cached_items_only_when_source_changes() {
    let ctrl_t = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
    let mut app = app();
    app.apply(Update::TurnStarted);
    tool_call(&mut app, "a", "a.txt", Some("ok"), false);
    assert_eq!(app.tool_inspector_build_count(), 0);

    // Opening and switching each build the newly shown list once.
    assert_eq!(app.key(ctrl_t), None);
    assert_eq!(app.tool_inspector_build_count(), 1);
    assert_eq!(app.key(ctrl_t), None);
    assert_eq!(app.tool_inspector_build_count(), 2);
    assert_eq!(app.picker_kind(), Some(&PickerKind::ToolRuns));
    let builds = app.tool_inspector_build_count();

    // Unrelated keys (navigation and filtering) and repeated syncs leave
    // the cached rows untouched.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Char('r'));
    press(&mut app, KeyCode::Backspace);
    app.sync_tool_inspector();
    app.sync_tool_inspector();
    assert_eq!(app.tool_inspector_build_count(), builds);

    // Unrelated transport updates change no transcript state.
    app.apply(Update::Usage {
        input: 5,
        output: 7,
        prompt_tokens: None,
        route: None,
    });
    app.apply(Update::Title("unrelated".into()));
    app.apply(Update::ModelChange(ModelChange::Stable));
    assert_eq!(app.tool_inspector_build_count(), builds);

    // Redrawing the open inspector never rebuilds it.
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    for _ in 0..2 {
        terminal
            .draw(|frame| crate::view::render(&mut app, frame))
            .unwrap();
    }
    assert_eq!(app.tool_inspector_build_count(), builds);

    // A result arriving while focused refreshes labels and state once.
    app.apply(Update::ToolResult {
        id: "a".into(),
        output: "done".into(),
        error: false,
        diffs: None,
    });
    assert_eq!(app.tool_inspector_build_count(), builds + 1);
    assert!(picker_items(&app)[0].label.contains("Read 1 file"));
    assert!(!picker_items(&app)[0].label.contains('…'));

    // A new tool call refreshes the open list once.
    let builds = app.tool_inspector_build_count();
    app.apply(Update::ToolCall {
        id: "b".into(),
        name: "read_file".into(),
        arguments: r#"{"path":"b.txt"}"#.into(),
    });
    assert_eq!(app.tool_inspector_build_count(), builds + 1);
    let items = picker_items(&app);
    assert_eq!(items.len(), 1);
    assert!(items[0].label.contains("Reading 2 files…"), "{items:#?}");
    assert!(items[0].detail.contains("b.txt (running)"), "{items:#?}");

    // Display-mode changes alter the runs' default open state and
    // refresh the open inspector once per actual view change.
    let builds = app.tool_inspector_build_count();
    app.set_display(Display::Detailed);
    assert_eq!(app.tool_inspector_build_count(), builds + 1);
    let items = picker_items(&app);
    assert!(
        items.iter().all(|item| item.label.contains("▾ open")),
        "{items:#?}"
    );
    app.set_display(Display::Normal);
    assert_eq!(app.tool_inspector_build_count(), builds + 2);
    assert!(picker_items(&app)[0].label.contains("▸ closed"));
    app.set_display(Display::Normal);
    assert_eq!(app.tool_inspector_build_count(), builds + 2);

    // A redraw that starts streaming a thought into the active run bumps
    // the transcript presentation revision during layout, yet still does
    // not rebuild the inspector.
    let builds = app.tool_inspector_build_count();
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning("next step".into())));
    let revision = app.transcript.revision();
    for _ in 0..2 {
        terminal
            .draw(|frame| crate::view::render(&mut app, frame))
            .unwrap();
    }
    assert_ne!(
        app.transcript.revision(),
        revision,
        "streaming hint should change presentation revision"
    );
    assert_eq!(app.tool_inspector_build_count(), builds);
}

#[test]
fn enter_before_ready_keeps_draft_after_ready_and_submits_exactly_once() {
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "s1".into(),
    });
    let prompt = "compare @src/vi with @tests/other 漢字e\u{301} @\"My Notes/plan final.md\"";
    type_text(&mut app, prompt);
    let now = Instant::now();
    let enter = |kind| KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, kind);

    // Enter while connecting is refused with a reason and keeps the draft.
    assert_eq!(app.key_at(enter(KeyEventKind::Press), now), None);
    assert_eq!(app.draft.text(), prompt);
    assert!(
        matches!(
            &app.toast,
            Some((text, Tone::Warning, _)) if text.contains("Still connecting to Harness")
        ),
        "{:?}",
        app.toast
    );
    assert!(!app.admitting && !app.busy());
    assert!(app.take_effects().is_empty());

    // A repeated or fresh press before Ready is also refused.
    assert_eq!(
        app.key_at(enter(KeyEventKind::Repeat), now + Duration::from_millis(5)),
        None
    );
    assert_eq!(
        app.key_at(enter(KeyEventKind::Press), now + Duration::from_millis(10)),
        None
    );
    assert_eq!(app.draft.text(), prompt);
    assert!(app.take_effects().is_empty());

    // Ready and redraws do not submit or clear the held draft.
    app.apply(Update::Ready);
    assert_eq!(app.connection, Connection::Ready);
    assert_eq!(app.draft.text(), prompt);
    assert!(!app.admitting && app.submitted.is_empty());
    assert!(app.take_effects().is_empty());

    // One deliberate Enter submits exactly once; a second press while the
    // receipt is outstanding cannot duplicate the request.
    assert_eq!(
        app.key_at(enter(KeyEventKind::Press), now + Duration::from_millis(20)),
        Some(Effect::Submit(prompt.into()))
    );
    assert!(app.admitting);
    assert_eq!(app.draft.text(), prompt);
    assert_eq!(
        app.key_at(enter(KeyEventKind::Press), now + Duration::from_millis(30)),
        None
    );
    assert!(
        matches!(
            &app.toast,
            Some((text, Tone::Warning, _))
                if text.contains("Waiting for Harness to accept the last prompt")
        ),
        "{:?}",
        app.toast
    );
    assert!(app.take_effects().is_empty());

    app.apply(Update::Accepted);
    assert!(app.draft.is_empty());
    assert_eq!(app.history, [prompt]);
    assert!(app.take_effects().is_empty());
    // A duplicate receipt consumes nothing further.
    app.apply(Update::Accepted);
    assert!(app.take_effects().is_empty());
}

#[test]
fn embedded_path_completion_attempts_preserve_draft_cursor_paste_and_attachments() {
    let mut app = app();
    let prompt = "compare @src/vi with @tests/other 漢字e\u{301} @\"My Notes/plan final.md\"";
    app.draft.set(prompt);
    app.draft.home();
    for _ in 0..14 {
        press(&mut app, KeyCode::Right);
    }
    let edited = "compare @src/v2i with @tests/other 漢字e\u{301} @\"My Notes/plan final.md\"";
    press(&mut app, KeyCode::Char('2'));
    assert_eq!(app.draft.text(), edited);
    assert!(app.suggestions().is_empty());
    let cursor = app.draft.layout(72).cursor;
    assert_eq!(press(&mut app, KeyCode::Tab), None);
    assert_eq!(app.draft.text(), edited);
    assert_eq!(app.draft.layout(72).cursor, cursor);
    assert!(app.take_effects().is_empty());

    // Preserve a multiline collapsed paste boundary and staged attachment.
    app.draft.end();
    press(&mut app, KeyCode::Char(' '));
    app.paste("line one\nline two 漢字\n3\n4");
    let pasted = format!("{edited} line one\nline two 漢字\n3\n4");
    assert_eq!(app.draft.text(), pasted);
    assert_eq!(app.draft.collapsed_pastes().len(), 1);
    let staged = staged_image("shot one.png");
    app.staged.push(staged.clone());

    // Cursor back inside the first path token: completion still leaves
    // every neighbor, paste boundary, cursor and attachment untouched.
    app.draft.home();
    for _ in 0..14 {
        press(&mut app, KeyCode::Right);
    }
    let cursor = app.draft.layout(72).cursor;
    assert!(app.suggestions().is_empty());
    assert_eq!(press(&mut app, KeyCode::Tab), None);
    assert_eq!(app.draft.text(), pasted);
    assert_eq!(app.draft.layout(72).cursor, cursor);
    assert_eq!(app.draft.collapsed_pastes().len(), 1);
    assert_eq!(app.staged.as_slice(), std::slice::from_ref(&staged));
    assert!(app.take_effects().is_empty());

    // The whole prompt goes out once with its exact bytes and attachment.
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit(pasted.clone()))
    );
    assert_eq!(app.submission_attachments(), std::slice::from_ref(&staged));
    assert_eq!(app.draft.text(), pasted);
    app.apply(Update::Accepted);
    assert!(app.draft.is_empty());
    assert!(app.staged.is_empty());
    assert_eq!(app.history, [pasted]);

    // The only completion surface is the slash-command popup. Accepting
    // it replaces the whole single-line command draft, preserves staged
    // attachments and never treats an embedded @token as a candidate.
    let mut slash = self::app();
    slash.draft.set("/mod");
    slash.draft.home();
    slash.staged.push(staged.clone());
    assert_eq!(slash.suggestions()[0].label, "/model");
    assert_eq!(press(&mut slash, KeyCode::Tab), None);
    assert_eq!(slash.draft.text(), "/model");
    assert_eq!(slash.draft.layout(72).cursor, (0, 6));
    assert_eq!(slash.staged, [staged]);
    assert!(slash.take_effects().is_empty());

    // A concealed multiline paste keeps completion inert.
    let mut multiline = self::app();
    multiline.paste("/mod\n");
    assert!(multiline.suggestions().is_empty());
    assert_eq!(press(&mut multiline, KeyCode::Tab), None);
    assert_eq!(multiline.draft.text(), "/mod\n");
}

#[test]
fn focus_changes_never_forward_enter_or_escape_to_another_owner() {
    use crate::transport::{Approval, Outcome};
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    app.apply(Update::Reply("visible transcript".into()));
    app.apply(Update::ToolCall {
        id: "t1".into(),
        name: "read_file".into(),
        arguments: "{\"path\":\"notes.txt\"}".into(),
    });
    app.apply(Update::ToolResult {
        id: "t1".into(),
        output: "tool output".into(),
        error: false,
        diffs: None,
    });
    app.draft.set("keep this draft");
    let now = Instant::now();
    let approval = |ticket| {
        Update::Approval(Approval {
            ticket,
            tool: "fixture-write".into(),
            call: Some("t1".into()),
            reason: None,
            child_session: None,
            arguments: None,
        })
    };
    let enter = |kind| KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, kind);
    let esc = |kind| KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, kind);

    // An active transcript selection does not survive an approval taking
    // focus; a fresh Enter is ignored until the panel is armed.
    app.selection.begin(select::Point { row: 0, col: 0 });
    app.selection
        .extend(select::Point { row: 0, col: 4 }, None, now);
    assert!(app.selection.active());
    app.apply(approval(3));
    assert!(!app.selection.active());
    assert!(app.approval_active() && app.decision_waiting_for_idle());
    for (kind, at) in [
        (KeyEventKind::Press, 1),
        (KeyEventKind::Repeat, 2),
        (KeyEventKind::Release, 3),
    ] {
        assert_eq!(
            app.key_at(enter(kind), now + Duration::from_millis(at)),
            None
        );
    }
    assert_eq!(app.interactions.len(), 1);
    assert_eq!(app.draft.text(), "keep this draft");
    assert!(app.running);
    assert!(app.take_effects().is_empty());

    // Once armed, one deliberate Enter answers only the approval.
    assert!(app.decision_input_idle());
    assert_eq!(
        app.key_at(enter(KeyEventKind::Press), now + Duration::from_millis(10)),
        Some(Effect::Respond(3, Reply::Approval(Outcome::AllowOnce)))
    );
    assert!(app.interactions.is_empty());
    assert!(app.running);
    assert_eq!(app.draft.text(), "keep this draft");

    // Escape belongs to the focused approval, not to interrupt; repeats
    // and releases do not act.
    app.selection.begin(select::Point { row: 0, col: 1 });
    app.apply(approval(4));
    assert!(!app.selection.active());
    assert_eq!(
        app.key_at(esc(KeyEventKind::Release), now + Duration::from_millis(20)),
        None
    );
    assert_eq!(
        app.key_at(esc(KeyEventKind::Repeat), now + Duration::from_millis(21)),
        None
    );
    assert_eq!(
        app.key_at(esc(KeyEventKind::Press), now + Duration::from_millis(22)),
        Some(Effect::Respond(4, Reply::Approval(Outcome::Cancel)))
    );
    assert!(app.interactions.is_empty());
    assert!(app.running);
    assert_eq!(app.draft.text(), "keep this draft");

    // Closing the overlay before the old release leaves no selection
    // behind; stale pointer input does nothing.
    app.selection.begin(select::Point { row: 0, col: 2 });
    app.apply(approval(5));
    app.apply(Update::ApprovalSettled { ticket: 5 });
    assert!(!app.selection.active());
    assert!(!app.approval_active());
    assert_eq!(app.mouse_up_at(5, 5, now), None);

    // The picker owns Enter after taking focus from a selection: it
    // chooses its row without submitting the draft or interrupting.
    app.selection.begin(select::Point { row: 0, col: 3 });
    assert_eq!(
        app.key_at(
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
            now + Duration::from_millis(25)
        ),
        None
    );
    assert!(!app.selection.active());
    assert!(matches!(
        app.modal,
        Some(Modal::Picker {
            kind: PickerKind::ToolOutputs,
            ..
        })
    ));
    assert_eq!(
        app.key_at(enter(KeyEventKind::Press), now + Duration::from_millis(26)),
        None
    );
    assert!(app.modal.is_none());
    assert!(app.running);
    assert_eq!(app.draft.text(), "keep this draft");
    assert!(app.take_effects().is_empty());

    // Only a fresh composer Enter submits the preserved draft, once.
    assert_eq!(
        app.key_at(enter(KeyEventKind::Press), now + Duration::from_millis(30)),
        Some(Effect::Control(Control::Steer {
            text: "keep this draft".into()
        }))
    );
    assert!(app.running);
    assert!(app.take_effects().is_empty());
}

fn settings_view(
    id: crate::settings::SettingId,
    value: f64,
    source: crate::settings::SettingSource,
    revision: u64,
) -> crate::settings::SettingView {
    crate::settings::SettingView {
        id,
        value,
        base_value: 5000.0,
        base_source: crate::settings::BaseSource::Default,
        source,
        revision,
        editable: source != crate::settings::SettingSource::External,
        reason: None,
    }
}

fn open_settings_modal(app: &mut App) -> u64 {
    let effect = app.open_settings();
    let Some(Effect::Control(Control::Settings {
        request_id,
        call: crate::settings::SettingsCall::List,
    })) = effect
    else {
        panic!("opening settings must request the allowlisted list");
    };
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
    request_id
}

#[test]
fn settings_command_is_local_lazy_and_never_submits() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    let before = texts(&app);
    type_text(&mut app, "/settings");
    let effect = press(&mut app, KeyCode::Enter);
    let Some(Effect::Control(Control::Settings {
        request_id,
        call: crate::settings::SettingsCall::List,
    })) = effect
    else {
        panic!("expected a lazy settings/describe request");
    };
    assert!(request_id > 0);
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
    assert!(app.draft.is_empty());
    assert_eq!(texts(&app), before);
    assert!(app.take_effects().is_empty());
    assert!(!app.busy());
    assert!(!app.admitting);
    // Esc in the browser closes it without touching Harness.
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(app.modal.is_none());
    assert_eq!(app.history, ["/settings"]);
}

#[test]
fn settings_rejects_arguments_preserves_draft_and_requires_ready() {
    let mut app = app();
    app.draft.set("/settings extra");
    app.stage(staged_image("keep.png"));
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.draft.text(), "/settings extra");
    assert_eq!(app.staged.len(), 1);
    assert!(app.modal.is_none());
    assert_eq!(app.toast.as_ref().unwrap().0, "Usage: /settings");

    let mut connecting = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "s1".into(),
    });
    connecting.draft.set("keep");
    assert_eq!(connecting.run_with(Command::Settings, String::new()), None);
    assert_eq!(connecting.draft.text(), "keep");
    assert!(connecting.modal.is_none());
    assert!(connecting.toast.is_some());
}

#[test]
fn settings_modal_preserves_composer_cursor_and_attachments() {
    let mut app = app();
    app.draft.set("keep this");
    for _ in 0..5 {
        app.draft.left();
    }
    app.stage(staged_image("keep.png"));
    let staged_id = app.staged[0].name.clone();
    let request_id = open_settings_modal(&mut app);
    app.apply(Update::Settings {
        request_id,
        result: Ok(crate::settings::SettingsReply::Snapshot(
            crate::settings::SettingsSnapshot {
                subagents: None,
                capable: true,
                reason: None,
                settings: vec![
                    settings_view(
                        crate::settings::SettingId::DeepSeekApiKeyModelTimeout,
                        5000.0,
                        crate::settings::SettingSource::Default,
                        0,
                    ),
                    settings_view(
                        crate::settings::SettingId::DeepSeekAccountModelTimeout,
                        500.0,
                        crate::settings::SettingSource::User,
                        1,
                    ),
                ],
            },
        )),
    });
    // Typing goes to the settings search, never the composed prompt.
    type_text(&mut app, "account");
    assert_eq!(app.draft.text(), "keep this");
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(press(&mut app, KeyCode::Down), None);
    let effect = press(&mut app, KeyCode::Enter);
    let Some(Effect::Control(Control::Settings {
        request_id,
        call:
            crate::settings::SettingsCall::Update {
                id: crate::settings::SettingId::DeepSeekAccountModelTimeout,
                action: crate::settings::SettingsAction::Set(750.0),
                revision: 1,
            },
    })) = effect
    else {
        panic!("expected a settings update");
    };
    // Another Enter cannot duplicate a pending write.
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    app.apply(Update::Settings {
        request_id,
        result: Ok(crate::settings::SettingsReply::Outcome(
            crate::settings::SettingsOutcome::Updated {
                setting: Some(settings_view(
                    crate::settings::SettingId::DeepSeekAccountModelTimeout,
                    750.0,
                    crate::settings::SettingSource::User,
                    2,
                )),
            },
        )),
    });
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
    assert!(
        render_modal(&mut app, 80, 24)
            .iter()
            .any(|row| row.contains("Updated DeepSeek · Account"))
    );
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(app.modal.is_none());
    assert_eq!(app.draft.text(), "keep this");
    assert_eq!(app.staged.len(), 1);
    assert_eq!(app.staged[0].name, staged_id);
    // The cursor stayed after "keep" (three characters from the end).
    app.draft.insert('!');
    assert_eq!(app.draft.text(), "keep! this");
    assert!(app.history.is_empty());
    assert!(app.take_effects().is_empty());
}

#[test]
fn settings_late_replies_and_detached_writes_are_correlated() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    let request_id = open_settings_modal(&mut app);
    // A foreign/late reply never reaches the active modal.
    app.apply(Update::Settings {
        request_id: request_id + 500,
        result: Err(crate::settings::SettingsError::confirmed("stale")),
    });
    assert!(matches!(&app.modal, Some(Modal::Settings(ui)) if ui.awaits(request_id)));
    app.apply(Update::Settings {
        request_id,
        result: Ok(crate::settings::SettingsReply::Snapshot(
            crate::settings::SettingsSnapshot {
                subagents: None,
                capable: true,
                reason: None,
                settings: vec![settings_view(
                    crate::settings::SettingId::DeepSeekApiKeyModelTimeout,
                    5000.0,
                    crate::settings::SettingSource::Default,
                    0,
                )],
            },
        )),
    });
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(press(&mut app, KeyCode::Down), None);
    let Some(Effect::Control(Control::Settings {
        request_id: write_id,
        call: crate::settings::SettingsCall::Update { .. },
    })) = press(&mut app, KeyCode::Enter)
    else {
        panic!("expected write");
    };
    // Leave the editor, close the modal while that write is still in flight.
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(matches!(app.modal, Some(Modal::Settings(_))));
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(app.modal.is_none());
    assert_eq!(app.settings_detached, vec![write_id]);
    app.apply(Update::Settings {
        request_id: write_id,
        result: Ok(crate::settings::SettingsReply::Outcome(
            crate::settings::SettingsOutcome::Updated {
                setting: Some(settings_view(
                    crate::settings::SettingId::DeepSeekApiKeyModelTimeout,
                    300.0,
                    crate::settings::SettingSource::User,
                    1,
                )),
            },
        )),
    });
    assert!(app.modal.is_none());
    assert!(app.settings_detached.is_empty());
    assert_eq!(app.toast.as_ref().unwrap().0, "Harness setting updated");
    assert!(app.history.is_empty());

    // A dismissed read produces no notice or reopen, even if its reply lands late.
    let read_id = open_settings_modal(&mut app);
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    app.apply(Update::Settings {
        request_id: read_id,
        result: Ok(crate::settings::SettingsReply::Snapshot(
            crate::settings::SettingsSnapshot {
                subagents: None,
                capable: true,
                reason: None,
                settings: Vec::new(),
            },
        )),
    });
    assert!(app.modal.is_none());
    assert!(app.settings_detached.is_empty());
}

#[test]
fn settings_modal_dismisses_on_session_start_and_keeps_a_detached_write() {
    let mut app = app();
    let read_id = open_settings_modal(&mut app);
    app.apply(Update::Settings {
        request_id: read_id,
        result: Ok(crate::settings::SettingsReply::Snapshot(
            crate::settings::SettingsSnapshot {
                subagents: None,
                capable: true,
                reason: None,
                settings: vec![settings_view(
                    crate::settings::SettingId::DeepSeekApiKeyModelTimeout,
                    5000.0,
                    crate::settings::SettingSource::Default,
                    0,
                )],
            },
        )),
    });
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(press(&mut app, KeyCode::Down), None);
    let Some(Effect::Control(Control::Settings {
        request_id: write_id,
        call: crate::settings::SettingsCall::Update { .. },
    })) = press(&mut app, KeyCode::Enter)
    else {
        panic!("expected write");
    };
    app.session_started("s2".into());
    assert!(app.modal.is_none());
    assert_eq!(app.settings_detached, vec![write_id]);
    app.apply(Update::Settings {
        request_id: write_id,
        result: Ok(crate::settings::SettingsReply::Outcome(
            crate::settings::SettingsOutcome::ReadOnly {
                reason: "Overridden by a home patch or command-line overlay".into(),
                setting: None,
            },
        )),
    });
    assert!(app.settings_detached.is_empty());
    assert!(app.modal.is_none());
    assert_eq!(
        app.toast.as_ref().unwrap().0,
        "Harness setting is read-only"
    );
}

fn control(app: &mut App, ch: char) -> Option<Effect> {
    app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL))
}

#[test]
fn a_cleared_draft_is_kept_in_history_and_can_be_undone() {
    for clear in [
        (|app: &mut App| {
            press(app, KeyCode::Esc);
            press(app, KeyCode::Esc);
        }) as fn(&mut App),
        |app| {
            control(app, 'c');
        },
    ] {
        let mut app = app();
        type_text(&mut app, "long thought");
        clear(&mut app);
        assert!(app.draft.is_empty());
        assert!(!app.prompted(), "nothing was sent, so nothing to resume");
        press(&mut app, KeyCode::Up);
        assert_eq!(app.draft.text(), "long thought");
        // Clearing the recalled entry again does not store it twice.
        clear(&mut app);
        assert_eq!(app.history, ["long thought"]);
        control(&mut app, '_');
        assert_eq!(app.draft.text(), "long thought");
    }
}

#[test]
fn any_key_between_two_escapes_keeps_the_draft() {
    let mut app = app();
    type_text(&mut app, "ab");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.draft.text(), "ab");
    let now = Instant::now();
    key_at(&mut app, KeyCode::Esc, now + TOAST * 2);
    assert_eq!(app.draft.text(), "ab", "the first press expired");
}

#[test]
fn ctrl_d_deletes_forward_and_quits_only_an_empty_prompt_twice() {
    let mut app = app();
    type_text(&mut app, "ab");
    press(&mut app, KeyCode::Home);
    assert_eq!(control(&mut app, 'd'), None);
    assert_eq!(app.draft.text(), "b");
    control(&mut app, 'd');
    assert!(app.draft.is_empty());
    assert_eq!(control(&mut app, 'd'), None);
    press(&mut app, KeyCode::Left);
    assert_eq!(control(&mut app, 'd'), None, "another key disarms it");
    assert_eq!(control(&mut app, 'd'), Some(Effect::Quit));
    app.connection = Connection::Lost;
    assert_eq!(control(&mut app, 'd'), Some(Effect::Quit));
}

#[test]
fn killed_text_yanks_and_stashed_drafts_return() {
    let mut app = app();
    type_text(&mut app, "one two");
    control(&mut app, 'w');
    control(&mut app, 'a');
    control(&mut app, 'y');
    assert_eq!(app.draft.text(), "twoone ");
    control(&mut app, 's');
    assert!(app.draft.is_empty());
    type_text(&mut app, "x");
    control(&mut app, 's');
    control(&mut app, 's');
    assert_eq!(app.draft.text(), "x");
    control(&mut app, 'u');
    control(&mut app, 's');
    assert_eq!(app.draft.text(), "twoone ");
}

fn command(app: &mut App, code: KeyCode, extra: KeyModifiers) {
    assert_eq!(chord(app, code, KeyModifiers::SUPER | extra), None);
}

#[test]
fn command_chords_edit_or_do_nothing_but_never_type() {
    let none = KeyModifiers::NONE;
    let mut app = app();
    type_text(&mut app, "one two");
    for ch in "acvxsqk/7".chars() {
        for modifier in [KeyModifiers::SUPER, KeyModifiers::HYPER, KeyModifiers::META] {
            assert_eq!(chord(&mut app, KeyCode::Char(ch), modifier), None);
        }
    }
    command(&mut app, KeyCode::Enter, none);
    assert_eq!(app.draft.text(), "one two");
    command(&mut app, KeyCode::Left, none);
    type_text(&mut app, ">");
    command(&mut app, KeyCode::Right, none);
    type_text(&mut app, "<");
    assert_eq!(app.draft.text(), ">one two<");
    command(&mut app, KeyCode::Backspace, none);
    assert!(app.draft.is_empty());
    command(&mut app, KeyCode::Char('z'), none);
    assert_eq!(app.draft.text(), ">one two<");
    command(&mut app, KeyCode::Char('Z'), KeyModifiers::SHIFT);
    assert!(app.draft.is_empty());
    control(&mut app, 'y');
    assert_eq!(app.draft.text(), ">one two<");

    command(&mut app, KeyCode::Esc, none);
    press(&mut app, KeyCode::Esc);
    command(&mut app, KeyCode::Esc, none);
    assert_eq!(app.draft.text(), ">one two<");
}

#[test]
fn command_chords_do_nothing_in_dialogs_find_and_approvals() {
    let keys = [
        KeyCode::Char('v'),
        KeyCode::Backspace,
        KeyCode::Delete,
        KeyCode::Left,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Enter,
        KeyCode::Esc,
    ];
    let none = KeyModifiers::NONE;
    let mut app = app();
    app.bridge = true;
    app.apply(Update::Running(true));

    control(&mut app, 'r');
    type_text(&mut app, "ab");
    for key in keys {
        command(&mut app, key, none);
    }
    let Some(Modal::History { query, .. }) = &app.modal else {
        panic!("the dialog closed");
    };
    assert_eq!((query.text(), query.search_window(9).1), ("ab", 2));
    press(&mut app, KeyCode::Esc);

    control(&mut app, 'f');
    type_text(&mut app, "ab");
    for key in keys {
        command(&mut app, key, none);
    }
    let query = &app.find.as_ref().expect("find stays open").query;
    assert_eq!((query.text(), query.search_window(9).1), ("ab", 2));
    press(&mut app, KeyCode::Esc);

    app.paste("a\nb\nc\nd");
    control(&mut app, 'p');
    command(&mut app, KeyCode::Esc, none);
    assert!(app.paste_editor.is_some(), "Cmd+Esc is not Esc");
    command(&mut app, KeyCode::Right, none);
    press(&mut app, KeyCode::Char('!'));
    assert_eq!(app.paste_editor.as_ref().unwrap().text(), "a!\nb\nc\nd");
    press(&mut app, KeyCode::Esc);

    app.apply(Update::Approval(crate::transport::Approval {
        ticket: 1,
        tool: "fixture-write".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    assert!(app.decision_input_idle());
    for key in keys {
        command(&mut app, key, none);
    }
    assert!(app.approval_active());
    assert!(press(&mut app, KeyCode::Enter).is_some(), "still on Yes");
}

/// With the Kitty protocol, Ctrl and Alt are keys of their own.
#[test]
fn pressing_a_modifier_is_not_a_key() {
    use crossterm::event::ModifierKeyCode::{LeftAlt, LeftControl};
    let hold = |app: &mut App, key, modifiers| {
        assert_eq!(chord(app, KeyCode::Modifier(key), modifiers), None);
    };
    let mut app = app();
    type_text(&mut app, "one two three");
    for _ in 0..2 {
        hold(&mut app, LeftControl, KeyModifiers::CONTROL);
        control(&mut app, 'w');
    }
    assert_eq!(app.draft.text(), "one ");
    // Any other key ends the run, also one that leaves the prompt alone.
    press(&mut app, KeyCode::PageUp);
    control(&mut app, 'w');
    control(&mut app, 'y');
    assert_eq!(app.draft.text(), "one ");
    hold(&mut app, LeftAlt, KeyModifiers::ALT);
    chord(&mut app, KeyCode::Char('y'), KeyModifiers::ALT);
    assert_eq!(app.draft.text(), "two three");

    control(&mut app, 'c');
    control(&mut app, 'c');
    hold(&mut app, LeftControl, KeyModifiers::CONTROL);
    assert_eq!(control(&mut app, 'c'), Some(Effect::Quit));
}

/// Kitty reports Shift with a letter as the capital alone: crossterm parses
/// `CSI 122:90;6u` as Ctrl and `Z`, and `CSI 122:90;10u` as Cmd and `Z`.
#[test]
fn shifted_chords_work_when_only_the_capital_says_so() {
    for modifier in [KeyModifiers::CONTROL, KeyModifiers::SUPER] {
        let mut app = app();
        type_text(&mut app, "one");
        control(&mut app, '_');
        assert!(app.draft.is_empty());
        assert_eq!(chord(&mut app, KeyCode::Char('Z'), modifier), None);
        assert_eq!(app.draft.text(), "one");
        // Also in the paste panel.
        app.paste("a\nb\nc\nd");
        control(&mut app, 'p');
        type_text(&mut app, "e");
        control(&mut app, '_');
        chord(&mut app, KeyCode::Char('Z'), modifier);
        assert_eq!(app.paste_editor.as_ref().unwrap().text(), "ea\nb\nc\nd");
    }
    let mut app = app();
    assert_eq!(control(&mut app, 'G'), Some(Effect::Submit("/plan".into())));
}

#[test]
fn word_kills_accumulate_until_another_key() {
    let alt = KeyModifiers::ALT;
    let mut app = app();
    type_text(&mut app, "alpha beta/gamma");
    control(&mut app, 'w');
    control(&mut app, 'w');
    control(&mut app, 'y');
    assert_eq!(app.draft.text(), "alpha beta/gamma");
    chord(&mut app, KeyCode::Backspace, alt);
    assert_eq!(app.draft.text(), "alpha beta/");
    press(&mut app, KeyCode::Home);
    chord(&mut app, KeyCode::Char('d'), alt);
    assert_eq!(app.draft.text(), " beta/");
    chord(&mut app, KeyCode::Delete, KeyModifiers::CONTROL);
    assert_eq!(app.draft.text(), "/");
    control(&mut app, 'y');
    assert_eq!(app.draft.text(), "alpha beta/");
    chord(&mut app, KeyCode::Char('y'), alt);
    assert_eq!(app.draft.text(), "gamma/");
    control(&mut app, '_');
    chord(&mut app, KeyCode::Char('/'), alt);
    assert_eq!(app.draft.text(), "gamma/");
    control(&mut app, '/');
    assert_eq!(app.draft.text(), "alpha beta/");
    chord(
        &mut app,
        KeyCode::Char('Z'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    assert_eq!(app.draft.text(), "gamma/");
}

#[test]
fn ctrl_p_opens_the_nearest_block_from_anywhere() {
    let mut app = app();
    control(&mut app, 'p');
    assert!(app.modal.is_none());
    app.paste("first\n2\n3\n4");
    type_text(&mut app, " and more");
    control(&mut app, 'p');
    assert!(matches!(app.modal, Some(Modal::PasteEditor)));
    let editor = app.paste_editor.as_ref().unwrap();
    assert!(editor.text().starts_with("first"));
}

#[test]
fn an_editor_result_keeps_tabs_and_blocks() {
    let mut app = app();
    type_text(&mut app, "fix ");
    app.paste("fn a() {\n\tb();\n}\n");
    app.paste("1\n2\n3\n4");
    let before = app.draft.text().to_owned();
    app.edited(Ok(format!("{before} ok")));
    assert_eq!(app.draft.text(), format!("{before} ok"));
    assert_eq!(app.draft.collapsed_pastes().len(), 1);
    control(&mut app, '_');
    assert_eq!(app.draft.text(), before);
    assert_eq!(app.draft.collapsed_pastes().len(), 1);
}

fn queued_app() -> App {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    for text in ["first", "second"] {
        app.queue.push(Queued {
            text: text.into(),
            user: true,
        });
    }
    app.take_effects();
    app
}

#[test]
fn up_takes_queued_prompts_back_ahead_of_the_draft() {
    let mut app = queued_app();
    type_text(&mut app, "typed");
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    assert_eq!(
        app.take_effects(),
        [Effect::Control(Control::RecallQueue { steers: vec![] })],
        "a second Up waits for the first answer"
    );
    assert_eq!(app.draft.text(), "typed");
    app.apply(Update::QueueRecalled(Ok(QueueRecall {
        texts: vec!["first".into(), "second".into()],
        kept: 1,
        ..QueueRecall::default()
    })));
    assert_eq!(app.draft.text(), "first\nsecond\ntyped");
    assert!(!app.draft.has_paste(), "typed prompts come back editable");
    assert_eq!(
        app.toast.as_ref().unwrap().0,
        "Editing 2 queued prompts · 1 with attachments stay queued"
    );
}

#[test]
fn an_unanswered_recall_keeps_the_prompts_in_history() {
    let mut app = queued_app();
    press(&mut app, KeyCode::Up);
    app.apply(Update::QueueRecalled(Err(RecallFailure {
        reason: "timed out".into(),
        uncertain: true,
    })));
    assert!(app.draft.is_empty());
    assert_eq!(app.history, ["first", "second"]);
    // A refusal changed nothing, so nothing is copied.
    let mut app = queued_app();
    press(&mut app, KeyCode::Up);
    app.apply(Update::QueueRecalled(Err(RecallFailure {
        reason: "busy".into(),
        uncertain: false,
    })));
    assert!(app.history.is_empty());
}

fn matches(app: &mut App, paths: &[(&str, bool)]) {
    let request_id = app.files.last_id;
    app.apply(Update::FileMatches {
        request_id,
        result: Ok(paths
            .iter()
            .map(|(path, directory)| FileMatch {
                path: (*path).into(),
                directory: *directory,
            })
            .collect()),
    });
}

fn lookups(app: &mut App) -> Vec<String> {
    app.take_effects()
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Control(Control::CompleteFiles { query, .. }) => Some(query),
            _ => None,
        })
        .collect()
}

#[test]
fn file_mentions_complete_one_lookup_at_a_time() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.take_effects();
    type_text(&mut app, "see @sr");
    assert_eq!(lookups(&mut app), [""], "later queries wait for the first");
    matches(&mut app, &[("README.md", false), ("src", true)]);
    assert_eq!(lookups(&mut app), ["sr"], "then only the newest is asked");
    let labels =
        |app: &App| -> Vec<String> { app.suggestions().into_iter().map(|row| row.label).collect() };
    assert_eq!(labels(&app), ["src/"], "typed past README.md already");
    matches(&mut app, &[("src", true)]);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.draft.text(), "see @src/");
    assert_eq!(lookups(&mut app), ["src/"], "a directory stays open");
    matches(&mut app, &[("src/a b.rs", false)]);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.draft.text(), "see @\"src/a b.rs\" ");
    assert!(app.suggestions().is_empty());
    // An earlier answer that arrives late is ignored.
    app.apply(Update::FileMatches {
        request_id: 1,
        result: Err("late".into()),
    });
    assert!(!app.files.warned);
}

#[test]
fn a_complete_mention_leaves_enter_to_the_prompt_and_esc_only_closes_the_menu() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    type_text(&mut app, "@a.rs");
    matches(&mut app, &[]);
    matches(&mut app, &[("a.rs", false), ("a.rs.bak", false)]);
    assert!(app.suggestions().is_empty());
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("@a.rs".into()))
    );

    let mut app = queued_app();
    type_text(&mut app, "@a");
    matches(&mut app, &[]);
    matches(&mut app, &[("a.rs", false)]);
    assert_eq!(app.suggestions().len(), 1);
    assert_eq!(press(&mut app, KeyCode::Esc), None, "not an interrupt");
    assert_eq!(app.draft.text(), "@a");
    assert!(app.suggestions().is_empty());
    type_text(&mut app, ".");
    assert!(
        app.suggestions().is_empty(),
        "stays closed for this mention"
    );
    assert_eq!(press(&mut app, KeyCode::Esc), Some(Effect::Interrupt));
}

#[test]
fn skills_join_the_slash_menu_without_shadowing_commands() {
    let mut app = app();
    app.skills = SkillMenu::default();
    app.apply(Update::Bridge(true));
    app.take_effects();
    type_text(&mut app, "/re");
    assert_eq!(
        app.take_effects(),
        [Effect::Control(Control::CompleteSkills)],
        "read once"
    );
    app.apply(Update::SkillMatches(Ok(vec![
        ("release-notes".into(), "Write them\nmore".into()),
        ("resume".into(), "never replaces the command".into()),
    ])));
    let rows = app.suggestions();
    assert!(matches!(rows[0].accept, Accept::Command(_)));
    let skills: Vec<_> = rows
        .iter()
        .filter(|row| row.accept == Accept::Named)
        .map(|row| (row.label.as_str(), row.detail.as_str()))
        .collect();
    assert_eq!(skills, [("/release-notes", "Write them")]);
    type_text(&mut app, "lease");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(Effect::Submit("/release-notes".into()))
    );
}

#[test]
fn preferences_round_trip_and_leave_temporary_views_out() {
    let mut app = app();
    app.set_thinking("full");
    app.set_diffs("off");
    app.set_enter("queue");
    control(&mut app, 'o');
    let saved = serde_json::Value::Object(app.take_unsaved_preferences().unwrap());
    assert_eq!(
        saved,
        serde_json::json!({"thinking": "full", "diffs": false, "enter": "queue"})
    );
    assert_eq!(app.take_unsaved_preferences(), None);
    type_text(&mut app, "/view detailed");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.take_unsaved_preferences().unwrap()["view"], "detailed");

    let mut next = super::App::new(app.info.clone());
    assert!(next.steer, "steering is the default");
    next.apply_preferences(&saved);
    assert_eq!(
        (next.thinking, next.diffs, next.steer),
        (Thinking::Full, false, false)
    );
    next.apply_preferences(&serde_json::json!({"view": "nope", "diffs": 3}));
    assert_eq!((next.display, next.diffs), (Display::default(), false));
    assert_eq!(
        next.take_unsaved_preferences(),
        None,
        "loading saves nothing"
    );
}

#[test]
fn a_launch_prompt_is_sent_once_ready_unless_edited() {
    let start = |edit: bool| {
        let mut app = App::new(app().info.clone());
        app.set_launch(Launch {
            prompt: Some("fix the build".into()),
            resume: LaunchResume::No,
        });
        assert_eq!(app.draft.text(), "fix the build");
        if edit {
            press(&mut app, KeyCode::Backspace);
        }
        app.take_effects();
        app.apply(Update::Ready);
        app.take_effects()
    };
    assert!(start(false).contains(&Effect::Submit("fix the build".into())));
    assert!(
        !start(true)
            .iter()
            .any(|effect| matches!(effect, Effect::Submit(_)))
    );
}

#[test]
fn a_launch_prompt_never_runs_as_a_shell_command() {
    let mut app = App::new(app().info.clone());
    app.set_launch(Launch {
        prompt: Some("!touch /tmp/x".into()),
        resume: LaunchResume::No,
    });
    app.apply(Update::Bridge(true));
    app.apply(Update::Ready);
    assert!(shell_runs(&mut app).is_empty() && !app.shell_running());
    // It waits for the user's own Enter.
    assert_eq!(app.draft.text(), "!touch /tmp/x");
    press(&mut app, KeyCode::Enter);
    assert_eq!(shell_runs(&mut app)[0].1, "touch /tmp/x");
}

#[test]
fn continue_opens_the_session_last_used_here() {
    let entry = |id: &str, cwd: &str, opened_ms, delegated| SessionEntry {
        id: id.into(),
        title: None,
        opened_ms,
        cwd: Some(cwd.into()),
        live: false,
        delegated,
        title_unavailable: false,
        title_loaded: true,
        resume_id: None,
    };
    let resumed = |last: Option<(&str, u64)>, cwd: &str| {
        let mut app = App::new(app().info.clone());
        app.set_launch(Launch {
            prompt: Some("go on".into()),
            resume: LaunchResume::Latest {
                cwd: cwd.into(),
                last: last.map(|(id, at)| (id.into(), at)),
            },
        });
        app.apply(Update::Bridge(true));
        app.apply(Update::Ready);
        assert!(
            app.take_effects()
                .contains(&Effect::Control(Control::Sessions))
        );
        app.apply(Update::Sessions(Ok(SessionCatalog {
            entries: vec![
                entry("old", "/w", 10, false),
                entry("new", "/w", 20, false),
                entry("child", "/w", 30, true),
                entry("elsewhere", "/x", 40, false),
            ],
            root_total: 3,
            delegated_total: 1,
        })));
        assert_eq!(app.draft.text(), "go on", "the prompt moves along");
        app.take_effects()
    };
    let resume = |id: &str| Effect::Resume(id.into());
    assert!(resumed(None, "/w").contains(&resume("new")));
    assert!(resumed(Some(("old", 25)), "/w").contains(&resume("old")));
    assert!(
        resumed(Some(("old", 15)), "/w").contains(&resume("new")),
        "one created since, for example in Desktop, is newer"
    );
    assert!(resumed(Some(("gone", 99)), "/w").contains(&resume("new")));
    assert!(
        resumed(None, "/none").contains(&Effect::Submit("go on".into())),
        "with nothing to continue, the prompt starts a session"
    );
}

#[test]
fn ctrl_p_and_ctrl_n_step_through_history_without_a_block() {
    let mut app = app();
    for text in ["older", "a\nb\nc\nd\ne", "newest"] {
        let mut prompt = Composer::default();
        prompt.paste_text(text);
        app.remember_input(Prompt::of(&prompt));
    }
    type_text(&mut app, "draft");
    // Stepping past a recalled block does not open it.
    for expected in ["newest", "a\nb\nc\nd\ne", "older"] {
        control(&mut app, 'p');
        assert_eq!(app.draft.text(), expected);
    }
    for expected in ["a\nb\nc\nd\ne", "newest", "draft"] {
        control(&mut app, 'n');
        assert_eq!(app.draft.text(), expected);
    }
    control(&mut app, 'p');
    control(&mut app, 'p');
    press(&mut app, KeyCode::Left);
    control(&mut app, 'p');
    assert!(app.paste_editor.is_some(), "after another key it does");
}

#[test]
fn ctrl_p_and_ctrl_n_move_in_the_completion_menu() {
    let mut app = app();
    type_text(&mut app, "/");
    control(&mut app, 'n');
    assert_eq!(app.popup, 1);
    control(&mut app, 'p');
    assert_eq!(app.popup, 0);
    assert_eq!(app.draft.text(), "/");
}

fn shell_app() -> App {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.effects.clear();
    app
}

/// The commands sent since the last call, with their runs.
fn shell_runs(app: &mut App) -> Vec<(u64, String)> {
    std::mem::take(&mut app.effects)
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Control(Control::RunShell { run, command }) => Some((run, command)),
            _ => None,
        })
        .collect()
}

fn shell_done(run: u64) -> Update {
    Update::Shell {
        run,
        state: crate::shell::State::finished(
            &serde_json::json!({"exitCode": 0, "signal": null}),
            "ok",
        ),
    }
}

#[test]
fn a_shell_command_runs_without_submitting_a_prompt() {
    let mut app = shell_app();
    type_text(&mut app, "!git status ");
    assert!(app.shell_draft());
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    let runs = shell_runs(&mut app);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].1, "git status");
    assert!(app.draft.is_empty() && !app.admitting && app.shell_running());
    assert!(texts(&app).contains(&"shell:git status".to_owned()));

    assert!(!app.prompted());
    app.apply(shell_done(runs[0].0));
    assert!(app.prompted(), "the session now holds the command");
    assert!(!app.shell_running() && app.started.is_none());
    assert!(app.effects.is_empty());
}

fn submits(app: &mut App) -> Vec<String> {
    std::mem::take(&mut app.effects)
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Submit(text) => Some(text),
            _ => None,
        })
        .collect()
}

fn enter(app: &mut App, text: &str) {
    type_text(app, text);
    assert_eq!(press(app, KeyCode::Enter), None, "{text}");
}

#[test]
fn a_prompt_waits_for_the_command_and_leaves_the_next_draft_alone() {
    let mut app = shell_app();
    enter(&mut app, "!make");
    let run = shell_runs(&mut app)[0].0;
    app.stage(staged_image("one.png"));
    enter(&mut app, "why? ");
    assert!(app.draft.is_empty() && app.staged.is_empty());
    assert_eq!(app.waiting().collect::<Vec<_>>(), ["why? "]);
    // What is typed and attached meanwhile belongs to the next prompt.
    app.stage(staged_image("two.png"));
    type_text(&mut app, "why?");
    app.apply(shell_done(run));
    assert_eq!(submits(&mut app), ["why?"]);
    assert_eq!(app.submission_attachments()[0].name, "one.png");
    assert_eq!(app.submission_attachments().len(), 1);
    app.apply(Update::Accepted);
    assert_eq!(app.draft.text(), "why?");
    assert_eq!(app.staged.len(), 1);
    assert_eq!(app.staged[0].name, "two.png");
    assert_eq!(app.waiting().count(), 0);
}

#[test]
fn prompts_and_commands_entered_during_a_turn_keep_their_order() {
    let mut app = shell_app();
    app.steer = false;
    app.apply(Update::Running(true));
    for text in ["!one", "two", "!three"] {
        enter(&mut app, text);
    }
    assert_eq!(app.waiting().collect::<Vec<_>>(), ["!one", "two", "!three"]);
    app.apply(Update::Running(false));
    let run = shell_runs(&mut app)[0].0;
    app.apply(shell_done(run));
    assert_eq!(submits(&mut app), ["two"]);
    app.apply(Update::Running(true));
    app.apply(Update::Accepted);
    assert!(shell_runs(&mut app).is_empty(), "the turn comes first");
    app.apply(Update::Running(false));
    assert_eq!(shell_runs(&mut app)[0].1, "three");
}

#[test]
fn a_waiting_prompt_is_never_lost() {
    let waiting = || {
        let mut app = shell_app();
        enter(&mut app, "!make");
        let run = shell_runs(&mut app)[0].0;
        app.stage(staged_image("one.png"));
        enter(&mut app, "why?");
        (app, run)
    };
    // Up takes it back, with its attachment.
    let (mut app, _) = waiting();
    press(&mut app, KeyCode::Up);
    assert_eq!((app.draft.text(), app.staged.len()), ("why?", 1));
    // Harness refuses it, or never answers, while another draft is open.
    for outcome in [
        Update::Rejected("no".into()),
        Update::SubmissionUncertain("late".into()),
    ] {
        let (mut app, run) = waiting();
        type_text(&mut app, "next");
        app.apply(shell_done(run));
        app.apply(outcome);
        assert_eq!((app.draft.text(), app.staged.len()), ("why?\nnext", 1));
        assert_eq!(app.waiting().count(), 0);
    }
    // Harness stops, before or after it was sent.
    for sent in [false, true] {
        let (mut app, run) = waiting();
        if sent {
            app.apply(shell_done(run));
        }
        app.apply(Update::Disconnected("gone".into()));
        assert_eq!((app.draft.text(), app.staged.len()), ("why?", 1));
    }
    // Clearing the queue leaves it in history.
    let (mut app, _) = waiting();
    app.run_with(Command::Queue, "clear".into());
    assert_eq!(app.waiting().count(), 0);
    assert_eq!(app.history.last().unwrap().text(), "why?");
}

#[test]
fn shell_commands_wait_for_the_turn_and_run_in_order() {
    let mut app = shell_app();
    app.apply(Update::Running(true));
    for command in ["!one", "!two", "!three"] {
        type_text(&mut app, command);
        assert_eq!(press(&mut app, KeyCode::Enter), None);
    }
    assert!(shell_runs(&mut app).is_empty());
    assert_eq!(
        app.waiting().collect::<Vec<_>>(),
        ["!one", "!two", "!three"]
    );
    // Up takes the newest back for editing.
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), "!three");
    app.draft.clear();
    app.apply(Update::Running(false));
    let first = shell_runs(&mut app);
    assert_eq!(first[0].1, "one");
    app.apply(shell_done(first[0].0));
    let second = shell_runs(&mut app);
    assert_eq!(second[0].1, "two");
    assert!(second[0].0 > first[0].0);
    app.apply(shell_done(second[0].0));
    assert!(shell_runs(&mut app).is_empty());
}

#[test]
fn escape_leaves_shell_mode_or_stops_the_command() {
    let mut app = shell_app();
    type_text(&mut app, "!");
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(app.draft.is_empty());
    for (code, modifiers) in [
        (KeyCode::Esc, KeyModifiers::NONE),
        (KeyCode::Char('c'), KeyModifiers::CONTROL),
    ] {
        type_text(&mut app, "!sleep 9");
        press(&mut app, KeyCode::Enter);
        let run = shell_runs(&mut app)[0].0;
        assert_eq!(
            chord(&mut app, code, modifiers),
            Some(Effect::Control(Control::StopShell { run }))
        );
        app.apply(shell_done(run));
    }
}

#[test]
fn only_visible_text_becomes_a_shell_command() {
    let mut app = shell_app();
    // Pasted on its own, a block stays a prompt.
    app.paste("!one\ntwo\nthree\nfour\nfive");
    assert_eq!(app.draft.collapsed_pastes().len(), 1);
    assert!(!app.shell_draft());
    app.draft.clear();
    // Pasted into a command, it is shown and runs as one command.
    type_text(&mut app, "!");
    app.paste("one\n\ttwo\nthree\nfour\nfive\n");
    assert!(app.draft.collapsed_pastes().is_empty());
    press(&mut app, KeyCode::Enter);
    let runs = shell_runs(&mut app);
    assert_eq!(runs[0].1, "one\n\ttwo\nthree\nfour\nfive");
    app.apply(shell_done(runs[0].0));
    // What cannot be shown exactly stays collapsed and is refused.
    type_text(&mut app, "!");
    app.paste("cat\u{202e}\nx");
    press(&mut app, KeyCode::Enter);
    assert!(shell_runs(&mut app).is_empty());
    assert!(app.toast.as_ref().unwrap().0.contains("collapsed paste"));
}

#[test]
fn tab_completes_a_shell_command_from_history() {
    let mut app = shell_app();
    for command in ["!cargo test", "!cargo build"] {
        app.remember_input(command.into());
    }
    type_text(&mut app, "!cargo t");
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.draft.text(), "!cargo test");
}

#[test]
fn tab_completes_a_path_in_a_shell_command() {
    let mut app = shell_app();
    // The first word is a program, not a file.
    type_text(&mut app, "!sr");
    press(&mut app, KeyCode::Tab);
    assert!(lookups(&mut app).is_empty());
    app.draft.clear();

    // Nothing is offered before Tab. Then one match goes straight in.
    type_text(&mut app, "!cat sr");
    assert!(lookups(&mut app).is_empty());
    press(&mut app, KeyCode::Tab);
    assert_eq!(lookups(&mut app), ["sr"]);
    matches(&mut app, &[("src", true)]);
    assert_eq!(app.draft.text(), "!cat src/");
    // A directory stays open; several matches make a menu.
    assert_eq!(lookups(&mut app), ["src/"]);
    matches(&mut app, &[("src/a b.rs", false), ("src/$c.rs", false)]);
    assert_eq!(app.suggestions().len(), 2);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Up);
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(app.draft.text(), "!cat src/a\\ b.rs ");
    assert!(app.suggestions().is_empty() && shell_runs(&mut app).is_empty());

    // Esc closes the menu and leaves Enter to the command.
    app.draft.clear();
    type_text(&mut app, "!ls >o");
    press(&mut app, KeyCode::Tab);
    assert_eq!(lookups(&mut app), ["o"]);
    matches(&mut app, &[("one", false), ("only", false)]);
    press(&mut app, KeyCode::Esc);
    assert!(app.suggestions().is_empty());
    press(&mut app, KeyCode::Enter);
    assert_eq!(shell_runs(&mut app)[0].1, "ls >o");
}

#[test]
fn leaving_the_session_stops_its_shell_command() {
    let mut app = shell_app();
    type_text(&mut app, "!sleep 9");
    press(&mut app, KeyCode::Enter);
    let run = shell_runs(&mut app)[0].0;
    app.apply(Update::SessionChanged {
        session: "s2".into(),
        resumed: false,
    });
    assert!(!app.shell_running());
    assert!(
        app.effects
            .contains(&Effect::Control(Control::StopShell { run }))
    );
}

#[test]
fn a_waiting_prompt_stays_with_its_session_when_you_switch() {
    let mut app = shell_app();
    app.apply(Update::SessionChanged {
        session: "s1".into(),
        resumed: false,
    });
    app.apply(Update::Bridge(true));
    enter(&mut app, "!make");
    app.stage(staged_image("one.png"));
    enter(&mut app, "why?");
    enter(&mut app, "!later");
    type_text(&mut app, "draft");
    app.begin_switch_to(Some("s2"));
    assert!(app.draft.is_empty() && app.staged.is_empty());
    app.apply(Update::SessionChanged {
        session: "s2".into(),
        resumed: true,
    });
    assert_eq!(app.waiting().count(), 0);
    assert!(app.draft.is_empty() && submits(&mut app).is_empty());
    app.begin_switch_to(Some("s1"));
    assert_eq!((app.draft.text(), app.staged.len()), ("why?\ndraft", 1));
}

#[test]
fn waiting_prompts_follow_a_stopped_command_and_a_model_change() {
    let mut app = shell_app();
    app.steer = false;
    enter(&mut app, "!make");
    let run = shell_runs(&mut app)[0].0;
    enter(&mut app, "one");
    app.stage(staged_image("only.png"));
    enter(&mut app, "");
    assert_eq!(app.waiting().collect::<Vec<_>>(), ["one", "(attachments)"]);
    assert_eq!(
        press(&mut app, KeyCode::Esc),
        Some(Effect::Control(Control::StopShell { run }))
    );
    app.model_change = ModelChange::Pending;
    app.apply(shell_done(run));
    assert!(submits(&mut app).is_empty(), "the model is changing");
    app.apply(Update::ModelChange(ModelChange::Stable));
    assert_eq!(submits(&mut app), ["one"]);
    app.apply(Update::Accepted);
    assert_eq!(submits(&mut app), [""]);
    assert_eq!(app.submission_attachments().len(), 1);
    app.apply(Update::Accepted);
    assert!(app.staged.is_empty() && app.waiting().count() == 0);
}

#[test]
fn completed_paths_reach_the_shell_as_one_word() {
    for (path, word) in [
        ("-rf", Some(r"./-rf")),
        ("a'b\"$(x)`;&*", Some(r#"a\'b\"\$\(x\)\`\;\&\*"#)),
        ("~x#!", Some(r"\~x\#\!")),
        ("café/日本", Some("café/日本")),
        ("a\nb", None),
        ("a\u{202e}b", None),
    ] {
        assert_eq!(shell::shell_path(path, false).as_deref(), word);
    }
}

/// Esc or Ctrl+C, and what it asked for.
fn stop_key(app: &mut App, ctrl_c: bool) -> Option<Effect> {
    if ctrl_c {
        control(app, 'c')
    } else {
        press(app, KeyCode::Esc)
    }
}

#[test]
fn a_stop_key_takes_the_turn_first_and_then_the_shell_command() {
    for ctrl_c in [false, true] {
        let mut app = shell_app();
        enter(&mut app, "!sleep 9");
        let run = shell_runs(&mut app)[0].0;
        // Something else, such as a schedule, starts a turn meanwhile.
        app.apply(Update::Running(true));
        type_text(&mut app, "next");
        assert_eq!(stop_key(&mut app, ctrl_c), Some(Effect::Interrupt));
        let stop = Some(Effect::Control(Control::StopShell { run }));
        assert_eq!(stop_key(&mut app, ctrl_c), stop);
        assert_eq!(app.draft.text(), "next", "stopping keeps the draft");
    }
}

#[test]
fn a_command_that_will_not_stop_does_not_hold_ctrl_c_back() {
    let mut app = shell_app();
    enter(&mut app, "!sleep 9");
    let run = shell_runs(&mut app)[0].0;
    let stop = Some(Effect::Control(Control::StopShell { run }));
    let mut held = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    held.kind = KeyEventKind::Repeat;
    assert_eq!(app.key(held), None, "a held Esc that closed something");
    assert_eq!(control(&mut app, 'c'), stop);
    // Esc can ask again.
    assert_eq!(press(&mut app, KeyCode::Esc), stop);
    assert_eq!(control(&mut app, 'c'), None);
    let hint = app.toast.as_ref().unwrap().0.clone();
    assert!(hint.contains("A shell command is running"), "{hint}");
    assert_eq!(control(&mut app, 'c'), Some(Effect::Quit));
    // The next command starts afresh.
    app.apply(shell_done(run));
    enter(&mut app, "!sleep 8");
    assert!(app.shell_running() && !app.shell_stopping());
}

#[test]
fn history_saves_a_shell_command_once_it_runs() {
    let saved = |app: &mut App| -> Vec<String> {
        let prompts = app.take_unsaved_prompts();
        prompts.iter().map(|p| p.text().to_owned()).collect()
    };
    let mut app = shell_app();
    app.apply(Update::Running(true));
    enter(&mut app, "!one");
    enter(&mut app, "!two");
    assert!(saved(&mut app).is_empty(), "neither has run");
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), "!two");
    app.draft.clear();
    app.apply(Update::Running(false));
    assert_eq!(saved(&mut app), ["!one"]);

    // A later session reads it back as a command, however long it is.
    let long = format!("!echo {}", "word ".repeat(200) + "\nend");
    let line = crate::prompt_history::Prompt::new(long.clone(), Default::default()).to_json("/a");
    let prompt = crate::prompt_history::Prompt::from_json(line.as_bytes(), "/a").unwrap();
    let mut later = shell_app();
    later.set_past_prompts(vec![prompt]);
    press(&mut later, KeyCode::Up);
    assert!(later.shell_draft());
    press(&mut later, KeyCode::Enter);
    assert_eq!(shell_runs(&mut later)[0].1, long[1..]);
}

#[test]
fn a_replayed_shell_command_comes_back_as_a_command() {
    let mut app = shell_app();
    let command = format!("echo {}\nend", "word ".repeat(200));
    let state =
        crate::shell::State::finished(&serde_json::json!({"exitCode": 0, "signal": null}), "ok");
    app.apply(Update::HistoryStart);
    for command in [command.clone(), "echo \u{2060}".into()] {
        app.apply(Update::ShellRecorded {
            run: 1,
            command,
            state: state.clone(),
        });
    }
    app.apply(Update::HistoryEnd {
        complete: true,
        oldest_seq: None,
    });
    press(&mut app, KeyCode::Up);
    // As a block it would go to the model.
    assert!(app.shell_draft() && app.draft.collapsed_pastes().is_empty());
    assert_eq!(app.draft.text()[1..], command);
}

#[test]
fn a_shell_command_run_from_history_gives_the_draft_back() {
    let mut app = shell_app();
    app.remember_input("!make".into());
    type_text(&mut app, "half a thought");
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), "!make");
    press(&mut app, KeyCode::Enter);
    let run = shell_runs(&mut app)[0].0;
    assert_eq!(app.draft.text(), "half a thought");
    // A prompt that waits leaves the draft behind it in history.
    press(&mut app, KeyCode::Up);
    app.draft.set("why?");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.waiting().collect::<Vec<_>>(), ["why?"]);
    assert_eq!(app.history.last().unwrap().text(), "half a thought");
    app.apply(shell_done(run));
    assert_eq!(submits(&mut app), ["why?"]);
}

#[test]
fn a_shell_command_waits_for_the_clipboard_too() {
    let mut app = shell_app();
    type_text(&mut app, "!cat ");
    control(&mut app, 'v');
    press(&mut app, KeyCode::Enter);
    assert!(shell_runs(&mut app).is_empty());
    app.clipboard_text("a\nb\n");
    press(&mut app, KeyCode::Enter);
    assert_eq!(shell_runs(&mut app)[0].1, "cat a\nb");
}

#[test]
fn commands_that_never_ran_are_named_and_kept() {
    let mut app = shell_app();
    enter(&mut app, "!make");
    shell_runs(&mut app);
    enter(&mut app, "!later");
    app.begin_switch_to(None);
    app.session_started("s2".into());
    assert!(
        texts(&app)
            .iter()
            .any(|text| text.contains("Did not run: !later"))
    );
    assert_eq!(app.history.last().unwrap().text(), "!later");
    assert!(shell_runs(&mut app).is_empty());
}

fn release(app: &mut App, ch: char) {
    let mut key = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
    key.kind = KeyEventKind::Release;
    app.key(key);
}

/// The Work calls queued since the last look.
fn work_calls(app: &mut App) -> Vec<WorkCall> {
    app.take_effects()
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Control(Control::Work(call)) => Some(call),
            _ => None,
        })
        .collect()
}

/// Harness reports `count` running subagents and `workflows`, and answers the
/// list's read.
fn run_agents(app: &mut App, revision: u64, count: usize, workflows: usize) {
    use crate::work::model::complete;
    let now = Instant::now();
    let capabilities = serde_json::json!({
        "jobs": true, "subagents": true, "workflows": true,
        "interrupt": true, "jobStop": true, "conversations": true, "message": true,
        "facts": true, "selectModel": true});
    let counts = serde_json::json!({"workflows": workflows, "subagents": count, "jobs": 0});
    let changed = crate::work::model::notification(
        "work/changed",
        &serde_json::json!({"sessionId": "s1", "revision": revision, "available": true,
            "capabilities": capabilities, "counts": counts, "activity": true}),
        "s1",
    )
    .expect("a change");
    app.apply(Update::Work(changed));
    app.tick(now + Duration::from_secs(5 * revision));
    let Some(call @ WorkCall::Snapshot { .. }) = work_calls(app).pop() else {
        return;
    };
    let subagents: Vec<_> = (1..=count)
        .map(|n| {
            serde_json::json!({"id": format!("child-{n}"), "runId": format!("run-{n}"),
                "backend": "spawn", "label": format!("agent {n}"), "local": true,
                "startedAt": 0, "busy": true, "interruptible": true,
                "activity": {"word": "reading", "title": "src/auth.rs"}})
        })
        .collect();
    let flows: Vec<_> = (1..=workflows)
        .map(|n| {
            serde_json::json!({"id": format!("flow-{n}"), "label": format!("audit {n}"),
                "startedAt": 0, "state": "running", "membersStarted": 5,
                "membersActive": 3, "membersExecuting": 2})
        })
        .collect();
    let value = serde_json::json!({"sessionId": "s1", "revision": revision, "now": 72_000,
        "available": true, "capabilities": capabilities, "counts": counts,
        "workflows": flows, "subagents": subagents, "jobs": []});
    app.apply(Update::Work(complete(call, &value, None, "s1").unwrap()));
}

fn screen_rows(app: &mut App, width: u16, height: u16) -> Vec<String> {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            crate::view::render_at(app, frame, Instant::now());
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

fn agents_app(count: usize, workflows: usize) -> App {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.take_effects();
    run_agents(&mut app, 1, count, workflows);
    screen_rows(&mut app, 100, 24);
    app
}

#[test]
fn running_subagents_are_listed_under_the_footer() {
    let mut app = agents_app(2, 1);
    let rows = screen_rows(&mut app, 100, 24);
    assert!(rows[17].contains('╰'), "{rows:#?}");
    assert!(
        rows[18].contains("↓ 1 workflow · 2 subagents") && !rows[18].contains('◆'),
        "{rows:#?}"
    );
    assert!(rows[19].trim().is_empty(), "{rows:#?}");
    assert!(rows[20].starts_with("  main "), "{rows:#?}");
    assert!(
        rows[21].starts_with("  ├ ● agent 1  Reading src/auth.rs"),
        "{rows:#?}"
    );
    assert!(rows[21].ends_with(" 1m 12s  "), "{rows:#?}");
    assert!(rows[22].contains("agent 2"), "{rows:#?}");
    assert!(
        rows[23].starts_with("  └ ◆ audit 1  Workflow · 3 active"),
        "{rows:#?}"
    );
    // A short terminal keeps its transcript.
    assert!(!screen_rows(&mut app, 100, 9).concat().contains("agent 1"));
    assert!(!app.agent_list.focus());
    // The last one ended: its rows go at once, and so does the live watch.
    run_agents(&mut app, 2, 0, 0);
    assert!(!screen_rows(&mut app, 100, 24).concat().contains("agent 1"));
}

#[test]
fn live_work_is_watched_only_while_something_is_listed() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.take_effects();
    let counts = |count| crate::work::model::WorkEvent::Changed {
        session: "s1".into(),
        revision: 1 + count as u64,
        available: true,
        capabilities: Default::default(),
        counts: crate::work::model::WorkCounts {
            subagents: count,
            jobs: 1,
            ..Default::default()
        },
        activity: false,
    };
    app.apply(Update::Work(counts(0)));
    assert!(work_calls(&mut app).is_empty(), "a job is not listed");
    app.apply(Update::Work(counts(1)));
    assert!(matches!(
        work_calls(&mut app)[..],
        [WorkCall::Watch { active: true }]
    ));
    app.tick(Instant::now());
    assert!(matches!(
        work_calls(&mut app)[..],
        [WorkCall::Snapshot { .. }]
    ));
    // The dashboard takes the same watch over, and gives it back.
    app.open_work(Instant::now());
    app.tick(Instant::now());
    assert!(work_calls(&mut app).is_empty(), "a read is out already");
    press(&mut app, KeyCode::Esc);
    assert!(work_calls(&mut app).is_empty());
    // Off: nothing is followed any more, and the choice is saved.
    app.show_agent_list(false);
    assert!(matches!(
        work_calls(&mut app)[..],
        [WorkCall::Watch { active: false }]
    ));
    assert_eq!(
        app.take_unsaved_preferences().unwrap()["subagent_list"],
        false
    );
    assert_eq!(app.work_deadline(), None);
    let mut next = agents_app(0, 0);
    next.apply_preferences(&serde_json::json!({"subagent_list": false}));
    run_agents(&mut next, 2, 2, 0);
    assert!(!screen_rows(&mut next, 100, 24).concat().contains("agent 1"));
}

#[test]
fn down_enters_the_subagents_and_escape_from_one_returns_to_the_prompt() {
    let mut app = agents_app(3, 0);
    app.apply(Update::Running(true));
    type_text(&mut app, "my draft");
    press(&mut app, KeyCode::Down);
    assert!(app.agent_list.focused());
    let rows = screen_rows(&mut app, 100, 24);
    assert!(rows[21].contains("› ├ ● agent 1"), "{rows:#?}");
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert!(work_calls(&mut app).iter().any(|call| matches!(
        call, WorkCall::Conversation { child_id, active: true } if child_id == "child-2"
    )));
    assert!(app.modal.is_none(), "not to the dashboard");
    assert!(!app.agent_list.focused(), "typing goes to the subagent");
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(!app.viewing());
    assert!(
        work_calls(&mut app)
            .iter()
            .any(|call| matches!(call, WorkCall::Conversation { active: false, .. }))
    );
    // Holding Esc goes on to interrupt nothing.
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert_eq!(app.draft.text(), "my draft");
    // Up from the first row returns too; typing goes to the prompt.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Up);
    assert_eq!(app.agent_list.selected(), Some("main"));
    press(&mut app, KeyCode::Up);
    assert!(!app.agent_list.focused());
    press(&mut app, KeyCode::Down);
    type_text(&mut app, "!");
    assert!(!app.agent_list.focused());
    assert_eq!(app.draft.text(), "my draft!");
}

#[test]
fn down_still_walks_the_prompt_history_first() {
    let mut app = agents_app(1, 0);
    app.history = vec!["older".into()];
    type_text(&mut app, "draft");
    app.draft.home();
    press(&mut app, KeyCode::Up);
    assert_eq!(app.draft.text(), "older");
    press(&mut app, KeyCode::Down);
    assert_eq!(app.draft.text(), "draft");
    assert!(!app.agent_list.focused());
    press(&mut app, KeyCode::Down);
    assert!(app.agent_list.focused());
}

#[test]
fn the_selected_subagent_stays_selected_when_the_roster_is_read_again() {
    let mut app = agents_app(6, 0);
    for _ in 0..5 {
        press(&mut app, KeyCode::Down);
    }
    let rows = screen_rows(&mut app, 100, 24);
    assert!(
        rows[22].contains("› ├ ● agent 5") && rows[23].contains("↓ 1 more"),
        "{rows:#?}"
    );
    run_agents(&mut app, 2, 6, 0);
    assert_eq!(app.agent_list.selected(), Some("subagent:run-5"));
    // It ended: its neighbour takes its place.
    run_agents(&mut app, 3, 2, 0);
    assert_eq!(app.agent_list.selected(), Some("subagent:run-2"));
    let rows = screen_rows(&mut app, 100, 24);
    assert!(rows[23].contains("› └ ● agent 2"), "{rows:#?}");
}

#[test]
fn a_listed_subagent_opens_by_click_and_the_wheel_scrolls_the_list() {
    let mut app = agents_app(6, 0);
    let now = Instant::now();
    let at = |kind, row| MouseEvent {
        kind,
        column: 10,
        row,
        modifiers: KeyModifiers::NONE,
    };
    app.mouse_event(at(MouseEventKind::ScrollDown, 21), now);
    let rows = screen_rows(&mut app, 100, 24);
    assert!(
        rows[17].contains("agent 1") && rows[22].contains("agent 6"),
        "{rows:#?}"
    );
    app.mouse_event(at(MouseEventKind::Down(MouseButton::Left), 19), now);
    app.mouse_event(at(MouseEventKind::Up(MouseButton::Left), 19), now);
    assert!(work_calls(&mut app).iter().any(|call| matches!(
        call, WorkCall::Conversation { child_id, active: true } if child_id == "child-3"
    )));
    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none() && !app.viewing());
}

#[test]
fn an_approval_takes_the_keyboard_from_the_subagent_list() {
    let mut app = agents_app(1, 0);
    press(&mut app, KeyCode::Down);
    app.apply(Update::Approval(crate::transport::Approval {
        ticket: 3,
        tool: "bash".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    screen_rows(&mut app, 100, 24);
    assert!(!app.agent_list.focused() && !app.agent_list.visible());
}

/// Replaces the listed subagents with ones of these names.
fn name_agents(app: &mut App, names: &[&str]) {
    use crate::work::model::complete;
    let capabilities = serde_json::json!({"jobs": true, "subagents": true, "workflows": true,
        "interrupt": true, "jobStop": true, "conversations": true});
    let now = Instant::now() + Duration::from_secs(500);
    app.work.refresh(now);
    app.tick(now);
    let call = work_calls(app).pop().expect("a read");
    let subagents: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(n, name)| {
            serde_json::json!({"id": format!("c{n}"), "runId": format!("r{n}"),
                "backend": "spawn", "label": name, "local": true, "startedAt": 0,
                "busy": true, "interruptible": true,
                "activity": {"word": "running", "title": name}})
        })
        .collect();
    let value = serde_json::json!({"sessionId": "s1", "revision": 50, "now": 9_000_000,
        "available": true, "capabilities": capabilities,
        "counts": {"workflows": 0, "subagents": names.len(), "jobs": 0},
        "workflows": [], "subagents": subagents, "jobs": []});
    app.apply(Update::Work(complete(call, &value, None, "s1").unwrap()));
}

#[test]
fn listed_names_never_break_the_screen_at_any_size() {
    let long = "a very long name ".repeat(40);
    let names = [
        "",
        "two\nlines\r\tand\u{1b}[31m escapes",
        "検索して修正する 🐳 エージェント",
        &long,
        "same",
        "same",
    ];
    let mut app = agents_app(1, 0);
    name_agents(&mut app, &names);
    for focused in [false, true] {
        for width in 1..=130 {
            for height in [1, 2, 3, 5, 8, 9, 10, 11, 12, 24, 60] {
                if focused {
                    screen_rows(&mut app, 100, 24);
                    app.agent_list.focus();
                    app.agent_list.step(true);
                }
                let rows = screen_rows(&mut app, width, height).concat();
                assert!(!rows.contains('\u{1b}') && !rows.contains('\n'));
            }
        }
    }
    let rows = screen_rows(&mut app, 60, 24);
    // What each does and for how long share columns, wide glyphs too.
    let list: Vec<_> = rows
        .iter()
        .filter(|row| row.contains('├') || row.contains('└'))
        .collect();
    assert!(
        list.iter()
            .all(|row| row.contains("  Running") && row.ends_with("  2h 30m  ")),
        "{rows:#?}"
    );
    // An unnamed subagent goes by what runs it.
    assert!(list[0].contains("spawn"), "{rows:#?}");
}

#[test]
fn the_subagent_list_lets_go_of_the_keyboard_when_it_goes_away() {
    // The last one ends, the bridge drops, or the terminal gets too short.
    let ended = |app: &mut App| run_agents(app, 2, 0, 0);
    let dropped = |app: &mut App| app.apply(Update::Bridge(false));
    let shrunk = |app: &mut App| {
        screen_rows(app, 100, 8);
    };
    for gone in [&ended as &dyn Fn(&mut App), &dropped, &shrunk] {
        let mut app = agents_app(3, 0);
        press(&mut app, KeyCode::Down);
        assert!(app.agent_list.focused());
        gone(&mut app);
        assert!(!app.agent_list.focused());
        type_text(&mut app, "ok");
        assert_eq!(app.draft.text(), "ok");
    }
    // Back to a usable size: listed again, the prompt keeps the keyboard.
    let mut app = agents_app(3, 0);
    press(&mut app, KeyCode::Down);
    screen_rows(&mut app, 100, 8);
    assert!(screen_rows(&mut app, 100, 24)[21].contains("  ├ ● agent 1"));
    assert!(!app.agent_list.focused());
}

#[test]
fn enter_in_the_subagent_list_never_submits_the_draft() {
    let mut app = agents_app(2, 0);
    type_text(&mut app, "not yet");
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.draft.text(), "not yet");
    // A paste is for the prompt.
    app.paste("!");
    assert_eq!(app.draft.text(), "not yet!");
    assert!(!app.agent_list.focused());
}

#[test]
fn down_moves_inside_a_draft_and_the_command_menu_before_the_list() {
    let mut app = agents_app(2, 0);
    app.composer_width = 80;
    app.draft.set("one\ntwo");
    app.draft.home();
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Down);
    assert!(!app.agent_list.focused(), "to the second line");
    press(&mut app, KeyCode::Down);
    assert!(app.agent_list.focused());
    press(&mut app, KeyCode::Esc);
    app.draft.clear();
    type_text(&mut app, "/");
    press(&mut app, KeyCode::Down);
    assert!(!app.agent_list.focused() && app.popup == 1);
}

#[test]
fn a_failed_subagent_read_is_tried_again_and_keeps_the_rows() {
    let mut app = agents_app(2, 0);
    let now = Instant::now() + Duration::from_secs(60);
    app.work.refresh(now);
    app.tick(now);
    let Some(WorkCall::Snapshot { request_id, .. }) = work_calls(&mut app).pop() else {
        panic!("a read");
    };
    assert_eq!(app.work_deadline(), None, "one read at a time");
    app.apply(Update::Work(crate::work::model::WorkEvent::Snapshot {
        session: "s1".into(),
        request_id,
        result: Err("timed out".into()),
    }));
    assert!(screen_rows(&mut app, 100, 24)[22].contains("agent 1"));
    assert!(app.work_deadline().is_some());
}

#[test]
fn stopping_the_main_agent_says_which_subagents_go_on() {
    let ended = |problem: &str| Update::TurnEnded {
        problem: Some(problem.into()),
    };
    let toast = |app: &App| app.toast.as_ref().map(|(text, ..)| text.clone());
    for (count, said) in [
        (
            1,
            "Main agent stopped · 1 subagent still running and will report back",
        ),
        (
            2,
            "Main agent stopped · 2 subagents still running and will report back",
        ),
    ] {
        let mut app = agents_app(count, 0);
        app.apply(ended("Interrupted."));
        assert_eq!(toast(&app).as_deref(), Some(said));
        assert!(work_calls(&mut app).is_empty(), "nothing else is stopped");
    }
    // None running, a workflow only, another ending, or replayed history.
    let mut app = agents_app(0, 1);
    app.apply(ended("Interrupted."));
    assert_eq!(toast(&app), None);
    let mut app = agents_app(2, 0);
    app.apply(ended("Turn failed: no route"));
    assert_eq!(toast(&app), None);
    app.replaying = true;
    app.apply(ended("Interrupted."));
    assert_eq!(toast(&app), None);
}

#[test]
fn ctrl_n_and_ctrl_p_move_in_the_subagent_list_too() {
    let mut app = agents_app(3, 0);
    app.history = vec!["older".into()];
    app.draft.paste_text("a\nb\nc\nd\ne");
    control(&mut app, 'n');
    assert!(app.agent_list.focused());
    control(&mut app, 'n');
    assert_eq!(app.agent_list.selected(), Some("subagent:run-2"));
    // The collapsed paste is the prompt's: Ctrl+P does not open it from here.
    assert!(!screen_rows(&mut app, 120, 24)[18].contains("edit paste"));
    control(&mut app, 'p');
    assert_eq!(app.agent_list.selected(), Some("subagent:run-1"));
    control(&mut app, 'p');
    assert_eq!(app.agent_list.selected(), Some("main"));
    control(&mut app, 'p');
    assert!(!app.agent_list.focused() && app.modal.is_none());
    assert!(screen_rows(&mut app, 120, 24)[18].contains("edit paste"));
}

#[test]
fn every_key_for_the_prompt_takes_the_keyboard_from_the_subagent_list() {
    use crate::voice::{Action, Mode};
    let space = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE);
    let mut app = agents_app(2, 0);
    app.draft.set("ab");
    app.draft.home();
    press(&mut app, KeyCode::Down);
    assert!(app.agent_list.focused());
    control(&mut app, 'd');
    assert_eq!(app.draft.text(), "b");
    assert!(!app.agent_list.focused());
    // Dictation takes Space before the prompt sees it.
    app.voice_mode = Mode::Tap;
    press(&mut app, KeyCode::Down);
    assert!(app.agent_list.focused());
    assert_eq!(app.voice_key(space, Instant::now()), Action::Start);
    assert!(!app.agent_list.focused());
}

#[test]
fn the_selected_subagent_stays_in_view_when_the_list_gets_shorter() {
    let mut app = agents_app(4, 0);
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    let rows = screen_rows(&mut app, 100, 11);
    assert!(rows[10].contains("› └ ● agent 4"), "{rows:#?}");
}

#[test]
fn the_subagent_list_is_drawn_again_only_when_a_time_it_shows_changes() {
    let next = |app: &mut App, width: u16| {
        let now = Instant::now();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 24)).unwrap();
        let mut frames = None;
        terminal
            .draw(|frame| frames = Some(crate::view::render_at(app, frame, now)))
            .unwrap();
        assert_eq!(app.work_frame_cadence(), None);
        frames.unwrap().next.map(|at| at - now)
    };
    let mut app = agents_app(2, 0);
    app.whale_enabled = false;
    // In colour the dots of working subagents pulse, as they do in a turn.
    crate::theme::with_test_palette("tide", || {
        let wait = next(&mut app, 100).expect("the dots pulse");
        assert!(wait <= Duration::from_millis(600), "{wait:?}");
    });
    crate::theme::with_test_palette("plain", || without_colour(&mut app, &next));
}

fn without_colour(app: &mut App, next: &dyn Fn(&mut App, u16) -> Option<Duration>) {
    let wait = next(app, 100).expect("seconds are shown");
    assert!(wait <= Duration::from_secs(1), "{wait:?}");
    // Hours and minutes: no redraw every second.
    name_agents(app, &["old", "older"]);
    let wait = next(app, 100).expect("minutes are shown");
    assert!(wait > Duration::from_secs(50), "{wait:?}");
    // No room for the time, or a dialog in front.
    assert_eq!(next(app, 12), None);
    app.run(Command::Help);
    assert_eq!(next(app, 100), None);
}

#[test]
fn the_activity_row_names_the_key_that_interrupts_from_the_subagent_list() {
    let mut app = agents_app(1, 0);
    app.apply(Update::Running(true));
    assert!(
        screen_rows(&mut app, 100, 24)
            .concat()
            .contains("Esc interrupt")
    );
    press(&mut app, KeyCode::Down);
    let rows = screen_rows(&mut app, 100, 24).concat();
    assert!(rows.contains("Ctrl+C interrupt") && !rows.contains("Esc interrupt"));
    assert_eq!(control(&mut app, 'c'), Some(Effect::Interrupt));
}

#[test]
fn ctrl_c_stops_a_shell_command_from_the_subagent_list() {
    let mut app = agents_app(1, 0);
    enter(&mut app, "!make");
    let run = shell_runs(&mut app)[0].0;
    press(&mut app, KeyCode::Down);
    assert!(app.agent_list.focused());
    let rows = screen_rows(&mut app, 100, 24).concat();
    assert!(rows.contains("Ctrl+C stop") && !rows.contains("Esc stop"));
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(!app.agent_list.focused());
    press(&mut app, KeyCode::Down);
    assert_eq!(
        control(&mut app, 'c'),
        Some(Effect::Control(Control::StopShell { run }))
    );
}

fn prefetch_app(now: Instant) -> App {
    let mut app = app();
    app.apply_at(Update::Bridge(true), now);
    app.take_effects();
    app
}

fn catalog_with_roots(ids: &[&str]) -> SessionCatalog {
    SessionCatalog {
        entries: ids
            .iter()
            .enumerate()
            .map(|(index, id)| {
                se(
                    id,
                    Some(id),
                    false,
                    Some(id),
                    false,
                    None,
                    1000 - index as u64,
                )
            })
            .collect(),
        root_total: ids.len(),
        delegated_total: 0,
    }
}

#[test]
fn session_prefetch_waits_for_first_frame_ready_bridge_and_idle_window() {
    let start = Instant::now();
    let idle = SESSIONS_PREFETCH_IDLE;
    let mut first = prefetch_app(start);
    assert_eq!(first.deadline(start), None, "no first frame yet");
    first.apply_at(Update::Notice("still idle".into()), start);
    assert_eq!(first.deadline(start), None);

    first.first_frame_submitted(start);
    assert_eq!(first.deadline(start), Some(start + idle));
    assert!(!first.tick(start + idle - Duration::from_millis(1)));
    assert!(first.take_effects().is_empty());
    first.tick(start + idle);
    assert_eq!(first.take_effects(), [Effect::Control(Control::Sessions)]);
    assert!(first.sessions_refreshing);

    // Ready is required even after the first frame and bridge are present.
    let mut connecting = App::new(Info::default());
    connecting.bridge = true;
    connecting.first_frame_submitted(start);
    assert_eq!(connecting.deadline(start), None);
    let ready_at = start + Duration::from_millis(200);
    connecting.apply_at(Update::Ready, ready_at);
    connecting.take_effects();
    assert_eq!(connecting.deadline(ready_at), Some(ready_at + idle));
    assert!(!connecting.tick(ready_at + idle - Duration::from_millis(1)));
    connecting.tick(ready_at + idle);
    assert_eq!(
        connecting.take_effects(),
        [Effect::Control(Control::Sessions)]
    );

    // Bridge is required too; Ready alone leaves the prefetch unarmed.
    let mut no_bridge = app();
    no_bridge.first_frame_submitted(start);
    assert_eq!(no_bridge.deadline(start), None);
    let bridge_at = start + Duration::from_millis(150);
    no_bridge.apply_at(Update::Bridge(true), bridge_at);
    assert_eq!(no_bridge.deadline(bridge_at), Some(bridge_at + idle));
}

#[test]
fn session_prefetch_resets_its_quiet_window_on_input_and_applied_updates() {
    let start = Instant::now();
    let idle = SESSIONS_PREFETCH_IDLE;

    let mut input = prefetch_app(start);
    input.first_frame_submitted(start);
    let input_at = start + Duration::from_millis(400);
    input.key_at(
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
        input_at,
    );
    assert_eq!(input.deadline(input_at), Some(input_at + idle));
    assert!(!input.tick(start + idle));
    assert!(input.take_effects().is_empty());
    input.tick(input_at + idle);
    assert_eq!(input.take_effects(), [Effect::Control(Control::Sessions)]);

    let mut updated = prefetch_app(start);
    updated.first_frame_submitted(start);
    let update_at = start + Duration::from_millis(650);
    updated.apply_at(Update::Notice("quiet update".into()), update_at);
    assert_eq!(updated.deadline(update_at), Some(update_at + idle));
    assert!(!updated.tick(start + idle));
    assert!(updated.take_effects().is_empty());
    updated.tick(update_at + idle);
    assert_eq!(updated.take_effects(), [Effect::Control(Control::Sessions)]);
}

#[test]
fn session_prefetch_skips_launch_pending_prompt_modal_busy_and_replay() {
    let start = Instant::now();
    let idle = SESSIONS_PREFETCH_IDLE;

    for resume in [
        LaunchResume::Pick,
        LaunchResume::Latest {
            cwd: "~".into(),
            last: None,
        },
    ] {
        let mut app = prefetch_app(start);
        app.set_launch(Launch {
            prompt: None,
            resume,
        });
        app.first_frame_submitted(start);
        assert_eq!(app.deadline(start), None);
        assert!(!app.tick(start + idle));
        assert!(app.take_effects().is_empty());
    }

    let mut prompt = prefetch_app(start);
    prompt.set_launch(Launch {
        prompt: Some("fix".into()),
        resume: LaunchResume::No,
    });
    prompt.first_frame_submitted(start);
    assert_eq!(prompt.deadline(start), None);
    assert!(!prompt.tick(start + idle));
    assert!(prompt.take_effects().is_empty());

    let mut pending = prefetch_app(start);
    pending.draft.paste_text("pending");
    assert!(matches!(
        pending.key_at(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), start),
        Some(Effect::Submit(_))
    ));
    assert!(pending.admitting);
    pending.first_frame_submitted(start);
    assert_eq!(pending.deadline(start), None);
    assert!(!pending.tick(start + idle));
    assert!(pending.take_effects().is_empty());

    let mut modal = prefetch_app(start);
    modal.modal = Some(Modal::Help);
    modal.first_frame_submitted(start);
    assert_eq!(modal.deadline(start), None);
    assert!(!modal.tick(start + idle));
    assert!(modal.take_effects().is_empty());

    let mut busy = prefetch_app(start);
    busy.apply_at(Update::Running(true), start);
    busy.take_effects();
    assert!(busy.busy());
    busy.first_frame_submitted(start);
    assert_eq!(busy.deadline(start), None);
    assert!(!busy.tick(start + idle));
    assert!(busy.take_effects().is_empty());

    let mut replay = prefetch_app(start);
    replay.apply_at(Update::HistoryStart, start);
    replay.take_effects();
    assert!(replay.replaying);
    replay.first_frame_submitted(start);
    assert_eq!(replay.deadline(start), None);
    assert!(!replay.tick(start + idle));
    assert!(replay.take_effects().is_empty());

    let mut voice = prefetch_app(start);
    voice.voice_state = crate::voice::State::Recording;
    voice.first_frame_submitted(start);
    assert_eq!(voice.deadline(start), None);
    assert!(!voice.tick(start + idle));
    assert!(voice.take_effects().is_empty());
}

#[test]
fn foreground_session_listing_failure_never_retries_as_background_prefetch() {
    let start = Instant::now();
    let idle = SESSIONS_PREFETCH_IDLE;
    let mut app = prefetch_app(start);
    app.first_frame_submitted(start);
    let failed_at = start + Duration::from_millis(200);
    app.apply_at(
        Update::Sessions(Err("foreground listing failed".into())),
        failed_at,
    );
    assert!(matches!(app.sessions_feed, SessionsFeed::Failed(_)));
    assert_eq!(app.deadline(failed_at), None);
    let later = failed_at + Duration::from_secs(2);
    app.apply_at(Update::Notice("idle again".into()), later);
    assert_eq!(app.deadline(later), None);
    assert!(!app.tick(later + idle));
    assert!(app.take_effects().is_empty());
}

#[test]
fn session_prefetch_cancels_when_eligibility_is_lost_before_firing() {
    let start = Instant::now();
    let idle = SESSIONS_PREFETCH_IDLE;
    let mut app = prefetch_app(start);
    app.first_frame_submitted(start);

    let lost_at = start + Duration::from_millis(300);
    app.modal = Some(Modal::Help);
    app.refresh_sessions_prefetch(lost_at);
    assert_eq!(app.deadline(lost_at), None);
    assert!(!app.tick(start + idle));
    assert!(app.take_effects().is_empty());

    app.modal = None;
    app.refresh_sessions_prefetch(lost_at);
    assert_eq!(app.deadline(lost_at), Some(lost_at + idle));
    assert!(!app.tick(start + idle));
    app.tick(lost_at + idle);
    assert_eq!(app.take_effects(), [Effect::Control(Control::Sessions)]);

    let mut complete = prefetch_app(start);
    complete.apply_at(Update::Sessions(Ok(catalog_with_roots(&["cached"]))), start);
    complete.take_effects();
    assert!(complete.sessions_complete);
    complete.first_frame_submitted(start);
    assert_eq!(complete.deadline(start), None);

    let mut in_flight = prefetch_app(start);
    in_flight.sessions_refreshing = true;
    in_flight.first_frame_submitted(start);
    assert_eq!(in_flight.deadline(start), None);
}

#[test]
fn session_prefetch_is_one_shot_and_failure_is_silent_without_retry() {
    let start = Instant::now();
    let idle = SESSIONS_PREFETCH_IDLE;
    let mut app = prefetch_app(start);
    app.first_frame_submitted(start);
    let due = start + idle;
    app.tick(due);
    assert_eq!(app.take_effects(), [Effect::Control(Control::Sessions)]);
    assert!(app.sessions_refreshing);

    // A triggered attempt never re-arms.
    assert_eq!(app.deadline(due), None);
    assert!(!app.tick(due + idle));
    assert!(app.take_effects().is_empty());

    let failed_at = due + Duration::from_millis(50);
    app.apply_at(
        Update::Sessions(Err("background scan failed".into())),
        failed_at,
    );
    assert!(app.toast.is_none(), "prefetch failure must not toast");
    assert!(!app.sessions_refreshing);
    assert!(!app.sessions_complete);
    assert!(matches!(app.sessions_feed, SessionsFeed::Failed(_)));
    // Eligibility is back, yet the failed background attempt does not retry.
    assert_eq!(app.deadline(failed_at), None);
    let later = failed_at + Duration::from_millis(500);
    app.apply_at(Update::Notice("idle again".into()), later);
    assert_eq!(app.deadline(later), None);
    app.tick(later + idle + Duration::from_secs(5));
    assert!(app.take_effects().is_empty());

    // A user open still works normally after the silent failure.
    assert_eq!(
        app.open_sessions_picker(),
        Some(Effect::Control(Control::Sessions))
    );
    app.apply_at(
        Update::Sessions(Ok(catalog_with_roots(&["fresh"]))),
        later + Duration::from_secs(6),
    );
    assert!(app.sessions_complete);
    assert!(!app.sessions_refreshing);
    assert_eq!(sessions_root_picker(&app).items.len(), 1);
}

#[test]
fn session_prefetch_coalesces_with_picker_open_without_prefetching_titles() {
    let start = Instant::now();
    let idle = SESSIONS_PREFETCH_IDLE;
    let mut app = prefetch_app(start);
    app.first_frame_submitted(start);
    app.tick(start + idle);
    assert_eq!(app.take_effects(), [Effect::Control(Control::Sessions)]);
    assert!(app.sessions_refreshing);
    assert!(
        app.demand_visible_session_titles().is_none(),
        "no picker means no title demand"
    );

    // Opening while the prefetch is in flight joins the same listing
    // generation; the SDK coalesces the duplicate effect.
    assert_eq!(
        open_sessions_test(&mut app),
        Some(Effect::Control(Control::Sessions))
    );
    assert!(app.sessions_refreshing);
    assert!(matches!(app.modal, Some(Modal::Sessions(_))));
    assert!(app.demand_visible_session_titles().is_none());

    let catalog = SessionCatalog {
        entries: vec![unloaded_root("root-a", 100), unloaded_root("root-b", 90)],
        root_total: 2,
        delegated_total: 0,
    };
    app.apply_at(
        Update::Sessions(Ok(catalog)),
        start + idle + Duration::from_millis(50),
    );
    assert!(app.sessions_complete);
    assert!(!app.sessions_refreshing);
    assert_eq!(sessions_root_picker(&app).items.len(), 2);

    // Titles are requested only now, for rows the open picker draws.
    render_modal(&mut app, 120, 40);
    assert!(matches!(
        app.demand_visible_session_titles(),
        Some(Effect::Control(Control::SessionTitles { .. }))
    ));
}

#[test]
fn completed_session_prefetch_makes_the_first_picker_open_show_cached_rows() {
    let start = Instant::now();
    let idle = SESSIONS_PREFETCH_IDLE;
    let mut app = prefetch_app(start);
    app.first_frame_submitted(start);
    app.tick(start + idle);
    assert_eq!(app.take_effects(), [Effect::Control(Control::Sessions)]);

    let listed_at = start + idle + Duration::from_millis(10);
    app.apply_at(
        Update::Sessions(Ok(catalog_with_roots(&["root-a", "root-b"]))),
        listed_at,
    );
    assert!(app.sessions_complete);
    assert!(app.modal.is_none());

    assert_eq!(
        open_sessions_test(&mut app),
        Some(Effect::Control(Control::Sessions))
    );
    assert!(matches!(app.sessions_feed, SessionsFeed::Ready));
    assert!(app.sessions_refreshing);
    assert_eq!(sessions_root_picker(&app).items.len(), 2);
    assert_eq!(app.deadline(listed_at), None);
}

mod agent_facts;
mod agents;
mod plugin_commands;
mod unknown_command;
