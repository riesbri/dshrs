use super::*;

fn item(label: &str) -> Item {
    Item {
        search: String::new(),
        label: label.into(),
        badge: None,
        detail: format!("{label} detail"),
        value: label.into(),
    }
}

fn render(picker: &Picker, width: u16, height: u16) -> ratatui::buffer::Buffer {
    use ratatui::{Terminal, backend::TestBackend};
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| picker.render(frame)).unwrap();
    terminal.backend().buffer().clone()
}

fn rows(buffer: &ratatui::buffer::Buffer, width: u16, height: u16) -> Vec<String> {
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

fn draw(picker: &Picker, width: u16, height: u16) -> Vec<String> {
    let buffer = render(picker, width, height);
    rows(&buffer, width, height)
}

#[test]
fn raw_picker_fields_are_sanitized_only_when_drawn() {
    let title = "Pick\u{1b}\u{202e}\u{2028}Title";
    let hint = "hint\u{2029}\x07";
    let label = "raw\u{202e}label\u{2028}";
    let detail = "raw\u{200b}detail\x1b";
    let badge = "bad\u{061c}ge";
    let raw_item = Item {
        search: "raw-secret".into(),
        label: label.into(),
        badge: Some((badge.into(), Tone::Info)),
        detail: detail.into(),
        value: "raw-value".into(),
    };
    let picker = Picker::new(title, hint, "").with_items(vec![
        raw_item.clone(),
        Item {
            search: String::new(),
            label: "other witness".into(),
            badge: None,
            detail: "second row".into(),
            value: "other".into(),
        },
    ]);
    // Stored fields and filtering identity stay raw.
    assert_eq!(picker.title, title);
    assert_eq!(picker.hint, hint);
    assert_eq!(picker.items[0], raw_item);
    assert_eq!(picker.current().unwrap().value, "raw-value");

    let rows = draw(&picker, 100, 24);
    let rendered = rows.join("\n");
    assert!(
        !rendered
            .chars()
            .any(|ch| ch != '\n' && crate::display::is_terminal_control(ch)),
        "{rendered:#?}"
    );
    for expected in ["Pick", "Title", "raw", "label", "detail", "bad"] {
        assert!(
            rendered.contains(expected),
            "missing {expected:?}: {rendered:#?}"
        );
    }
    assert!(rendered.contains('\u{fffd}'), "{rendered:#?}");
    assert!(!rendered.contains("raw-secret"), "{rendered:#?}");

    // The empty-state copy is sanitized multiline text as well.
    let empty = "empty\u{1b}\u{202e}line\nmore\u{2029}\u{feff}";
    let picker = Picker::new("Empty picker", "", empty);
    assert_eq!(picker.empty, empty);
    let rows = draw(&picker, 100, 24);
    let rendered = rows.join("\n");
    assert!(
        !rendered
            .chars()
            .any(|ch| ch != '\n' && crate::display::is_terminal_control(ch)),
        "{rendered:#?}"
    );
    assert!(rendered.contains("empty"), "{rendered:#?}");
    assert!(rendered.contains("more"), "{rendered:#?}");
    assert!(rendered.contains('\u{fffd}'), "{rendered:#?}");
}

#[test]
fn short_lists_fit_their_content_with_hints_in_the_border() {
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut picker = Picker::new("Thinking", "enter choose · esc close", "")
        .with_items(vec![item("full"), item("hidden")]);
    let rows = draw(&picker, 100, 24);
    let framed: Vec<_> = rows.iter().filter(|row| row.contains('│')).collect();
    // Two items and no search row or padding.
    assert_eq!(framed.len(), 2, "{rows:#?}");
    assert!(framed[0].contains("▌ full"), "{rows:#?}");
    let top = rows.iter().find(|row| row.contains("╭ Thinking")).unwrap();
    assert!(
        top.trim().chars().count() < 80,
        "dialog fits content: {top}"
    );
    let bottom = rows
        .iter()
        .find(|row| row.contains("╰ enter choose"))
        .unwrap();
    assert!(bottom.contains("esc close"), "{bottom}");
    assert!(bottom.contains("type to filter"), "{bottom}");
    // Typing reveals the search row and a match counter.
    picker.key(key(KeyCode::Char('h')));
    let rows = draw(&picker, 100, 24);
    assert!(rows.iter().any(|row| row.contains("⌕ h")), "{rows:#?}");
    assert!(rows.iter().any(|row| row.contains(" 1/1 ╮")), "{rows:#?}");
}

fn modes() -> Picker {
    let mut long = item("normal");
    long.detail = "One summary line per tool run; failures listed; click to open".into();
    Picker::new("Transcript view", "enter choose · esc close", "")
        .with_items(vec![item("focus"), long])
        .docked()
}

fn draw_in(picker: &Picker, dock: Rect, width: u16, height: u16) -> Vec<String> {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| picker.render_in(frame, dock))
        .unwrap();
    rows(terminal.backend().buffer(), width, height)
}

