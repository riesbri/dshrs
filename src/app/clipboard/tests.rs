use super::*;
use crate::{
    modal::Modal,
    transcript::{Cell, Info},
    transport::{Approval, Update},
};
use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};
use std::time::Instant;

fn app() -> App {
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "s1".into(),
    });
    app.apply(Update::Ready);
    app.apply(Update::Bridge(true));
    app.cache_meter = false;
    app.skills.read_live = Some(true);
    app.push(Cell::User("transcriptword here".into()));
    app.take_effects();
    app
}

fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Option<Effect> {
    app.key(KeyEvent::new(code, modifiers))
}

fn control(app: &mut App, ch: char) -> Option<Effect> {
    press(app, KeyCode::Char(ch), KeyModifiers::CONTROL)
}

fn draw(app: &mut App) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| {
            crate::view::render_at(app, frame, Instant::now());
        })
        .unwrap();
    terminal.backend().buffer().clone()
}

/// Drags over `text`, which must be drawn, and returns what was copied.
fn select(app: &mut App, text: &str) -> Option<Effect> {
    let buffer = draw(app);
    let (x, y) = (0..24)
        .flat_map(|y| (0..80).map(move |x| (x, y)))
        .find(|&(x, y)| {
            text.chars().enumerate().all(|(index, ch)| {
                buffer
                    .cell((x + index as u16, y))
                    .is_some_and(|cell| cell.symbol() == ch.to_string())
            })
        })
        .unwrap_or_else(|| panic!("{text} is not drawn"));
    // A dialog's selection includes the cell under the pointer.
    let over = app.modal.is_some() || !app.interactions.is_empty();
    let end = x + text.chars().count() as u16 - u16::from(over);
    let mut copied = None;
    for (kind, column) in [
        (MouseEventKind::Down(MouseButton::Left), x),
        (MouseEventKind::Drag(MouseButton::Left), end),
        (MouseEventKind::Up(MouseButton::Left), end),
    ] {
        let event = MouseEvent {
            kind,
            column,
            row: y,
            modifiers: KeyModifiers::NONE,
        };
        copied = app.mouse_event(event, Instant::now()).flatten();
        draw(app);
    }
    copied
}

fn copy(text: &str) -> Option<Effect> {
    Some(Effect::Copy(text.into()))
}

fn toast(app: &App) -> &str {
    app.toast.as_ref().map_or("", |(text, ..)| text)
}

#[test]
fn ctrl_c_copies_a_selection_and_nothing_else() {
    for modifiers in [KeyModifiers::CONTROL, KeyModifiers::SUPER] {
        for text in ["beta", "transcriptword", "fixture/fixture"] {
            for running in [false, true] {
                let mut app = app();
                app.apply(Update::Running(running));
                app.draft.set("alpha beta gamma");
                assert_eq!(select(&mut app, text), copy(text));
                let c = KeyCode::Char('c');
                assert_eq!(press(&mut app, c, modifiers), copy(text), "{text}");
                assert_eq!(app.draft.text(), "alpha beta gamma");
                assert!(app.quit_armed.is_none());
                assert!(app.selection_text().is_none(), "the highlight is gone");
            }
        }
    }
}

#[test]
fn the_next_ctrl_c_has_its_usual_meaning() {
    let mut app = app();
    app.apply(Update::Running(true));
    app.draft.set("alpha beta");
    select(&mut app, "beta");
    control(&mut app, 'c');
    assert_eq!(control(&mut app, 'c'), Some(Effect::Interrupt));
    select(&mut app, "transcriptword");
    assert_eq!(control(&mut app, 'c'), copy("transcriptword"));
    assert_eq!(app.draft.text(), "alpha beta");
    assert_eq!(control(&mut app, 'c'), None);
    assert!(app.draft.is_empty(), "it clears the prompt");
}

