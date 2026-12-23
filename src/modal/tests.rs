use super::*;

fn context_modal(view: ContextView) -> Modal {
    Modal::Context {
        view,
        scroll: 0,
        page: 1,
    }
}

fn render_modal(modal: &mut Modal, width: u16, height: u16) -> (Vec<String>, String) {
    use ratatui::{Terminal, backend::TestBackend};
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| modal.render(frame, &[])).unwrap();
    let buffer = terminal.backend().buffer();
    let rows: Vec<String> = (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol().to_owned())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect();
    let text = rows.join("\n");
    (rows, text)
}

fn render_context(view: ContextView, width: u16, height: u16) -> (Vec<String>, String) {
    let mut modal = context_modal(view);
    render_modal(&mut modal, width, height)
}

fn full_context_view() -> ContextView {
    let mut view = ContextView::headline(
        "Estimate",
        "━━━━━━━━━━────────── 709.0k of 1.00M (70%) · recent request capacity",
    )
    .push(ContextRow::labeled("Last measured prompt", "709.0k tokens"))
    .push(ContextRow::labeled("Selected model window", "1.00M"))
    .push(ContextRow::labeled(
        "Approximate composition",
        "system 1.2k • tools 7.4k • messages 683.8k",
    ));
    view.note(
            "not yet verified for this model selection · the recorded capacity and pressure may predate it",
        );
    view
}

#[test]
fn context_dashboard_renders_labelled_rows_like_the_sessions_picker() {
    let mut view = ContextView::headline(
        "Estimate",
        "━━━━━━━━━━────────── 709.0k of 1.00M (70%) · recent request capacity",
    )
    .push(ContextRow::labeled("Last measured prompt", "709.0k tokens"))
    .push(ContextRow::labeled(
        "Approximate composition",
        "system 1.2k • tools 7.4k • messages 683.8k",
    ));
    view.note("not yet verified for this model selection · the recorded capacity and pressure may predate it");
    let (rows, text) = render_context(view, 100, 24);
    // Labels sit on their own lines; values follow beneath, so the
    // dashboard no longer runs several observations into one line.
    assert!(text.contains("Estimate"), "{text}");
    assert!(text.contains("709.0k of 1.00M (70%)"), "{text}");
    assert!(text.contains("Last measured prompt"), "{text}");
    assert!(text.contains("709.0k tokens"), "{text}");
    assert!(text.contains("Approximate composition"), "{text}");
    assert!(text.contains("system 1.2k"), "{text}");
    assert!(text.contains("recent request capacity"), "{text}");
    assert!(text.contains("may predate it"), "{text}");
    assert!(
        !text.contains("Estimate ━"),
        "the headline value is on its own line: {text}"
    );
    // Every row is drawn: the dialog grows with the wrapped rows instead
    // of clipping notes at a fixed height.
    let estimate = text.find("Estimate").unwrap();
    let measured = text.find("Last measured prompt").unwrap();
    let composition = text.find("Approximate composition").unwrap();
    let note = text.find("not yet verified").unwrap();
    assert!(
        estimate < measured && measured < composition && composition < note,
        "{text}"
    );
    assert!(
        rows.iter().all(|row| row.chars().count() <= 100),
        "{rows:#?}"
    );
}