#[test]
fn docked_lists_sit_at_the_bottom_of_the_dock_at_its_width() {
    let rows = draw_in(&modes(), Rect::new(0, 0, 100, 18), 100, 24);
    assert!(rows[14].starts_with("╭ Transcript view"), "{rows:#?}");
    assert!(rows[14].trim_end().ends_with('╮'), "{rows:#?}");
    assert_eq!(rows[14].trim_end().chars().count(), 100, "{rows:#?}");
    assert!(rows[17].starts_with('╰'), "{rows:#?}");
    assert!(rows[18..].iter().all(|row| row.trim().is_empty()));
    // Every detail fits beside its label: no separate description.
    assert!(rows[16].contains("click to open"), "{rows:#?}");
}

#[test]
fn narrow_docked_lists_show_the_selected_description_in_full() {
    let dock = Rect::new(0, 0, 44, 18);
    let mut picker = modes();
    picker.items[1].badge = Some(("current".into(), Tone::Info));
    let first = draw_in(&picker, dock, 44, 24);
    picker.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    let second = draw_in(&picker, dock, 44, 24);
    let text = second.join("\n");
    assert!(!text.contains('…'), "{text}");
    assert!(text.contains("One summary line per tool run;"), "{text}");
    assert!(text.contains("click to open"), "{text}");
    assert!(text.contains("✓ current"), "{text}");
    assert!(!text.contains("focus detail"), "{text}");
    // Moving between a short and a long description keeps the frame.
    let top = |rows: &[String]| rows.iter().position(|row| row.starts_with('╭'));
    assert_eq!(top(&first), top(&second), "{first:#?}");
    // A dock too short for a list falls back to the whole screen.
    let short = draw_in(&picker, Rect::new(0, 0, 44, 2), 44, 12).join("\n");
    assert!(short.contains("▌ normal"), "{short}");
}

#[test]
fn a_failed_read_is_named_once_and_keeps_its_keys() {
    let error = "models/list failed · try again";
    let hint = format!("F5 retry · Esc close · {error}");
    let rows = draw(&Picker::new("Models", &hint, error), 100, 12);
    let text = rows.join("\n");
    assert_eq!(text.matches("models/list failed").count(), 1, "{text}");
    assert!(text.contains("f5 retry · esc close"), "{text}");
}

#[test]
fn long_lists_search_scroll_and_align_badges() {
    let mut items: Vec<_> = (0..20).map(|i| item(&format!("s{i:02}"))).collect();
    items[1].badge = Some(("active".into(), Tone::Warning));
    let picker = Picker::new("Sessions", "", "").with_items(items);
    let rows = draw(&picker, 60, 20);
    assert!(
        rows.iter().any(|row| row.contains("⌕ Search…")),
        "{rows:#?}"
    );
    assert!(rows.iter().any(|row| row.contains(" 1/20 ╮")), "{rows:#?}");
    // Character column of each row's detail text.
    let column = |label: &str| {
        let row = rows.iter().find(|row| row.contains(label)).unwrap();
        let bytes = row.find(&format!("{label} detail")).unwrap();
        row[..bytes].chars().count()
    };
    assert_eq!(column("s00"), column("s01"), "{rows:#?}");
    assert_eq!(column("s01"), column("s02"), "{rows:#?}");
    assert!(rows.iter().any(|row| row.contains("▲ active")), "{rows:#?}");
}