#[test]
fn a_copy_ends_the_wait_for_a_second_esc() {
    let mut app = app();
    app.draft.set("alpha beta");
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    select(&mut app, "beta");
    assert_eq!(control(&mut app, 'c'), copy("beta"));
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(app.draft.text(), "alpha beta");
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.draft.is_empty(), "two in a row still clear it");
}

#[test]
fn holding_ctrl_c_after_a_copy_never_clears_or_interrupts() {
    let held = KeyEvent::new_with_kind(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
    );
    let mut app = app();
    app.apply(Update::Running(true));
    app.draft.set("alpha beta");
    select(&mut app, "beta");
    control(&mut app, 'c');
    for _ in 0..3 {
        assert_eq!(app.key(held), None);
    }
    assert_eq!(app.draft.text(), "alpha beta");
    assert_eq!(control(&mut app, 'c'), Some(Effect::Interrupt));
}

#[test]
fn a_press_without_a_drag_leaves_ctrl_c_alone() {
    let mut app = app();
    app.apply(Update::Running(true));
    draw(&mut app);
    let view = app.selection.view().unwrap();
    assert!(app.mouse_down(view.x, view.y));
    assert_eq!(control(&mut app, 'c'), Some(Effect::Interrupt));
}

#[test]
fn ctrl_c_copies_from_a_dialog_without_closing_it() {
    let mut app = app();
    app.modal = Some(Modal::Help);
    assert_eq!(select(&mut app, "send prompt"), copy("send prompt"));
    assert_eq!(control(&mut app, 'c'), copy("send prompt"));
    assert!(matches!(app.modal, Some(Modal::Help)));
    control(&mut app, 'c');
    assert!(app.modal.is_none());
}

fn approval() -> Update {
    Update::Approval(Approval {
        ticket: 7,
        tool: "bash".into(),
        call: None,
        reason: Some("make deploy".into()),
        child_session: None,
        arguments: None,
    })
}

#[test]
fn copying_from_an_approval_does_not_answer_it() {
    let mut app = app();
    app.apply(approval());
    assert_eq!(select(&mut app, "make deploy"), copy("make deploy"));
    assert_eq!(control(&mut app, 'c'), copy("make deploy"));
    assert_eq!(app.interactions.len(), 1);
    while app.approval_waiting_for_idle() {
        app.approval_input_idle();
    }
    assert!(matches!(
        control(&mut app, 'c'),
        Some(Effect::Respond(7, _))
    ));
}

#[test]
fn keys_edit_the_selected_part_of_the_prompt_as_one_step() {
    let none = KeyModifiers::NONE;
    for (code, modifiers, expected) in [
        (KeyCode::Char('x'), none, "alpha x gamma"),
        (KeyCode::Char('?'), none, "alpha ? gamma"),
        (KeyCode::Backspace, none, "alpha  gamma"),
        (KeyCode::Backspace, KeyModifiers::ALT, "alpha  gamma"),
        (KeyCode::Delete, none, "alpha  gamma"),
        (KeyCode::Char('d'), KeyModifiers::CONTROL, "alpha  gamma"),
        (KeyCode::Char('x'), KeyModifiers::CONTROL, "alpha  gamma"),
        (KeyCode::Char('x'), KeyModifiers::SUPER, "alpha  gamma"),
        (KeyCode::Enter, KeyModifiers::SHIFT, "alpha \n gamma"),
        (KeyCode::Char('j'), KeyModifiers::CONTROL, "alpha \n gamma"),
    ] {
        let mut app = app();
        app.draft.set("alpha beta gamma");
        select(&mut app, "beta");
        let effect = press(&mut app, code, modifiers);
        assert_eq!(app.draft.text(), expected, "{code:?} {modifiers:?}");
        let cut = code == KeyCode::Char('x') && modifiers != none;
        assert_eq!(effect, cut.then(|| Effect::Copy("beta".into())));
        assert!(!app.composer_selection.active());
        assert!(app.quit_armed.is_none());
        control(&mut app, '_');
        assert_eq!(app.draft.text(), "alpha beta gamma", "one undo");
    }
}

