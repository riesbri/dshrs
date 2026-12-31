use super::*;
use crate::transport::Question;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn approval() -> Interaction {
    Interaction::approval(
        Approval {
            ticket: 3,
            tool: "bash".into(),
            call: Some("c".into()),
            reason: Some("writes outside the workspace".into()),
            child_session: None,
            arguments: None,
        },
        Some(vec![CallDetail::Target("rm -rf build".into())]),
    )
}

fn question(id: &str, multi: bool) -> Question {
    Question {
        id: id.into(),
        header: Some("Plan review".into()),
        question: "Approve this plan?".into(),
        detail: Some("1. do it".into()),
        options: vec![
            ("Approve".into(), None),
            ("Keep planning".into(), Some("revise first".into())),
        ],
        multi,
        plan_review: false,
    }
}

#[test]
fn approval_defaults_to_yes_and_one_fresh_enter_allows_once() {
    let mut panel = approval();
    let stay = |panel: &mut Interaction, event| assert!(matches!(panel.key(event), Step::Stay));
    assert!(panel.decision_waiting_for_idle());

    // An Enter already queued with the request cannot decide it.
    stay(&mut panel, key(KeyCode::Enter));
    assert!(panel.decision_input_idle());
    assert!(!panel.decision_waiting_for_idle());
    for kind in [KeyEventKind::Repeat, KeyEventKind::Release] {
        stay(
            &mut panel,
            KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, kind),
        );
    }
    stay(
        &mut panel,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL),
    );
    stay(
        &mut panel,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
    );
    panel.paste("\r\n1\u{19}\u{07}");
    for code in [
        KeyCode::Tab,
        KeyCode::Char(' '),
        KeyCode::Char('1'),
        KeyCode::Char('y'),
        KeyCode::Char('n'),
    ] {
        stay(&mut panel, key(code));
    }
    stay(
        &mut panel,
        KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
    );
    stay(
        &mut panel,
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
    );
    stay(
        &mut panel,
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
    );
    assert!(matches!(
        panel.key(key(KeyCode::Enter)),
        Step::Done(Reply::Approval(Outcome::AllowOnce), _)
    ));
}

fn shown(panel: &Interaction, width: usize, height: usize) -> Vec<String> {
    panel
        .approval_lines(width, height)
        .iter()
        .map(|line| line.spans.iter().map(|span| &*span.content).collect())
        .collect()
}

fn approval_of(details: Option<Vec<CallDetail>>) -> Interaction {
    Interaction::approval(
        Approval {
            ticket: 3,
            tool: "bash".into(),
            call: Some("c".into()),
            reason: None,
            child_session: None,
            arguments: None,
        },
        details,
    )
}

#[test]
fn approval_without_details_defaults_to_no() {
    let mut panel = approval_of(None);
    let rows = shown(&panel, 60, 9);
    assert!(
        rows.iter()
            .any(|row| row.starts_with("Harness did not show"))
    );
    assert!(rows.contains(&"❯ No".to_owned()));
    assert!(!rows.contains(&"❯ Yes".to_owned()));
    panel.decision_input_idle();
    assert!(matches!(
        panel.key(key(KeyCode::Enter)),
        Step::Done(Reply::Approval(Outcome::Reject), _)
    ));
}

#[test]
fn approval_shows_every_line_of_a_command_that_fits() {
    let panel = approval_of(Some(vec![
        CallDetail::Target("echo one\n\trm -rf two\u{202e}".into()),
        CallDetail::Argument("timeoutMs".into(), "5".into()),
    ]));
    assert_eq!(panel.height(64), 3 + 5 + 2);
    assert_eq!(
        shown(&panel, 60, 8),
        [
            "Allow bash?",
            "echo one",
            "    rm -rf two\u{fffd}",
            "timeoutMs: 5",
            "",
            "❯ Yes",
            "  No",
            APPROVAL_HINT,
        ]
    );
    assert!(!panel.scroll_call(true, true), "nothing is out of view");
}

