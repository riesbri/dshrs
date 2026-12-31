//! Clicks, wheels and drags aimed at what a real frame shows.
use super::*;
use crate::{
    app::{App, Effect},
    modal::Modal,
    theme,
    transcript::Info,
    transport::{Approval, Question, Questions, Update},
    view,
};
use crossterm::event::{KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};

struct Ui {
    app: App,
    size: (u16, u16),
    now: Instant,
    buffer: Buffer,
}

impl Ui {
    fn new(width: u16, height: u16) -> Self {
        let mut app = App::new(Info {
            model: "fixture/fixture".into(),
            cwd: "~/work".into(),
            session: "s1".into(),
        });
        app.apply(Update::Ready);
        let mut ui = Self {
            app,
            size: (width, height),
            now: Instant::now(),
            buffer: Buffer::default(),
        };
        ui.draw();
        ui
    }

    fn draw(&mut self) -> String {
        let mut terminal = Terminal::new(TestBackend::new(self.size.0, self.size.1)).unwrap();
        terminal
            .draw(|frame| {
                view::render_at(&mut self.app, frame, self.now);
            })
            .unwrap();
        self.app.mouse.submitted(self.now);
        self.buffer = terminal.backend().buffer().clone();
        self.text()
    }

    fn text(&self) -> String {
        (0..self.size.1)
            .map(|y| self.row(y).0 + "\n")
            .collect::<String>()
    }

    /// A row's text, and the column of each of its bytes.
    fn row(&self, y: u16) -> (String, Vec<u16>) {
        let (mut text, mut columns, mut x) = (String::new(), Vec::new(), 0);
        while x < self.size.0 {
            let symbol = self.buffer[(x, y)].symbol();
            columns.extend(symbol.bytes().map(|_| x));
            text.push_str(symbol);
            x += symbol.width().max(1) as u16;
        }
        (text, columns)
    }

    /// Where `needle` is drawn, lowest first: dialogs sit over the page.
    fn find(&self, needle: &str) -> (u16, u16) {
        (0..self.size.1)
            .rev()
            .find_map(|y| {
                let (text, columns) = self.row(y);
                text.find(needle).map(|at| (columns[at], y))
            })
            .unwrap_or_else(|| panic!("{needle:?} is not drawn:\n{}", self.text()))
    }

    fn wait(&mut self, ms: u64) {
        self.now += Duration::from_millis(ms);
        self.draw();
    }

    fn click_at(&mut self, (x, y): (u16, u16)) -> Option<Effect> {
        self.app.mouse_down_at(x, y, self.now);
        self.draw();
        let effect = self.app.mouse_up_at(x, y, self.now);
        self.draw();
        effect
    }

    /// A deliberate click, clear of the last one and of any guard.
    fn click(&mut self, needle: &str) -> Option<Effect> {
        self.wait(1_000);
        self.click_at(self.find(needle))
    }

    fn drag(&mut self, from: (u16, u16), to: (u16, u16)) -> Option<Effect> {
        self.wait(1_000);
        self.app.mouse_down_at(from.0, from.1, self.now);
        self.draw();
        self.app.mouse_drag(to.0, to.1, self.now);
        self.draw();
        let effect = self.app.mouse_up_at(to.0, to.1, self.now);
        self.draw();
        effect
    }

    fn wheel(&mut self, needle: &str, down: bool) {
        let (x, y) = self.find(needle);
        self.app.wheel(x, y, down, self.now);
        self.wait(100);
    }

    fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.key(KeyCode::Char(ch));
        }
        self.draw();
    }

    fn key(&mut self, code: KeyCode) -> Option<Effect> {
        self.app.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn run(&mut self, command: &str) -> Option<Effect> {
        self.type_text(command);
        let effect = self.key(KeyCode::Enter);
        self.draw();
        effect
    }

    fn approval(&mut self, ticket: u64, command: &str) {
        let id = format!("call-{ticket}");
        self.app.apply(Update::Running(true));
        self.app.apply(Update::ToolCall {
            id: id.clone(),
            name: "bash".into(),
            arguments: serde_json::json!({ "command": command }).to_string(),
        });
        self.app.apply(Update::Approval(Approval {
            ticket,
            tool: "bash".into(),
            call: Some(id),
            reason: None,
            child_session: None,
            arguments: None,
        }));
        self.draw();
        assert!(self.app.decision_input_idle());
        self.draw();
    }

    fn question_pending(&mut self, multi: bool) {
        self.app.apply(Update::Questions(Questions {
            ticket: 3,
            request: "q".into(),
            items: vec![Question {
                id: "pick".into(),
                header: None,
                question: "Which one?".into(),
                detail: None,
                options: vec![("Alpha".into(), None), ("Beta".into(), None)],
                multi,
                plan_review: false,
            }],
        }));
        self.draw();
    }

    fn question(&mut self, multi: bool) {
        self.question_pending(multi);
        assert!(self.app.decision_input_idle());
        self.draw();
    }
}