#[test]
fn typing_on_after_a_replacement_stays_one_step() {
    let mut app = app();
    app.draft.set("alpha beta gamma");
    select(&mut app, "beta");
    for ch in "two".chars() {
        press(&mut app, KeyCode::Char(ch), KeyModifiers::NONE);
    }
    assert_eq!(app.draft.text(), "alpha two gamma");
    control(&mut app, '_');
    assert_eq!(app.draft.text(), "alpha beta gamma");
}

#[test]
fn moving_or_a_selection_elsewhere_leaves_the_prompt_alone() {
    let mut app = app();
    app.draft.set("alpha beta gamma");
    select(&mut app, "beta");
    press(&mut app, KeyCode::Left, KeyModifiers::NONE);
    assert!(!app.composer_selection.active());
    assert_eq!(app.draft.text(), "alpha beta gamma");
    for text in ["transcriptword", "fixture/fixture"] {
        app.draft.set("alpha beta gamma");
        select(&mut app, text);
        press(&mut app, KeyCode::Char('!'), KeyModifiers::NONE);
        assert_eq!(app.draft.text(), "alpha beta gamma!");
    }
}

#[test]
fn a_key_during_a_drag_only_ends_it() {
    let mut app = app();
    app.draft.set("alpha beta gamma");
    draw(&mut app);
    let view = app.composer_selection.view().unwrap();
    assert!(app.mouse_down(view.x, view.y));
    assert!(app.mouse_drag(view.x + 5, view.y, Instant::now()));
    press(&mut app, KeyCode::Char('!'), KeyModifiers::NONE);
    assert_eq!(app.draft.text(), "alpha beta gamma!");
    assert!(!app.composer_selection.active());
}

#[test]
fn a_paste_replaces_the_selection_as_one_step() {
    let mut app = app();
    app.draft.set("alpha beta gamma");
    select(&mut app, "beta");
    app.paste("");
    assert_eq!(app.draft.text(), "alpha beta gamma");
    select(&mut app, "beta");
    app.paste("one\ntwo\nthree\nfour\nfive");
    assert_eq!(app.draft.text(), "alpha one\ntwo\nthree\nfour\nfive gamma");
    control(&mut app, '_');
    assert_eq!(app.draft.text(), "alpha beta gamma");
    select(&mut app, "beta");
    app.paste(&"x".repeat(crate::composer::LIMIT));
    assert_eq!(app.draft.text(), "alpha beta gamma", "it did not fit");
    assert!(toast(&app).contains("draft unchanged"));
}