#[test]
fn filters_selects_and_keeps_selection_on_refresh() {
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut picker = Picker::new("Models", "", "none").with_items(vec![
        item("deepseek/v4"),
        item("openai-codex/gpt-6.1-sol"),
        item("openai/gpt-5"),
    ]);
    for ch in "open".chars() {
        picker.key(key(KeyCode::Char(ch)));
    }
    picker.key(key(KeyCode::Down));
    assert_eq!(picker.current().unwrap().value, "openai/gpt-5");
    picker.set_items(vec![item("openai/gpt-5"), item("openai-codex/gpt-6.1-sol")]);
    assert_eq!(picker.current().unwrap().value, "openai/gpt-5");
    assert!(
        matches!(picker.key(key(KeyCode::Enter)), Choice::Chose(value) if value == "openai/gpt-5")
    );
    picker.paste("zzz");
    assert!(picker.current().is_none());
    assert!(matches!(picker.key(key(KeyCode::Esc)), Choice::Close));
}
#[test]
fn badge_columns_do_not_underflow_at_extremely_narrow_widths() {
    let picker = Picker::new("Badge", "enter choose · esc close", "").with_items(vec![Item {
        search: String::new(),
        label: "model".into(),
        badge: Some(("active".into(), Tone::Warning)),
        detail: "detail".into(),
        value: "model".into(),
    }]);
    for width in 1..=16 {
        let rows = draw(&picker, width, 6);
        assert_eq!(rows.len(), 6);
        if width < 12 {
            assert!(
                !rows.iter().any(|row| row.contains("active")),
                "{width}: {rows:#?}"
            );
        }
    }
    assert!(
        draw(&picker, 60, 8)
            .iter()
            .any(|row| row.contains("▲ active"))
    );
}

#[test]
fn marker_only_badges_show_one_tick_and_keep_their_column() {
    let item = |label: &str, selected: bool| Item {
        search: String::new(),
        label: label.into(),
        badge: selected.then(|| (String::new(), Tone::Info)),
        detail: format!("{label} detail"),
        value: label.into(),
    };
    let selected = Picker::new("Models", "enter toggle", "")
        .with_items(vec![item("first", true), item("second", false)])
        .reserve_badge();
    let other = Picker::new("Models", "enter toggle", "")
        .with_items(vec![item("first", false), item("second", true)])
        .reserve_badge();
    let detail_column = |picker: &Picker| {
        let buffer = render(picker, 60, 8);
        let rows = rows(&buffer, 60, 8);
        let y = rows.iter().position(|row| row.contains(" detail")).unwrap();
        (0..60)
            .find(|&x| buffer[(x, y as u16)].symbol() == "d")
            .unwrap()
    };
    assert_eq!(
        detail_column(&selected),
        detail_column(&other),
        "selection never shifts the details"
    );
    for picker in [&selected, &other] {
        let rows = draw(picker, 60, 8);
        assert_eq!(
            rows.join("").matches('✓').count(),
            1,
            "exactly one tick: {rows:#?}"
        );
        assert!(!rows.iter().any(|row| row.contains("✓ ✓")), "{rows:#?}");
    }
    for width in 1..=16 {
        let rows = draw(&selected, width, 6);
        assert_eq!(rows.len(), 6);
    }
}