fn event(kind: MouseEventKind, x: u16, y: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    }
}

// Permissions and questions.

#[test]
fn a_permission_click_counts_only_once_the_panel_has_been_in_place() {
    let mut ui = Ui::new(80, 24);
    ui.approval(1, "ls");
    let yes = ui.find("Yes");
    ui.wait(199);
    assert_eq!(ui.click_at(yes), None, "one millisecond early");
    assert!(ui.app.approval_active());
    ui.wait(1);
    assert!(ui.click_at(yes).is_some());
    assert!(!ui.app.approval_active());
}

#[test]
fn a_press_before_the_guard_ends_cannot_answer_on_a_late_release() {
    let mut ui = Ui::new(80, 24);
    ui.approval(1, "ls");
    let (x, y) = ui.find("Yes");
    ui.app.mouse_down_at(x, y, ui.now);
    ui.wait(1_000);
    assert_eq!(ui.app.mouse_up_at(x, y, ui.now), None);
    assert!(ui.app.approval_active());
}

#[test]
fn a_double_click_cannot_answer_the_next_permission_too() {
    let mut ui = Ui::new(80, 24);
    ui.approval(1, "ls");
    ui.app.apply(Update::Approval(Approval {
        ticket: 2,
        tool: "bash".into(),
        call: Some("call-1".into()),
        reason: None,
        child_session: None,
        arguments: None,
    }));
    ui.wait(1_000);
    let yes = ui.find("Yes");
    assert!(ui.click_at(yes).is_some());
    assert!(ui.app.approval_active(), "the next request is up");
    ui.app.decision_input_idle();
    ui.wait(100);
    assert_eq!(ui.click_at(yes), None, "second half of the double click");
    assert!(ui.app.approval_active());
    ui.wait(1_000);
    assert!(ui.click_at(ui.find("No")).is_some());
    assert!(!ui.app.approval_active());
}

#[test]
fn a_panel_that_moves_or_is_replaced_starts_the_wait_again() {
    let mut ui = Ui::new(80, 24);
    ui.approval(1, "ls");
    ui.wait(1_000);
    ui.size = (80, 20);
    ui.draw();
    let yes = ui.find("Yes");
    ui.wait(150);
    assert_eq!(ui.click_at(yes), None, "just resized");
    ui.wait(400);
    let (x, y) = ui.find("Yes");
    // Pressed on one request, released on another.
    ui.app.mouse_down_at(x, y, ui.now);
    ui.app.apply(Update::ApprovalSettled { ticket: 1 });
    ui.approval(2, "rm -rf important");
    assert_eq!(ui.app.mouse_up_at(x, y, ui.now), None);
    assert!(ui.app.approval_active());
}

#[test]
fn dragging_from_yes_to_no_answers_nothing() {
    let mut ui = Ui::new(80, 24);
    ui.approval(1, "ls");
    let (yes, no) = (ui.find("Yes"), ui.find("No"));
    ui.drag(yes, no);
    assert!(ui.app.approval_active());
}

#[test]
fn a_wrapped_command_copies_as_the_one_line_it_is() {
    let command = "printf '%s' alpha beta gamma delta epsilon zeta eta theta iota kappa lambda";
    let mut ui = Ui::new(48, 24);
    ui.approval(1, command);
    let from = ui.find("printf");
    let (x, y) = ui.find("lambda");
    assert!(y > from.1, "the command must wrap:\n{}", ui.text());
    assert_eq!(
        ui.drag(from, (x + 5, y)),
        Some(Effect::Copy(command.into()))
    );
    assert!(ui.app.approval_active());
}