#[test]
fn approval_pages_through_a_call_that_does_not_fit() {
    let command: Vec<_> = (1..=9).map(|n| format!("line {n}")).collect();
    let panel = approval_of(Some(vec![CallDetail::Target(command.join("\n"))]));
    let rows = shown(&panel, 60, 9);
    assert_eq!(rows.len(), 9);
    assert_eq!(
        rows[1..5],
        ["line 1", "line 2", "line 3", "rows 1–3 of 9 · pgup/pgdn"]
    );
    for _ in 0..9 {
        assert!(panel.scroll_call(true, true));
    }
    assert_eq!(
        shown(&panel, 60, 9)[1..5],
        ["line 7", "line 8", "line 9", "rows 7–9 of 9 · pgup/pgdn"]
    );
    // However short the panel, hidden rows are announced and the choices
    // stay visible.
    for height in 3..9 {
        let rows = shown(&panel, 60, height);
        assert_eq!(rows.len(), height, "{rows:?}");
        assert!(
            rows.iter()
                .any(|row| row.contains("of 9") || row.contains("rows hidden"))
        );
        assert!(rows.iter().any(|row| row == "❯ Yes") && rows.iter().any(|row| row == "  No"));
    }
    assert_eq!(shown(&panel, 60, 2), ["❯ Yes", "  No"]);
}

#[test]
fn approval_says_when_the_call_is_unknown_and_marks_edits() {
    let panel = approval_of(None);
    assert!(shown(&panel, 60, 9)[1].starts_with("Harness did not show"));
    let panel = approval_of(Some(vec![
        CallDetail::Target("src/a.rs".into()),
        CallDetail::Removed("old\n".into()),
        CallDetail::Added("new\nmore".into()),
    ]));
    assert_eq!(
        shown(&panel, 60, 10)[1..5],
        ["src/a.rs", "- old", "+ new", "+ more"]
    );
}

#[test]
fn approval_arrows_select_and_escape_cancels() {
    let mut panel = approval();
    assert!(matches!(
        panel.key(key(KeyCode::Esc)),
        Step::Done(Reply::Approval(Outcome::Cancel), _)
    ));

    for gesture in [
        key(KeyCode::Esc),
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
    ] {
        let mut panel = approval();
        panel.decision_input_idle();
        assert!(matches!(
            panel.key(gesture),
            Step::Done(Reply::Approval(Outcome::Cancel), _)
        ));
    }

    let mut panel = approval();
    assert!(matches!(panel.key(key(KeyCode::Down)), Step::Stay));
    panel.decision_input_idle();
    panel.key(key(KeyCode::Down));
    assert!(matches!(
        panel.key(key(KeyCode::Enter)),
        Step::Done(Reply::Approval(Outcome::Reject), _)
    ));

    let mut panel = approval();
    panel.decision_input_idle();
    panel.key(key(KeyCode::Down));
    panel.key(key(KeyCode::Up));
    assert!(matches!(
        panel.key(key(KeyCode::Enter)),
        Step::Done(Reply::Approval(Outcome::AllowOnce), _)
    ));
}