#[test]
fn matching_indices_use_the_same_case_insensitive_rule_as_the_list() {
    let mut picker = Picker::new("Models", "", "").with_items(vec![
        Item {
            search: String::new(),
            label: "Alpha".into(),
            badge: None,
            detail: "one".into(),
            value: "a".into(),
        },
        Item {
            search: String::new(),
            label: "beta".into(),
            badge: None,
            detail: "Two".into(),
            value: "b".into(),
        },
        Item {
            search: String::new(),
            label: "gamma".into(),
            badge: None,
            detail: "three".into(),
            value: "c".into(),
        },
    ]);
    let all: Vec<_> = picker.matching_indices().collect();
    assert_eq!(all, [0, 1, 2]);
    picker.paste("tWo");
    let matched: Vec<_> = picker.matching_indices().collect();
    assert_eq!(matched, [1], "detail matches case-insensitively");
    assert_eq!(picker.current().unwrap().value, "b");
    for _ in 0..3 {
        picker.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    }
    picker.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    let matched: Vec<_> = picker.matching_indices().collect();
    assert_eq!(
        matched,
        [0, 1, 2],
        "label and detail matches share the display rule"
    );
}

#[test]
fn counter_and_scrolling_use_the_drawable_capacity() {
    let mut picker = Picker::new("Sessions", "enter choose · esc close", "")
        .with_items((0..10).map(|index| item(&format!("s{index:02}"))).collect());
    // Ten items would want fourteen rows, but only six fit inside the
    // borders and search row here; the counter must reflect that.
    let rows = draw(&picker, 60, 10);
    assert!(rows[0].contains("1/10"), "{rows:#?}");
    picker.select_value("s09");
    let rows = draw(&picker, 60, 10);
    assert!(rows.iter().any(|row| row.contains("s09")), "{rows:#?}");
    assert!(!rows.iter().any(|row| row.contains("s00")), "{rows:#?}");
    assert!(rows[0].contains("10/10"), "{rows:#?}");

    // A tall terminal draws all ten, so there is no position counter.
    let rows = draw(&picker, 60, 24);
    assert!(!rows[0].contains("/10"), "{rows:#?}");
    assert!(rows.iter().any(|row| row.contains("s09")), "{rows:#?}");
}

#[test]
fn short_pickers_advertise_filtering_until_the_search_row_appears() {
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut picker = Picker::new("Enter while busy", "enter choose · esc close", "")
        .with_items(vec![item("queue"), item("steer")]);
    let rows = draw(&picker, 70, 20);
    assert!(!rows.iter().any(|row| row.contains("⌕")), "{rows:#?}");
    assert!(
        rows.iter().any(|row| row.contains("type to filter")),
        "{rows:#?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("esc close")),
        "{rows:#?}"
    );

    // The minimum dialog width still keeps both the filter hint and the
    // escape hatch; dropping action hints is preferable to losing either.
    let minimum = draw(&picker, 44, 12);
    assert!(
        minimum.iter().any(|row| row.contains("type to filter")),
        "{minimum:#?}"
    );
    assert!(
        minimum.iter().any(|row| row.contains("esc close")),
        "{minimum:#?}"
    );

    picker.key(key(KeyCode::Char('s')));
    let rows = draw(&picker, 70, 20);
    assert!(rows.iter().any(|row| row.contains("⌕ s")), "{rows:#?}");
    assert!(
        !rows.iter().any(|row| row.contains("type to filter")),
        "{rows:#?}"
    );

    // Even at a terminal width below the dialog minimum, the close hint
    // survives when the action hints have to be dropped.
    let narrow = draw(&picker, 20, 10);
    assert!(
        narrow.iter().any(|row| row.contains("esc close")),
        "{narrow:#?}"
    );

    // A short terminal also hides the search row for lack of height.
    let short = draw(&picker, 70, 4);
    assert!(
        short.iter().any(|row| row.contains("type to filter")),
        "{short:#?}"
    );
    assert!(
        short.iter().any(|row| row.contains("esc close")),
        "{short:#?}"
    );
}

