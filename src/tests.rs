use super::*;

#[cfg(feature = "voice")]
#[test]
fn finished_voice_worker_recovers_without_changing_the_composer_draft() {
    let mut app = App::new(Info::default());
    assert!(app.draft.paste_exact("keep this draft"));
    let generation = app.voice_start();
    let mut capture = VoiceCapture::new(&wake::Waker::detached());
    capture.worker = Some(std::thread::spawn(|| {}));
    // Wait for the synthetic worker to finish without sleeping.
    while !capture.worker.as_ref().unwrap().is_finished() {
        std::thread::yield_now();
    }

    assert!(capture.poll(&mut app));
    assert_eq!(app.voice_state, voice::State::Error);
    assert_eq!(app.voice_error.as_deref(), Some("Voice worker failed"));
    assert_eq!(app.draft.text(), "keep this draft");

    let retry_generation = app.voice_start();
    assert!(retry_generation > generation);
    assert!(!app.voice_event(
        generation,
        voice::VoiceEvent::Final("stale transcript".into())
    ));
    assert_eq!(app.draft.text(), "keep this draft");

    capture
        .ui_tx
        .tx
        .send(voice::VoiceEvent::Tagged {
            generation: retry_generation,
            event: Box::new(voice::VoiceEvent::Error(
                "Deepgram authentication failed".into(),
            )),
        })
        .unwrap();
    assert!(capture.poll(&mut app));
    assert_eq!(app.voice_state, voice::State::Error);
    assert_eq!(
        app.voice_error.as_deref(),
        Some("Deepgram authentication failed")
    );
    assert_eq!(app.draft.text(), "keep this draft");
    assert!(app.voice_start() > retry_generation);
}

#[cfg(feature = "voice")]
#[test]
fn finished_worker_drains_late_final_and_stopped_before_fallback() {
    let mut app = App::new(Info::default());
    assert!(app.draft.paste_exact("keep this draft "));
    app.voice_mode = voice::Mode::Hold;
    let generation = app.voice_start();
    app.voice_stop();
    let mut capture = VoiceCapture::new(&wake::Waker::detached());
    capture.worker = Some(std::thread::spawn(|| {}));
    while !capture.worker.as_ref().unwrap().is_finished() {
        std::thread::yield_now();
    }

    assert!(!capture.drain_events(&mut app));
    for event in [
        voice::VoiceEvent::Final("heard words".into()),
        voice::VoiceEvent::Stopped,
    ] {
        capture
            .ui_tx
            .tx
            .send(voice::VoiceEvent::Tagged {
                generation,
                event: Box::new(event),
            })
            .unwrap();
    }

    assert!(capture.recover_finished_worker(&mut app));
    assert_eq!(app.voice_state, voice::State::Ready);
    assert!(app.voice_error.is_none());
    assert_eq!(app.draft.text(), "keep this draft heard words ");
}

#[cfg(feature = "voice")]
#[test]
fn finished_worker_drains_late_error_before_fallback() {
    let mut app = App::new(Info::default());
    let generation = app.voice_start();
    let mut capture = VoiceCapture::new(&wake::Waker::detached());
    capture.worker = Some(std::thread::spawn(|| {}));
    while !capture.worker.as_ref().unwrap().is_finished() {
        std::thread::yield_now();
    }

    assert!(!capture.drain_events(&mut app));
    capture
        .ui_tx
        .tx
        .send(voice::VoiceEvent::Tagged {
            generation,
            event: Box::new(voice::VoiceEvent::Error(
                "Deepgram authentication failed".into(),
            )),
        })
        .unwrap();

    assert!(capture.recover_finished_worker(&mut app));
    assert_eq!(app.voice_state, voice::State::Error);
    assert_eq!(
        app.voice_error.as_deref(),
        Some("Deepgram authentication failed")
    );
}

#[test]
fn the_decision_gate_waits_for_a_submitted_frame_and_quiet_input() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    // Due 500 ms after the later of the last input and the last frame.
    assert_eq!(
        decision_idle_at(true, false, false, 0, at(5), Some(at(10))),
        Some(at(510))
    );
    assert_eq!(
        decision_idle_at(true, false, false, 0, at(50), Some(at(10))),
        Some(at(550))
    );
    // Never while something is left to draw: the cue must be on screen.
    assert_eq!(
        decision_idle_at(true, true, false, 0, at(5), Some(at(10))),
        None
    );
    // A zero-time wait after budget exhaustion is not a quiet observation:
    // the queued frames can still withdraw or replace this approval.
    assert_eq!(
        decision_idle_at(true, false, true, 0, at(5), Some(at(10))),
        None
    );
    // Never before any frame has been submitted.
    assert_eq!(decision_idle_at(true, false, false, 0, at(5), None), None);
    // Never while keys are held behind a failed frame.
    assert_eq!(
        decision_idle_at(true, false, false, 3, at(5), Some(at(10))),
        None
    );
    // And no deadline at all when no approval waits for idle input,
    // so an ordinary idle loop is not woken.
    assert_eq!(
        decision_idle_at(false, false, false, 0, at(5), Some(at(10))),
        None
    );
}