#[test]
fn clicking_an_option_answers_and_a_multiple_choice_toggles() {
    let mut ui = Ui::new(80, 24);
    ui.question(false);
    assert!(ui.click("Beta").is_some());
    let mut ui = Ui::new(80, 24);
    ui.question(true);
    let before = ui.draw();
    assert_eq!(ui.click("Beta"), None);
    assert_ne!(ui.text(), before, "Beta is ticked");
    assert_eq!(ui.click("Beta"), None);
    assert!(!ui.app.interactions.is_empty());
}

#[test]
fn a_question_click_cannot_answer_before_the_panel_is_armed() {
    let mut ui = Ui::new(80, 24);
    ui.question_pending(false);
    let beta = ui.find("Beta");
    ui.wait(1_000);
    assert_eq!(ui.click_at(beta), None);
    assert!(ui.app.decision_waiting_for_idle());
    assert_eq!(ui.app.interactions.len(), 1);
    assert!(ui.app.decision_input_idle());
    ui.wait(1_000);
    assert!(ui.click_at(beta).is_some());
    assert!(ui.app.interactions.is_empty());
}

// Lists.

#[test]
fn every_picker_row_is_clickable_where_it_is_drawn_at_any_size() {
    for (width, height) in [(120, 40), (80, 24), (44, 14), (30, 10)] {
        let mut ui = Ui::new(width, height);
        ui.run("/thinking");
        assert!(matches!(ui.app.modal, Some(Modal::Picker { .. })));
        ui.click("full");
        assert!(ui.app.modal.is_none(), "{width}x{height}:\n{}", ui.text());
        let saved = ui.app.take_unsaved_preferences().unwrap();
        assert_eq!(saved["thinking"], "full", "{width}x{height}");
    }
}

#[test]
fn a_filtered_list_acts_on_the_row_shown_not_the_one_that_was_there() {
    let mut ui = Ui::new(80, 24);
    ui.run("/thinking");
    ui.type_text("hidden");
    // The search field also says "hidden", and is not a row.
    let y = (0..24).find(|y| ui.row(*y).0.contains('▌')).unwrap();
    ui.wait(1_000);
    ui.click_at((40, y));
    let saved = ui.app.take_unsaved_preferences().unwrap();
    assert_eq!(saved["thinking"], "hidden");
}

#[test]
fn clicking_outside_a_dialog_does_nothing_and_its_hint_closes_it() {
    let mut ui = Ui::new(100, 30);
    ui.app.draft.set("");
    ui.run("/settings");
    ui.wait(1_000);
    for at in [(0, 0), (99, 29), (50, 0)] {
        assert_eq!(ui.click_at(at), None);
        assert!(ui.app.modal.is_some(), "{at:?}");
        ui.wait(1_000);
    }
    ui.click("esc close");
    assert!(ui.app.modal.is_none(), "{}", ui.text());
}

#[test]
fn a_row_that_changes_under_the_press_is_not_clicked() {
    let mut mouse = Mouse::default();
    let mut buffer = Buffer::empty(Rect::new(0, 0, 10, 2));
    let now = Instant::now();
    let mut show = |mouse: &mut Mouse, name: &str| {
        begin();
        row(Rect::new(0, 0, 10, 1), 0, name);
        mouse.present(take(), &mut buffer);
    };
    show(&mut mouse, "alpha");
    assert!(mouse.down(2, 0, now));
    show(&mut mouse, "beta");
    assert_eq!(mouse.up(2, 0, now), None);
    // A hand that slips one cell still clicks; two cells is a drag.
    let later = now + Duration::from_secs(1);
    mouse.down(2, 0, later);
    assert!(mouse.dragged(3, 0));
    assert!(mouse.up(3, 0, later).is_some());
    let later = later + Duration::from_secs(1);
    mouse.down(2, 0, later);
    assert!(!mouse.dragged(4, 0));
    assert_eq!(mouse.up(2, 0, later), None, "back again is still a drag");
}

#[test]
fn the_slash_menu_scrolls_and_runs_the_clicked_command() {
    let mut ui = Ui::new(80, 24);
    ui.type_text("/");
    let first = ui.app.popup;
    let row = ui.find("/model");
    ui.app.wheel(row.0, row.1, true, ui.now);
    ui.draw();
    assert_eq!(ui.app.popup, first + 1, "{}", ui.text());
    ui.app.draft.set("");
    ui.type_text("/thin");
    ui.click("/thinking");
    assert!(ui.app.modal.is_some(), "{}", ui.text());
}