#[test]
fn questions_step_through_options_custom_text_and_multi_select() {
    let mut panel = Interaction::questions(Questions {
        ticket: 1,
        request: "r".into(),
        items: vec![
            question("a", false),
            question("b", false),
            question("c", true),
        ],
    });
    assert!(panel.decision_waiting_for_idle());
    assert!(panel.decision_input_idle());
    assert!(matches!(panel.key(key(KeyCode::Char('2'))), Step::Stay));
    // Each next question is a fresh panel and waits again.
    assert!(panel.decision_waiting_for_idle());
    assert!(panel.decision_input_idle());
    panel.key(key(KeyCode::Down));
    panel.key(key(KeyCode::Down));
    panel.key(key(KeyCode::Enter));
    for ch in "later".chars() {
        panel.key(key(KeyCode::Char(ch)));
    }
    assert!(matches!(panel.key(key(KeyCode::Enter)), Step::Stay));
    assert!(panel.decision_waiting_for_idle());
    assert!(panel.decision_input_idle());
    panel.key(key(KeyCode::Char(' ')));
    panel.key(key(KeyCode::Down));
    panel.key(key(KeyCode::Char(' ')));
    // Multi-select ticks do not advance the question, so the gate stays open.
    assert!(!panel.decision_waiting_for_idle());
    let Step::Done(Reply::Answers(answers), summary) = panel.key(key(KeyCode::Enter)) else {
        panic!("expected answers");
    };
    assert_eq!(answers[0].selected, ["Keep planning"]);
    assert_eq!(answers[1].custom.as_deref(), Some("later"));
    assert_eq!(answers[2].selected, ["Approve", "Keep planning"]);
    assert_eq!(
        answers.iter().map(|a| a.id.as_str()).collect::<String>(),
        "abc"
    );
    assert!(summary.starts_with("Plan review → Keep planning"));
}

#[test]
fn free_text_questions_start_typing_and_esc_dismisses() {
    let mut item = question("a", false);
    item.options.clear();
    let mut panel = Interaction::questions(Questions {
        ticket: 1,
        request: "r".into(),
        items: vec![item],
    });
    panel.paste("ignored while waiting");
    assert!(matches!(panel.key(key(KeyCode::Enter)), Step::Stay));
    assert!(panel.decision_input_idle());
    assert!(matches!(panel.key(key(KeyCode::Enter)), Step::Stay));
    panel.paste("why");
    assert!(matches!(
        panel.key(key(KeyCode::Enter)),
        Step::Done(Reply::Answers(answers), _) if answers[0].custom.as_deref() == Some("why")
    ));
    let mut panel = Interaction::questions(Questions {
        ticket: 1,
        request: "r".into(),
        items: vec![question("a", false)],
    });
    assert!(panel.decision_waiting_for_idle());
    assert!(matches!(
        panel.key(key(KeyCode::Esc)),
        Step::Done(Reply::Dismissed, _)
    ));
}

#[test]
fn decision_panels_ignore_answers_until_idle_and_clicks_cannot_bypass_it() {
    let mut panel = approval();
    assert!(matches!(panel.click(0), Step::Stay));
    assert!(panel.decision_waiting_for_idle());
    assert!(panel.decision_input_idle());
    assert!(matches!(
        panel.click(0),
        Step::Done(Reply::Approval(Outcome::AllowOnce), _)
    ));

    let mut panel = Interaction::questions(Questions {
        ticket: 1,
        request: "r".into(),
        items: vec![question("a", false)],
    });
    assert!(matches!(panel.key(key(KeyCode::Char('2'))), Step::Stay));
    assert!(matches!(panel.key(key(KeyCode::Enter)), Step::Stay));
    assert!(matches!(panel.click(0), Step::Stay));
    assert!(panel.decision_waiting_for_idle());
    assert!(panel.decision_input_idle());
    let Step::Done(Reply::Answers(answers), _) = panel.key(key(KeyCode::Enter)) else {
        panic!("expected the default choice");
    };
    assert_eq!(answers[0].selected, ["Approve"]);

    // A click cannot arm the panel either.
    let mut panel = Interaction::questions(Questions {
        ticket: 1,
        request: "r".into(),
        items: vec![question("a", false)],
    });
    assert!(matches!(panel.click(1), Step::Stay));
    assert!(panel.decision_waiting_for_idle());
}

/// The model can write the reason: it must not reorder or hide text.
#[test]
fn the_reason_shows_controls_as_marks() {
    let rows = |reason: &str| {
        crate::theme::with_test_palette("plain", || {
            approval_rows(Some(&[]), Some(reason), 40)
                .iter()
                .map(|row| row.line.to_string())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(
        rows("safe \u{202e}mr\u{1b}[2K\nthen"),
        ["reason safe \u{fffd}mr\u{fffd}[2K", "       then"]
    );
}