#[test]
fn typing_while_an_approval_appears_does_not_answer_it() {
    use crate::transport::{Approval, Outcome, Reply, Update};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let mut app = ready_app();
    app.apply_at(Update::Running(true), start);
    app.apply_at(
        Update::ToolCall {
            id: "call".into(),
            name: "bash".into(),
            arguments: serde_json::json!({ "command": "echo hi" }).to_string(),
        },
        start,
    );
    app.apply_at(
        Update::Approval(Approval {
            ticket: 7,
            tool: "bash".into(),
            call: Some("call".into()),
            reason: None,
            child_session: None,
            arguments: None,
        }),
        at(0),
    );
    let presented_at = Some(at(0));
    let mut input_at = at(0);
    // The event loop's quiet gate: when its deadline falls due before the
    // next key, it arms the panel; input restarts the wait.
    let arm_before = |app: &mut App, input_at: Instant, until: Instant| {
        if let Some(deadline) = decision_idle_at(
            app.decision_waiting_for_idle(),
            false,
            false,
            0,
            input_at,
            presented_at,
        ) && deadline <= until
        {
            assert!(app.decision_input_idle());
        }
    };
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    // Normal typing: keys and then Enter, each about 100 ms apart.
    let mut when = 0;
    for code in [KeyCode::Char('h'), KeyCode::Char('i'), KeyCode::Enter] {
        when += 100;
        arm_before(&mut app, input_at, at(when));
        input_at = at(when);
        let effect = app.key_at(key(code), at(when));
        if code == KeyCode::Enter {
            assert_eq!(
                effect, None,
                "typing in progress must not approve the tool call"
            );
        }
    }
    assert_eq!(app.interactions.len(), 1, "the approval is still pending");
    assert!(app.decision_waiting_for_idle());

    // Once typing stops for good, a deliberate Enter still answers once.
    when += 1_000;
    arm_before(&mut app, input_at, at(when));
    assert_eq!(
        app.key_at(key(KeyCode::Enter), at(when)),
        Some(Effect::Respond(7, Reply::Approval(Outcome::AllowOnce)))
    );
}

#[test]
fn typing_while_a_question_appears_does_not_answer_or_replay() {
    use crate::transport::{Question, Questions, Reply, Update};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    for plan_review in [false, true] {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut app = ready_app();
        app.apply_at(Update::Running(true), start);
        app.apply_at(
            Update::Questions(Questions {
                ticket: 9,
                request: "q".into(),
                items: vec![Question {
                    id: "pick".into(),
                    header: Some("Plan review".into()),
                    question: "Approve?".into(),
                    detail: None,
                    options: vec![("One".into(), None), ("Two".into(), None)],
                    multi: false,
                    plan_review,
                }],
            }),
            at(0),
        );
        let presented_at = Some(at(0));
        let mut input_at = at(0);
        let arm_before = |app: &mut App, input_at: Instant, until: Instant| {
            if let Some(deadline) = decision_idle_at(
                app.decision_waiting_for_idle(),
                false,
                false,
                0,
                input_at,
                presented_at,
            ) && deadline <= until
            {
                assert!(app.decision_input_idle());
            }
        };
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut when = 0;
        for code in [KeyCode::Char('2'), KeyCode::Char('h'), KeyCode::Enter] {
            when += 100;
            arm_before(&mut app, input_at, at(when));
            input_at = at(when);
            assert_eq!(
                app.key_at(key(code), at(when)),
                None,
                "plan_review={plan_review}: typing must not answer"
            );
        }
        assert_eq!(app.interactions.len(), 1);
        assert!(app.decision_waiting_for_idle());
        assert!(app.take_effects().is_empty());

        when += 1_000;
        arm_before(&mut app, input_at, at(when));
        let Some(Effect::Respond(9, Reply::Answers(answers))) =
            app.key_at(key(KeyCode::Enter), at(when))
        else {
            panic!("plan_review={plan_review}: a deliberate Enter did not answer");
        };
        assert_eq!(
            answers[0].selected,
            ["One"],
            "plan_review={plan_review}: the ignored '2' must not be replayed"
        );
    }
}

/// A Harness whose input pipe is gone: every write fails.
struct DeadTransport {
    new_session: Option<String>,
}

