use super::*;
use crate::{
    composer::LIMIT,
    transcript::Info,
    transport::{Approval, Update},
};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};

const BLOCK: &str = "one\n\ttwo\r\nthree\nfour";

fn app() -> App {
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "s1".into(),
    });
    app.apply(Update::Ready);
    app.apply(Update::Bridge(true));
    app.take_effects();
    app
}

/// The panel open on `BLOCK`, in the prompt "see [block] ok".
fn open() -> App {
    let mut app = app();
    typed(&mut app, "see ");
    app.paste(BLOCK);
    typed(&mut app, " ok");
    control(&mut app, 'p');
    assert!(matches!(app.modal, Some(Modal::PasteEditor)));
    app
}

fn press(app: &mut App, code: KeyCode) -> Option<Effect> {
    app.key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn control(app: &mut App, ch: char) -> Option<Effect> {
    app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL))
}

fn typed(app: &mut App, text: &str) {
    for ch in text.chars() {
        press(app, KeyCode::Char(ch));
    }
}

fn draw(app: &mut App) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| {
            crate::view::render_at(app, frame, Instant::now());
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..24)
        .map(|y| (0..80).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

fn find(app: &mut App, text: &str) -> (u16, u16) {
    let rows = draw(app);
    rows.iter()
        .enumerate()
        .find_map(|(y, row)| {
            let at = row.find(text)?;
            Some((row[..at].chars().count() as u16, y as u16))
        })
        .unwrap_or_else(|| panic!("{text} is not drawn: {rows:#?}"))
}

fn mouse(app: &mut App, kind: MouseEventKind, (column, row): (u16, u16)) -> Option<Effect> {
    let event = MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let effect = app.mouse_event(event, Instant::now()).flatten();
    draw(app);
    effect
}

fn drag(app: &mut App, text: &str) -> Option<Effect> {
    let (x, y) = find(app, text);
    let end = (x + text.chars().count() as u16, y);
    mouse(app, MouseEventKind::Down(MouseButton::Left), (x, y));
    mouse(app, MouseEventKind::Drag(MouseButton::Left), end);
    mouse(app, MouseEventKind::Up(MouseButton::Left), end)
}

fn whole(block: &str) -> String {
    format!("see {block} ok")
}

#[test]
fn saving_updates_the_block_as_one_undoable_edit() {
    let mut app = open();
    typed(&mut app, "zero");
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.draft.text(),
        whole(BLOCK),
        "nothing changes until saved"
    );
    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none() && app.paste_editor.is_none());
    assert_eq!(app.draft.text(), whole(&format!("zero\n{BLOCK}")));
    let rows = draw(&mut app).join("\n");
    assert!(rows.contains("[Pasted text 1: 5 lines]"), "{rows}");
    control(&mut app, '_');
    assert_eq!(app.draft.text(), whole(BLOCK));
    assert_eq!(app.draft.collapsed_pastes().len(), 1);
}

#[test]
fn emptying_removes_the_block_and_discarding_keeps_it() {
    let mut app = open();
    draw(&mut app);
    app.paste_editor.as_mut().unwrap().edited(String::new());
    control(&mut app, 'c');
    assert!(app.paste_editor.is_some(), "changes need a second press");
    control(&mut app, 'c');
    assert!(app.paste_editor.is_none());
    assert_eq!(app.draft.text(), whole(BLOCK));

    control(&mut app, 'p');
    app.paste_editor.as_mut().unwrap().edited(String::new());
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.draft.text(), whole(""));
    assert!(app.draft.collapsed_pastes().is_empty());
}

#[test]
fn a_save_that_does_not_fit_keeps_the_panel_open() {
    let mut app = open();
    app.paste(&"x".repeat(LIMIT - BLOCK.len()));
    press(&mut app, KeyCode::Esc);
    assert!(app.paste_editor.is_some());
    assert_eq!(app.draft.text(), whole(BLOCK));
    assert!(draw(&mut app).join("\n").contains("Not saved"));
}

#[test]
fn an_approval_parks_the_panel_with_its_edits() {
    let mut app = open();
    typed(&mut app, "mine ");
    app.apply(Update::Approval(Approval {
        ticket: 7,
        tool: "bash".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    assert!(app.modal.is_none(), "the approval has the keyboard");
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.modal, Some(Modal::PasteEditor)));
    typed(&mut app, "and ");
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.draft.text(), whole(&format!("mine and {BLOCK}")));
}

#[test]
fn another_session_never_gets_the_edits() {
    let mut app = open();
    typed(&mut app, "mine ");
    app.commit_session("s2".into(), false);
    app.draft.clear();
    app.paste(BLOCK);
    app.restore_paste_editor();
    assert!(app.paste_editor.is_none() && app.modal.is_none());
    assert_eq!(app.draft.text(), BLOCK);
    let kept = app
        .history
        .iter()
        .any(|entry| entry.text().starts_with("mine one"));
    assert!(kept, "the edits stay in prompt history");
}