#[test]
fn hovering_never_moves_what_enter_does() {
    theme::with_test_palette("tide", || {
        let mut ui = Ui::new(80, 24);
        ui.run("/thinking");
        let marker = |ui: &Ui| (0..24).find(|y| ui.row(*y).0.contains('▌'));
        let selected = marker(&ui);
        let (x, y) = ui.find("hidden");
        let plain = ui.buffer[(x, y)].clone();
        assert!(ui.app.mouse.moved(x, y));
        assert!(!ui.app.mouse.moved(x + 1, y), "the same row: no redraw");
        ui.draw();
        assert_eq!(marker(&ui), selected);
        assert_ne!(ui.buffer[(x, y)].bg, plain.bg, "highlighted");
        ui.key(KeyCode::Down);
        ui.draw();
        assert!(ui.app.mouse.pointer.is_none(), "keys take over");
    });
}

// Title and footer.

#[test]
fn title_and_footer_items_open_their_screens_and_keep_the_draft() {
    let ready = || {
        let mut ui = Ui::new(120, 30);
        ui.app.apply(Update::Bridge(true));
        ui.app.permission = "workspace-write".into();
        ui.app.effort = Some("high".into());
        ui.type_text("unsent words");
        ui.draw();
        ui
    };
    for item in ["fixture/fixture · ", "high ╮", "workspace-write"] {
        let mut ui = ready();
        let effect = ui.click(item);
        assert!(
            effect.is_some() || ui.app.modal.is_some(),
            "{item} did nothing:\n{}",
            ui.text()
        );
        assert_eq!(ui.app.draft.text(), "unsent words", "{item}");
    }
    let mut ui = ready();
    assert_eq!(ui.click("~/work"), None);
    assert!(ui.app.modal.is_none(), "the directory opens nothing");
}

#[test]
fn a_permission_chosen_from_the_footer_leaves_the_draft_alone() {
    let mut ui = Ui::new(120, 30);
    ui.app.apply(Update::Bridge(true));
    ui.app.permission = "workspace-write".into();
    ui.type_text("unsent words");
    let effect = ui.click("workspace-write");
    assert!(matches!(effect, Some(Effect::Control(_))), "{effect:?}");
    assert_eq!(ui.app.draft.text(), "unsent words");
}

#[test]
fn the_background_is_not_clickable_behind_a_dialog() {
    let mut ui = Ui::new(120, 30);
    ui.app.permission = "workspace-write".into();
    ui.draw();
    let at = ui.find("workspace-write");
    ui.run("/settings");
    ui.wait(1_000);
    assert_eq!(ui.click_at(at), None);
    assert!(matches!(ui.app.modal, Some(Modal::Settings(_))));
}

// Transcript and composer.

#[test]
fn links_open_by_click_and_still_copy_by_drag() {
    let mut ui = Ui::new(60, 24);
    ui.app.apply(Update::Reply(
        "漢字 see https://example.com/docs, or [the guide](https://example.com/guide).".into(),
    ));
    ui.draw();
    assert_eq!(
        ui.click("https://example.com/docs"),
        Some(Effect::OpenLink("https://example.com/docs".into()))
    );
    assert_eq!(
        ui.click("guide"),
        Some(Effect::OpenLink("https://example.com/guide".into()))
    );
    let (x, y) = ui.find("https://example.com/docs");
    assert_eq!(
        ui.drag((x, y), (x + 5, y)),
        Some(Effect::Copy("https".into()))
    );
    assert_eq!(ui.click("see"), None);
}

#[test]
fn the_more_lines_row_returns_to_the_live_end() {
    let mut ui = Ui::new(80, 20);
    let reply: String = (0..80).map(|n| format!("line-{n:02}\n\n")).collect();
    ui.app.apply(Update::Reply(reply));
    ui.draw();
    for _ in 0..5 {
        ui.wheel("line-", false);
    }
    assert!(ui.app.viewport.showing_history());
    ui.click("more lines");
    ui.wait(1_000);
    assert!(!ui.app.viewport.showing_history(), "{}", ui.text());
}

#[test]
fn a_composer_click_places_the_caret_between_wide_characters() {
    let mut ui = Ui::new(60, 18);
    ui.type_text("漢字 word");
    let (x, y) = ui.find("字");
    ui.wait(1_000);
    ui.click_at((x, y));
    ui.type_text("-");
    assert_eq!(ui.app.draft.text(), "漢-字 word");
    // Past the end of the text is its end.
    ui.wait(1_000);
    ui.click_at((x + 20, y));
    ui.type_text("!");
    assert_eq!(ui.app.draft.text(), "漢-字 word!");
}