impl Transport for DeadTransport {
    fn submit(&mut self, _: &str, _: &[attachments::Image]) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
    fn new_session(&mut self) -> io::Result<Option<String>> {
        match self.new_session.take() {
            Some(session) => Ok(Some(session)),
            None => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }
    fn resume(&mut self, _: &str) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
    fn set_cwd(&mut self, _: &str) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
    fn control(&mut self, _: transport::Control) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
    fn interrupt(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
    fn respond(&mut self, _: u64, _: transport::Reply) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
    fn poll(&mut self, _: &mut usize) -> io::Result<transport::Inbound> {
        Ok(transport::Inbound::Empty)
    }
}

fn ready_app() -> App {
    let mut app = App::new(Info {
        model: "acme/model".into(),
        cwd: "~/work".into(),
        session: "s".into(),
    });
    app.apply(transport::Update::Ready);
    app
}

/// Updates already translated and queued, as one history reply leaves them.
struct QueuedTransport(std::collections::VecDeque<transport::Update>);

impl Transport for QueuedTransport {
    fn submit(&mut self, _: &str, _: &[attachments::Image]) -> io::Result<()> {
        Ok(())
    }
    fn new_session(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }
    fn resume(&mut self, _: &str) -> io::Result<()> {
        Ok(())
    }
    fn set_cwd(&mut self, _: &str) -> io::Result<()> {
        Ok(())
    }
    fn control(&mut self, _: transport::Control) -> io::Result<()> {
        Ok(())
    }
    fn interrupt(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn respond(&mut self, _: u64, _: transport::Reply) -> io::Result<()> {
        Ok(())
    }
    fn poll(&mut self, remaining: &mut usize) -> io::Result<transport::Inbound> {
        Ok(match self.0.pop_front() {
            Some(update) => transport::Inbound::Update(update),
            None if *remaining == 0 => transport::Inbound::Exhausted,
            None => transport::Inbound::Empty,
        })
    }
}

fn echoes(count: usize) -> impl Iterator<Item = transport::Update> {
    (0..count).map(|n| transport::Update::Echo(format!("prompt {n}")))
}

fn user_cells(app: &App) -> usize {
    app.transcript
        .cells()
        .filter(|cell| matches!(cell, transcript::Cell::User(_)))
        .count()
}

/// A turn that reaches a replay finishes it, so the frame drawn
/// after that turn never shows part of the restored history.
#[test]
fn a_turn_applies_a_whole_history_replay_before_drawing() {
    let mut app = ready_app();
    let replay = 5 * UPDATES_PER_TURN;
    let mut queue: std::collections::VecDeque<_> = echoes(10).collect();
    queue.push_back(transport::Update::HistoryStart);
    queue.extend(echoes(replay));
    queue.push_back(transport::Update::HistoryEnd {
        complete: true,
        oldest_seq: Some(1),
    });
    // Live work queued behind the replay keeps the ordinary budget.
    queue.extend(echoes(3 * UPDATES_PER_TURN));
    let mut transport = QueuedTransport(queue);

    assert_eq!(
        apply_updates(&mut transport, &mut app).unwrap(),
        (true, true)
    );
    assert!(!app.replaying());
    assert_eq!(user_cells(&app), 10 + replay);
    assert!(
            app.transcript
                .cells()
                .any(|cell| matches!(cell, transcript::Cell::Notice(text) if text.starts_with("History restored")))
        );

    // The next turn is back to the fixed budget.
    assert_eq!(
        apply_updates(&mut transport, &mut app).unwrap(),
        (true, true)
    );
    assert_eq!(user_cells(&app), 10 + replay + UPDATES_PER_TURN);
}

/// Without a replay, one turn still applies at most `UPDATES_PER_TURN`,
/// and a replay whose end never arrives cannot hold the turn open.
#[test]
fn the_update_budget_holds_outside_a_replay_and_on_an_unfinished_one() {
    let mut app = ready_app();
    let mut transport = QueuedTransport(echoes(2 * UPDATES_PER_TURN).collect());
    assert_eq!(
        apply_updates(&mut transport, &mut app).unwrap(),
        (true, true)
    );
    assert_eq!(user_cells(&app), UPDATES_PER_TURN);

    let mut transport = QueuedTransport(
        std::iter::once(transport::Update::HistoryStart)
            .chain(echoes(2 * UPDATES_PER_TURN))
            .collect(),
    );
    assert_eq!(
        apply_updates(&mut transport, &mut app).unwrap(),
        (true, false)
    );
    assert!(app.replaying());
    assert_eq!(
        apply_updates(&mut transport, &mut app).unwrap(),
        (false, false)
    );
}

fn last_error(app: &App) -> String {
    match app.transcript.cells().last() {
        Some(transcript::Cell::Error(text)) => text.clone(),
        _ => panic!("expected an error cell last"),
    }
}

fn dispatch(transport: &mut impl Transport, app: &mut App, effect: Effect) -> bool {
    let mut catalog_job = None;
    let waker = wake::Waker::detached();
    let mut clipboard = Vec::new();
    dispatch_effect(
        transport,
        app,
        &mut catalog_job,
        "",
        &waker,
        &mut clipboard,
        effect,
    )
    .unwrap()
}

/// A write that fails because Harness is going away is shown on
/// the state the effect left waiting; it never ends the event loop.
#[test]
fn transport_errors_become_feedback_not_an_exit() {
    let mut transport = DeadTransport { new_session: None };
    let mut app = ready_app();
    app.cwd_pending = true;
    assert!(!dispatch(
        &mut transport,
        &mut app,
        Effect::Cd("/tmp".into())
    ));
    assert!(!app.cwd_pending, "/cd must not stay pending");
    assert!(last_error(&app).starts_with("Could not change directory"));

    assert!(!dispatch(
        &mut transport,
        &mut app,
        Effect::Resume("other".into())
    ));
    assert!(last_error(&app).starts_with("Could not resume"));
    assert!(app.connection == app::Connection::Ready);

    for (effect, prefix) in [
        (
            Effect::Respond(1, transport::Reply::Dismissed),
            "Could not answer Harness",
        ),
        (Effect::Interrupt, "Could not interrupt"),
        (
            Effect::Control(transport::Control::Sessions),
            "Harness request failed",
        ),
        (Effect::NewSession, "Could not start a new session"),
    ] {
        assert!(!dispatch(&mut transport, &mut app, effect), "{prefix}");
        assert!(last_error(&app).starts_with(prefix), "{prefix}");
    }
    assert_eq!(app.info.session, "s");

    app.admitting = true;
    assert!(!dispatch(
        &mut transport,
        &mut app,
        Effect::Submit("hi".into())
    ));
    assert!(
        !app.admitting,
        "an uncertain submission is not left admitting"
    );
    assert!(last_error(&app).starts_with("Delivery unconfirmed"));
}

/// `/new` switches only when Harness accepted it.
#[test]
fn new_session_switches_only_on_acceptance() {
    let mut app = ready_app();
    let mut transport = DeadTransport {
        new_session: Some("fresh".into()),
    };
    assert!(!dispatch(&mut transport, &mut app, Effect::NewSession));
    assert_eq!(app.info.session, "fresh");
}

#[test]
fn shared_dispatch_handles_local_effects() {
    let mut app = ready_app();
    let mut transport = QueuedTransport(std::collections::VecDeque::new());
    let mut catalog_job = None;
    let waker = wake::Waker::detached();
    let mut clipboard = Vec::new();
    let dsh = "/nonexistent/dsh/bin/dsh";

    let outcome = dispatch_effect(
        &mut transport,
        &mut app,
        &mut catalog_job,
        dsh,
        &waker,
        &mut clipboard,
        Effect::UpdateCatalog { rollback: true },
    )
    .unwrap();
    assert!(!outcome);
    assert!(catalog_job.is_none());
    assert!(last_error(&app).starts_with("Catalog:"));

    let outcome = dispatch_effect(
        &mut transport,
        &mut app,
        &mut catalog_job,
        dsh,
        &waker,
        &mut clipboard,
        Effect::Attach("/nonexistent/missing.png".into()),
    )
    .unwrap();
    assert!(!outcome);
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(text, ..)| text.starts_with("Could not attach"))
    );
    assert!(clipboard.is_empty());

    let outcome = dispatch_effect(
        &mut transport,
        &mut app,
        &mut catalog_job,
        dsh,
        &waker,
        &mut clipboard,
        Effect::Copy("hello".into()),
    )
    .unwrap();
    assert!(!outcome);
    assert_eq!(
        String::from_utf8(clipboard).unwrap(),
        "\x1b]52;c;aGVsbG8=\x07"
    );

    let outcome = dispatch_effect(
        &mut transport,
        &mut app,
        &mut catalog_job,
        dsh,
        &waker,
        &mut Vec::new(),
        Effect::Quit,
    )
    .unwrap();
    assert!(outcome);
}

#[test]
fn shared_dispatch_keeps_clipboard_io_fatal() {
    struct FailingWriter;
    impl io::Write for FailingWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut app = ready_app();
    let mut transport = QueuedTransport(std::collections::VecDeque::new());
    let mut catalog_job = None;
    let waker = wake::Waker::detached();
    let error = dispatch_effect(
        &mut transport,
        &mut app,
        &mut catalog_job,
        "/nonexistent/dsh/bin/dsh",
        &waker,
        &mut FailingWriter,
        Effect::Copy("x".into()),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
}

#[test]
fn shared_dispatch_drains_update_generated_local_effects() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut app = ready_app();
    app.set_pending_sign_in();
    let url = "https://auth.example/device";
    app.apply(transport::Update::AuthNotice {
        attempt: 1,
        message: "Open the page".into(),
        url: Some(url.into()),
        code: Some("ABCD".into()),
    });
    let mut transport = QueuedTransport(std::collections::VecDeque::new());
    let mut catalog_job = None;
    let waker = wake::Waker::detached();
    let mut clipboard = Vec::new();
    let drained = drain_effects(
        &mut transport,
        &mut app,
        &mut catalog_job,
        "/nonexistent/dsh/bin/dsh",
        &waker,
        &mut clipboard,
    )
    .unwrap();
    assert_eq!(drained, Drain::Dispatched);
    assert_eq!(
        String::from_utf8(clipboard).unwrap(),
        format!("\x1b]52;c;{}\x07", STANDARD.encode(url))
    );
    assert!(
        app.transcript
            .cells()
            .any(|cell| { matches!(cell, transcript::Cell::Notice(text) if text.contains(url)) })
    );
}

#[test]
fn drain_applies_transport_failure_in_one_pass() {
    let mut app = ready_app();
    app.apply(transport::Update::ActionDone("done".into()));
    let mut transport = DeadTransport { new_session: None };
    let mut catalog_job = None;
    let waker = wake::Waker::detached();
    let drained = drain_effects(
        &mut transport,
        &mut app,
        &mut catalog_job,
        "/nonexistent/dsh/bin/dsh",
        &waker,
        &mut Vec::new(),
    )
    .unwrap();
    assert_eq!(drained, Drain::Dispatched);
    assert!(last_error(&app).starts_with("Harness request failed"));
    assert!(app.take_effects().is_empty());
}

fn draw_frame_at(
    terminal: &mut ratatui::Terminal<ratatui::backend::TestBackend>,
    frames: &output::Frames<Vec<u8>>,
    app: &mut App,
    now: Instant,
) {
    draw_app_frame(terminal, frames, false, app, now).unwrap();
}

#[test]
fn incidental_frames_keep_absolute_activity_boundaries() {
    use transport::{Stream, Update};
    theme::with_test_palette("tide", || {
        let mut app = ready_app();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        app.apply_at(Update::TurnStarted, start);
        app.started = Some(start);
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
        let (_, frames) = output::frame_writer(Vec::<u8>::new());
        let mut previous = Vec::new();
        for ms in (0..120).step_by(4) {
            app.draft.set(&ms.to_string());
            let mut submitted =
                draw_app_frame(&mut terminal, &frames, false, &mut app, at(ms)).unwrap();
            submitted.at = at(ms + 4); // a write may straddle the next boundary
            assert_eq!(
                frame_deadlines(&app, Some(&submitted), None).0,
                Some(at(ms / 60 * 60 + 60))
            );
            let buffer = terminal.backend().buffer();
            let colors: Vec<_> = (0..20)
                .find_map(|y| {
                    // The status row reads ` Working`, with no status dot.
                    let label: String = (1..8).map(|x| buffer[(x, y)].symbol()).collect();
                    (label == "Working").then(|| (1..8).map(|x| buffer[(x, y)].fg).collect())
                })
                .unwrap();
            if ms > 0 {
                assert_eq!(colors != previous, ms == 60);
            }
            previous = colors;
        }

        // Recover after missing several boundaries: draw the current phase
        // once, even as the activity verb changes with streaming.
        for (ms, delta) in [
            (417, Stream::Reasoning("why".into())),
            (418, Stream::Text("reply".into())),
        ] {
            app.apply_at(Update::Stream(delta), at(ms));
            let frame = draw_app_frame(&mut terminal, &frames, false, &mut app, at(ms)).unwrap();
            assert_eq!(frame.activity.next, Some(at(420)));
        }
        app.apply_at(Update::Running(false), at(422));
        let frame = draw_app_frame(&mut terminal, &frames, false, &mut app, at(422)).unwrap();
        assert_eq!(frame_deadlines(&app, Some(&frame), None), (None, None));
    });
}

#[test]
fn footer_token_glide_and_retry_deadlines_overlap_without_drift() {
    use transport::Update;
    theme::with_test_palette("tide", || {
        let mut app = ready_app();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        app.apply_at(Update::TurnStarted, start);
        app.started = Some(start);
        for n in 0..80 {
            app.transcript
                .push(transcript::Cell::Notice(format!("row {n}")));
        }
        app.apply_at(
            Update::Usage {
                input: 0,
                output: 1000,
                prompt_tokens: None,
                route: None,
            },
            start,
        );
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
        let (_, frames) = output::frame_writer(Vec::<u8>::new());
        let mut frame = draw_app_frame(&mut terminal, &frames, false, &mut app, at(40)).unwrap();
        frame.at = at(40);
        assert_eq!(
            frame_deadlines(&app, Some(&frame), None),
            (Some(at(56)), Some(at(56)))
        );
        frame.at = at(55);
        assert_eq!(
            frame_deadlines(&app, Some(&frame), None),
            (Some(at(60)), Some(at(71)))
        );
        app.viewport.page(-1, at(40));
        assert!(app.gliding());
        frame.at = at(40);
        assert_eq!(
            frame_deadlines(&app, Some(&frame), None),
            (Some(at(48)), Some(at(48)))
        );

        struct WouldBlock;
        impl io::Write for WouldBlock {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::WouldBlock.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let (_, blocked) = output::frame_writer(WouldBlock);
        // Exercise a recoverable write failure and then repaint at the
        // current phase, rather than resetting the phase epoch.
        let err = draw_app_frame(&mut terminal, &blocked, false, &mut app, at(199)).err();
        assert!(output::recoverable(&err.unwrap()));
        let retry = at(219);
        assert_eq!(
            frame_deadlines(&app, Some(&frame), Some(retry)),
            (Some(retry), None)
        );
        let recovered = draw_app_frame(&mut terminal, &frames, true, &mut app, retry).unwrap();
        assert_eq!(recovered.activity.next, Some(at(240)));
        assert_eq!(app.output_tokens_shown(), 1000);
        assert_eq!(
            frame_deadlines(&app, Some(&recovered), None),
            (Some(at(240)), None)
        );
    });
}

#[test]
fn a_plan_arriving_during_repaint_holds_queued_enter_until_submission() {
    use transport::{Question, Questions, Update};
    let mut app = ready_app();
    let now = Instant::now();
    let retry = Some(now + REDRAW_RETRY);
    let (wakeups, _, tx) = wake::channel();
    let enter = Event::Key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::NONE,
    ));
    tx.send(wake::Wake::Input(enter.clone(), now)).unwrap();
    let review = |ticket| {
        Update::Questions(Questions {
            ticket,
            request: format!("plan-{ticket}"),
            items: vec![Question {
                id: "review".into(),
                header: Some("Plan review".into()),
                question: "Approve?".into(),
                detail: Some("Proposed plan".into()),
                options: vec![("Approve".into(), None)],
                multi: false,
                plan_review: true,
            }],
        })
    };
    app.apply_at(review(1), now);
    assert!(app.plan_review_active());
    assert!(matches!(wakeups.wait(Some(now)), Some(wake::Wake::Input(event, _)) if event == enter));
    assert!(hold_input_for_repaint(&app, retry, false));
    let owner = repaint_input_owner(&app, &enter);
    assert_eq!(owner, Some(1));
    app.apply_at(
        Update::QuestionsWithdrawn {
            request: "plan-1".into(),
        },
        now,
    );
    app.apply_at(review(2), now);