#[test]
fn a_selected_block_is_replaced_whole_and_comes_back() {
    let mut app = app();
    app.draft.set("fix ");
    assert!(app.draft.paste_collapsed("l1\nl2\nl3"));
    app.draft.insert('!');
    assert_eq!(select(&mut app, "Pasted"), copy("l1\nl2\nl3"));
    press(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(app.draft.text(), "fix !");
    assert!(app.draft.collapsed_pastes().is_empty());
    control(&mut app, '_');
    assert_eq!(app.draft.text(), "fix l1\nl2\nl3!");
    assert_eq!(app.draft.collapsed_pastes().len(), 1);
}

#[test]
fn a_dictation_tap_types_its_space_over_the_selection() {
    let mut app = app();
    app.draft.set("alpha beta");
    select(&mut app, "beta");
    app.voice_space();
    assert_eq!(app.draft.text(), "alpha  ");
}

const PASTE: Option<Effect> = Some(Effect::PasteClipboard { images: true });

#[test]
fn ctrl_v_pastes_text_at_the_caret_or_over_the_selection() {
    let mut app = app();
    app.draft.set("alpha beta gamma");
    assert_eq!(control(&mut app, 'v'), PASTE);
    assert_eq!(control(&mut app, 'v'), None, "one read at a time");
    // Typing goes on while the clipboard is read.
    press(&mut app, KeyCode::Char('!'), KeyModifiers::NONE);
    app.clipboard_text("?");
    assert_eq!(app.draft.text(), "alpha beta gamma!?");

    app.draft.set("alpha beta gamma");
    select(&mut app, "beta");
    assert_eq!(control(&mut app, 'v'), PASTE);
    app.clipboard_text("two");
    assert_eq!(app.draft.text(), "alpha two gamma");

    // The draft changed: the old range means nothing any more.
    select(&mut app, "two");
    control(&mut app, 'v');
    press(&mut app, KeyCode::Char('!'), KeyModifiers::NONE);
    app.clipboard_text("?");
    assert_eq!(app.draft.text().len(), "alpha two gamma!?".len());
    assert!(app.draft.text().contains("two"));
}

#[test]
fn a_late_paste_replaces_nothing_once_the_caret_or_selection_moved() {
    let ask = || {
        let mut app = app();
        app.draft.set("alpha beta gamma");
        select(&mut app, "beta");
        assert_eq!(control(&mut app, 'v'), PASTE);
        app
    };
    let mut app = ask();
    press(&mut app, KeyCode::Home, KeyModifiers::NONE);
    app.clipboard_text("?");
    assert_eq!(app.draft.text(), "?alpha beta gamma");
    let mut app = ask();
    select(&mut app, "alpha");
    app.clipboard_text("?");
    assert_eq!(app.draft.text(), "alpha beta gamma?");
}

#[test]
fn a_late_clipboard_never_reaches_another_panel_or_session() {
    let secret = || Modal::Secret {
        provider: "p".into(),
        reference: "r".into(),
        shared_with: vec![],
        input: Composer::default(),
    };
    let mut app = app();
    app.draft.set("draft");
    control(&mut app, 'v');
    app.modal = Some(secret());
    app.clipboard_text("hunter2");
    assert!(matches!(&app.modal, Some(Modal::Secret { input, .. }) if input.is_empty()));
    assert!(toast(&app).starts_with("Not pasted"));
    app.modal = None;

    control(&mut app, 'v');
    app.apply(approval());
    app.clipboard_text("y\n");
    assert_eq!(app.interactions.len(), 1);
    app.interactions.clear();
    assert_eq!(app.draft.text(), "draft");

    control(&mut app, 'v');
    app.session_started("s2".into());
    app.clipboard_text("late");
    assert!(!app.draft.text().contains("late"));
    assert_eq!(toast(&app), "Not pasted: the conversation changed");
    // Nothing was asked for, so nothing lands.
    app.clipboard_text("stray");
    assert!(!app.draft.text().contains("stray"));
}

#[test]
fn a_late_clipboard_stays_with_the_prompt_it_was_asked_in() {
    // Asked before any session, it lands in the first one, and only there.
    let unattached = || {
        let mut app = app();
        app.info.session.clear();
        control(&mut app, 'v');
        app.session_started("s1".into());
        app
    };
    let mut app = unattached();
    app.clipboard_text("first");
    assert_eq!(app.draft.text(), "first");
    let mut app = unattached();
    app.session_started("s2".into());
    app.clipboard_text("late");
    assert_eq!(app.draft.text(), "");
    assert_eq!(toast(&app), "Not pasted: the conversation changed");

    // `/new` clears the prompt before Harness names the next session.
    let mut app = self::app();
    control(&mut app, 'v');
    app.begin_switch_to(None);
    app.clipboard_text("late");
    assert_eq!(app.draft.text(), "");

    // The old read neither holds the new prompt back nor blocks its own.
    control(&mut app, 'v');
    app.session_started("s2".into());
    app.clipboard_text("mine");
    assert_eq!(app.draft.text(), "mine");
    control(&mut app, 'v');
    app.begin_switch_to(None);
    app.session_started("s3".into());
    app.draft.set("next");
    let enter = press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(enter, Some(Effect::Submit("next".into())));
    assert_eq!(control(&mut app, 'v'), PASTE);
}

#[test]
fn a_paste_moves_with_the_prompt_into_the_session_continued_at_startup() {
    use crate::{
        app::{Launch, LaunchResume},
        transport::{SessionCatalog, SessionEntry},
    };
    let mut app = App::new(app().info.clone());
    app.set_launch(Launch {
        prompt: Some("go on".into()),
        resume: LaunchResume::Latest {
            cwd: "/w".into(),
            last: None,
        },
    });
    app.apply(Update::Bridge(true));
    app.apply(Update::Ready);
    control(&mut app, 'v');
    app.apply(Update::Sessions(Ok(SessionCatalog {
        entries: vec![SessionEntry {
            id: "last".into(),
            title: None,
            opened_ms: 1,
            cwd: Some("/w".into()),
            live: false,
            delegated: false,
            title_unavailable: false,
            title_loaded: true,
            resume_id: None,
        }],
        root_total: 1,
        delegated_total: 0,
    })));
    assert!(app.take_effects().contains(&Effect::Resume("last".into())));
    app.clipboard_text("!");
    assert_eq!(app.draft.text(), "go on!");
}

#[test]
fn text_pastes_when_the_message_holds_no_more_images() {
    let mut app = app();
    for _ in 0..crate::attachments::MAX_IMAGES {
        app.stage(Image {
            name: "a.png".into(),
            mime: "image/png",
            bytes: 1,
            data: String::from("AA==").into(),
            file: None,
        });
    }
    assert_eq!(
        control(&mut app, 'v'),
        Some(Effect::PasteClipboard { images: false })
    );
    app.clipboard_text("words");
    assert_eq!(app.draft.text(), "words");
}

#[test]
fn a_failed_read_is_reported_and_can_be_retried() {
    let mut app = app();
    control(&mut app, 'v');
    app.clipboard_failed("The clipboard has no image or text");
    assert_eq!(toast(&app), "The clipboard has no image or text");
    assert_eq!(control(&mut app, 'v'), PASTE);
}

#[test]
fn a_terminal_paste_with_only_carriage_returns_gets_line_feeds() {
    for (sent, kept) in [
        ("a\rb\r", "a\nb\n"),
        ("a\r\nb", "a\r\nb"),
        ("a\rb\nc", "a\rb\nc"),
        ("a\nb", "a\nb"),
    ] {
        let mut app = app();
        app.terminal_paste(sent);
        assert_eq!(app.draft.text(), kept);
    }
    // The clipboard is read directly, so it is kept as it is.
    let mut app = app();
    control(&mut app, 'v');
    app.clipboard_text("a\rb");
    assert_eq!(app.draft.text(), "a\rb");
}

#[test]
fn enter_waits_for_a_paste_that_is_still_being_read() {
    let mut app = app();
    app.draft.set("look at ");
    control(&mut app, 'v');
    let enter = |app: &mut App| press(app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(enter(&mut app), None);
    assert!(toast(&app).contains("clipboard"), "{}", toast(&app));
    app.clipboard_text("this");
    assert_eq!(enter(&mut app), Some(Effect::Submit("look at this".into())));

    // A read that fails, or that Esc gives up, releases it.
    for give_up in [true, false] {
        let mut app = self::app();
        app.apply(Update::Bridge(true));
        app.draft.set("look at ");
        control(&mut app, 'v');
        enter(&mut app);
        if give_up {
            press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
            assert!(!app.reading_clipboard());
            app.clipboard_text("late");
            assert_eq!(app.draft.text(), "look at ");
        } else {
            app.clipboard_failed("no answer");
        }
        assert_eq!(enter(&mut app), Some(Effect::Submit("look at".into())));
    }

    // Until Enter had to wait, Esc keeps its meaning.
    let mut app = self::app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    control(&mut app, 'v');
    assert_eq!(
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE),
        Some(Effect::Interrupt)
    );
    assert!(app.reading_clipboard());
}