#[test]
fn the_wheel_scrolls_a_long_draft_under_the_pointer_and_typing_returns() {
    let mut ui = Ui::new(60, 30);
    let reply: String = (0..80).map(|n| format!("line-{n:02}\n\n")).collect();
    ui.app.apply(Update::Reply(reply));
    let draft: Vec<_> = (0..20).map(|n| format!("draft-{n:02}")).collect();
    ui.app.draft.set(&draft.join("\n"));
    let text = ui.draw();
    assert!(text.contains("draft-19") && !text.contains("draft-05"));
    let transcript = ui.app.viewport.displayed_top();
    for _ in 0..30 {
        ui.wheel("draft-", false);
    }
    assert!(ui.text().contains("draft-00"), "{}", ui.text());
    assert_eq!(
        ui.app.viewport.displayed_top(),
        transcript,
        "the edge does not pass the wheel on"
    );
    ui.type_text("!");
    assert!(ui.text().contains("draft-19!"), "{}", ui.text());
    ui.wheel("line-", false);
    assert!(ui.app.viewport.displayed_top() < transcript);
    // A draft that fits leaves the wheel to the transcript.
    ui.app.draft.set("short");
    ui.draw();
    let before = ui.app.viewport.displayed_top();
    ui.wheel("short", false);
    assert!(ui.app.viewport.displayed_top() < before);
}

// Modes and settings.

#[test]
fn each_mode_takes_only_its_own_reports() {
    let mut ui = Ui::new(80, 24);
    let reply: String = (0..80).map(|n| format!("line-{n:02}\n\n")).collect();
    ui.app.apply(Update::Reply(reply));
    ui.draw();
    let press = event(MouseEventKind::Down(MouseButton::Left), 5, 5);
    let wheel = event(MouseEventKind::ScrollUp, 5, 5);
    for (mode, takes_press, takes_wheel) in [
        (Mode::On, true, true),
        (Mode::Scroll, false, true),
        (Mode::Off, false, false),
    ] {
        ui.app.mouse.mode = mode;
        assert_eq!(
            ui.app.mouse_event(press, ui.now).is_some(),
            takes_press,
            "{mode:?}"
        );
        ui.app.cancel_selection();
        assert_eq!(
            ui.app.mouse_event(wheel, ui.now).is_some(),
            takes_wheel,
            "{mode:?}"
        );
    }
}

#[test]
fn interface_settings_work_before_harness_answers_and_are_saved() {
    let mut ui = Ui::new(100, 30);
    ui.run("/settings");
    let text = ui.draw();
    assert!(text.contains("Reading settings from Harness"), "{text}");
    // Enter while loading must not reach a setting nobody chose.
    assert_eq!(ui.key(KeyCode::Enter), None);
    assert_eq!(ui.app.take_unsaved_preferences(), None);
    ui.click("Scroll speed");
    assert_eq!(ui.app.viewport.wheel_rows, 2);
    assert!(ui.text().contains("2 rows"), "{}", ui.text());
    ui.click("Mouse");
    assert_eq!(ui.app.mouse.mode, Mode::Scroll);
    let saved = serde_json::Value::Object(ui.app.take_unsaved_preferences().unwrap());
    assert_eq!(
        saved,
        serde_json::json!({"mouse": "scroll", "scroll_rows": 2})
    );
    let mut next = Ui::new(80, 24);
    next.app.apply_preferences(&saved);
    assert_eq!(next.app.mouse.mode, Mode::Scroll);
    assert_eq!(next.app.viewport.wheel_rows, 2);
}

#[test]
fn welcome_whale_can_be_disabled_and_enabled_across_launches() {
    let mut ui = Ui::new(100, 30);
    ui.run("/settings");
    assert!(ui.draw().contains("Welcome whale  ‹ On ›"));
    ui.click("Welcome whale");
    let saved = serde_json::Value::Object(ui.app.take_unsaved_preferences().unwrap());
    assert_eq!(saved, serde_json::json!({"whale": false}));

    let mut next = Ui::new(80, 24);
    next.app.apply_preferences(&saved);
    next.run("/settings");
    assert!(next.draw().contains("Welcome whale  ‹ Off ›"));
    next.click("Welcome whale");
    assert!(next.app.whale_enabled);
    assert_eq!(next.app.take_unsaved_preferences().unwrap()["whale"], true);
}