    let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
    let (_, frames) = output::frame_writer(Vec::<u8>::new());
    let submitted = draw_app_frame(&mut terminal, &frames, true, &mut app, now).unwrap();
    assert_eq!(submitted.activity, view::ActivityFrames::default());
    assert!(!hold_input_for_repaint(&app, None, true));
    assert_eq!(repaint_input_owner(&app, &enter), Some(2));
    assert_ne!(repaint_input_owner(&app, &enter), owner);
}

#[test]
fn continuous_sub_16ms_frames_advance_footer_tokens_without_a_periodic_tick() {
    let mut app = ready_app();
    let start = Instant::now();
    app.apply_at(transport::Update::TurnStarted, start);
    app.apply_at(
        transport::Update::Usage {
            input: 0,
            output: 1000,
            prompt_tokens: None,
            route: None,
        },
        start,
    );
    assert_eq!(app.output_tokens_shown(), 0);
    assert!(app.token_animating());

    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    let (_writer, frames) = output::frame_writer(Vec::<u8>::new());

    let mut previous = 0;
    let mut saw_partial = false;
    // Four-millisecond frames for 260 ms: every frame resets the periodic
    // tick's deadline, so only the draw path can advance the counter.
    for step in 1..=65 {
        draw_frame_at(
            &mut terminal,
            &frames,
            &mut app,
            start + Duration::from_millis(step * 4),
        );
        let shown = app.output_tokens_shown();
        assert!(shown >= previous, "went backwards at {step}: {shown}");
        assert!(shown <= 1000, "overshot at {step}: {shown}");
        if step == 10 {
            assert!(shown > 0 && shown < 1000, "no early progress: {shown}");
            saw_partial = true;
        }
        previous = shown;
    }
    assert!(saw_partial);
    assert_eq!(previous, 1000);
    assert!(!app.token_animating());
}

