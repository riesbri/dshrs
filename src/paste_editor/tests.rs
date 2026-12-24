use super::*;
use ratatui::{Terminal, backend::TestBackend};

fn panel(text: &str) -> PasteEditor {
    PasteEditor::new(1, 1, "s1".into(), text)
}

fn press(panel: &mut PasteEditor, code: KeyCode, modifiers: KeyModifiers) -> Step {
    panel.key(KeyEvent::new(code, modifiers), &mut KillRing::default())
}

fn control(panel: &mut PasteEditor, ch: char) -> Step {
    press(panel, KeyCode::Char(ch), KeyModifiers::CONTROL)
}

fn draw(panel: &mut PasteEditor, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| panel.render(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

#[test]
fn opening_and_closing_never_alters_the_text() {
    for text in [
        "a\nb\nc\nd",
        "\tif x {\r\n\t}\r\n\n",
        "e\u{301} 👩‍💻 注释\n",
        "\x1b[31mred\x07\n",
        "one\rtwo\r",
        "a\u{202e}b\u{200b}c",
    ] {
        let mut panel = panel(text);
        for (width, height) in [(80, 24), (12, 5), (3, 2), (1, 1)] {
            draw(&mut panel, width, height);
            for code in [
                KeyCode::Down,
                KeyCode::End,
                KeyCode::PageDown,
                KeyCode::PageUp,
            ] {
                press(&mut panel, code, KeyModifiers::NONE);
            }
        }
        assert_eq!(panel.text(), text);
        assert!(!panel.changed());
        assert_eq!(
            press(&mut panel, KeyCode::Esc, KeyModifiers::NONE),
            Step::Save
        );
    }
}

#[test]
fn undisplayable_text_is_safe_on_screen_and_read_only() {
    let text = "a\x1b[31mb\u{202e}c\u{200b}d\n\tnext\r\nlone\rcr";
    let mut panel = panel(text);
    let screen = draw(&mut panel, 80, 24).join("\n");
    assert!(screen.contains("Read-only"), "{screen}");
    assert!(screen.contains("a�[31mb�c�d"), "{screen}");
    assert!(
        screen.contains("    next ") && screen.contains("lone�cr"),
        "{screen}"
    );
    press(&mut panel, KeyCode::Char('x'), KeyModifiers::NONE);
    press(&mut panel, KeyCode::Backspace, KeyModifiers::NONE);
    panel.paste("more", None);
    assert_eq!(panel.text(), text);
    assert!(
        draw(&mut panel, 80, 24)
            .join("\n")
            .contains("ctrl+g edit in your editor")
    );
    assert_eq!(control(&mut panel, 'g'), Step::Editor);
    // Once the editor made it displayable, it can be edited here too.
    panel.edited("clean".into());
    press(&mut panel, KeyCode::Char('x'), KeyModifiers::NONE);
    assert_eq!(panel.text(), "xclean");
}

#[test]
fn a_block_over_the_size_limit_is_read_only_and_scrolls() {
    let text = "0123456789\n".repeat(EDITABLE_BYTES / 11 + 1);
    let mut panel = panel(&text);
    assert!(draw(&mut panel, 60, 20).join("\n").contains("too large"));
    press(&mut panel, KeyCode::End, KeyModifiers::NONE);
    assert!(draw(&mut panel, 60, 20).join("\n").contains("0123456789"));
    press(&mut panel, KeyCode::Char('x'), KeyModifiers::NONE);
    assert_eq!(panel.text(), text);
}

#[test]
fn editing_uses_the_prompts_keys() {
    let mut panel = panel("alpha beta\ngamma");
    draw(&mut panel, 80, 24);
    press(&mut panel, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(panel.text(), "\nalpha beta\ngamma");
    control(&mut panel, '_');
    assert!(!panel.changed());
    press(&mut panel, KeyCode::Char('/'), KeyModifiers::ALT);
    assert_eq!(panel.text(), "\nalpha beta\ngamma");
    control(&mut panel, '_');
    press(&mut panel, KeyCode::End, KeyModifiers::CONTROL);
    control(&mut panel, 'w');
    assert_eq!(panel.text(), "alpha beta\n");
    press(&mut panel, KeyCode::Home, KeyModifiers::CONTROL);
    control(&mut panel, 'd');
    press(&mut panel, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(panel.text(), "\tlpha beta\n");
}

#[test]
fn pages_move_the_caret_by_what_is_shown() {
    let text = (0..100).map(|n| format!("row{n:02}\n")).collect::<String>();
    let mut panel = panel(&text);
    assert!(draw(&mut panel, 40, 12).join("\n").contains("row00"));
    press(&mut panel, KeyCode::PageDown, KeyModifiers::NONE);
    press(&mut panel, KeyCode::PageDown, KeyModifiers::NONE);
    let page = panel.page;
    let screen = draw(&mut panel, 40, 12).join("\n");
    assert!(screen.contains(&format!("row{:02}", page * 2)), "{screen}");
    press(&mut panel, KeyCode::PageUp, KeyModifiers::NONE);
    press(&mut panel, KeyCode::PageUp, KeyModifiers::NONE);
    press(&mut panel, KeyCode::Char('x'), KeyModifiers::NONE);
    assert!(panel.text().starts_with("xrow00"));
}

#[test]
fn discarding_changes_takes_two_presses_in_a_row() {
    let mut panel = panel("abc");
    assert_eq!(control(&mut panel, 'c'), Step::Discard);
    press(&mut panel, KeyCode::Char('x'), KeyModifiers::NONE);
    assert_eq!(control(&mut panel, 'c'), Step::Stay);
    assert!(
        draw(&mut panel, 80, 24)
            .join("\n")
            .contains("again to discard")
    );
    press(&mut panel, KeyCode::Right, KeyModifiers::NONE);
    assert_eq!(control(&mut panel, 'c'), Step::Stay);
    assert_eq!(control(&mut panel, 'c'), Step::Discard);
}

#[test]
fn a_paste_is_exact_or_refused_with_a_reason() {
    let mut panel = panel("[]");
    press(&mut panel, KeyCode::Right, KeyModifiers::NONE);
    panel.paste("\ta\r\nb\n", None);
    assert_eq!(panel.text(), "[\ta\r\nb\n]");
    panel.paste("x\x1b[0m", None);
    assert_eq!(panel.text(), "[\ta\r\nb\n]");
    assert!(draw(&mut panel, 90, 24).join("\n").contains("Not pasted"));
    panel.paste("Z", Some(0..panel.text().len()));
    assert_eq!(panel.text(), "Z");
}

#[test]
fn a_paste_over_a_selection_counts_only_what_stays() {
    let mut panel = panel(&"x".repeat(EDITABLE_BYTES));
    panel.paste("Z", None);
    assert_eq!(panel.text().len(), EDITABLE_BYTES);
    panel.paste("Z", Some(0..EDITABLE_BYTES));
    assert!(panel.text() == "Z");
}

#[test]
fn no_way_of_inserting_text_passes_the_panels_limit() {
    let mut draft = Composer::plain("ab ", 4);
    draft.insert('c');
    draft.insert('d');
    assert_eq!(draft.text(), "ab c");
    assert!(!draft.paste_exact("\t"));
    // One byte goes, two would come: the selected text stays.
    draft.type_over(0..1, 'é');
    assert_eq!(draft.text(), "ab c");
    draft.type_over(0..1, 'x');
    assert_eq!(draft.text(), "xb c");
}

#[test]
fn typing_into_a_full_panel_says_why_nothing_happens() {
    let mut panel = panel(&"x".repeat(EDITABLE_BYTES));
    for key in [KeyCode::Char('y'), KeyCode::Enter, KeyCode::Tab] {
        press(&mut panel, KeyCode::Right, KeyModifiers::NONE);
        press(&mut panel, key, KeyModifiers::NONE);
        assert!(!panel.changed());
        let screen = draw(&mut panel, 90, 24).join("\n");
        assert!(screen.contains("too large to edit here"), "{key:?}");
    }
}

#[test]
fn a_read_only_panel_keeps_its_notice_while_typing_goes_on() {
    let mut panel = panel("a\x1b[31mb");
    for _ in 0..3 {
        press(&mut panel, KeyCode::Char('x'), KeyModifiers::NONE);
        let screen = draw(&mut panel, 80, 24).join("\n");
        assert!(screen.contains("ctrl+g edit in your editor"), "{screen}");
    }
    press(&mut panel, KeyCode::Down, KeyModifiers::NONE);
    let screen = draw(&mut panel, 80, 24).join("\n");
    assert!(!screen.contains("edit in your editor"), "{screen}");
}