#[test]
fn context_dashboard_wraps_long_values_and_notes_inside_the_dialog() {
    let mut view = ContextView::headline(
        "Estimate",
        "━━━━━━━━━━────────── 709.0k of 1.00M (70%) · recent request capacity",
    )
    .push(ContextRow::labeled(
        "Approximate composition",
        "system 1.2k • tools 7.4k • messages 683.8k",
    ));
    view.note(
            "not yet verified for this model selection · the recorded capacity and pressure may predate it",
        );
    let (rows, text) = render_context(view, 48, 24);
    assert!(text.contains("709.0k of 1.00M"), "{text}");
    assert!(text.contains("(70%)"), "{text}");
    assert!(text.contains("recent request capacity"), "{text}");
    assert!(text.contains("system 1.2k"), "{text}");
    assert!(text.contains("683.8k"), "{text}");
    assert!(text.contains("not yet verified"), "{text}");
    assert!(text.contains("predate it"), "{text}");
    assert!(
        rows.iter().all(|row| row.chars().count() <= 48),
        "{rows:#?}"
    );
    // Wrapped continuation lines inside the value/note keep room for the
    // dialog border and do not get cut off at the bottom.
    assert!(
        rows.iter().any(|row| row.contains("predate it")),
        "{rows:#?}"
    );
}

#[test]
fn context_dashboard_keeps_its_range_and_scroll_hint_at_28_columns() {
    let mut modal = context_modal(full_context_view());
    let (_, text) = render_modal(&mut modal, 28, 12);
    let top = text.lines().next().unwrap();
    assert!(top.contains('/'), "range indicator missing: {text}");
    assert!(top.contains("Context"), "{text}");
    assert!(text.contains("↑↓"), "scroll hint missing: {text}");
    assert!(top.contains("1-"), "range missing from narrow title: {top}");
    assert!(
        text.split('\n').all(|row| row.chars().count() <= 28),
        "{text}"
    );
}

#[test]
fn context_dashboard_keys_close_and_scroll() {
    let mut modal = context_modal(ContextView::row("Context", "Reading context from Harness…"));
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    for code in [
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Home,
        KeyCode::End,
    ] {
        assert!(matches!(modal.key(key(code), &[]), Action::Stay));
    }
    assert!(matches!(modal.key(key(KeyCode::Esc), &[]), Action::Close));
    assert!(matches!(modal.key(key(KeyCode::Enter), &[]), Action::Close));
}

#[test]
fn context_dashboard_page_keys_use_the_viewport_height() {
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut modal = context_modal(full_context_view());
    // 48x6 leaves a four-row body (borders take two rows).
    let (_, top) = render_modal(&mut modal, 48, 6);
    assert!(
        top.lines().next().unwrap().contains("1-4/"),
        "expected a four-row initial range: {top}"
    );
    assert!(matches!(
        modal.key(key(KeyCode::PageDown), &[]),
        Action::Stay
    ));
    let (_, next) = render_modal(&mut modal, 48, 6);
    assert!(
        next.lines().next().unwrap().contains("5-8/"),
        "PageDown should advance by the four visible rows: {next}"
    );
    assert!(matches!(modal.key(key(KeyCode::PageUp), &[]), Action::Stay));
    let (_, back) = render_modal(&mut modal, 48, 6);
    assert_eq!(back, top, "PageUp should return to the first page");
}