#[test]
fn hidden_footer_counter_does_not_schedule_animation_frames() {
    use transport::Update;
    theme::with_test_palette("tide", || {
        let mut app = ready_app();
        let start = Instant::now();
        app.apply_at(Update::TurnStarted, start);
        app.started = Some(start);
        app.apply_at(
            Update::Usage {
                input: 0,
                output: 1000,
                prompt_tokens: None,
                route: None,
            },
            start,
        );

        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 20)).unwrap();
        let (_, frames) = output::frame_writer(Vec::<u8>::new());
        let mut frame = draw_app_frame(
            &mut terminal,
            &frames,
            false,
            &mut app,
            start + Duration::from_millis(40),
        )
        .unwrap();
        frame.at = start + Duration::from_millis(40);
        assert!(app.token_animating());
        assert!(!frame.activity.tokens, "the usage field is not visible");
        // The activity shimmer keeps its own boundary; only the footer
        // counter's precise 16 ms frame is absent.
        assert_eq!(
            frame_deadlines(&app, Some(&frame), None),
            (Some(start + Duration::from_millis(60)), None)
        );
    });
}

#[test]
fn revealing_the_footer_counter_resumes_from_the_sampled_value() {
    use transport::Update;
    theme::with_test_palette("tide", || {
        let mut app = ready_app();
        let start = Instant::now();
        app.apply_at(Update::TurnStarted, start);
        app.started = Some(start);
        app.apply_at(
            Update::Usage {
                input: 0,
                output: 1000,
                prompt_tokens: None,
                route: None,
            },
            start,
        );
        let (_, frames) = output::frame_writer(Vec::<u8>::new());

        let mut narrow =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(20, 20)).unwrap();
        draw_app_frame(
            &mut narrow,
            &frames,
            false,
            &mut app,
            start + Duration::from_millis(40),
        )
        .unwrap();

        let mut wide = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        let mut frame = draw_app_frame(
            &mut wide,
            &frames,
            false,
            &mut app,
            start + Duration::from_millis(80),
        )
        .unwrap();
        frame.at = start + Duration::from_millis(80);
        let shown = app.output_tokens_shown();
        assert!(shown > 0 && shown < 1000, "{shown}");
        assert!(frame.activity.tokens);
        assert_eq!(
            frame_deadlines(&app, Some(&frame), None).1,
            Some(start + Duration::from_millis(96))
        );

        let frame = draw_app_frame(
            &mut wide,
            &frames,
            false,
            &mut app,
            start + crate::tokens::CATCH_UP + Duration::from_millis(1),
        )
        .unwrap();
        assert_eq!(app.output_tokens_shown(), 1000);
        assert!(!frame.activity.tokens);
        assert_eq!(frame_deadlines(&app, Some(&frame), None).1, None);
    });
}