#[test]
fn cjk_emoji_and_long_names_align_and_truncate() {
    let all_badge = |label: &str, detail: &str| Item {
        search: String::new(),
        label: label.into(),
        badge: Some(("current".into(), Tone::Info)),
        detail: detail.into(),
        value: label.into(),
    };
    let picker = Picker::new("Models", "enter choose · esc close", "").with_items(vec![
        all_badge("模型/深度求索", "detail-alpha"),
        all_badge("🧠 reasoner", "detail-beta"),
        all_badge(
            "openai-codex/gpt-6.1-sol-with-a-very-long-name",
            "detail-gamma",
        ),
    ]);
    let rows = draw(&picker, 80, 20);
    let buffer = render(&picker, 80, 20);
    // A TestBackend cell holds one column; find the first cell of each
    // detail run instead of measuring a string where wide-character
    // continuation cells appear as spaces.
    let column = |detail: &str| {
        let y = rows.iter().position(|row| row.contains(detail)).unwrap() as u16;
        (0..80)
            .find(|&x| {
                detail.chars().enumerate().all(|(offset, ch)| {
                    let at = x + offset as u16;
                    at < 80 && buffer[(at, y)].symbol() == ch.to_string()
                })
            })
            .unwrap()
    };
    assert_eq!(column("detail-alpha"), column("detail-beta"), "{rows:#?}");
    assert_eq!(column("detail-alpha"), column("detail-gamma"), "{rows:#?}");
    assert!(rows.iter().any(|row| row.contains('…')), "{rows:#?}");
    assert!(
        rows.iter().all(|row| row.chars().count() <= 80),
        "{rows:#?}"
    );

    // Narrow CJK/emoji rows still stay inside the terminal.
    let narrow = draw(&picker, 44, 12);
    assert!(
        narrow.iter().all(|row| row.chars().count() <= 44),
        "{narrow:#?}"
    );
    assert!(narrow.iter().any(|row| row.contains('╭')), "{narrow:#?}");
}

#[test]
fn selection_is_reverse_video_in_plain_and_contrast() {
    use ratatui::style::Modifier;
    let picker =
        Picker::new("Thinking", "enter choose", "").with_items(vec![item("full"), item("hidden")]);
    for id in ["plain", "contrast"] {
        crate::theme::with_test_palette(id, || {
            let buffer = render(&picker, 60, 12);
            let rows = rows(&buffer, 60, 12);
            let y = rows.iter().position(|row| row.contains("▌ full")).unwrap();
            let marker = (0..60)
                .find(|&x| buffer[(x, y as u16)].symbol() == "▌")
                .unwrap();
            assert!(
                buffer[(marker, y as u16)]
                    .modifier
                    .contains(Modifier::REVERSED),
                "{id}"
            );
            let label = (0..60)
                .find(|&x| buffer[(x, y as u16)].symbol() == "f")
                .unwrap();
            assert!(
                buffer[(label, y as u16)]
                    .modifier
                    .contains(Modifier::REVERSED),
                "{id}"
            );
            let other = rows.iter().position(|row| row.contains("hidden")).unwrap();
            let other_label = (0..60)
                .find(|&x| buffer[(x, other as u16)].symbol() == "h")
                .unwrap();
            assert!(
                !buffer[(other_label, other as u16)]
                    .modifier
                    .contains(Modifier::REVERSED),
                "{id}"
            );
        });
    }
}
#[test]
fn picker_resizes_without_losing_the_selection() {
    let mut picker = Picker::new("Sessions", "enter choose · esc close", "")
        .with_items((0..12).map(|index| item(&format!("s{index:02}"))).collect());
    picker.select_value("s08");
    for (width, height) in [(100, 24), (44, 10), (20, 6), (80, 24)] {
        let rows = draw(&picker, width, height);
        assert!(
            rows.iter().any(|row| row.contains("s08")),
            "{width}x{height}: {rows:#?}"
        );
    }
}