#[test]
fn context_dashboard_scrolls_overflowing_warnings_at_narrow_sizes() {
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    for (width, height) in [(80, 10), (48, 12), (32, 16)] {
        let mut modal = context_modal(full_context_view());
        let (rows, top) = render_modal(&mut modal, width, height);
        assert!(
            top.contains("↑↓ scroll"),
            "{width}x{height}: overflow hint missing: {top}"
        );
        assert!(
            top.lines().next().unwrap().contains('/'),
            "{width}x{height}: range indicator missing: {top}"
        );
        assert!(
            rows.iter().all(|row| row.chars().count() <= width as usize),
            "{width}x{height}: {rows:#?}"
        );

        // One-line and paging keys move the viewport; Home returns to the
        // first range and End reaches the warning at the bottom.
        assert!(matches!(modal.key(key(KeyCode::Down), &[]), Action::Stay));
        let (_, down) = render_modal(&mut modal, width, height);
        assert_ne!(down, top, "{width}x{height}: Down did not scroll");
        assert!(matches!(modal.key(key(KeyCode::Home), &[]), Action::Stay));
        let (_, home) = render_modal(&mut modal, width, height);
        assert_eq!(home, top, "{width}x{height}: Home did not return");
        assert!(matches!(
            modal.key(key(KeyCode::PageDown), &[]),
            Action::Stay
        ));
        let (_, paged) = render_modal(&mut modal, width, height);
        assert_ne!(paged, top, "{width}x{height}: PageDown did not scroll");
        assert!(matches!(modal.key(key(KeyCode::PageUp), &[]), Action::Stay));
        let (_, up) = render_modal(&mut modal, width, height);
        assert_eq!(up, top, "{width}x{height}: PageUp did not return");

        assert!(matches!(modal.key(key(KeyCode::End), &[]), Action::Stay));
        let (end_rows, end) = render_modal(&mut modal, width, height);
        assert!(
            end.contains("not yet verified") && end.contains("predate it"),
            "{width}x{height}: warning unreachable: {end}"
        );
        assert!(
            end_rows
                .iter()
                .all(|row| row.chars().count() <= width as usize),
            "{width}x{height}: {end_rows:#?}"
        );
        assert!(matches!(modal.key(key(KeyCode::Up), &[]), Action::Stay));
        let (_, moved) = render_modal(&mut modal, width, height);
        assert_ne!(moved, end, "{width}x{height}: Up did not scroll");
    }
}

#[test]
fn pasted_block_is_sanitized_and_read_only() {
    let mut modal = Modal::pasted_block("a\x1b[31m\nb\u{202e}".into());
    if let Modal::PastedBlock { text, .. } = &modal {
        assert_eq!(text, "a�[31m\nb�");
        assert_eq!(wrap_paste(text, 3), ["a�[", "31m", "b�"]);
    } else {
        panic!("wrong modal");
    }
    modal.paste("ignored");
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    assert!(matches!(modal.key(key(KeyCode::Enter), &[]), Action::Stay));
    assert!(matches!(modal.key(key(KeyCode::Down), &[]), Action::Stay));
    assert!(matches!(modal.key(key(KeyCode::Esc), &[]), Action::Close));
}

#[test]
fn history_sanitizes_display_but_recalls_raw_text() {
    let raw = "hello\x1b\u{202e}world".to_string();
    assert_eq!(crate::display::modal(&raw), "hello��world");
    let mut modal = Modal::history();
    assert!(
        matches!(modal.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), std::slice::from_ref(&raw)), Action::Recall(text) if text == raw)
    );
}

#[test]
fn history_filters_newest_first_and_recalls_without_submitting() {
    let history = ["Alpha first".into(), "other".into(), "alpha last".into()];
    let mut modal = Modal::history();
    modal.paste("ALPHA");
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    assert!(matches!(
        modal.key(key(KeyCode::Down), &history),
        Action::Stay
    ));
    assert!(
        matches!(modal.key(key(KeyCode::Enter), &history), Action::Recall(text) if text == "Alpha first")
    );
    modal.paste("missing");
    assert!(matches!(
        modal.key(key(KeyCode::Enter), &history),
        Action::Stay
    ));
    assert!(matches!(
        modal.key(key(KeyCode::Esc), &history),
        Action::Close
    ));
}

fn conflict_rows(in_herdr: bool) -> Vec<String> {
    use ratatui::{Terminal, backend::TestBackend};
    let mut modal = Modal::Conflict {
        session: "s-123".into(),
        message: "session \"s-123\" is already owned by an active write handle".into(),
        previous: None,
        in_herdr,
    };
    let (width, height) = (100, 24);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| modal.render(frame, &[])).unwrap();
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