#[test]
fn output_counter_frames_stop_when_compact_text_cannot_change() {
    use transport::Update;
    theme::with_test_palette("tide", || {
        let mut app = ready_app();
        let start = Instant::now();
        app.apply_at(Update::TurnStarted, start);
        app.started = Some(start);
        app.apply_at(
            Update::Usage {
                input: 0,
                output: 1_200_000,
                prompt_tokens: None,
                route: None,
            },
            start,
        );
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        let (_, frames) = output::frame_writer(Vec::<u8>::new());
        draw_app_frame(
            &mut terminal,
            &frames,
            false,
            &mut app,
            start + crate::tokens::CATCH_UP + Duration::from_millis(1),
        )
        .unwrap();
        assert_eq!(app.output_tokens_shown(), 1_200_000);

        app.apply_at(
            Update::Usage {
                input: 0,
                output: 500,
                prompt_tokens: None,
                route: None,
            },
            start + crate::tokens::CATCH_UP + Duration::from_millis(2),
        );
        assert!(app.token_animating());
        let mut frame = draw_app_frame(
            &mut terminal,
            &frames,
            false,
            &mut app,
            start + crate::tokens::CATCH_UP + Duration::from_millis(18),
        )
        .unwrap();
        frame.at = start + crate::tokens::CATCH_UP + Duration::from_millis(18);
        // Both sides render as `1.2M`; no frame can reveal the catch-up.
        assert!(!frame.activity.tokens);
        assert_eq!(frame_deadlines(&app, Some(&frame), None).1, None);
    });
}