#[test]
fn a_prompt_that_changed_meanwhile_is_not_overwritten() {
    let mut app = open();
    typed(&mut app, "mine ");
    app.draft.clear();
    typed_behind(&mut app, "new prompt");
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.draft.text(), "new prompt");
    assert!(
        app.history
            .iter()
            .any(|entry| entry.text().starts_with("mine one"))
    );
}

fn typed_behind(app: &mut App, text: &str) {
    for ch in text.chars() {
        app.draft.insert(ch);
    }
}

#[test]
fn clipboard_text_lands_only_in_the_panel_that_asked() {
    let ask = |app: &mut App| {
        let effect = control(app, 'v');
        assert_eq!(effect, Some(Effect::PasteClipboard { images: false }));
    };
    let mut app = open();
    ask(&mut app);
    app.clipboard_text("a\r\n\tb");
    let edited = format!("a\r\n\tb{BLOCK}");
    assert_eq!(app.paste_editor.as_ref().unwrap().text(), edited);

    // Closed, or closed and opened again: nowhere.
    ask(&mut app);
    press(&mut app, KeyCode::Esc);
    app.clipboard_text("late");
    assert_eq!(app.draft.text(), whole(&edited));
    control(&mut app, 'p');
    ask(&mut app);
    press(&mut app, KeyCode::Esc);
    control(&mut app, 'p');
    app.clipboard_text("late");
    assert_eq!(app.paste_editor.as_ref().unwrap().text(), edited);

    // Asked for in the prompt, it does not land in the panel either.
    press(&mut app, KeyCode::Esc);
    control(&mut app, 'v');
    control(&mut app, 'p');
    app.clipboard_text("late");
    assert_eq!(app.paste_editor.as_ref().unwrap().text(), edited);
    assert_eq!(app.draft.text(), whole(&edited));
}

#[test]
fn the_external_editor_edits_only_the_block() {
    let mut app = open();
    assert_eq!(control(&mut app, 'g'), Some(Effect::Editor));
    assert_eq!(app.editor_text(), BLOCK);
    app.edited(Ok("\x1b[1mnew\n".into()));
    assert_eq!(app.draft.text(), whole(BLOCK));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.draft.text(), whole("\x1b[1mnew\n"));
    // From the prompt it is the whole prompt again.
    assert_eq!(app.editor_text(), whole("\x1b[1mnew\n"));
    app.edited(Ok("all".into()));
    assert_eq!(app.draft.text(), "all");
}

#[test]
fn an_editor_result_for_a_closed_panel_goes_to_history() {
    let mut app = open();
    app.editor_text();
    app.commit_session("s2".into(), false);
    app.draft.clear();
    app.restore_paste_editor();
    app.edited(Ok("late edit".into()));
    assert_eq!(app.draft.text(), "");
    assert!(app.history.iter().any(|entry| entry.text() == "late edit"));
}

#[test]
fn an_oversized_editor_result_for_a_closed_panel_is_not_called_kept() {
    let mut app = open();
    app.editor_text();
    app.commit_session("s2".into(), false);
    app.draft.clear();
    app.restore_paste_editor();
    let entries = app.history.len();
    app.edited(Ok("x".repeat(LIMIT + 1)));
    assert_eq!(app.history.len(), entries);
    let toast = &app.toast.as_ref().expect("the loss is reported").0;
    assert!(toast.contains("too large"), "{toast}");
}

#[test]
fn the_mouse_places_the_caret_and_edits_a_selection() {
    let mut app = open();
    let (x, y) = find(&mut app, "three");
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        (x + 2, y),
    );
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), (x + 2, y));
    typed(&mut app, "X");
    let text = |app: &App| app.paste_editor.as_ref().unwrap().text().to_owned();
    assert_eq!(text(&app), "one\n\ttwo\r\nthXree\nfour");

    assert_eq!(drag(&mut app, "thX"), Some(Effect::Copy("thX".into())));
    assert_eq!(control(&mut app, 'c'), Some(Effect::Copy("thX".into())));
    assert!(app.paste_editor.is_some());
    drag(&mut app, "thX");
    assert_eq!(control(&mut app, 'x'), Some(Effect::Copy("thX".into())));
    assert_eq!(text(&app), "one\n\ttwo\r\nree\nfour");
    drag(&mut app, "ree");
    app.paste("3");
    drag(&mut app, "one");
    typed(&mut app, "1");
    assert_eq!(text(&app), "1\n\ttwo\r\n3\nfour");
    drag(&mut app, "four");
    press(&mut app, KeyCode::Esc);
    assert!(app.paste_editor.is_some(), "Esc first drops the selection");
    assert_eq!(app.draft.text(), whole(BLOCK));
}

#[test]
fn tab_replaces_a_selection_like_any_character() {
    let mut app = open();
    drag(&mut app, "three");
    press(&mut app, KeyCode::Tab);
    let text = app.paste_editor.as_ref().unwrap().text();
    assert_eq!(text, "one\n\ttwo\r\n\t\nfour");
}