#[test]
fn conflict_render_outside_herdr_keeps_generic_and_tmux_guidance() {
    for palette in ["plain", "tide"] {
        crate::theme::with_test_palette(palette, || {
            let text = conflict_rows(false).join("\n");
            assert!(text.contains("Session s-123 is in use."), "{text}");
            assert!(
                text.contains("Another Harness holds this session, even if it switched away."),
                "{text}"
            );
            assert!(
                text.contains("Return there, or quit that frontend when safe, then retry."),
                "{text}"
            );
            assert!(
                text.contains("Quitting it also ends its other open roots and unsent drafts."),
                "{text}"
            );
            assert!(
                text.contains("Using tmux? Run tmux ls on the launch host and reattach."),
                "{text}"
            );
            assert!(!text.contains("Herdr:"), "{text}");
            assert!(
                !text.contains("Quit the other frontend with Ctrl+D."),
                "{text}"
            );
        });
    }
}

#[test]
fn conflict_render_in_detected_herdr_shows_pane_guidance_without_tmux() {
    crate::theme::with_test_palette("tide", || {
        let text = conflict_rows(true).join("\n");
        assert!(
            text.contains("Another Harness holds this session, even if it switched away."),
            "{text}"
        );
        assert!(
            text.contains("Return there, or quit that frontend when safe, then retry."),
            "{text}"
        );
        assert!(
            text.contains("Quitting it also ends its other open roots and unsent drafts."),
            "{text}"
        );
        assert!(
            text.contains("Herdr: Ctrl+B, then g to find panes (default)."),
            "{text}"
        );
        assert!(text.contains("Detaching keeps them running."), "{text}");
        assert!(
            text.contains("Go To focuses terminals; it does not guarantee the owner."),
            "{text}"
        );
        assert!(!text.contains("Using tmux?"), "{text}");
        assert!(
            !text.contains("Quit the other frontend with Ctrl+D."),
            "{text}"
        );
    });
}

#[test]
fn conflict_keys_keep_retry_and_escape_back() {
    let mut modal = Modal::Conflict {
        session: "s-123".into(),
        message: "locked".into(),
        previous: None,
        in_herdr: true,
    };
    assert!(matches!(
        modal.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &[]),
        Action::RetryConflict(session) if session == "s-123"
    ));
    assert!(matches!(
        modal.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &[]),
        Action::Close
    ));
}

#[test]
fn history_render_handles_cjk_emoji_and_narrow_widths() {
    use ratatui::{Terminal, backend::TestBackend};
    let history = vec![
        "模型 session with emoji 🧠 and a prompt that is deliberately long".into(),
        "short".into(),
    ];
    let mut modal = Modal::History {
        query: crate::composer::Composer::default(),
        selected: 0,
    };
    for (width, height) in [(80, 20), (44, 10), (20, 6)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| modal.render(frame, &history))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect();
        assert!(
            rows.iter().any(|row| row.contains("▌")),
            "{width}x{height}: {rows:#?}"
        );
        assert!(
            rows.iter().any(|row| row.contains("esc cancel")),
            "{width}x{height}: {rows:#?}"
        );
    }
}

#[test]
fn cache_dashboard_uses_the_shared_scrolling_dashboard() {
    let mut view = ContextView::headline("Cache hit rate", "99.6%")
        .push(ContextRow::labeled("Cache reads", "996 tokens"))
        .push(ContextRow::labeled("Cache writes", "4 tokens"))
        .push(ContextRow::labeled("Uncached input", "0 tokens"));
    view.note("Cumulative provider-reported usage for this session.");
    let mut modal = Modal::Cache {
        view,
        scroll: 0,
        page: 1,
    };
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let (_, top) = render_modal(&mut modal, 48, 8);
    assert!(top.contains("╭ Cache "), "{top}");
    assert!(top.contains("Cache hit rate"), "{top}");
    assert!(matches!(
        modal.key(key(KeyCode::PageDown), &[]),
        Action::Stay
    ));
    let (_, scrolled) = render_modal(&mut modal, 48, 8);
    assert!(
        scrolled.contains("Cumulative provider-reported usage"),
        "{scrolled}"
    );
    assert!(matches!(modal.key(key(KeyCode::Esc), &[]), Action::Close));
}