#[test]
fn continuous_frames_retarget_output_tokens_from_the_drawn_value() {
    let mut app = ready_app();
    let start = Instant::now();
    app.apply_at(transport::Update::TurnStarted, start);
    app.apply_at(
        transport::Update::Usage {
            input: 0,
            output: 1000,
            prompt_tokens: None,
            route: None,
        },
        start,
    );

    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    let (_writer, frames) = output::frame_writer(Vec::<u8>::new());

    let mut previous = 0;
    for step in 1..=20 {
        draw_frame_at(
            &mut terminal,
            &frames,
            &mut app,
            start + Duration::from_millis(step * 4),
        );
        previous = app.output_tokens_shown();
        assert!(previous <= 1000);
    }
    assert!(previous > 0 && previous < 1000, "{previous}");

    // A stream event retargets while frames keep arriving every 4 ms.
    app.apply_at(
        transport::Update::Usage {
            input: 0,
            output: 500,
            prompt_tokens: None,
            route: None,
        },
        start + Duration::from_millis(80),
    );
    assert_eq!(app.output_tokens_shown(), previous);
    for step in 21..=40 {
        draw_frame_at(
            &mut terminal,
            &frames,
            &mut app,
            start + Duration::from_millis(step * 4),
        );
        let shown = app.output_tokens_shown();
        assert!(shown >= previous, "went backwards at {step}: {shown}");
        assert!(shown <= 1500, "overshot at {step}: {shown}");
        previous = shown;
    }

    // A second report during the same continuous redraw retargets again.
    app.apply_at(
        transport::Update::Usage {
            input: 0,
            output: 500,
            prompt_tokens: None,
            route: None,
        },
        start + Duration::from_millis(160),
    );
    assert_eq!(app.output_tokens_shown(), previous);
    for step in 41..=100 {
        draw_frame_at(
            &mut terminal,
            &frames,
            &mut app,
            start + Duration::from_millis(step * 4),
        );
        let shown = app.output_tokens_shown();
        assert!(shown >= previous, "went backwards at {step}: {shown}");
        assert!(shown <= 2000, "overshot at {step}: {shown}");
        previous = shown;
    }
    assert_eq!(previous, 2000);
    assert!(!app.token_animating());
}