#[test]
fn the_wheel_scrolls_without_moving_the_caret() {
    let mut app = app();
    app.paste(&(0..90).map(|n| format!("row{n:02}\n")).collect::<String>());
    control(&mut app, 'p');
    let at = find(&mut app, "row05");
    for _ in 0..10 {
        mouse(&mut app, MouseEventKind::ScrollDown, at);
    }
    assert!(!draw(&mut app).join("\n").contains("row00"));
    typed(&mut app, "x");
    assert!(draw(&mut app).join("\n").contains("xrow00"));
}

#[test]
fn the_hints_are_clickable() {
    let mut app = open();
    typed(&mut app, "x");
    let at = find(&mut app, "esc save");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), at);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), at);
    assert!(app.paste_editor.is_none());
    assert_eq!(app.draft.text(), whole(&format!("x{BLOCK}")));
}

#[test]
fn a_failed_clipboard_read_is_said_in_the_panel() {
    let mut app = open();
    control(&mut app, 'v');
    app.clipboard_failed("no clipboard tool");
    let rows = draw(&mut app).join("\n");
    assert!(rows.contains("no clipboard tool"), "{rows}");
}

#[test]
fn only_a_ctrl_c_right_after_the_warning_discards() {
    type Act = fn(&mut App);
    let between: [(&str, Act); 6] = [
        ("paste", |app| app.paste("more")),
        ("click", |app| {
            let at = find(app, "three");
            mouse(app, MouseEventKind::Down(MouseButton::Left), at);
            mouse(app, MouseEventKind::Up(MouseButton::Left), at);
        }),
        ("copy", |app| {
            drag(app, "three");
            control(app, 'c');
        }),
        ("wheel", |app| {
            let at = find(app, "three");
            mouse(app, MouseEventKind::ScrollDown, at);
        }),
        ("clipboard", |app| {
            control(app, 'v');
            control(app, 'c');
            app.clipboard_text("more");
        }),
        ("approval", |app| {
            app.apply(Update::Approval(Approval {
                ticket: 9,
                tool: "bash".into(),
                call: None,
                reason: None,
                child_session: None,
                arguments: None,
            }));
            press(app, KeyCode::Esc);
        }),
    ];
    for (name, act) in between {
        let mut app = open();
        typed(&mut app, "x");
        control(&mut app, 'c');
        act(&mut app);
        control(&mut app, 'c');
        assert!(app.paste_editor.is_some(), "{name}: asks again");
        release_ctrl_c(&mut app);
        control(&mut app, 'c');
        assert!(app.paste_editor.is_none(), "{name}");
    }
}

fn release_ctrl_c(app: &mut App) {
    app.key(KeyEvent::new_with_kind(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        crossterm::event::KeyEventKind::Release,
    ));
}

#[test]
fn a_yank_in_the_panel_is_plain_text_or_refused() {
    // Killed as a block, but short enough to show.
    let mut app = app();
    assert!(app.draft.paste_collapsed("hidden\nblock"));
    control(&mut app, 'w');
    app.paste(BLOCK);
    control(&mut app, 'p');
    control(&mut app, 'y');
    let panel = app.paste_editor.as_ref().unwrap();
    assert_eq!(panel.text(), format!("hidden\nblock{BLOCK}"));
    let rows = draw(&mut app).join("\n");
    assert!(!rows.contains("[Pasted text"), "{rows}");
    assert!(rows.contains("hidden"), "{rows}");

    // What cannot be shown stays out, also over a selection and with Alt-Y.
    let mut app = self::app();
    type_text_and_kill(&mut app);
    app.paste("hidden \x1b[31m");
    control(&mut app, 'w');
    app.paste(BLOCK);
    control(&mut app, 'p');
    control(&mut app, 'y');
    let panel = app.paste_editor.as_ref().unwrap();
    assert!(!panel.changed(), "{:?}", panel.text());
    let rows = draw(&mut app).join("\n");
    assert!(rows.contains("Not pasted"), "{rows}");
    drag(&mut app, "three");
    control(&mut app, 'y');
    assert!(!app.paste_editor.as_ref().unwrap().changed());

    // Alt-Y passes over it.
    typed(&mut app, "newer");
    control(&mut app, 'w');
    control(&mut app, 'y');
    let alt_y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::ALT);
    app.key(alt_y);
    let panel = app.paste_editor.as_ref().unwrap();
    assert!(panel.text().contains("older"), "{:?}", panel.text());
}

#[test]
fn a_yank_never_makes_the_panel_too_large_to_edit() {
    let mut panel = crate::paste_editor::PasteEditor::new(1, 1, "s1".into(), BLOCK);
    let mut kills = crate::composer::KillRing::default();
    let mut draft = Composer::default();
    assert!(draft.paste_collapsed(&"x\n".repeat(LIMIT / 2)));
    kills.kill(&mut draft, true, Composer::delete_word);
    let ctrl_y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL);
    panel.key(ctrl_y, &mut kills);
    assert!(!panel.changed());
}

fn type_text_and_kill(app: &mut App) {
    typed(app, "older");
    control(app, 'w');
    press(app, KeyCode::Left);
}