#[test]
fn stacked_rows_keep_state_and_failure_visible_at_40_columns() {
    let run = |id: &str, label: &str, detail: &str| Item {
        search: String::new(),
        label: label.into(),
        badge: None,
        detail: detail.into(),
        value: format!("run:{id}"),
    };
    let picker = Picker::new("Tool runs", "Enter open/fold · Esc close", "No tool runs")
        .with_items(vec![
            run(
                "2",
                "▸ closed · 1 failed · Read 4 files",
                "turn 1 · run 2 · alpha.txt, beta.txt",
            ),
            run("1", "▾ open · Read 1 file", "turn 1 · run 1 · gamma.txt"),
        ])
        .stacked();
    let rows = draw(&picker, 40, 12);
    let selected = rows.iter().find(|row| row.contains("▌")).unwrap();
    assert!(selected.contains("▸ closed"), "{rows:#?}");
    assert!(selected.contains("1 failed"), "{rows:#?}");
    assert!(
        rows.iter().any(|row| row.contains("turn 1 · run 2")),
        "{rows:#?}"
    );
    assert!(rows.iter().any(|row| row.contains("▾ open")), "{rows:#?}");
    assert!(
        rows.iter().all(|row| row.chars().count() <= 40),
        "{rows:#?}"
    );
    // Focus is a glyph, not only colour; the second row has no marker.
    assert_eq!(rows.iter().filter(|row| row.contains('▌')).count(), 1);
    // A stacked picker stays inside tiny frames too.
    for (width, height) in [(1, 1), (10, 3), (20, 5)] {
        let rows = draw(&picker, width, height);
        assert_eq!(rows.len(), height as usize, "{width}x{height}");
    }
}