#[test]
fn hover_repaints_do_not_postpone_the_decision_gate() {
    use crate::transport::{Approval, Update};
    use ratatui::{Terminal, backend::TestBackend};
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let mut app = ready_app();
    app.apply(Update::Running(true));
    let command: Vec<_> = (0..40).map(|n| format!("echo {n}")).collect();
    app.apply(Update::ToolCall {
        id: "c".into(),
        name: "bash".into(),
        arguments: serde_json::json!({ "command": command.join("\n") }).to_string(),
    });
    let ask = |ticket| {
        Update::Approval(Approval {
            ticket,
            tool: "bash".into(),
            call: Some("c".into()),
            reason: None,
            child_session: None,
            arguments: None,
        })
    };
    app.apply(ask(1));
    let submit = |app: &mut App, ms| {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| {
                view::render_at(app, frame, at(ms));
            })
            .unwrap();
        app.mouse.submitted(at(ms));
        decision_idle_at(true, false, false, 0, at(5), app.mouse.decision_at())
    };
    assert_eq!(submit(&mut app, 10), Some(at(510)));
    // Every report crosses into the other choice and repaints.
    let mut repaints = 0;
    for report in 1..24 {
        let row = 18 + (report % 6) as u16;
        repaints += usize::from(app.mouse.moved(4, row));
        assert_eq!(submit(&mut app, 10 + 7 * report), Some(at(510)));
    }
    assert!(repaints > 3, "the pointer never crossed a choice");
    // A different view of the command, or another request, is a new one.
    assert!(app.wheel(4, 20, true, at(200)));
    assert_eq!(submit(&mut app, 200), Some(at(700)));
    app.apply(Update::ApprovalSettled { ticket: 1 });
    app.apply(ask(2));
    assert_eq!(submit(&mut app, 300), Some(at(800)));
    // A frame the terminal never got does not count as presented.
    app.mouse.forget();
    assert_eq!(app.mouse.decision_at(), None);
}

#[test]
fn a_slow_write_does_not_use_up_the_click_guard() {
    use crate::transport::{Approval, Update};
    let mut app = ready_app();
    app.apply(Update::Running(true));
    let command: Vec<_> = (0..40).map(|n| format!("echo {n}")).collect();
    app.apply(Update::ToolCall {
        id: "c".into(),
        name: "bash".into(),
        arguments: serde_json::json!({ "command": command.join("\n") }).to_string(),
    });
    app.apply(Update::Approval(Approval {
        ticket: 1,
        tool: "bash".into(),
        call: Some("c".into()),
        reason: None,
        child_session: None,
        arguments: None,
    }));
    let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    let (_, frames) = output::frame_writer(Vec::<u8>::new());
    // Drawing starts 150 ms before the terminal has the frame.
    let mut submit = |app: &mut App| {
        let start = Instant::now() - Duration::from_millis(150);
        let frame = draw_app_frame(&mut terminal, &frames, false, app, start).unwrap();
        let buffer = terminal.backend().buffer();
        let yes = (0..24)
            .find(|y| {
                (0..80)
                    .map(|x| buffer[(x, *y)].symbol())
                    .collect::<String>()
                    .contains("❯ Yes")
            })
            .unwrap();
        (frame.at, yes)
    };
    submit(&mut app);
    assert!(app.decision_input_idle());
    submit(&mut app);
    assert!(app.wheel(6, 12, true, Instant::now()));
    let (shown, yes) = submit(&mut app);
    // A later repaint for the pointer keeps the first submission's time.
    app.mouse.moved(6, yes + 1);
    submit(&mut app);
    let mut click = |ms| {
        let at = shown + Duration::from_millis(ms);
        app.mouse_down_at(6, yes, at);
        app.mouse_up_at(6, yes, at)
    };
    assert_eq!(click(199), None, "199 ms after it was on screen");
    assert!(click(200).is_some());
}