#[test]
fn enabling_the_whale_replays_it_when_settings_close() {
    use crate::whale::Whale;
    theme::with_test_palette("tide", || {
        let mut ui = Ui::new(100, 34);
        let whale = |text: &str| text.chars().any(|c| ('\u{2801}'..='\u{28ff}').contains(&c));
        ui.run("/settings");
        ui.click("Welcome whale");
        ui.click("Welcome whale");
        // However long the menu stays open, no part of the breach is lost.
        ui.wait(60_000);
        assert!(matches!(ui.app.whale, Whale::Waiting));
        ui.app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(ui.app.modal.is_none());
        ui.draw();
        assert!(matches!(ui.app.whale, Whale::Playing(at) if at == ui.now));
        ui.wait(1_700);
        assert!(whale(&ui.text()), "{}", ui.text());
        ui.wait(4_000);
        assert!(!whale(&ui.text()), "{}", ui.text());
    });
}

#[test]
fn hints_offer_single_keys_but_never_stop_a_job() {
    let key = |name| hint_key(name).map(|key| (key.code, key.modifiers));
    assert_eq!(key("esc"), Some((KeyCode::Esc, KeyModifiers::NONE)));
    assert_eq!(key("esc/q"), Some((KeyCode::Esc, KeyModifiers::NONE)));
    assert_eq!(
        key("ctrl+s"),
        Some((KeyCode::Char('s'), KeyModifiers::CONTROL))
    );
    assert_eq!(key("f5"), Some((KeyCode::F(5), KeyModifiers::NONE)));
    for name in ["k", "↑↓", "pgup/pgdn", "required", "tokens", "f", "", "←→"] {
        assert_eq!(key(name), None, "{name}");
    }
    assert_eq!(hint_key("enter").unwrap().kind, KeyEventKind::Press);
}

#[test]
fn a_frame_that_never_reached_the_terminal_cannot_be_clicked() {
    let mut ui = Ui::new(80, 24);
    ui.approval(1, "ls");
    ui.wait(1_000);
    let (x, y) = ui.find("Yes");
    ui.app.mouse.forget();
    ui.app.mouse_down_at(x, y, ui.now);
    assert_eq!(ui.app.mouse_up_at(x, y, ui.now), None);
    assert!(ui.app.approval_active());
}

#[test]
fn dragging_in_a_dialog_copies_what_it_shows_and_nothing_else() {
    let mut ui = Ui::new(100, 30);
    ui.run("/settings");
    let (x, y) = ui.find("Reading settings");
    assert_eq!(
        ui.drag((x, y), (x + 6, y)),
        Some(Effect::Copy("Reading".into()))
    );
    // Past the dialog's edge the selection stays inside it.
    let Some(Effect::Copy(text)) = ui.drag((x, y), (99, y)) else {
        panic!("nothing copied");
    };
    assert_eq!(text, "Reading settings from Harness…");
    assert!(ui.app.modal.is_some());
}

fn long_command() -> String {
    let lines: Vec<_> = (0..40).map(|n| format!("echo step-{n:02}")).collect();
    lines.join("\n")
}

#[test]
fn scrolling_the_command_starts_the_wait_again() {
    let mut ui = Ui::new(80, 24);
    ui.approval(1, &long_command());
    ui.wait(300);
    let yes = ui.find("Yes");
    let before = ui.text();
    ui.app.wheel(yes.0, yes.1, true, ui.now);
    ui.draw();
    assert_ne!(ui.text(), before);
    assert_eq!(ui.find("Yes"), yes, "only the command moved");
    assert_eq!(ui.click_at(yes), None, "at once");
    ui.wait(199);
    assert_eq!(ui.click_at(yes), None, "one millisecond early");
    // Hovering is decoration and restarts nothing.
    let no = ui.find("No");
    assert!(ui.app.mouse.moved(no.0, no.1));
    ui.wait(1);
    assert!(ui.click_at(yes).is_some());
}