#[test]
fn refreshing_items_preserves_a_target_hidden_by_its_own_label_change() {
    let run = |id: u64, status: &str| Item {
        search: String::new(),
        label: "Read 1 file".into(),
        badge: None,
        detail: if status.is_empty() {
            format!("late.txt · run {id}")
        } else {
            format!("late.txt ({status}) · run {id}")
        },
        value: format!("run:{id}"),
    };
    let mut picker = Picker::new("Tool runs", "Enter open/fold · Esc close", "")
        .with_items(vec![run(1, "running"), run(2, "running")]);
    for ch in "running".chars() {
        picker.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_eq!(picker.current().unwrap().value, "run:1");
    // The focused run finishes: its label/detail no longer match the
    // unchanged filter, but it remains in the list with the same value.
    picker.refresh_items(vec![run(1, ""), run(2, "running")]);
    assert!(!picker.selection_lost());
    assert_eq!(picker.current().unwrap().value, "run:1");
    assert!(picker.items.iter().any(|item| item.value == "run:1"));
    assert!(matches!(
        picker.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Choice::Chose(value) if value == "run:1"
    ));
    // If its label matches the filter again, the focus returns to its row.
    picker.refresh_items(vec![run(1, "running"), run(2, "running")]);
    assert!(!picker.selection_lost());
    assert_eq!(picker.current().unwrap().value, "run:1");
    // A truly removed target is still invalidated rather than sliding.
    picker.refresh_items(vec![run(2, "running")]);
    assert!(picker.selection_lost());
    assert!(picker.current().is_none());
    assert!(matches!(
        picker.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Choice::Stay
    ));
    // Moving explicitly selects the surviving visible row.
    picker.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(picker.current().unwrap().value, "run:2");
}

#[test]
fn hidden_focus_with_no_visible_rows_stays_focused_and_navigation_is_inert() {
    let run = |value: &str, status: &str| Item {
        search: String::new(),
        label: "Read 1 file".into(),
        badge: None,
        detail: if status.is_empty() {
            format!("late.txt · {value}")
        } else {
            format!("late.txt ({status}) · {value}")
        },
        value: value.into(),
    };
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut picker = Picker::new("Tool runs", "Enter open/fold · Esc close", "")
        .with_items(vec![run("run:1", "running")]);
    for ch in "running".chars() {
        picker.key(key(KeyCode::Char(ch)));
    }
    picker.refresh_items(vec![run("run:1", "")]);
    assert_eq!(picker.matching_indices().count(), 0);
    assert!(!picker.selection_lost());
    assert_eq!(picker.current().unwrap().value, "run:1");
    for code in [
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::PageUp,
        KeyCode::PageDown,
    ] {
        picker.key(key(code));
        assert!(!picker.selection_lost(), "{code:?}");
        assert_eq!(picker.current().unwrap().value, "run:1", "{code:?}");
    }
    assert!(matches!(
        picker.key(key(KeyCode::Enter)),
        Choice::Chose(value) if value == "run:1"
    ));

    // A truly gone target with nothing visible remains lost across keys.
    let mut lost = Picker::new("Tool runs", "", "").with_items(vec![run("run:1", "running")]);
    for ch in "running".chars() {
        lost.key(key(KeyCode::Char(ch)));
    }
    lost.refresh_items(vec![run("run:2", "")]);
    assert_eq!(lost.matching_indices().count(), 0);
    assert!(lost.selection_lost());
    assert!(lost.current().is_none());
    for code in [
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::PageUp,
        KeyCode::PageDown,
    ] {
        lost.key(key(code));
        assert!(lost.selection_lost(), "{code:?}");
        assert!(lost.current().is_none(), "{code:?}");
    }
    assert!(matches!(lost.key(key(KeyCode::Enter)), Choice::Stay));
}

#[test]
fn visible_current_rejects_hidden_and_lost_targets() {
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut picker = Picker::new("Tool runs", "", "").with_items(vec![item("alpha"), item("beta")]);
    assert_eq!(picker.visible_current().unwrap().value, "alpha");
    for ch in "alpha".chars() {
        picker.key(key(KeyCode::Char(ch)));
    }
    picker.refresh_items(vec![
        Item {
            search: String::new(),
            label: "renamed".into(),
            badge: None,
            detail: "other".into(),
            value: "alpha".into(),
        },
        item("beta"),
    ]);
    assert_eq!(picker.current().unwrap().value, "alpha");
    assert!(picker.visible_current().is_none());
    assert!(matches!(picker.key(key(KeyCode::Enter)), Choice::Chose(_)));
    picker.invalidate_selection();
    assert!(picker.current().is_none());
    assert!(picker.visible_current().is_none());
    assert!(matches!(picker.key(key(KeyCode::Enter)), Choice::Stay));
    for _ in 0.."alpha".len() {
        picker.key(key(KeyCode::Backspace));
    }
    assert_eq!(picker.visible_current().unwrap().value, "alpha");
    picker.key(key(KeyCode::Down));
    assert_eq!(picker.visible_current().unwrap().value, "beta");
}

#[test]
fn refreshing_items_never_moves_a_lost_target_onto_another_row() {
    let run = |id: u64| Item {
        search: String::new(),
        label: "▸ closed · Read 1 file".into(),
        badge: None,
        detail: format!("run {id}"),
        value: format!("run:{id}"),
    };
    let mut picker = Picker::new("Tool runs", "Enter open/fold · esc close", "")
        .with_items(vec![run(1), run(2)])
        .stacked();
    picker.select_value("run:2");
    // The focused run disappears: no row is selected, so Enter is inert.
    picker.refresh_items(vec![run(1)]);
    assert!(picker.selection_lost());
    assert!(picker.current().is_none());
    assert!(matches!(
        picker.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Choice::Stay
    ));
    // Moving explicitly picks the remaining run.
    picker.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(picker.current().unwrap().value, "run:1");
    // A new row arriving above does not steal the focused value.
    picker.refresh_items(vec![run(3), run(1)]);
    assert_eq!(picker.current().unwrap().value, "run:1");
    assert!(!picker.selection_lost());
}

#[test]
fn hidden_search_text_filters_without_being_drawn() {
    let mut picker = Picker::new("Sessions", "enter choose", "").with_items(vec![
        Item {
            search: "019b2f4a-7c3d-7e2a /secret/project/path".into(),
            label: "Visible title".into(),
            badge: None,
            detail: "2h ago · project · 019b2f4a".into(),
            value: "first".into(),
        },
        item("Other"),
    ]);
    let rendered = draw(&picker, 80, 8).join("\n");
    assert!(rendered.contains("Visible title"), "{rendered}");
    assert!(!rendered.contains("7c3d-7e2a"), "{rendered}");
    assert!(!rendered.contains("/secret"), "{rendered}");
    for query in ["7c3d-7e2a", "/secret/project/", "PROJECT/PATH"] {
        picker.paste(query);
        let matched: Vec<_> = picker.matching_indices().collect();
        assert_eq!(matched, [0], "{query}");
        while !picker.query.text().is_empty() {
            picker.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        }
    }
}

#[test]
fn stacked_rows_keep_badges_and_use_wider_titles() {
    let title = "Investigate why /sessions dialog titles are cut to only a few words and make every session title readable";
    let picker = Picker::new("Sessions · 1 root", "Enter switch · Esc close", "")
        .with_items(vec![Item {
            search: String::new(),
            label: title.into(),
            badge: Some(("open here".into(), Tone::Warning)),
            detail: "2h ago · dshrs · 019b2f4a".into(),
            value: "session".into(),
        }])
        .stacked()
        .max_width(120);
    let rows = draw(&picker, 140, 12);
    let rendered = rows.join("\n");
    assert!(rendered.contains(title), "{rendered}");
    assert!(rendered.contains("▲ open here"), "{rendered}");
    assert!(rendered.contains("2h ago · dshrs · 019b2f4a"), "{rendered}");
    let top = rows.iter().find(|row| row.contains("╭")).unwrap();
    assert!(top.trim().chars().count() > 96, "{top}");
    assert!(
        rows.iter().all(|row| row.chars().count() <= 140),
        "{rows:#?}"
    );

    // The badge stays visible when a narrow dialog truncates the title.
    let rows = draw(&picker, 60, 12);
    let rendered = rows.join("\n");
    assert!(rendered.contains("▲ open here"), "{rendered}");
    assert!(rendered.contains('…'), "{rendered}");
    assert!(
        rows.iter().all(|row| row.chars().count() <= 60),
        "{rows:#?}"
    );
}

#[test]
fn rendered_values_track_only_rows_drawn_on_screen() {
    let mut picker = Picker::new("Sessions", "", "")
        .with_items((0..20).map(|index| item(&format!("s{index:02}"))).collect())
        .stacked()
        .max_width(120);
    render(&picker, 80, 16);
    let first = picker.rendered_values();
    assert!(!first.is_empty() && first.len() < 20, "{first:?}");
    assert!(first.starts_with(&["s00".to_owned()]), "{first:?}");

    picker.key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    render(&picker, 80, 16);
    let scrolled = picker.rendered_values();
    assert!(scrolled.contains(&"s08".to_owned()), "{scrolled:?}");
    assert!(!scrolled.contains(&"s00".to_owned()), "{scrolled:?}");

    for ch in "s1".chars() {
        picker.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    render(&picker, 80, 16);
    let filtered = picker.rendered_values();
    assert!(!filtered.is_empty(), "{filtered:?}");
    assert!(
        filtered.iter().all(|value| value.starts_with("s1")),
        "{filtered:?}"
    );

    picker.set_items(vec![item("only")]);
    assert!(
        picker.rendered_values().is_empty(),
        "refresh clears the drawn range"
    );
    render(&picker, 80, 16);
    picker.set_page_items(vec![item("page-two")]);
    assert!(
        picker.rendered_values().is_empty(),
        "page change clears the drawn range"
    );

    let plain = Picker::new("Models", "", "")
        .with_items((0..20).map(|index| item(&format!("s{index:02}"))).collect());
    render(&plain, 80, 10);
    let rendered = plain.rendered_values();
    assert!(!rendered.is_empty() && rendered.len() < 20, "{rendered:?}");
    assert_eq!(rendered[0], "s00");
}