#[test]
fn a_press_does_not_outlive_the_command_it_was_aimed_at() {
    let mut ui = Ui::new(80, 24);
    ui.approval(1, &long_command());
    ui.wait(300);
    let (x, y) = ui.find("Yes");
    ui.app.mouse_down_at(x, y, ui.now);
    let before = ui.draw();
    ui.app.wheel(x, y, true, ui.now);
    // Not the held selection's snapshot of the old view.
    assert_ne!(ui.draw(), before, "the command in force is on screen");
    ui.wait(1_000);
    assert_eq!(ui.app.mouse_up_at(x, y, ui.now), None);
    assert!(ui.app.approval_active());
}

#[test]
fn ticking_answers_quickly_is_not_a_new_question() {
    let mut ui = Ui::new(80, 24);
    ui.question(true);
    ui.wait(300);
    let (alpha, beta) = (ui.find("Alpha"), ui.find("Beta"));
    // Clear of the double-click distance: the rows are adjacent.
    let beta = (beta.0 + 20, beta.1);
    let before = ui.text();
    ui.click_at(alpha);
    let one = ui.text();
    assert_ne!(one, before);
    ui.wait(50);
    ui.click_at(beta);
    assert_ne!(ui.text(), one, "the second tick counts too");
}

/// A page full of links, and the URL on each row it shows.
fn linked(ui: &mut Ui) -> Vec<((u16, u16), String)> {
    let reply: String = (0..40)
        .map(|n| format!("https://example.com/{n:02}\n\n"))
        .collect();
    ui.app.apply(Update::Reply(reply));
    ui.draw();
    (0..ui.size.1)
        .filter_map(|y| {
            let (text, columns) = ui.row(y);
            let at = text.find("https://")?;
            Some(((columns[at], y), text[at..at + 22].to_owned()))
        })
        .collect()
}

#[test]
fn links_under_help_and_completions_open_only_once_uncovered() {
    for (width, height) in [(80, 24), (80, 9), (30, 12)] {
        for (open, close) in [('?', KeyCode::Esc), ('/', KeyCode::Backspace)] {
            let covered = || {
                let mut ui = Ui::new(width, height);
                let links = linked(&mut ui);
                ui.type_text(&open.to_string());
                ui.wait(1_000);
                (ui, links)
            };
            let (mut ui, links) = covered();
            let hidden = links
                .iter()
                .filter(|((_, y), url)| !ui.row(*y).0.contains(url.as_str()))
                .count();
            assert!(hidden > 0, "{open} covers no link at {width}x{height}");
            // The borders, the padding and the rows themselves.
            for ((left, y), _) in &links {
                for x in [0, 1, *left, left + 10, width - 1] {
                    let (mut ui, _) = covered();
                    let effect = ui.click_at((x, *y));
                    assert!(
                        !matches!(effect, Some(Effect::OpenLink(_))),
                        "{open} {width}x{height} at {x},{y}"
                    );
                }
            }
            ui.key(close);
            ui.wait(1_000);
            for (at, url) in links {
                assert_eq!(ui.click_at(at), Some(Effect::OpenLink(url)), "{open}");
                ui.wait(1_000);
            }
        }
    }
}

#[test]
fn background_items_do_not_act_while_a_menu_or_panel_is_open() {
    for open in ["/", "?", "/usage"] {
        let mut ui = Ui::new(120, 30);
        ui.app.permission = "workspace-write".into();
        ui.draw();
        let items = [ui.find("workspace-write"), ui.find("fixture/fixture ")];
        ui.type_text(open);
        if open.len() > 1 {
            ui.key(KeyCode::Enter);
            ui.draw();
            assert!(matches!(ui.app.modal, Some(Modal::Inspection(_))));
        }
        let before = ui.text();
        for at in items {
            ui.wait(1_000);
            assert_eq!(ui.click_at(at), None, "{open}");
            assert_eq!(ui.text(), before, "{open}");
        }
    }
}

#[test]
fn links_behind_a_permission_or_question_open_only_once_it_is_gone() {
    for permission in [true, false] {
        let mut ui = Ui::new(80, 24);
        linked(&mut ui);
        if permission {
            ui.approval(1, "ls");
        } else {
            ui.question(false);
        }
        assert_eq!(ui.click("https://example.com/"), None);
        assert!(!ui.app.interactions.is_empty());
        if permission {
            ui.app.apply(Update::ApprovalSettled { ticket: 1 });
        } else {
            ui.app.apply(Update::QuestionsWithdrawn {
                request: "q".into(),
            });
        }
        ui.wait(1_000);
        assert!(matches!(
            ui.click("https://example.com/"),
            Some(Effect::OpenLink(_))
        ));
    }
}
