use super::*;
use crate::tokens::CATCH_UP;
use crate::viewport::{ESCAPE_GUARD, GLIDE};
use crate::{
    transcript::{Display, Info, Thinking},
    transport::Update,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use std::time::Duration;

fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render(app, frame)).unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol().to_owned())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_no_unsafe_frame(text: &str) {
    for ch in text.chars().filter(|ch| *ch != '\n') {
        assert!(
            !crate::display::is_terminal_control(ch),
            "unsafe U+{:04X} reached the frame: {text}",
            ch as u32
        );
    }
}

#[test]
fn slash_menu_is_a_framed_list_above_the_composer() {
    let mut app = app();
    for ch in "/re".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let text = screen(&mut app, 100, 24);
    let rows: Vec<_> = text.lines().collect();
    let composer = rows.iter().rposition(|row| row.starts_with('╭')).unwrap();
    let above = rows[..composer]
        .iter()
        .rev()
        .find(|row| !row.trim().is_empty())
        .unwrap();
    assert!(above.trim_start().starts_with('╰'), "{text}");
    assert!(text.contains("╭ Commands"), "{text}");
    assert!(text.contains("▌ /reasoning"), "{text}");
}

fn app() -> App {
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~/work".into(),
        session: "s1".into(),
    });
    app.apply(Update::Ready);
    app
}

fn plan_review(detail: String) -> Update {
    use crate::transport::{Question, Questions};
    Update::Questions(Questions {
        ticket: 7,
        request: "plan".into(),
        items: vec![Question {
            id: "plan-review".into(),
            header: Some("Plan review".into()),
            question: "Approve this plan?".into(),
            detail: Some(detail),
            options: vec![("Approve".into(), None), ("Keep planning".into(), None)],
            multi: false,
            plan_review: true,
        }],
    })
}

#[test]
fn collapsed_paste_renders_summary_without_exposing_payload() {
    let mut app = app();
    app.draft.paste_collapsed("secret\nsecond line");
    let text = screen(&mut app, 80, 20);
    assert!(text.contains("[Pasted text 1: 2 lines]"), "{text}");
    assert!(
        !text.contains("secret") && !text.contains("second line"),
        "{text}"
    );
    assert!(text.contains("Ctrl+P edit paste"), "{text}");
    screen(&mut app, 20, 8);
}

#[test]
fn footer_drops_the_newline_hint_but_keeps_shift_enter_and_help() {
    let mut app = app();
    app.apply(Update::Usage {
        input: 1_200,
        output: 3_400,
        prompt_tokens: None,
        route: None,
    });
    for width in [34, 50, 60, 80, 120] {
        let text = screen(&mut app, width, 20);
        assert!(!text.contains("Shift+Enter newline"), "{width}: {text}");
    }
    // The reclaimed columns let the cwd and usage tokens stay in the
    // footer instead of being dropped behind the old hint. Output keeps
    // exact digits while they are no wider than the compact form.
    let footer = screen(&mut app, 60, 20);
    let footer = footer.lines().last().unwrap();
    assert!(footer.contains("↑1.2k ↓3400"), "{footer}");
    assert!(footer.contains("~/work"), "{footer}");
    assert!(footer.contains("Enter send") && footer.contains("? shortcuts"));

    // The shortcut remains functional and discoverable in help.
    app.draft.clear();
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    assert_eq!(app.draft.text(), "\n");
    app.draft.clear();
    app.key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    let help = screen(&mut app, 120, 24);
    assert!(help.contains("shift+enter"), "{help}");
    assert!(help.contains("new line"), "{help}");
}

#[test]
fn idle_screen_shows_header_composer_and_footer() {
    let mut app = app();
    let text = screen(&mut app, 60, 30);
    assert!(text.contains("›_ dshrs"), "{text}");
    assert!(text.contains("fixture/fixture"));
    assert!(text.contains("› Type a message · / menu"), "{text}");
    assert!(text.contains("? shortcuts") && text.contains("● ready"));
    assert!(text.contains("╭") && !text.contains(" ask "));

    let narrow = screen(&mut app, 24, 12);
    assert!(narrow.contains("› Type a message"), "{narrow}");
    assert!(!narrow.contains(" · /"), "{narrow}");
}

fn whale_dots(screen: &str) -> usize {
    screen
        .chars()
        .filter(|ch| ('\u{2801}'..='\u{28ff}').contains(ch))
        .count()
}

#[test]
fn whale_only_decorates_the_empty_page_and_never_owns_rows() {
    use crate::whale::Whale;
    theme::with_test_palette("tide", || {
        let mut app = app();
        let start = Instant::now();
        let peak = start + Duration::from_millis(1700);
        let settled = start + Duration::from_secs(6);
        let baseline = screen_at(&mut app, 80, 24, start);
        let view = app.selection.view();
        let revision = app.transcript.revision();
        app.whale = Whale::Playing(start);
        app.apply_preferences(&serde_json::json!({"whale": false}));
        assert_eq!(activity_frames(&mut app, 80, 24, peak).next, None);
        assert_eq!(screen_at(&mut app, 80, 24, peak), baseline);
        app.apply_preferences(&serde_json::json!({"whale": true}));
        let crest = screen_at(&mut app, 80, 24, peak);
        assert!(whale_dots(&crest) > 100, "{crest}");
        assert!(activity_frames(&mut app, 80, 24, peak).next.is_some());
        for (row, (before, after)) in baseline.lines().zip(crest.lines()).enumerate() {
            if !(2..18).contains(&row) {
                assert_eq!(before, after, "row {row}");
            }
        }
        assert_eq!(app.selection.view(), view);
        assert_eq!(app.transcript.revision(), revision);
        assert_eq!(app.transcript.cells().count(), 1);
        assert_eq!(whale_dots(&screen_at(&mut app, 40, 24, peak)), 0);
        assert_eq!(activity_frames(&mut app, 80, 12, peak).next, None);
        let native = screen_at(&mut app, 96, 34, peak);
        let full = screen_at(&mut app, 200, 64, peak);
        assert!(whale_dots(&full) > whale_dots(&native) * 2);
        assert_eq!(screen_at(&mut app, 80, 24, settled), baseline);
        assert_eq!(whale_dots(&screen_at(&mut app, 200, 64, settled)), 0);
        assert_eq!(activity_frames(&mut app, 80, 24, settled).next, None);
        app.whale = Whale::Still;
        assert_eq!(activity_frames(&mut app, 80, 24, peak).next, None);
        app.draft.set("hello");
        assert!(whale_dots(&screen_at(&mut app, 80, 24, settled)) > 100);
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.admitting);
        assert_eq!(whale_dots(&screen_at(&mut app, 80, 24, settled)), 0);
        app.apply(Update::Accepted);
        // The receipt can precede the first transcript event.
        assert_eq!(whale_dots(&screen_at(&mut app, 80, 24, settled)), 0);
        app.apply(Update::Echo("hello".into()));
        let first = screen_at(&mut app, 80, 24, settled);
        assert!(
            first.contains("hello") && whale_dots(&first) == 0,
            "{first}"
        );
    });
}

#[test]
fn whale_respects_overlays_content_and_resumed_sessions() {
    use crate::whale::Whale;
    theme::with_test_palette("ember", || {
        let mut app = app();
        let start = Instant::now();
        let peak = start + Duration::from_millis(1700);
        app.whale = Whale::Playing(start);
        app.draft.set("/");
        assert_eq!(activity_frames(&mut app, 100, 34, peak).next, None);
        assert_eq!(whale_dots(&screen_at(&mut app, 100, 34, peak)), 0);
        app.draft.set("");
        app.key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
        assert_eq!(activity_frames(&mut app, 100, 34, peak).next, None);
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(whale_dots(&screen_at(&mut app, 100, 34, peak)) > 100);
        app.apply(Update::Notice("Startup warning".into()));
        assert_eq!(activity_frames(&mut app, 100, 34, peak).next, None);
        assert_eq!(whale_dots(&screen_at(&mut app, 100, 34, peak)), 0);
        app.apply(Update::SessionChanged {
            session: "old".into(),
            resumed: true,
        });
        app.apply(Update::Ready);
        assert!(matches!(app.whale, Whale::Hidden));
        assert_eq!(whale_dots(&screen_at(&mut app, 100, 34, peak)), 0);
    });
}

#[test]
fn whale_never_animates_in_plain_or_high_contrast() {
    for palette in ["plain", "contrast"] {
        theme::with_test_palette(palette, || {
            let mut app = app();
            let start = Instant::now();
            let peak = start + Duration::from_millis(1700);
            app.whale = crate::whale::Whale::Playing(start);
            assert_eq!(activity_frames(&mut app, 80, 24, peak).next, None);
            assert_eq!(whale_dots(&screen_at(&mut app, 80, 24, peak)), 0);
        });
    }
}

#[test]
fn delivery_plan_and_attachments_stay_separate_at_both_widths() {
    let mut app = app();
    app.apply(Update::PlanMode(true));
    app.apply(Update::Attached(crate::attachments::Image {
        name: "notes.txt".into(),
        mime: "application/octet-stream",
        bytes: 42,
        data: Default::default(),
        file: Some("{}".into()),
    }));
    app.tick(std::time::Instant::now() + std::time::Duration::from_secs(4));
    for (width, height) in [(80, 24), (34, 10)] {
        let text = screen(&mut app, width, height);
        assert!(text.contains("› Enter to send"), "{text}");
        assert!(
            text.contains("▤ notes.txt") && text.contains("╭ Plan ─") && !text.contains("• Plan"),
            "{text}"
        );
        assert_eq!(text.contains("/detach clears"), width == 80, "{text}");
    }

    app.apply(Update::Running(true));
    app.steer = true;
    for connected in [false, true] {
        // Attachments cannot steer, so Enter queues them even while steering.
        app.apply(Update::Bridge(connected));
        for (width, height) in [(80, 24), (34, 10)] {
            let text = screen(&mut app, width, height);
            assert!(text.contains("› Type a message"), "{text}");
            assert!(text.contains("  Enter queue"), "{text}");
            assert!(text.contains("╭ Plan ─"), "{text}");
            assert!(
                !text.contains("Queue ─") && !text.contains("Steer ─"),
                "{text}"
            );
            assert!(text.contains("▤ notes.txt"), "{text}");
        }
    }
    // Too narrow for the Plan label itself: the footer has it instead.
    let text = screen(&mut app, 28, 10);
    assert!(text.contains("╭ Plan ─"), "{text}");
    let text = screen(&mut app, 22, 10);
    assert!(!text.contains("╭ Plan"), "{text}");
    assert!(text.lines().last().unwrap().contains("Plan"), "{text}");
}

#[test]
fn footer_alone_names_enter_delivery_while_the_composer_stays_neutral() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    for (steer, action) in [(true, "steer"), (false, "queue")] {
        app.steer = steer;
        let text = screen(&mut app, 80, 24);
        assert!(text.contains("› Type a message"), "{text}");
        assert!(text.contains(&format!("  Enter {action}")), "{text}");
        for stale in ["Steer this turn", "Add a follow-up", "╭ Steer", "╭ Queue"] {
            assert!(!text.contains(stale), "{stale}: {text}");
        }
    }
    app.apply(Update::Inbox {
        start: 0,
        removed: 0,
        inserted: vec!["queued prompt".into()],
        canceled: false,
    });
    for steer in [true, false] {
        app.steer = steer;
        let text = screen(&mut app, 80, 24);
        assert!(
            text.contains("› Type a message · ↑ to edit queued"),
            "{text}"
        );
        let narrow = screen(&mut app, 34, 10);
        assert!(narrow.contains("› Type a message"), "{narrow}");
        assert!(!narrow.contains("↑ to edit queued"), "{narrow}");
    }
    app.plan_mode = true;
    app.steer = true;
    let text = screen(&mut app, 80, 24);
    assert!(
        text.contains("╭ Plan ─") && !text.contains("· Steer"),
        "{text}"
    );
    assert!(text.contains("  Enter steer"), "{text}");
}

#[test]
fn staged_count_survives_when_a_chip_does_not_fit() {
    let mut app = app();
    app.staged.push(crate::attachments::Image {
        name: "a-rather-long-screenshot-name.png".into(),
        mime: "image/png",
        bytes: 1024,
        data: Default::default(),
        file: None,
    });
    let text = screen(&mut app, 24, 12);
    assert!(
        text.contains("1 staged") && text.contains("› Enter to send"),
        "{text}"
    );
    assert!(!text.contains("/detach"), "{text}");
}

fn buffer_at(app: &mut App, width: u16, height: u16, now: Instant) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            render_at(app, frame, now);
        })
        .unwrap();
    terminal.backend().buffer().clone()
}

fn composer_top(buffer: &ratatui::buffer::Buffer, height: u16) -> u16 {
    (0..height)
        .find(|y| buffer[(0, *y)].symbol() == "╭")
        .unwrap_or_else(|| panic!("no composer in {:?}", buffer))
}

#[test]
fn an_effort_change_in_flight_leaves_the_composer_and_footer_alone() {
    // Compares colours, which parallel tests change.
    theme::with_test_palette("tide", || {
        let mut app = app();
        let now = Instant::now();
        let idle = buffer_at(&mut app, 80, 20, now);
        app.effort_change = true;
        app.apply(Update::ModelChange(ModelChange::Pending));
        assert_eq!(buffer_at(&mut app, 80, 20, now), idle);

        // A model switch still says so.
        app.apply(Update::ModelChange(ModelChange::Stable));
        app.apply(Update::ModelChange(ModelChange::Pending));
        assert_ne!(buffer_at(&mut app, 80, 20, now), idle);
    });
}

#[test]
fn confirmed_reasoning_flashes_the_composer_accent_then_restores() {
    crate::theme::with_test_palette("tide", || {
        let mut app = app();
        let now = Instant::now();
        let normal = buffer_at(&mut app, 60, 20, now);
        let top = composer_top(&normal, 20);
        let normal_fg = normal[(0, top)].style().fg;
        assert_ne!(normal_fg, crate::theme::get().accent().fg);

        app.reasoning_flash = Some(now);
        let flashed = buffer_at(&mut app, 60, 20, now);
        assert_eq!(
            flashed[(0, top)].style().fg,
            crate::theme::get().accent().fg,
            "confirmed change tints the composer border"
        );

        app.tick(now + Duration::from_millis(1001));
        let restored = buffer_at(&mut app, 60, 20, now + Duration::from_millis(1001));
        assert_eq!(restored[(0, top)].style().fg, normal_fg);
    });
}

/// Reads an occupancy sample through the `/context` Dashboard.
fn sample_context(app: &mut App, projected: u64, window: u64) {
    use crate::app::Effect;
    use crate::transport::Control;
    app.apply(Update::Bridge(true));
    for ch in "/context".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_eq!(
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        None,
        "the picker must be local"
    );
    app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    let Some(Effect::Control(Control::SessionInfo { request_id, .. })) =
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("Dashboard did not request session info");
    };
    app.apply(Update::SessionInfo {
        request_id,
        result: Ok(Box::new(crate::transport::SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(projected),
            context_window: Some(window),
            // A zero projection counts only when a prompt sample anchors it.
            measured: Some(projected.max(1)),
            ..crate::transport::SessionInfo::default()
        })),
    });
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.modal.is_none());
}

#[test]
fn context_meter_is_full_on_wide_footers_compact_on_narrow() {
    let mut app = app();
    sample_context(&mut app, 709_000, 1_000_000);

    let wide = screen(&mut app, 100, 20);
    let footer = wide.lines().last().unwrap();
    assert!(footer.contains("709.0k of 1.00M (70%)"), "{footer}");
    assert!(footer.contains('━'), "{footer}");

    let compact = screen(&mut app, 80, 20);
    let footer = compact.lines().last().unwrap();
    assert!(footer.contains("ctx ~70%"), "{footer}");
    assert!(!footer.contains("709.0k"), "{footer}");
    let boundary = screen(&mut app, 60, 20);
    assert!(
        boundary.lines().last().unwrap().contains("ctx ~70%"),
        "{boundary}"
    );

    let narrow = screen(&mut app, 59, 20);
    let footer = narrow.lines().last().unwrap();
    assert!(!footer.contains("ctx ~"), "{footer}");
    assert!(footer.contains("ready"), "{footer}");

    // The dashboard is a read-only modal; Esc leaves the draft alone.
    app.draft.set("keep");
    app.modal = Some(crate::modal::Modal::Context {
        agent_request_id: None,
        view: crate::modal::ContextView::headline("Estimate", "709.0k of 1.00M (70%)").push(
            crate::modal::ContextRow::labeled("Approximate composition", "system 1.2k"),
        ),
        scroll: 0,
        page: 1,
    });
    let dashboard = screen(&mut app, 80, 20);
    assert!(dashboard.contains("Context"), "{dashboard}");
    assert!(dashboard.contains("709.0k of 1.00M"), "{dashboard}");
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.modal.is_none());
    assert_eq!(app.draft.text(), "keep");
}

#[test]
fn cache_rate_sits_between_directory_and_tokens_and_precedes_context() {
    use crate::transport::SessionUsage;

    let mut app = app();
    sample_context(&mut app, 407_000, 1_000_000);
    app.permission = "ask".into();
    app.info.cwd = "~/work".into();
    app.apply(Update::Usage {
        input: 1_200,
        output: 1_234,
        prompt_tokens: None,
        route: None,
    });
    app.advance_tokens(Instant::now() + CATCH_UP);
    app.set_cache_sample(Some(SessionUsage {
        uncached_input: 4,
        cache_read: 996,
        cache_write: 0,
        output: 0,
    }));

    let text = screen(&mut app, 140, 20);
    let footer = text.lines().last().unwrap();
    let cwd = footer.find("~/work").expect(footer);
    let cache = footer.find("CH99.6%").expect(footer);
    let tokens = footer.find("↑1.2k").expect(footer);
    let context = footer.find('━').expect(footer);
    assert!(
        cwd < cache && cache < tokens && tokens < context,
        "expected cwd < CH < tokens < context: {footer}"
    );
    assert!(footer.contains("↓1234"), "{footer}");

    let mut cache_dropped_before_tokens = false;
    for width in 40..=140 {
        let text = screen(&mut app, width, 20);
        let footer = text.lines().last().unwrap();
        let has_cache = footer.contains("CH99.6%");
        let has_tokens = footer.contains("↑1.2k");
        assert!(
            !(has_cache && !has_tokens),
            "cache outranked tokens at {width}: {footer}"
        );
        if has_cache {
            assert!(
                footer.find("CH99.6%").unwrap() < footer.find("↑1.2k").unwrap(),
                "{width}: {footer}"
            );
        }
        if !has_cache && has_tokens {
            cache_dropped_before_tokens = true;
        }
    }
    assert!(
        cache_dropped_before_tokens,
        "the footer never dropped cache while keeping tokens"
    );

    // No reported cache activity is hidden; real writes and exact full
    // hits keep their distinct text forms.
    app.set_cache_sample(Some(SessionUsage {
        uncached_input: 1_000,
        cache_read: 0,
        cache_write: 0,
        output: 0,
    }));
    let footer = screen(&mut app, 140, 20).lines().last().unwrap().to_owned();
    assert!(!footer.contains("CH"), "{footer}");
    app.set_cache_sample(Some(SessionUsage {
        uncached_input: 0,
        cache_read: 0,
        cache_write: 100,
        output: 0,
    }));
    let footer = screen(&mut app, 140, 20).lines().last().unwrap().to_owned();
    assert!(footer.contains("CH0.0%"), "{footer}");
    app.set_cache_sample(Some(SessionUsage {
        uncached_input: 0,
        cache_read: 1_000,
        cache_write: 0,
        output: 0,
    }));
    let footer = screen(&mut app, 140, 20).lines().last().unwrap().to_owned();
    assert!(footer.contains("CH100%"), "{footer}");
    app.set_cache_meter(false);
    let footer = screen(&mut app, 140, 20).lines().last().unwrap().to_owned();
    assert!(!footer.contains("CH"), "{footer}");
}

/// The context form a footer row shows, narrowest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Context {
    Hidden,
    Compact,
    Meter(usize),
}

/// The footer row's cells and whether its output counter requests frames.
fn footer_at(app: &mut App, width: u16, now: Instant) -> (Vec<String>, bool) {
    let mut terminal = Terminal::new(TestBackend::new(width, 20)).unwrap();
    let mut activity = ActivityFrames::default();
    terminal
        .draw(|frame| activity = render_at(app, frame, now))
        .unwrap();
    let buffer = terminal.backend().buffer();
    let cells = (0..width)
        .map(|x| buffer[(x, 19)].symbol().to_owned())
        .collect();
    (cells, activity.tokens)
}

/// Classifies the footer's context form from buffer cells, checking that
/// it ends two blank cells before the edge, that a graphical meter is
/// filled from the left and keeps two blank cells before its label, and
/// that the label is whole.
fn footer_context(cells: &[String], used: u64, window: u64, label: &str) -> Context {
    let width = cells.len();
    let row = cells.concat();
    let percent = u128::from(used) * 100 / u128::from(window);
    let glyph = |cell: &String| cell == "━" || cell == "─";
    let context = cells.iter().position(glyph);
    if context.is_some() || row.contains("ctx ~") {
        assert!(cells[width - 2..].iter().all(|cell| cell == " "), "{row}");
    }
    if let Some(first) = context {
        let segments = cells[first..].iter().take_while(|cell| glyph(cell)).count();
        let filled = ((used as f64 / window as f64) * segments as f64).ceil() as usize;
        let filled = filled.min(segments);
        let expected = "━".repeat(filled) + &"─".repeat(segments - filled);
        assert_eq!(cells[first..first + segments].concat(), expected, "{row}");
        assert_eq!(cells[first - 1], " ", "{row}");
        let after = first + segments;
        assert_eq!(cells[after..after + 2], [" ", " "], "{row}");
        assert_ne!(cells[after + 2], " ", "{row}");
        let shown = cells[after + 2..width - 2].concat();
        assert_eq!(shown, format!("{label} ({percent}%)"), "{row}");
        assert_eq!(shown.width(), width - 4 - after, "{row}");
        return Context::Meter(segments);
    }
    let compact = format!("ctx ~{percent}%");
    if row.contains("ctx ~") {
        let start = width - 2 - compact.width();
        assert_eq!(cells[start..width - 2].concat(), compact, "{row}");
        assert_eq!(cells[start - 1], " ", "{row}");
        return Context::Compact;
    }
    Context::Hidden
}

#[test]
fn fit_right_shortens_context_before_dropping_a_neighbour() {
    // permission, cwd, tokens; full, reduced and compact context.
    let parts = [9, 31, 12];
    let forms = [43, 35, 8];
    let all = vec![true; 3];
    let fit = |room| fit_right(&parts, &forms, room);
    assert_eq!(fit(104), (all.clone(), Some(0)));
    assert_eq!(fit(103), (all.clone(), Some(1)));
    assert_eq!(fit(96), (all.clone(), Some(1)));
    assert_eq!(fit(95), (all.clone(), Some(2)));
    assert_eq!(fit(69), (all.clone(), Some(2)));
    // Dropped in order: permission, cwd, tokens; context stays last.
    assert_eq!(fit(68), (vec![false, true, true], Some(2)));
    assert_eq!(fit(57), (vec![false, true, true], Some(2)));
    assert_eq!(fit(56), (vec![false, false, true], Some(1)));
    assert_eq!(fit(50), (vec![false, false, true], Some(1)));
    assert_eq!(fit(49), (vec![false, false, true], Some(2)));
    assert_eq!(fit(23), (vec![false, false, true], Some(2)));
    assert_eq!(fit(22), (vec![false, false, false], Some(2)));
    assert_eq!(fit(8), (vec![false, false, false], Some(2)));
    assert_eq!(fit(7), (vec![false, false, false], None));
    // Without context the existing drop policy is unchanged.
    assert_eq!(fit_right(&parts, &[], 58), (all, None));
    assert_eq!(fit_right(&parts, &[], 57), (vec![false, true, true], None));
    assert_eq!(fit_right(&[], &forms, 0), (vec![], None));
}

#[test]
fn context_meter_keeps_two_blank_cells_before_whole_labels() {
    // Occupancy around k/M formatting boundaries, empty, full and over.
    for (used, window, label) in [
        (0, 1_000_000, "0 of 1.00M"),
        (407_000, 1_000_000, "407.0k of 1.00M"),
        (999, 1_000, "999 of 1.0k"),
        (999_949, 1_000_000, "999.9k of 1.00M"),
        (990_000, 1_000_000, "990.0k of 1.00M"),
        (1_000_000, 1_000_000, "1.00M of 1.00M"),
        (1_234_567, 1_000_000, "1.23M of 1.00M"),
    ] {
        let mut app = app();
        sample_context(&mut app, used, window);
        let now = Instant::now();
        for width in [100, 101, 120] {
            let (cells, _) = footer_at(&mut app, width, now);
            assert_eq!(
                footer_context(&cells, used, window, label),
                Context::Meter(20),
                "{width}: {}",
                cells.concat()
            );
        }
        for width in [60, 79, 80, 99] {
            let (cells, _) = footer_at(&mut app, width, now);
            assert_eq!(
                footer_context(&cells, used, window, label),
                Context::Compact
            );
        }
        let (cells, _) = footer_at(&mut app, 59, now);
        assert_eq!(footer_context(&cells, used, window, label), Context::Hidden);
    }
}

#[test]
fn crowded_footers_shorten_context_widest_first_as_space_shrinks() {
    use crate::work::model::WorkCounts;
    let (used, window, label) = (407_000, 1_000_000, "407.0k of 1.00M");
    let crowded = |app: &mut App| {
        app.permission = "accept edits".into();
        app.info.cwd = "~/Documents/Projects/dshrs/.claude/worktrees".into();
        app.plan_mode = true;
        app.work.summary.counts = WorkCounts {
            workflows: 1,
            subagents: 2,
            jobs: 0,
            schedules: 0,
        };
        app.apply(Update::Usage {
            input: 12_345,
            output: 6_789,
            prompt_tokens: None,
            route: None,
        });
    };
    let now = Instant::now();
    use Context::{Compact, Hidden, Meter};
    // Forms at widths 59, 60, 79, 80, 99, 100, 101 and 120.
    let crowded_forms = [
        Hidden, Hidden, Hidden, Hidden, Compact, Compact, Compact, Compact,
    ];
    type Scenario<'a> = (&'a str, &'a dyn Fn(&mut App), [Context; 8]);
    let scenarios: [Scenario; 4] = [
        (
            "plain",
            &|_| {},
            [
                Hidden,
                Compact,
                Compact,
                Compact,
                Compact,
                Meter(20),
                Meter(20),
                Meter(20),
            ],
        ),
        ("crowded", &crowded, crowded_forms),
        (
            "toast",
            &|app| {
                crowded(app);
                app.toast = Some(("approval expired".into(), Tone::Warning, now));
            },
            [
                Hidden,
                Hidden,
                Compact,
                Compact,
                Compact,
                Compact,
                Compact,
                Meter(12),
            ],
        ),
        (
            "running",
            &|app| {
                crowded(app);
                app.apply(Update::Running(true));
                app.apply(Update::Usage {
                    input: 12_345,
                    output: 7_890,
                    prompt_tokens: None,
                    route: None,
                });
                app.started = Some(now);
            },
            [
                Hidden,
                Hidden,
                Compact,
                Compact,
                Compact,
                Compact,
                Compact,
                Meter(12),
            ],
        ),
    ];
    for (name, setup, expected) in scenarios {
        let mut app = app();
        sample_context(&mut app, used, window);
        setup(&mut app);
        let mut previous = (0, Context::Hidden);
        let mut seen = Vec::new();
        for width in 40..=200u16 {
            let (cells, tokens) = footer_at(&mut app, width, now);
            let row = cells.concat();
            let context = footer_context(&cells, used, window, label);
            // Neighbours outrank the meter's width: as the footer grows
            // a neighbour returns first, then context widens again. Left
            // hints claim space before both, so check once they all fit.
            let neighbours = [app.permission.as_str(), app.info.cwd.as_str(), "↓"]
                .iter()
                .filter(|part| !part.is_empty() && row.contains(*part))
                .count();
            if width > 100 {
                assert!((neighbours, context) >= previous, "{name} {width}: {row}");
            }
            previous = (neighbours, context);
            if !seen.contains(&context) {
                seen.push(context);
            }
            match width {
                ..60 => assert_eq!(context, Context::Hidden, "{name} {width}: {row}"),
                60..100 => assert!(context <= Context::Compact, "{name} {width}: {row}"),
                _ => {}
            }
            assert!(row.contains("ready") || name == "running", "{row}");
            // The toast keeps its own room; the right side never cuts it.
            if name == "toast" {
                let toast = if width >= 70 {
                    "approval expired"
                } else {
                    "approval"
                };
                assert!(row.contains(toast), "{name} {width}: {row}");
            }
            // The output counter animates only while it is drawn.
            if name == "running" {
                assert_eq!(tokens, row.contains('↓'), "{width}: {row}");
            }
            if let Some(index) = [59, 60, 79, 80, 99, 100, 101, 120]
                .iter()
                .position(|listed| *listed == width)
            {
                assert_eq!(context, expected[index], "{name} {width}: {row}");
            }
        }
        let reduced = name != "plain";
        assert_eq!(seen.contains(&Context::Meter(12)), reduced, "{name}");
        assert!(seen.contains(&Context::Meter(20)), "{name}");
    }
}

#[test]
fn context_form_boundaries_follow_candidate_widths() {
    use crate::work::model::WorkCounts;
    let mut app = app();
    sample_context(&mut app, 407_000, 1_000_000);
    app.permission = "accept edits".into();
    app.info.cwd = "~/Documents/Projects/dshrs/.claude/worktrees".into();
    app.plan_mode = true;
    app.work.summary.counts = WorkCounts {
        workflows: 1,
        subagents: 2,
        jobs: 0,
        schedules: 0,
    };
    app.apply(Update::Usage {
        input: 12_345,
        output: 6_789,
        prompt_tokens: None,
        route: None,
    });
    let now = Instant::now();
    let (cells, _) = footer_at(&mut app, 200, now);
    let hints = (0..cells.len())
        .find(|x| cells[*x..*x + 9].concat() == "shortcuts")
        .unwrap();
    let left = hints + 9;
    let label = "407.0k of 1.00M (40%)";
    // Every neighbour stays; each form appears exactly when its cells,
    // the neighbours, their separators and both margins fit.
    let neighbours = ["accept edits", app.info.cwd.as_str(), "↑12.3k ↓6789"]
        .iter()
        .map(|part| part.width() + 3)
        .sum::<usize>();
    for (form, context) in [
        ("ctx ~40%".width(), Context::Compact),
        (12 + 2 + label.width(), Context::Meter(12)),
        (20 + 2 + label.width(), Context::Meter(20)),
    ] {
        let boundary = (left + 4 + neighbours + form) as u16;
        let (cells, _) = footer_at(&mut app, boundary, now);
        let row = cells.concat();
        assert!(row.contains("accept edits"), "{boundary}: {row}");
        assert_eq!(
            footer_context(&cells, 407_000, 1_000_000, "407.0k of 1.00M"),
            context,
            "{boundary}: {row}"
        );
        let (cells, _) = footer_at(&mut app, boundary - 1, now);
        let row = cells.concat();
        let narrower = footer_context(&cells, 407_000, 1_000_000, "407.0k of 1.00M");
        assert!(
            narrower < context || !row.contains("accept edits"),
            "{boundary}: {row}"
        );
    }
}

#[test]
fn voice_meter_reuses_context_glyphs_in_twelve_segments() {
    crate::theme::with_test_palette("tide", || {
        let mut app = app();
        app.voice_mode = crate::voice::Mode::Tap;
        app.voice_state = crate::voice::State::Recording;
        app.voice_level = 0.5;
        app.voice_partial = "hello".into();
        let buffer = buffer_at(&mut app, 80, 20, Instant::now());
        let row_at = (0..20)
            .find(|y| {
                (0..80)
                    .map(|x| buffer[(x, *y)].symbol())
                    .collect::<String>()
                    .contains("Listening")
            })
            .expect("voice row");
        let row: String = (0..80).map(|x| buffer[(x, row_at)].symbol()).collect();
        assert!(row.contains("● Listening ━━━━━━────── · hello"), "{row}");
        let meter: String = row
            .chars()
            .filter(|glyph| matches!(glyph, '━' | '─'))
            .collect();
        assert_eq!(meter.chars().count(), VOICE_METER_SEGMENTS);
        assert_eq!(meter.chars().filter(|glyph| *glyph == '━').count(), 6);
        let t = crate::theme::get();
        let filled = row.chars().position(|glyph| glyph == '━').unwrap();
        let empty = row.chars().position(|glyph| glyph == '─').unwrap();
        assert_eq!(buffer[(filled as u16, row_at)].style().fg, t.accent().fg);
        assert_eq!(buffer[(empty as u16, row_at)].style().fg, t.chrome().fg);
        let partial = row[..row.find("hello").unwrap()].chars().count();
        assert_eq!(buffer[(partial as u16, row_at)].style().fg, t.subdued().fg);
    });
}

#[test]
fn narrow_terminals_shorten_then_hide_the_voice_meter() {
    let mut app = app();
    app.voice_mode = crate::voice::Mode::Tap;
    app.voice_state = crate::voice::State::Recording;
    app.voice_level = 0.5;
    app.voice_partial = "a long partial transcript".into();

    let shortened = screen(&mut app, 30, 20);
    let row = shortened
        .lines()
        .find(|line| line.contains("Listening"))
        .unwrap();
    let cells = row
        .chars()
        .filter(|glyph| matches!(glyph, '━' | '─'))
        .count();
    assert!(
        (VOICE_METER_MIN..VOICE_METER_SEGMENTS).contains(&cells),
        "{row}"
    );
    assert!(row.contains('…'), "{row}");

    let hidden = screen(&mut app, 20, 20);
    let row = hidden
        .lines()
        .find(|line| line.contains("Listening"))
        .unwrap();
    assert!(
        !row.chars().any(|glyph| matches!(glyph, '━' | '─')),
        "{row}"
    );
    assert!(row.contains("● Listening ·"), "{row}");
    assert!(row.contains('…'), "{row}");
    assert!(UnicodeWidthStr::width(row) <= 20, "{row}");
}

#[test]
fn voice_status_rows_show_listening_finalizing_and_ready_text() {
    let mut app = app();
    app.voice_mode = crate::voice::Mode::Tap;
    app.voice_state = crate::voice::State::Recording;
    app.voice_level = 0.5;
    app.voice_partial = "hello".into();
    assert!(screen(&mut app, 80, 20).contains("● Listening ━━━━━━────── · hello"));

    app.voice_state = crate::voice::State::Finalizing;
    let finalizing = screen(&mut app, 80, 20);
    assert!(finalizing.contains("◌ Finalizing · hello"));
    let row = finalizing
        .lines()
        .find(|line| line.contains("Finalizing"))
        .unwrap();
    assert!(!row.chars().any(|glyph| matches!(glyph, '━' | '─')));

    app.voice_state = crate::voice::State::Ready;
    app.voice_mode = crate::voice::Mode::Hold;
    assert!(screen(&mut app, 80, 20).contains("● Voice ready · hold Space to talk"));
    app.voice_mode = crate::voice::Mode::Tap;
    assert!(screen(&mut app, 80, 20).contains("● Voice ready · tap Space to toggle"));
}

#[test]
fn long_partial_transcription_is_truncated_to_the_row() {
    let mut app = app();
    app.voice_mode = crate::voice::Mode::Tap;
    app.voice_state = crate::voice::State::Recording;
    app.voice_level = 0.5;
    app.voice_partial = "世界世界世界世界世界世界".into();
    let text = screen(&mut app, 36, 20);
    let row = text
        .lines()
        .find(|line| line.contains("Listening"))
        .unwrap();
    assert!(row.contains('…'), "{row}");
    assert!(row.chars().count() <= 36, "{row}");
}

#[test]
fn footer_confirms_live_reasoning_but_not_replayed_changes() {
    let mut app = app();
    app.apply(Update::HistoryStart);
    app.apply(Update::Effort(Some("low".into())));
    assert!(!screen(&mut app, 40, 24).contains("Reasoning: low"));
    app.apply(Update::HistoryEnd {
        complete: true,
        oldest_seq: Some(1),
    });
    app.apply(Update::Effort(Some("high".into())));
    assert!(screen(&mut app, 36, 24).contains("Reasoning: high"));
    app.tick(std::time::Instant::now() + std::time::Duration::from_secs(4));
    let footer = screen(&mut app, 36, 24);
    assert!(footer.contains("Enter send") && !footer.contains("Reasoning: high"));
}

fn review_key(app: &mut App, code: KeyCode) -> Option<crate::app::Effect> {
    app.key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn review_command(app: &mut App, command: &str) -> Option<crate::app::Effect> {
    for ch in command.chars() {
        review_key(app, KeyCode::Char(ch));
    }
    review_key(app, KeyCode::Enter)
}

#[test]
fn turns_show_full_previews_then_changed_file_diff_with_scroll_and_back() {
    use crate::{
        app::Effect,
        transport::{
            ChangeCounts, ChangedFile, Control, TurnChanges, TurnDiff, TurnEntry, TurnPage,
        },
    };
    let mut app = app();
    app.apply(Update::Bridge(true));
    let Some(Effect::Control(Control::Turns {
        request_id,
        before_turn: None,
    })) = review_command(&mut app, "/turns")
    else {
        panic!("expected a turn-page request");
    };
    app.apply(Update::Turns {
        request_id,
        before_turn: None,
        result: Ok(TurnPage {
            has_more: false,
            turns: vec![TurnEntry {
                turn: 42,
                seq: 77,
                prompt: Some("first prompt line\nlast prompt line".into()),
                response: Some("first response line\nlast response line".into()),
                changes_seq: Some(81),
                changes: Some(ChangeCounts {
                    total: 3,
                    added: 4,
                    deleted: 2,
                }),
            }],
        }),
    });
    assert!(screen(&mut app, 80, 24).contains("Turn 42"));
    assert_eq!(review_key(&mut app, KeyCode::Enter), None);
    let detail = screen(&mut app, 80, 24);
    for text in [
        "Prompt preview",
        "last prompt line",
        "Response preview",
        "last response line",
        "enter files",
    ] {
        assert!(detail.contains(text), "{detail}");
    }
    let Some(Effect::Control(Control::TurnChanges {
        request_id,
        seq: 81,
    })) = review_key(&mut app, KeyCode::Enter)
    else {
        panic!("expected the changed-file summary request");
    };
    app.apply(Update::TurnChanges {
        request_id,
        seq: 81,
        result: Ok(Some(TurnChanges {
            counts: ChangeCounts {
                total: 3,
                added: 4,
                deleted: 2,
            },
            files: vec![
                ChangedFile {
                    display: "first.txt".into(),
                    added: None,
                    deleted: None,
                },
                ChangedFile {
                    display: "second.txt".into(),
                    added: Some(4),
                    deleted: Some(2),
                },
            ],
        })),
    });
    let files = screen(&mut app, 80, 24);
    assert!(
        files.contains("2/3 listed") && files.contains("second.txt"),
        "{files}"
    );
    review_key(&mut app, KeyCode::Down);
    let Some(Effect::Control(Control::TurnDiff {
        request_id,
        seq: 81,
        index: 1,
    })) = review_key(&mut app, KeyCode::Enter)
    else {
        panic!("expected the second file's comparison request");
    };
    let mut lines = vec![
        "@@ -1,50 +1,50 @@".into(),
        "-\tindent".into(),
        "+    indent ".into(),
    ];
    lines.extend((1..=50).map(|i| format!("+added line {i:02}")));
    app.apply(Update::TurnDiff {
        request_id,
        seq: 81,
        index: 1,
        result: Ok(Some(TurnDiff { lines })),
    });
    let diff = screen(&mut app, 80, 18);
    assert!(
        diff.contains("Diff · second.txt") && diff.contains("@@ -1,50 +1,50 @@"),
        "{diff}"
    );
    assert!(
        diff.contains("-⇥indent") && diff.contains("+    indent·"),
        "{diff}"
    );
    assert!(!diff.contains("+added line 50"));
    review_key(&mut app, KeyCode::End);
    assert!(screen(&mut app, 80, 18).contains("+added line 50"));
    for parent in ["Changed files", "Response preview", "Turns · saved outline"] {
        review_key(&mut app, KeyCode::Esc);
        assert!(screen(&mut app, 80, 24).contains(parent));
    }
    review_key(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
}

#[test]
fn review_reads_report_a_bridge_disconnect_while_loading() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    let effect = review_command(&mut app, "/older");
    assert!(effect.is_some(), "a review read is pending: {effect:?}");
    assert!(screen(&mut app, 80, 24).contains("Loading from Harness"));
    app.apply(Update::Bridge(false));
    let shown = screen(&mut app, 80, 24);
    assert!(
        shown.contains("Unavailable: the Harness bridge disconnected while loading."),
        "{shown}"
    );
    // The review stays open and closable after the disconnect.
    review_key(&mut app, KeyCode::Esc);
    assert!(!screen(&mut app, 80, 24).contains("Loading from Harness"));
}

#[test]
fn saved_history_browser_round_trips_across_replay_with_live_appends() {
    use crate::{
        app::Effect,
        transport::{Control, HistoryRead},
    };
    use serde_json::json;

    const LATEST: u64 = 9_007_199_254_740_991;
    fn complete(app: &mut App, effect: Option<Effect>, before_seq: u64, limit: u64, log_end: u64) {
        let Some(Effect::Control(Control::OlderHistory { request_id, read })) = effect else {
            panic!("expected saved history before {before_seq} with limit {limit}, got {effect:?}");
        };
        assert_eq!(read, HistoryRead { before_seq, limit });
        let end = before_seq.min(log_end);
        let start = end.saturating_sub(limit);
        let events: Vec<_> = (start..end)
                .map(|seq| {
                    if (4000..4100).contains(&seq) {
                        json!({"seq": seq, "type": "tool/result"})
                    } else {
                        json!({"seq": seq, "type": "command/done", "data": {"text": format!("saved event {seq:04}")}})
                    }
                })
                .collect();
        app.apply(Update::OlderHistory {
            request_id,
            read,
            result: crate::review_wire::older(&json!({
                "cursor": events.first().map(|_| start), "hasMore": start > 0,
                "logEnd": log_end, "events": events,
            })),
        });
    }

    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::HistoryEnd {
        complete: false,
        oldest_seq: Some(4000),
    });
    let open = review_command(&mut app, "/older");
    complete(&mut app, open, 4000, 100, 9023);
    let first = screen(&mut app, 80, 24);
    assert!(first.contains("Saved transcript · /older") && first.contains("saved event 3900"));
    assert!(first.contains("[ older · ] newer · l latest"));

    // Live activity changes the observed end, but can't shift the review cut.
    app.apply(Update::Reply("live message arrived while browsing".into()));
    let mut page = |key, end, limit, log_end| {
        let effect = review_key(&mut app, key);
        complete(&mut app, effect, end, limit, log_end);
        screen(&mut app, 80, 24)
    };
    let older = KeyCode::Char('[');
    let newer = KeyCode::Char(']');
    assert!(page(newer, 4100, 100, 9129).contains("No transcript rows on this page."));
    assert!(page(older, 4000, 100, 9129).contains("saved event 3900"));
    assert!(page(older, 3900, 100, 9129).contains("saved event 3800"));
    assert!(page(newer, 4000, 100, 9129).contains("saved event 3900"));
    for end in (4100..=9000).step_by(100) {
        page(newer, end, 100, 9129);
    }
    let tail = page(newer, 9023, 23, 9129);
    assert!(tail.contains("saved event 9000") && !tail.contains("] newer"));
    assert_eq!(page(KeyCode::F(5), 9023, 23, 9134), tail);
    assert!(page(older, 9000, 100, 9134).contains("saved event 8900"));
    assert_eq!(page(newer, 9023, 23, 9134), tail);

    let latest = page(KeyCode::Char('l'), LATEST, 100, 9134);
    assert!(latest.contains("saved event 9034") && !latest.contains("] newer"));
    assert!(page(older, 9034, 100, 9191).contains("saved event 8934"));
    assert_eq!(page(newer, 9134, 100, 9191), latest);
    assert_eq!(review_key(&mut app, newer), None);
    review_key(&mut app, KeyCode::Esc);
    let live = screen(&mut app, 80, 24);
    assert!(
        live.contains("live message arrived while browsing"),
        "{live}"
    );
    assert!(!live.contains("saved event"));
}

#[test]
fn searches_harness_content_with_visible_errors_and_rejects_stale_results() {
    use crate::{
        app::Effect,
        transport::{Control, SearchHit, SearchPage, SessionEntry},
    };
    let mut app = app();
    assert_eq!(review_command(&mut app, "/turns"), None);
    assert!(screen(&mut app, 58, 18).contains("Unavailable: the Harness bridge is disconnected"));
    review_key(&mut app, KeyCode::Esc);
    app.apply(Update::Bridge(true));
    let Some(Effect::Control(Control::SessionSearch {
        request_id: stale,
        query,
        cursor: None,
    })) = review_command(&mut app, "/sessions release notes")
    else {
        panic!("expected Harness full-text search");
    };
    assert_eq!(query, "release notes");
    review_key(&mut app, KeyCode::Esc);
    let Some(Effect::Control(Control::SessionSearch { request_id, .. })) =
        review_command(&mut app, "/sessions release notes")
    else {
        panic!("expected a fresh request");
    };
    let hit = || SearchHit {
        session: SessionEntry {
            id: "session-exact".into(),
            title: Some("Project conversation".into()),
            opened_ms: 0,
            cwd: None,
            live: false,
            delegated: false,
            title_unavailable: false,
            title_loaded: true,
            resume_id: None,
        },
        seq: 22,
        snippet: "Found old release notes".into(),
    };
    app.apply(Update::SessionSearch {
        request_id: stale,
        query: query.clone(),
        cursor: None,
        result: Ok(SearchPage {
            hits: vec![hit()],
            next_cursor: None,
        }),
    });
    let loading = screen(&mut app, 80, 24);
    assert!(
        loading.contains("Loading from Harness") && !loading.contains("Project conversation"),
        "{loading}"
    );
    app.apply(Update::SessionSearch {
        request_id,
        query: query.clone(),
        cursor: None,
        result: Err("content search is unavailable in this profile".into()),
    });
    assert!(screen(&mut app, 80, 24).contains("content search is unavailable in this profile"));
    let Some(Effect::Control(Control::SessionSearch { request_id, .. })) =
        review_key(&mut app, KeyCode::F(5))
    else {
        panic!("expected explicit retry");
    };
    app.apply(Update::SessionSearch {
        request_id,
        query,
        cursor: None,
        result: Ok(SearchPage {
            hits: vec![hit()],
            next_cursor: None,
        }),
    });
    assert!(screen(&mut app, 80, 24).contains("Found old release notes"));
    assert_eq!(
        review_key(&mut app, KeyCode::Enter),
        Some(Effect::Resume("session-exact".into()))
    );
}

#[test]
fn content_search_live_hit_badge_says_open_here() {
    use crate::{
        app::Effect,
        transport::{Control, SearchHit, SearchPage, SessionEntry},
    };
    let mut app = app();
    app.apply(Update::Bridge(true));
    let Some(Effect::Control(Control::SessionSearch {
        request_id,
        query,
        cursor,
    })) = review_command(&mut app, "/sessions needle")
    else {
        panic!("expected Harness full-text search");
    };
    app.apply(Update::SessionSearch {
        request_id,
        query,
        cursor,
        result: Ok(SearchPage {
            hits: vec![SearchHit {
                session: SessionEntry {
                    id: "live-root".into(),
                    title: Some("Live conversation".into()),
                    opened_ms: 0,
                    cwd: None,
                    live: true,
                    delegated: false,
                    title_unavailable: false,
                    title_loaded: true,
                    resume_id: Some("live-root".into()),
                },
                seq: 4,
                snippet: "found the needle".into(),
            }],
            next_cursor: None,
        }),
    });
    let shown = screen(&mut app, 80, 24);
    assert!(shown.contains("open here"), "{shown}");
    assert!(!shown.contains("locked elsewhere"), "{shown}");
}

#[test]
fn search_hit_lands_on_matching_older_page_when_ready() {
    use crate::{
        app::Effect,
        transport::{Control, SearchHit, SearchPage, SessionEntry},
    };
    use serde_json::json;
    let mut app = app();
    app.apply(Update::Bridge(true));
    let Some(Effect::Control(Control::SessionSearch { request_id, .. })) =
        review_command(&mut app, "/sessions needle")
    else {
        panic!("expected Harness full-text search");
    };
    app.apply(Update::SessionSearch {
        request_id,
        query: "needle".into(),
        cursor: None,
        result: Ok(SearchPage {
            hits: vec![SearchHit {
                session: SessionEntry {
                    id: "session-exact".into(),
                    title: Some("Project conversation".into()),
                    opened_ms: 0,
                    cwd: None,
                    live: false,
                    delegated: false,
                    title_unavailable: false,
                    title_loaded: true,
                    resume_id: Some("session-exact".into()),
                },
                seq: 22,
                snippet: "Found the needle".into(),
            }],
            next_cursor: None,
        }),
    });
    assert_eq!(
        review_key(&mut app, KeyCode::Enter),
        Some(Effect::Resume("session-exact".into()))
    );
    // Neither picking nor attaching navigates: only Ready does.
    assert!(app.modal.is_none());
    app.apply(Update::SessionChanged {
        session: "session-exact".into(),
        resumed: true,
    });
    assert!(
        app.take_effects()
            .iter()
            .all(|effect| !matches!(effect, Effect::Control(Control::OlderHistory { .. })))
    );
    app.apply(Update::Ready);
    let nav = app.take_effects().into_iter().find_map(|effect| {
        if let Effect::Control(Control::OlderHistory { request_id, read }) = effect {
            Some((request_id, read))
        } else {
            None
        }
    });
    let Some((request_id, read)) = nav else {
        panic!("expected navigation to the matching page on Ready");
    };
    // The bridge slices raw [before-limit, before): before=seq+1 ends
    // the page at the match.
    assert_eq!(read.before_seq, 23);
    assert!(matches!(app.modal, Some(crate::modal::Modal::Review(_))));

    // Fallback: the matched seq is not among the rendered rows
    // (filtered out or compacted). The pager says so honestly and
    // still shows the surrounding saved page instead of erroring.
    app.apply(Update::OlderHistory {
        request_id,
        read,
        result: crate::review_wire::older(&json!({
            "cursor": 21, "hasMore": true, "logEnd": 30,
            "events": [
                {"seq": 21, "type": "command/done", "data": {"text": "surrounding saved event"}},
            ],
        })),
    });
    let shown = screen(&mut app, 80, 24);
    assert!(shown.contains("surrounding saved event"), "{shown}");
    assert!(shown.contains("not displayed on this page"), "{shown}");

    // F5 re-reads the same page; when the match now renders, no
    // stale not-displayed notice survives (focus was consumed).
    let Some(Effect::Control(Control::OlderHistory {
        request_id: refresh_id,
        read: refresh_read,
    })) = review_key(&mut app, KeyCode::F(5))
    else {
        panic!("expected explicit refresh");
    };
    app.apply(Update::OlderHistory {
            request_id: refresh_id,
            read: refresh_read,
            result: crate::review_wire::older(&json!({
                "cursor": 22, "hasMore": true, "logEnd": 30,
                "events": [
                    {"seq": 22, "type": "assistant/message", "data": {"message": {"content": [{"type": "text", "text": "the matched text"}]}}},
                ],
            })),
        });
    let shown = screen(&mut app, 80, 24);
    assert!(shown.contains("the matched text"), "{shown}");
    assert!(!shown.contains("not displayed on this page"), "{shown}");

    // Esc returns to the live tail.
    review_key(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
}

#[test]
fn model_picker_shows_partial_rows_and_reopens_without_waiting() {
    use crate::transport::{Catalog, ProviderModels};

    let mut app = app();
    review_command(&mut app, "/model");
    assert!(screen(&mut app, 80, 24).contains("Loading models from Harness"));

    let provider = ProviderModels {
        provider: "test".into(),
        models: vec![("fast".into(), "Fast".into())],
        error: None,
    };
    app.apply(Update::Models(Catalog::Partial(vec![provider.clone()])));
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("test/fast") && text.contains("Loading other providers"));
    app.apply(Update::Models(Catalog::Ready(vec![provider])));
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    review_command(&mut app, "/model");
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("test/fast") && text.contains("Refreshing models"));
    app.paste("Not a route");
    assert!(screen(&mut app, 80, 24).contains("No matches"));
    app.apply(Update::Models(Catalog::Ready(vec![])));
    assert!(screen(&mut app, 80, 24).contains("No models advertised"));
}

#[test]
fn conversation_renders_with_gutters_and_activity() {
    let mut app = app();
    for ch in "hi".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.apply(Update::Inbox {
        start: 0,
        removed: 0,
        inserted: vec!["hi".into()],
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
    app.apply(Update::ToolCall {
        id: "c".into(),
        name: "str_replace_editor".into(),
        arguments: r#"{"path": "src/main.rs"}"#.into(),
    });
    let text = screen(&mut app, 60, 24);
    assert!(text.contains("› hi"));
    assert!(text.contains("Working"), "{text}");
    // A running call is a one-line summary plus what it works on.
    assert!(text.contains("◆ Editing 1 file…"), "{text}");
    assert!(text.contains("⎿ src/main.rs"), "{text}");
    app.apply(Update::ToolResult {
        id: "c".into(),
        output: (1..=9).map(|n| format!("line {n}\n")).collect(),
        error: false,
        diffs: None,
    });
    app.apply(Update::Reasoning("weigh options\nthen act".into()));
    app.apply(Update::Reply("**done** and `code`".into()));
    app.apply(Update::Usage {
        input: 12_345,
        output: 678,
        prompt_tokens: None,
        route: None,
    });
    app.apply(Update::Running(false));
    app.apply(Update::Settled { error: None });
    let text = screen(&mut app, 60, 30);
    // Done: past tense, output and the reasoning after the call folded.
    assert!(text.contains("◆ Edited 1 file"), "{text}");
    assert!(
        !text.contains("line 1") && !text.contains("weigh options"),
        "{text}"
    );
    assert!(text.contains("● done and code"), "{text}");
    assert!(text.contains("↑12.3k ↓678"), "{text}");
    assert!(!text.contains("Working"));
    // Ctrl-O is the Detailed view: the run opens with each call's
    // output preview, while reasoning keeps its own (collapsed) setting.
    app.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    let text = screen(&mut app, 60, 40);
    assert!(text.contains("◆ Str Replace Editor src/main.rs"), "{text}");
    assert!(
        text.contains("⎿ line 1")
            && text.contains("line 8")
            && text.contains("… +1 line · click to expand"),
        "{text}"
    );
    assert!(text.contains("✻ weigh options …"), "{text}");
    assert!(!text.contains("then act"), "{text}");
}

#[test]
fn footer_animates_exact_cumulative_output_while_input_stays_compact() {
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(Update::Usage {
        input: 1_200,
        output: 1_234,
        prompt_tokens: None,
        route: None,
    });
    let mid = screen(&mut app, 80, 20);
    assert!(mid.contains("↑1.2k ↓"), "{mid}");
    assert!(!mid.contains("tokens"), "{mid}");
    app.advance_tokens(Instant::now() + CATCH_UP);
    let text = screen(&mut app, 80, 20);
    assert!(text.contains("↑1.2k ↓1234"), "{text}");
    assert!(!text.contains("↓ 1234 tokens"), "{text}");
    assert!(!text.contains("1.2k tokens"), "{text}");
}

#[test]
fn footer_output_stays_exact_until_compact_is_narrower() {
    // Exact digits animate every increment and are no wider than the
    // compact form below one million.
    assert_eq!(footer_output(0, 1_234), "   0");
    assert_eq!(footer_output(1_234, 1_234), "1234");
    assert_eq!(footer_output(1_234, 12_345), " 1234");
    assert_eq!(footer_output(123_456, 123_456), "123456");
    assert_eq!(footer_output(999_999, 999_999), "999999");
    // The notation follows the confirmed target, so one catch-up cannot
    // flip between exact and compact as the drawn value changes.
    for shown in [0, 1, 999, 1_000, 1_234] {
        assert_eq!(footer_output(shown, 1_234).width(), 4);
    }
    assert_eq!(footer_output(999_999, 1_000_000), "1.0M");
    assert_eq!(footer_output(1_000_000, 1_000_000), "1.0M");
    assert_eq!(footer_output(1_200_000, 1_500_000), "1.2M");
    assert_eq!(footer_output(9_900_000, 12_300_000), " 9.9M");
}

#[test]
fn footer_output_preserves_boundary_widths_and_alignment() {
    assert_eq!(footer_output(0, 0), "0");
    assert_eq!(footer_output(999, 999), "999");
    assert_eq!(footer_output(0, 999), "  0");
    assert_eq!(footer_output(1_000, 1_000), "1000");
    assert_eq!(footer_output(999, 1_000), " 999");
    assert_eq!(footer_output(1_000, 999_999), "  1000");
    assert_eq!(footer_output(999_999, 999_999), "999999");
    assert_eq!(footer_output(0, 1_000_000), "0.0M");
    assert_eq!(footer_output(1_000_000, 1_234_567), "1.0M");
    assert_eq!(footer_output(1_234_567, 1_234_567), "1.2M");
    assert_eq!(footer_output(1_000_000, 12_000_000), " 1.0M");
    assert_eq!(footer_output(1_234_567, 12_345_678), " 1.2M");
}

fn activity_frames(app: &mut App, width: u16, height: u16, now: Instant) -> ActivityFrames {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let mut activity = ActivityFrames::default();
    terminal
        .draw(|frame| activity = render_at(app, frame, now))
        .unwrap();
    activity
}

#[test]
fn activity_boundaries_use_the_sample_and_keep_submillisecond_remainders() {
    let mut app = app();
    app.apply(Update::Running(true));
    let started = Instant::now();
    let after = |ms| started + Duration::from_millis(ms);
    app.started = Some(started);
    for (palette, step) in [
        ("tide", 60),
        ("ember", 60),
        ("paper", 60),
        ("contrast", 120),
    ] {
        theme::with_test_palette(palette, || {
            let before = after(step) - Duration::from_nanos(1);
            assert_eq!(
                activity_frames(&mut app, 80, 20, before).next,
                Some(after(step))
            );
            assert_eq!(
                activity_frames(&mut app, 80, 20, after(step)).next,
                Some(after(2 * step))
            );
            // At this width only the connection glyph, not its label or clock, fits.
            app.connection = Connection::Connecting;
            assert_eq!(
                activity_frames(&mut app, 3, 20, started).next,
                Some(after(120))
            );
            assert_eq!(
                activity_frames(&mut app, 80, 20, started).next,
                Some(after(step))
            );
            app.connection = Connection::Ready;
        });
    }
    app.started = None;
    assert_eq!(activity_frames(&mut app, 80, 20, after(120)).next, None);
}

#[test]
fn connection_glyph_and_elapsed_text_use_the_render_sample() {
    let mut app = app();
    app.connection = Connection::Resuming;
    let started = Instant::now();
    app.started = Some(started);
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    for (elapsed_ms, glyph, elapsed_text) in [
        (0, "⠋", "0s"),
        (65_000, "⠙", "1m 05s"),
        (65_040, "⠹", "1m 05s"),
    ] {
        terminal
            .draw(|frame| {
                render_at(&mut app, frame, started + Duration::from_millis(elapsed_ms));
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert!((0..20).any(|y| {
            let row: String = (0..80).map(|x| buffer[(x, y)].symbol()).collect();
            row.starts_with(&format!(" {glyph} Reopening session • {elapsed_text}"))
        }));
    }
}

#[test]
fn plain_turns_only_schedule_visible_elapsed_changes() {
    theme::with_test_palette("plain", || {
        let mut app = app();
        app.apply(Update::Running(true));
        let started = Instant::now();
        app.started = Some(started);
        let after = |secs| started + Duration::from_secs(secs);
        for (now, next) in [(0, 1), (3599, 3600), (3600, 3601), (3601, 3660)] {
            assert_eq!(
                activity_frames(&mut app, 80, 20, after(now)).next,
                Some(after(next))
            );
        }
        assert_eq!(activity_frames(&mut app, 8, 20, after(0)).next, None);
    });
}

#[test]
fn animation_hints_follow_the_visible_activity_branch() {
    theme::with_test_palette("tide", || {
        let mut app = app();
        let now = Instant::now();
        app.apply(Update::Running(true));
        app.apply(Update::Usage {
            input: 0,
            output: 1_234,
            prompt_tokens: None,
            route: None,
        });
        app.started = Some(now);
        assert!(app.token_animating());
        let animated = ActivityFrames {
            next: Some(now + Duration::from_millis(60)),
            tokens: true,
        };
        assert_eq!(activity_frames(&mut app, 80, 20, now), animated);
        assert!(!activity_frames(&mut app, 15, 20, now).tokens);
        let work = || crate::modal::Modal::Work(Box::new(crate::work::ui::WorkUi::new(true, now)));
        app.modal = Some(work());
        assert_eq!(
            activity_frames(&mut app, 80, 20, now),
            ActivityFrames::default()
        );
        app.apply(Update::Approval(crate::transport::Approval {
            ticket: 1,
            tool: "fixture-write".into(),
            call: None,
            reason: None,
            child_session: None,
            arguments: None,
        }));
        app.modal = Some(work());
        // The interaction panel replaces the composed footer as well as
        // the activity row, so the hidden counter must not request frames.
        // The activity shimmer keeps its own cadence.
        assert_eq!(
            activity_frames(&mut app, 80, 20, now),
            ActivityFrames {
                next: Some(now + Duration::from_millis(60)),
                tokens: false,
            }
        );
        assert_eq!(
            activity_frames(&mut app, 80, 5, now),
            ActivityFrames::default()
        );
        app.interactions.clear();
        app.modal = None;
        app.apply(plan_review("review".into()));
        assert_eq!(
            activity_frames(&mut app, 80, 20, now),
            ActivityFrames::default()
        );
    });
}

#[test]
fn hidden_or_overwritten_footer_counters_request_no_frames() {
    theme::with_test_palette("tide", || {
        let mut app = app();
        let now = Instant::now();
        app.apply(Update::Running(true));
        app.apply(Update::Usage {
            input: 0,
            output: 1_234,
            prompt_tokens: None,
            route: None,
        });
        app.started = Some(now);
        assert!(app.token_animating());

        // Too narrow for the usage field: no catch-up frames even though
        // the animation is pending.
        assert!(!activity_frames(&mut app, 24, 12, now).tokens);
        assert!(activity_frames(&mut app, 80, 24, now).tokens);

        // An open dialog suspends the footer animation even when the
        // footer remains visible, and a terminal too short for the footer
        // must not request frames for it either.
        app.modal = Some(crate::modal::Modal::Help);
        assert!(!activity_frames(&mut app, 80, 24, now).tokens);
        assert!(!activity_frames(&mut app, 60, 3, now).tokens);
        app.modal = None;

        // The slash completion overlay likewise leaves the footer alone
        // unless it has to reuse its row.
        app.draft.set("/h");
        assert!(activity_frames(&mut app, 80, 24, now).tokens);
        assert!(!activity_frames(&mut app, 60, 3, now).tokens);
        app.draft.clear();

        // A toast does not hide the footer.
        app.toast = Some(("saved".into(), Tone::Info, now));
        assert!(activity_frames(&mut app, 80, 24, now).tokens);
    });
}

#[test]
fn open_dialogs_suspend_footer_animation_without_hiding_it() {
    // Plain and High Contrast deliberately skip the dimming backdrop, so
    // the footer is still fully visible under the dialog. Suppression is
    // an explicit foreground policy, not an occlusion conclusion.
    for palette in ["plain", "contrast"] {
        theme::with_test_palette(palette, || {
            let mut app = app();
            let now = Instant::now();
            app.apply(Update::Running(true));
            app.apply(Update::Usage {
                input: 0,
                output: 1_234,
                prompt_tokens: None,
                route: None,
            });
            app.started = Some(now);
            app.modal = Some(crate::modal::Modal::Context {
                agent_request_id: None,
                view: crate::modal::ContextView::row("Context", "estimate"),
                scroll: 0,
                page: 1,
            });
            let text = screen_at(&mut app, 80, 20, now);
            let footer = text.lines().last().unwrap();
            assert!(footer.contains("↓"), "palette {palette}: {text}");
            assert!(!activity_frames(&mut app, 80, 20, now).tokens);
        });
    }
}

#[test]
fn hidden_counter_advances_before_a_new_confirmed_total_is_revealed() {
    let mut app = app();
    let start = Instant::now();
    app.apply_at(Update::Running(true), start);
    app.apply_at(
        Update::Usage {
            input: 0,
            output: 1_000,
            prompt_tokens: None,
            route: None,
        },
        start,
    );
    app.started = Some(start);

    // Hidden by the narrow footer: no frame samples the pending catch-up.
    assert!(!activity_frames(&mut app, 24, 12, start).tokens);
    // Time passes, then a new confirmed total arrives before the reveal.
    app.apply_at(
        Update::Usage {
            input: 0,
            output: 1_000,
            prompt_tokens: None,
            route: None,
        },
        start + Duration::from_millis(100),
    );
    let shown = app.output_tokens_shown();
    assert!(shown > 0, "retarget reused a stale zero presentation");
    assert!(shown < 2_000, "{shown}");
    assert!(app.token_animating());

    // The reveal follows the ordinary pre-draw sampling path.
    let reveal = start + Duration::from_millis(120);
    app.advance_tokens(reveal);
    let shown = app.output_tokens_shown();
    assert!((1_000..2_000).contains(&shown), "{shown}");
    let text = screen_at(&mut app, 80, 20, reveal);
    let expected = footer_output(shown, app.usage.1);
    assert!(
        text.contains(&format!("↓{expected}")),
        "expected ↓{expected}: {text}"
    );
}

#[test]
fn revealing_the_footer_shows_the_time_correct_value() {
    let mut app = app();
    let now = Instant::now();
    app.apply(Update::Running(true));
    app.apply(Update::Usage {
        input: 0,
        output: 1_000,
        prompt_tokens: None,
        route: None,
    });
    app.started = Some(now);
    assert!(!activity_frames(&mut app, 24, 12, now).tokens);

    // Hiding the counter never freezes presentation time: the next draw
    // samples it before the footer becomes visible again.
    app.advance_tokens(now + CATCH_UP + Duration::from_millis(1));
    assert_eq!(app.output_tokens_shown(), 1_000);
    assert!(!app.token_animating());
    let text = screen(&mut app, 80, 20);
    assert!(text.contains("↓1000"), "{text}");
}

#[test]
fn footer_counter_stops_when_its_formatted_value_cannot_change() {
    let mut app = app();
    let now = Instant::now();
    app.apply(Update::Running(true));
    app.apply(Update::Usage {
        input: 0,
        output: 1_200_000,
        prompt_tokens: None,
        route: None,
    });
    app.advance_tokens(now + CATCH_UP + Duration::from_millis(1));
    assert_eq!(app.output_tokens_shown(), 1_200_000);
    app.apply(Update::Usage {
        input: 0,
        output: 500,
        prompt_tokens: None,
        route: None,
    });
    assert!(app.token_animating());
    // Both values render as `1.2M`, so the footer cannot visibly change.
    assert!(!activity_frames(&mut app, 80, 24, now).tokens);
    let text = screen(&mut app, 80, 20);
    assert!(text.contains("↓1.2M"), "{text}");
}

#[test]
fn elapsed_activity_lines_render_compact_durations_at_narrow_width() {
    let mut app = app();
    app.started = Some(std::time::Instant::now() - Duration::from_secs(65));
    app.apply(Update::Running(true));
    let working = screen(&mut app, 42, 14);
    assert!(
        working.lines().any(|line| line.contains("1m 05s")),
        "{working}"
    );

    app.apply(Update::Running(false));
    app.connection = Connection::Connecting;
    app.started = Some(std::time::Instant::now() - Duration::from_secs(65));
    let connecting = screen(&mut app, 42, 14);
    assert!(
        connecting.lines().any(|line| line.contains("1m 05s")),
        "{connecting}"
    );
    app.connection = Connection::Resuming;
    let resuming = screen(&mut app, 42, 14);
    assert!(
        resuming.lines().any(|line| line.contains("1m 05s")),
        "{resuming}"
    );
}

#[test]
fn working_and_thinking_show_neither_a_spinner_nor_a_status_dot() {
    // The braille spinner is for connecting. The status row names the
    // work with a shimmer only; running dots belong to transcript runs.
    use crate::transport::Stream;

    let mut app = app();
    app.apply(Update::Running(true));
    let text = screen(&mut app, 42, 14);
    assert!(
        !text
            .lines()
            .any(|line| line.contains("Working") && line.contains('●')),
        "{text}"
    );
    assert_eq!(
        text.to_ascii_lowercase().matches("working").count(),
        1,
        "{text}"
    );
    assert!(
        text.lines().any(|line| line.starts_with(" Working • ")),
        "{text}"
    );
    assert!(
        !CONNECTION_SPINNER.iter().any(|glyph| text.contains(glyph)),
        "{text}"
    );
    assert!(
        text.lines()
            .last()
            .unwrap()
            .trim_start()
            .starts_with("Enter queue"),
        "{text}"
    );

    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(
        "compare the two options".into(),
    )));
    let text = screen(&mut app, 42, 14);
    assert!(
        text.lines().any(|line| line.starts_with(" Thinking • ")),
        "{text}"
    );
    assert!(
        !CONNECTION_SPINNER.iter().any(|glyph| text.contains(glyph)),
        "{text}"
    );
    assert!(!text.to_ascii_lowercase().contains("working"), "{text}");
    assert!(text.contains("✻ compare the two options"), "{text}");
}

fn thinking_command(app: &mut App, mode: &str) {
    app.draft.set(&format!("/thinking {mode}"));
    assert_eq!(
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        None
    );
}

#[test]
fn thinking_hidden_suppresses_stream_and_commit_even_with_ctrl_o() {
    use crate::transport::Stream;

    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(
        "PRIVATE first\nPRIVATE last".into(),
    )));
    let screen_before = screen(&mut app, 80, 24);
    assert!(screen_before.contains("✻"), "{screen_before}");
    thinking_command(&mut app, "hidden");
    for verbose in [false, true] {
        if verbose {
            app.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
        }
        let hidden = screen(&mut app, 80, 24);
        assert!(hidden.contains(" Thinking • "), "{hidden}");
        assert!(
            !hidden.contains("PRIVATE") && !hidden.contains("✻"),
            "{hidden}"
        );
    }
    app.apply(Update::Stream(Stream::Text("Visible answer".into())));
    let provisional = screen(&mut app, 80, 24);
    assert!(provisional.contains("● Visible answer▍"), "{provisional}");
    assert!(
        !provisional.contains("PRIVATE") && !provisional.contains("✻"),
        "{provisional}"
    );

    app.apply(Update::Stream(Stream::Clear));
    app.apply(Update::Reasoning("PRIVATE first\nPRIVATE last".into()));
    app.apply(Update::Reply("Visible answer".into()));
    let committed = screen(&mut app, 80, 24);
    assert!(committed.contains("● Visible answer"), "{committed}");
    assert!(
        !committed.contains("PRIVATE") && !committed.contains("✻"),
        "{committed}"
    );
    assert!(!committed.contains("▍"), "{committed}");
    // A hidden live cell must not add an empty spacer before the answer.
    let answer_row = |text: &str| {
        text.lines()
            .position(|line| line.contains("● Visible answer"))
    };
    assert_eq!(answer_row(&provisional), answer_row(&committed));
}

#[test]
fn thinking_full_wraps_and_survives_mode_changes_and_commit() {
    use crate::transport::Stream;

    const REASONING: &str = "first thought with enough words to wrap\nlast thought";
    let mut app = app();
    thinking_command(&mut app, "full");
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(REASONING.into())));
    for committed in [false, true] {
        if committed {
            app.apply(Update::Stream(Stream::Clear));
            app.apply(Update::Reasoning(REASONING.into()));
        }
        let wide = screen(&mut app, 80, 24);
        assert!(
            wide.contains("✻ first thought with enough words to wrap"),
            "{wide}"
        );
        assert!(wide.contains("last thought"), "{wide}");
        let narrow = screen(&mut app, 30, 24);
        assert!(narrow.contains("✻ first thought with"), "{narrow}");
        assert!(
            narrow.contains("words to wrap") && narrow.contains("last thought"),
            "{narrow}"
        );
        assert_eq!(narrow.matches('✻').count(), 1, "{narrow}");
        for _ in 0..2 {
            app.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
            let full = screen(&mut app, 30, 24);
            assert!(full.contains("last thought"), "{full}");
        }
        thinking_command(&mut app, "collapsed");
        let collapsed = screen(&mut app, 80, 24);
        // One row: the latest while it streams, the first once committed.
        let (shown, folded) = if committed {
            (
                "✻ first thought with enough words to wrap …",
                "last thought",
            )
        } else {
            ("✻ last thought", "first thought")
        };
        assert!(collapsed.contains(shown), "{collapsed}");
        assert!(!collapsed.contains(folded), "{collapsed}");
        thinking_command(&mut app, "full");
    }
}

#[test]
fn ctrl_o_toggles_detailed_tools_without_touching_reasoning() {
    use crate::transport::Stream;

    let mut app = app();
    app.apply(Update::TurnStarted);
    app.apply(Update::ToolCall {
        id: "tool".into(),
        name: "bash".into(),
        arguments: "{}".into(),
    });
    app.apply(Update::ToolResult {
        id: "tool".into(),
        output: "one\ntwo\nthree\nfour\nTOOL DETAILS".into(),
        error: false,
        diffs: None,
    });
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(
        "first thought\nlast thought".into(),
    )));
    for committed in [false, true] {
        if committed {
            app.apply(Update::Stream(Stream::Clear));
            app.apply(Update::Reasoning("first thought\nlast thought".into()));
        }
        // One row: the latest while it streams, the first once committed.
        let (shown, folded) = if committed {
            ("✻ first thought", "last thought")
        } else {
            ("✻ last thought", "first thought")
        };
        for detailed in [true, false] {
            app.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
            assert_eq!(app.display == Display::Detailed, detailed);
            assert_eq!(app.thinking, Thinking::Collapsed);
            let text = screen(&mut app, 80, 24);
            // Reasoning stays collapsed in both views.
            assert!(text.contains(shown), "{text}");
            assert!(!text.contains(folded), "{text}");
            assert_eq!(text.contains("TOOL DETAILS"), detailed, "{text}");
        }
    }
}

#[test]
fn connecting_and_queued_prompts_are_visible() {
    let mut app = App::new(Info::default());
    let text = screen(&mut app, 60, 12);
    assert!(text.contains("Connecting to") && text.contains("Waiting for Harness…"));
    assert!(!text.contains("Enter send"));
    app.apply(Update::Ready);
    app.apply(Update::Running(true));
    app.apply(Update::Inbox {
        start: 0,
        removed: 0,
        inserted: vec!["next one".into()],
        canceled: false,
    });
    let text = screen(&mut app, 60, 12);
    assert!(text.contains("queued  next one"), "{text}");
    app.apply(Update::Disconnected("gone".into()));
    let text = screen(&mut app, 60, 12);
    assert!(text.contains("Harness disconnected") && text.contains("Harness is not running"));
    assert!(!text.contains("Enter send"));
}

#[test]
fn queue_rows_sanitize_raw_prompt_display_and_keep_raw_storage() {
    let mut app = app();
    app.apply(Update::Running(true));
    let raw = "one\x1b[31m\u{202e}two\u{2028}three\u{2029}\tfour\nfive";
    app.apply(Update::Inbox {
        start: 0,
        removed: 0,
        inserted: vec![raw.into()],
        canceled: false,
    });
    assert_eq!(app.queued().next(), Some(raw), "queue storage stays raw");
    let text = screen(&mut app, 90, 24);
    assert_no_unsafe_frame(&text);
    assert!(text.contains("queued"), "{text}");
    assert!(text.contains("one") && text.contains("two"), "{text}");
    assert!(text.contains('\u{fffd}'), "{text}");
    assert!(text.contains("; "), "line breaks stay separated: {text}");
    assert_eq!(app.queued().next(), Some(raw), "drawing leaves queue raw");
}

#[test]
fn toast_line_break_reads_as_a_space_in_the_footer() {
    let mut app = app();
    app.toast = Some((
        "Could not read presets: first\nsecond".into(),
        Tone::Error,
        Instant::now(),
    ));
    let text = screen(&mut app, 100, 24);
    assert!(text.contains("first second"), "{text}");
    assert!(!text.contains('\u{fffd}'), "{text}");
}

#[test]
fn header_footer_toast_staged_and_voice_text_is_sanitized_at_draw() {
    let mut app = app();
    let raw_cwd = "/work/\u{202e}proj\u{2028}\x1b";
    app.apply(Update::Cwd(raw_cwd.into()));
    assert_eq!(app.info.cwd, raw_cwd, "cwd storage stays raw");
    app.toast = Some((
        "stale\u{202e}\u{2028}\x1btoast".into(),
        Tone::Warning,
        Instant::now(),
    ));
    app.staged.push(crate::attachments::Image {
        name: "img\u{202e}\u{2028}\x1b.png".into(),
        mime: "image/png",
        bytes: 10,
        data: Default::default(),
        file: None,
    });
    app.voice_error = Some("voice\u{202e}\u{2028}\x1b error".into());
    let text = screen(&mut app, 100, 24);
    assert_no_unsafe_frame(&text);
    assert!(text.contains('\u{fffd}'), "{text}");
    assert!(text.contains("/work/"), "{text}");
    assert!(text.contains("img"), "{text}");
    assert!(text.contains("voice"), "{text}");
    assert!(text.contains("toast"), "{text}");
    assert!(
        text.lines()
            .next()
            .is_some_and(|line| line.contains("/work/")),
        "header cwd: {text}"
    );
    assert!(
        text.lines()
            .last()
            .is_some_and(|line| line.contains("/work/")),
        "footer cwd: {text}"
    );

    app.voice_error = None;
    app.voice_mode = crate::voice::Mode::Hold;
    app.voice_state = crate::voice::State::Recording;
    app.voice_partial = "partial\u{202e}\u{2028}\x1b text".into();
    let text = screen(&mut app, 100, 24);
    assert_no_unsafe_frame(&text);
    assert!(text.contains("partial"), "{text}");
    assert!(text.contains('\u{fffd}'), "{text}");
}

#[test]
fn canceled_queue_rows_disappear_without_becoming_transcript_prompts() {
    let mut app = app();
    app.apply(Update::Running(true));
    let queued: Vec<_> = ["one", "two", "three", "four", "five"]
        .into_iter()
        .map(Into::into)
        .collect();
    app.apply(Update::Inbox {
        start: 0,
        removed: 0,
        inserted: queued,
        canceled: false,
    });
    let text = screen(&mut app, 60, 16);
    assert!(text.contains("+3 more queued"), "{text}");
    for _ in 0..5 {
        app.apply(Update::Inbox {
            start: 0,
            removed: 1,
            inserted: vec![],
            canceled: true,
        });
    }
    let text = screen(&mut app, 60, 16);
    assert!(!text.contains("queued"), "{text}");
    assert!(
        !text.contains("› one") && !text.contains("› five"),
        "{text}"
    );
}

#[test]
fn footer_distinguishes_pending_and_queued_submissions() {
    let mut app = app();
    app.paste("first");
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let text = screen(&mut app, 40, 16);
    assert!(
        text.contains("sending…") && text.contains("› first"),
        "{text}"
    );
    assert!(
        !text.contains("Enter send") && !text.contains("Enter queue"),
        "{text}"
    );
    app.apply(Update::Running(true));
    app.apply(Update::Accepted);
    assert!(screen(&mut app, 40, 16).contains("Enter queue"));

    app.paste("follow-up");
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let text = screen(&mut app, 40, 16);
    assert!(
        text.contains("sending…") && !text.contains("Enter queue"),
        "{text}"
    );
    app.apply(Update::Rejected("fixture refusal".into()));
    assert_eq!(app.draft.text(), "follow-up");
    assert!(screen(&mut app, 80, 16).contains("draft kept"));
}

#[test]
fn tool_output_picker_jumps_to_one_result_and_preserves_the_draft() {
    let mut app = app();
    for (id, path) in [("1", "first"), ("2", "second")] {
        app.apply(Update::ToolCall {
            id: id.into(),
            name: "read_file".into(),
            arguments: format!(r#"{{"path":"{path}"}}"#),
        });
        app.apply(Update::ToolResult {
            id: id.into(),
            output: (1..=8).map(|n| format!("{path}-{n}\n")).collect(),
            error: false,
            diffs: None,
        });
    }
    app.apply(Update::Reply("later\n\n".repeat(35)));
    app.paste("keep my draft");
    assert!(!screen(&mut app, 64, 22).contains("first-8"));

    let picker = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    app.key(picker);
    assert!(screen(&mut app, 64, 22).contains("Tool results"));
    app.paste("first");
    app.key(enter);
    let text = screen(&mut app, 64, 22);
    assert!(
        text.contains("first-8") && !text.contains("second-8"),
        "{text}"
    );
    assert!(text.contains("keep my draft") && !text.contains("Tool results"));

    app.key(picker);
    app.paste("second");
    app.key(enter);
    let text = screen(&mut app, 64, 22);
    assert!(text.contains("second-8"), "{text}");
    assert!(
        app.transcript
            .tool_outputs()
            .any(|(tool, pinned)| tool.id == "1" && !pinned)
    );
}

#[test]
fn plan_review_waits_with_a_static_status() {
    use crate::transport::{Question, Questions};
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    app.apply(Update::Questions(Questions {
        ticket: 7,
        request: "plan".into(),
        items: vec![Question {
            id: "plan-review".into(),
            header: Some("Plan review".into()),
            question: "Approve this plan and leave plan mode?".into(),
            detail: Some(format!("# Plan\n\n{}", many_line_reply(40))),
            options: vec![("Approve".into(), None), ("Keep planning".into(), None)],
            multi: false,
            plan_review: true,
        }],
    }));
    let text = screen(&mut app, 80, 20);
    assert!(text.contains("Plan ready · awaiting approval"), "{text}");
    assert!(!text.contains("Working"), "{text}");
    assert!(text.contains("Harness asks"), "{text}");

    let narrow = screen(&mut app, 24, 20);
    assert!(narrow.contains("Plan ready"), "{narrow}");
    assert!(!narrow.contains("awaiting approval"), "{narrow}");

    app.apply(Update::QuestionsWithdrawn {
        request: "plan".into(),
    });
    let resumed = screen(&mut app, 80, 20);
    assert!(!resumed.contains("Plan ready"), "{resumed}");
    assert!(resumed.contains("Working"), "{resumed}");
}

#[test]
fn a_cancellable_compaction_shows_the_escape_cue() {
    use crate::transport::Compaction;
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Compaction(Compaction::Started {
        id: "m".into(),
        turn: None,
    }));
    let wide = screen(&mut app, 80, 14);
    assert!(wide.contains("Compacting context…"), "{wide}");
    assert!(wide.contains("Esc cancel"), "{wide}");
    assert!(!wide.contains("Esc interrupt"), "{wide}");
}

#[test]
fn compaction_takes_the_activity_row_at_every_width() {
    use crate::transport::{Compaction, CompactionOutcome, Question, Questions};
    let mut app = app();
    let idle = screen(&mut app, 80, 14);
    assert!(!idle.contains("Compacting"), "{idle}");

    // A standalone attempt between turns has no turn and no interrupt cue.
    app.apply(Update::Compaction(Compaction::Started {
        id: "m".into(),
        turn: None,
    }));
    let wide = screen(&mut app, 80, 14);
    assert!(
        wide.lines()
            .any(|line| line.starts_with(" Compacting context… • ")),
        "{wide}"
    );
    assert!(!wide.contains("Esc interrupt"), "{wide}");
    let narrow = screen(&mut app, 22, 14);
    assert!(
        narrow
            .lines()
            .any(|line| line.starts_with(" Compacting… •")),
        "{narrow}"
    );
    assert!(!narrow.contains("context"), "{narrow}");
    app.apply(Update::Compaction(Compaction::Ended {
        id: "m".into(),
        outcome: CompactionOutcome::Succeeded,
    }));
    let settled = screen(&mut app, 80, 14);
    assert!(!settled.contains("Compacting"), "{settled}");
    assert!(settled.contains("✓ Context compacted"), "{settled}");

    // Inside a turn it replaces the turn's verb, then hands it back.
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    app.apply(Update::Compaction(Compaction::Started {
        id: "a".into(),
        turn: Some(1),
    }));
    let turn = screen(&mut app, 80, 14);
    assert!(turn.contains("Compacting context…"), "{turn}");
    assert!(!turn.contains("Working"), "{turn}");

    // A question waiting for the user keeps its static status.
    app.apply(Update::Questions(Questions {
        ticket: 3,
        request: "q".into(),
        items: vec![Question {
            id: "pick".into(),
            header: None,
            question: "Which one?".into(),
            detail: None,
            options: vec![("A".into(), None), ("B".into(), None)],
            multi: false,
            plan_review: false,
        }],
    }));
    let asking = screen(&mut app, 80, 20);
    assert!(asking.contains("Waiting for your response"), "{asking}");
    assert!(!asking.contains("Compacting"), "{asking}");
    app.apply(Update::QuestionsWithdrawn {
        request: "q".into(),
    });
    app.apply(Update::Compaction(Compaction::Ended {
        id: "a".into(),
        outcome: CompactionOutcome::Failed("summary too large".into()),
    }));
    let resumed = screen(&mut app, 80, 14);
    assert!(resumed.contains("Working"), "{resumed}");
    assert!(
        resumed.contains("Compaction failed: summary too large"),
        "{resumed}"
    );
}

#[test]
fn compaction_verb_shortens_exactly_at_its_boundary() {
    use crate::transport::Compaction;
    // " " + "Compacting context…" (19) + " • " + "59s" = 26 cells.
    // The elapsed reserve is ELAPSED_MIN_WIDTH (3), the widest sub-minute
    // label (`59s`), even though this render shows `0s`: do not shrink it
    // to 2, or the verb would be clipped later in the first minute.
    let boundary = 1 + COMPACTING.width() + ACTIVITY_DETAIL_SEPARATOR.width() + 3;
    assert_eq!(boundary, 26);
    assert!(verb_fits(COMPACTING, 0, boundary));
    assert!(!verb_fits(COMPACTING, 0, boundary - 1));
    // An Escape cue and its separator move the boundary by their width.
    let cue = ACTIVITY_DETAIL_SEPARATOR.width() + "Esc to latest".width();
    assert!(verb_fits(COMPACTING, cue, boundary + cue));
    assert!(!verb_fits(COMPACTING, cue, boundary + cue - 1));

    let mut app = app();
    app.apply(Update::Compaction(Compaction::Started {
        id: "m".into(),
        turn: None,
    }));
    let fits = screen(&mut app, boundary as u16, 14);
    assert!(
        fits.lines()
            .any(|line| line.starts_with(" Compacting context… • 0s")),
        "{fits}"
    );
    let short = screen(&mut app, boundary as u16 - 1, 14);
    assert!(
        short
            .lines()
            .any(|line| line.starts_with(" Compacting… • 0s")),
        "{short}"
    );
    assert!(!short.contains("context"), "{short}");
}

#[test]
fn ordinary_questions_wait_statically_too() {
    use crate::transport::{Question, Questions};
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(Update::Questions(Questions {
        ticket: 8,
        request: "question".into(),
        items: vec![Question {
            id: "choice".into(),
            header: None,
            question: "Which route?".into(),
            detail: None,
            options: vec![("One".into(), None)],
            multi: false,
            plan_review: false,
        }],
    }));
    let text = screen(&mut app, 80, 20);
    assert!(text.contains("Waiting for your response"), "{text}");
    assert!(!text.contains("Working"), "{text}");
}

#[test]
fn approval_panel_replaces_the_composer_with_yes_and_no() {
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(Update::Approval(crate::transport::Approval {
        ticket: 1,
        tool: "fixture-write".into(),
        call: None,
        reason: Some("write approval marker".into()),
        child_session: None,
        arguments: None,
    }));
    assert!(screen(&mut app, 70, 20).contains("Allow fixture-write?"));
    assert!(app.decision_input_idle());
    let text = screen(&mut app, 70, 20);
    assert!(text.contains("Permission"), "{text}");
    assert!(text.contains("Allow fixture-write?"), "{text}");
    assert!(
        text.contains("Harness did not show this call's details here."),
        "{text}"
    );
    assert!(text.contains("reason write approval marker"), "{text}");
    assert!(text.contains("  Yes") && text.contains("❯ No"), "{text}");
    assert!(
        text.contains("↑↓ select · enter confirm · esc cancel"),
        "{text}"
    );
    assert!(!text.contains("Ctrl+Y") && !text.contains("Ctrl+N"));
    assert!(!text.contains("enter choose"));
    assert!(!text.contains("Type a message"));
    screen(&mut app, 12, 5);
}

#[test]
fn approval_panel_prioritizes_context_and_choices_at_small_sizes() {
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(Update::ToolCall {
        id: "a".into(),
        name: "write_file".into(),
        arguments: r#"{"path":"marker.txt"}"#.into(),
    });
    app.apply(Update::Approval(crate::transport::Approval {
        ticket: 1,
        tool: "write_file".into(),
        call: Some("a".into()),
        reason: Some("Update the marker. ".repeat(60)),
        child_session: None,
        arguments: None,
    }));
    assert!(app.decision_input_idle());
    for (width, height) in [(80, 24), (44, 10), (36, 6)] {
        let text = screen(&mut app, width, height);
        assert!(text.contains("Allow write_file?"), "{text}");
        assert!(text.contains("❯ Yes") && text.contains("  No"), "{text}");
        if height > 6 {
            assert!(
                text.contains("↑↓ select · enter confirm · esc cancel"),
                "{text}"
            );
        }
        if height == 24 {
            assert!(
                text.contains("marker.txt") && text.contains("reason Update"),
                "{text}"
            );
        }
    }
}

#[test]
fn subagent_approval_renders_the_full_child_command_without_a_transcript() {
    use crate::transport::Approval;
    let mut app = app();
    app.apply(Update::Running(true));
    let long = format!("echo {}", "x".repeat(72));
    let command = format!("printf '%s\\n' first\n{long}\nprintf '%s\\n' last");
    app.apply(Update::Approval(Approval {
        ticket: 1,
        tool: "bash".into(),
        call: Some("child-call".into()),
        reason: None,
        child_session: Some("child".into()),
        arguments: Some(serde_json::json!({"command": command}).to_string()),
    }));
    assert!(app.decision_input_idle());
    let text = screen(&mut app, 120, 30);
    assert!(text.contains("Allow bash?"), "{text}");
    assert!(text.contains("(from a subagent)"), "{text}");
    assert!(text.contains("printf '%s\\n' first"), "{text}");
    assert!(text.contains(&long), "{text}");
    assert!(text.contains("printf '%s\\n' last"), "{text}");
    assert!(
        !text.contains("Harness did not show this call's details here."),
        "{text}"
    );
    assert!(text.contains("❯ Yes") && text.contains("  No"), "{text}");
}

#[test]
fn root_and_subagent_approvals_with_the_same_call_id_do_not_mix() {
    use crate::transport::Approval;
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(Update::ToolCall {
        id: "same-call".into(),
        name: "bash".into(),
        arguments: serde_json::json!({"command": "echo root command"}).to_string(),
    });
    let panel = |text: &str| {
        let start = text
            .lines()
            .position(|line| line.contains("Allow bash?"))
            .unwrap();
        text.lines().skip(start).collect::<Vec<_>>().join("\n")
    };

    app.apply(Update::Approval(Approval {
        ticket: 1,
        tool: "bash".into(),
        call: Some("same-call".into()),
        reason: None,
        child_session: None,
        arguments: None,
    }));
    let root = panel(&screen(&mut app, 90, 26));
    assert!(root.contains("echo root command"), "{root}");
    assert!(!root.contains("echo child command"), "{root}");
    assert!(!root.contains("Harness did not show"), "{root}");
    assert!(root.contains("❯ Yes"), "{root}");
    app.apply(Update::ApprovalSettled { ticket: 1 });

    app.apply(Update::Approval(Approval {
        ticket: 2,
        tool: "bash".into(),
        call: Some("same-call".into()),
        reason: None,
        child_session: Some("child".into()),
        arguments: Some(serde_json::json!({"command": "echo child command"}).to_string()),
    }));
    let child = panel(&screen(&mut app, 90, 26));
    assert!(child.contains("echo child command"), "{child}");
    assert!(!child.contains("echo root command"), "{child}");
    assert!(!child.contains("Harness did not show"), "{child}");
    assert!(child.contains("❯ Yes"), "{child}");
    app.apply(Update::ApprovalSettled { ticket: 2 });

    // A child approval without its own arguments never falls back to the
    // root transcript's call with the same id.
    app.apply(Update::Approval(Approval {
        ticket: 3,
        tool: "bash".into(),
        call: Some("same-call".into()),
        reason: None,
        child_session: Some("child".into()),
        arguments: None,
    }));
    let missing = panel(&screen(&mut app, 90, 26));
    assert!(
        missing.contains("Harness did not show this call's details here."),
        "{missing}"
    );
    assert!(!missing.contains("echo root command"), "{missing}");
    assert!(
        missing.contains("❯ No") && missing.contains("  Yes"),
        "{missing}"
    );
    assert!(app.decision_input_idle());
    assert_eq!(
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Some(crate::app::Effect::Respond(
            3,
            crate::transport::Reply::Approval(crate::transport::Outcome::Reject)
        ))
    );
}

#[test]
fn slash_popup_keeps_the_composer_and_footer_anchored() {
    let mut app = app();
    let before = screen(&mut app, 60, 20);
    app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    let text = screen(&mut app, 60, 20);
    assert!(
        text.contains("/model") && text.contains("/sessions"),
        "{text}"
    );
    assert!(text.contains("Enter run"), "{text}");
    let composer_row = |text: &str| {
        text.lines()
            .position(|line| line.contains("fixture/fixture"))
    };
    assert_eq!(composer_row(&before), composer_row(&text));
}

#[test]
fn long_transcripts_render_quickly() {
    let mut app = app();
    for index in 0..3000 {
        app.apply(Update::Reply(format!(
            "Reply {index} with **bold**, `code` and a list:\n\n- one\n- two"
        )));
    }
    screen(&mut app, 120, 50);
    let started = std::time::Instant::now();
    for _ in 0..20 {
        screen(&mut app, 120, 50);
    }
    // Cached layout + windowed rows: a frame must not scale with history.
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

fn screen_at(app: &mut App, width: u16, height: u16, now: Instant) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            render_at(app, frame, now);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol().to_owned())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The row just above the composer's top border.
fn rule(text: &str) -> &str {
    let rows: Vec<_> = text.lines().collect();
    let composer = rows.iter().position(|row| row.starts_with('╭')).unwrap();
    rows[composer - 1]
}

/// Transcript rows by screen position, so a geometry change shows up as
/// the same text moving to another row.
fn transcript_rows(text: &str) -> Vec<(usize, String)> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| line.contains("notice line"))
        .map(|(row, line)| (row, line.trim_end().to_owned()))
        .collect()
}

fn long_app() -> App {
    let mut app = app();
    for line in 0..60 {
        app.apply(Update::Notice(format!("notice line {line:02}")));
    }
    app
}

fn key_at(app: &mut App, code: KeyCode, now: Instant) {
    app.key_at(KeyEvent::new(code, KeyModifiers::NONE), now);
}

#[test]
fn reading_history_survives_eviction_from_a_full_transcript() {
    let mut app = app();
    for line in 0..520 {
        app.apply(Update::Notice(format!("notice line {line:04}")));
    }
    let now = Instant::now();
    screen_at(&mut app, 60, 16, now);
    for _ in 0..20 {
        app.key_at(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE), now);
    }
    let before = screen_at(&mut app, 60, 16, now + GLIDE);
    let top = |text: &str| {
        text.lines()
            .find(|line| line.contains("notice line"))
            .map(str::to_owned)
    };
    let anchored = top(&before).unwrap();
    // Harness keeps talking: each new cell evicts the oldest one.
    for line in 520..550 {
        app.apply(Update::Notice(format!("notice line {line:04}")));
    }
    let after = screen_at(&mut app, 60, 16, now + GLIDE * 2);
    assert_eq!(top(&after).unwrap(), anchored, "{after}");
    assert!(rule(&after).contains("Esc to latest"), "{after}");
}

#[test]
fn row_above_composer_is_blank_at_tail_and_carries_the_way_back() {
    let mut app = long_app();
    let now = Instant::now();
    let text = screen_at(&mut app, 60, 16, now);
    assert_eq!(rule(&text), "", "no rule between transcript and composer");
    assert!(!text.contains("Esc to latest"), "{text}");

    key_at(&mut app, KeyCode::PageUp, now);
    let text = screen_at(&mut app, 60, 16, now + GLIDE);
    assert!(
        !rule(&text).contains('─')
            && rule(&text)
                .trim_end()
                .ends_with("more lines · Esc to latest"),
        "{text}"
    );
    assert_eq!(text.matches("Esc to latest").count(), 1, "{text}");
    let rows: Vec<_> = text.lines().collect();
    let above = rows.iter().position(|row| row.starts_with('╭')).unwrap() - 1;
    assert!(rows[..above].iter().all(|row| !row.contains('↓')), "{text}");
    // Too narrow for the long label: the short one, in the same row.
    let text = screen_at(&mut app, 24, 16, now + GLIDE * 2);
    assert!(rule(&text).contains("· Esc"), "{text}");
}

#[test]
fn history_cues_follow_the_drawn_viewport_through_a_glide() {
    let mut app = long_app();
    let now = Instant::now();
    screen_at(&mut app, 60, 16, now);
    key_at(&mut app, KeyCode::PageUp, now);
    // Asked for history, but the first frame is still the tail.
    let first = screen_at(&mut app, 60, 16, now);
    assert!(!first.contains("Esc to latest"), "{first}");
    let counts: Vec<usize> = [30, 60, 90, 120]
        .into_iter()
        .map(|ms| {
            let text = screen_at(&mut app, 60, 16, now + Duration::from_millis(ms));
            let rule = rule(&text);
            let start = rule.find('↓').unwrap() + '↓'.len_utf8();
            rule[start..]
                .split_whitespace()
                .next()
                .unwrap()
                .parse()
                .unwrap()
        })
        .collect();
    assert!(
        counts.windows(2).all(|pair| pair[0] <= pair[1]),
        "{counts:?}"
    );
    assert!(counts[0] > 0);
}

#[test]
fn a_blank_row_sets_the_transcript_apart_on_tall_terminals() {
    for (height, blank) in [(24, true), (20, true), (19, false), (10, false)] {
        let mut app = long_app();
        app.apply(Update::Running(true));
        let text = screen(&mut app, 60, height);
        let rows: Vec<_> = text.lines().collect();
        let activity = rows.iter().position(|row| row.contains("Working")).unwrap();
        let above = rows[activity - 1].trim_end_matches(['│', '┃']).trim();
        assert_eq!(above.is_empty(), blank, "{height}: {text}");
    }
}

#[test]
fn prompt_history_opens_right_above_the_composer() {
    let mut app = app();
    app.history = vec!["first prompt".into()];
    app.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    let text = screen(&mut app, 80, 24);
    let rows: Vec<_> = text.lines().collect();
    let top = rows
        .iter()
        .position(|row| row.starts_with("╭ Prompt history"))
        .unwrap_or_else(|| panic!("{text}"));
    assert!(rows[top + 4].starts_with('╰'), "{text}");
    assert!(rows[top + 6].starts_with('╭'), "{text}");
}

#[test]
fn no_output_turn_keeps_transcript_rows_fixed() {
    for (width, height) in [(80, 24), (60, 16), (42, 14), (34, 10), (24, 8)] {
        let mut app = long_app();
        let now = Instant::now();
        let idle = screen_at(&mut app, width, height, now);
        let rows = transcript_rows(&idle);
        assert!(!rows.is_empty(), "{width}x{height}: {idle}");
        assert!(idle.contains('╭'), "{width}x{height}: {idle}");

        app.apply(Update::Running(true));
        let busy = screen_at(&mut app, width, height, now);
        assert_eq!(
            rows,
            transcript_rows(&busy),
            "{width}x{height}: turn start moved transcript rows\n{idle}\n---\n{busy}"
        );
        assert!(busy.contains("Working"), "{width}x{height}: {busy}");

        app.apply(Update::Running(false));
        let finished = screen_at(&mut app, width, height, now);
        assert_eq!(
            rows,
            transcript_rows(&finished),
            "{width}x{height}: turn finish moved transcript rows\n{idle}\n---\n{finished}"
        );
        assert!(finished.contains('╭'), "{width}x{height}: {finished}");
    }
}

#[test]
fn no_output_turn_keeps_browsing_geometry_cues_and_tokens_stable() {
    let mut app = long_app();
    let now = Instant::now();
    screen_at(&mut app, 60, 16, now);
    key_at(&mut app, KeyCode::PageUp, now);
    let scrolled = screen_at(&mut app, 60, 16, now + GLIDE);
    let view = app.selection.view().unwrap();
    assert!(app.viewport.showing_history(), "{scrolled}");
    let hidden = app.viewport.hidden_below();
    assert!(hidden > 0);
    let rows = transcript_rows(&scrolled);

    app.apply(Update::Running(true));
    app.apply(Update::Usage {
        input: 0,
        output: 1_234,
        prompt_tokens: None,
        route: None,
    });
    app.advance_tokens(Instant::now() + CATCH_UP);
    let busy = screen_at(&mut app, 60, 16, now + GLIDE);
    assert_eq!(app.selection.view(), Some(view), "{busy}");
    assert_eq!(app.viewport.hidden_below(), hidden, "{busy}");
    assert!(app.viewport.showing_history(), "{busy}");
    assert_eq!(rows, transcript_rows(&busy), "{busy}");
    assert!(busy.contains("Working"), "{busy}");
    assert!(busy.contains(&format!("↓ {hidden} · Esc")), "{busy}");
    assert!(busy.contains("↓1234"), "{busy}");
    assert!(!busy.contains("1234 tokens"), "{busy}");
    assert!(
        !busy.contains("more lines"),
        "the status row owns the compact cue: {busy}"
    );

    app.apply(Update::Running(false));
    let finished = screen_at(&mut app, 60, 16, now + GLIDE);
    assert_eq!(app.selection.view(), Some(view), "{finished}");
    assert_eq!(rows, transcript_rows(&finished), "{finished}");
    assert!(app.viewport.showing_history(), "{finished}");
    assert!(
        rule(&finished).contains("more lines · Esc to latest"),
        "the free divider row keeps the full cue: {finished}"
    );
}

#[test]
fn connection_and_cwd_statuses_keep_the_way_back_cue() {
    let mut app = long_app();
    let now = Instant::now();
    screen_at(&mut app, 60, 16, now);
    key_at(&mut app, KeyCode::PageUp, now);
    let scrolled = screen_at(&mut app, 60, 16, now + GLIDE);
    let hidden = app.viewport.hidden_below();
    assert!(hidden > 0, "{scrolled}");
    let cue = format!("↓ {hidden} · Esc");

    for (connection, label) in [
        (Connection::Lost, "Harness disconnected"),
        (Connection::Unattached, "No session attached"),
        (Connection::Connecting, "Connecting to Harness"),
        (Connection::Resuming, "Reopening session"),
    ] {
        app.connection = connection;
        let text = screen_at(&mut app, 60, 16, now + GLIDE);
        assert!(text.contains(label), "{label}: {text}");
        assert_eq!(text.matches(&cue).count(), 1, "{label}: {text}");
        assert!(app.viewport.showing_history(), "{label}: {text}");
        assert!(!text.contains("more lines"), "{label}: {text}");
    }

    app.connection = Connection::Ready;
    app.cwd_pending = true;
    let text = screen_at(&mut app, 60, 16, now + GLIDE);
    assert!(text.contains("Changing working directory"), "{text}");
    assert!(text.contains(&cue), "{text}");
}

#[test]
fn narrow_status_keeps_the_compact_cue_whole() {
    let mut app = long_app();
    let now = Instant::now();
    screen_at(&mut app, 24, 16, now);
    key_at(&mut app, KeyCode::PageUp, now);
    screen_at(&mut app, 24, 16, now + GLIDE);
    let hidden = app.viewport.hidden_below();
    assert!(hidden > 0);

    app.apply(Update::Running(true));
    let text = screen_at(&mut app, 24, 16, now + GLIDE);
    assert!(text.contains("Working"), "{text}");
    assert!(
        text.contains(&format!("↓ {hidden} · Esc")),
        "the compact cue leads the status details: {text}"
    );
}

#[test]
fn interrupt_cue_yields_to_the_way_back_while_browsing() {
    let mut app = long_app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    let now = Instant::now();
    let tail = screen_at(&mut app, 60, 16, now);
    assert!(tail.contains("Esc interrupt"), "{tail}");
    app.stopping = true;
    let stopping = screen_at(&mut app, 60, 16, now);
    assert!(stopping.contains("Stopping…"), "{stopping}");
    assert!(!stopping.contains("Esc interrupt"), "{stopping}");
    app.stopping = false;

    key_at(&mut app, KeyCode::PageUp, now);
    let browsing = screen_at(&mut app, 60, 16, now + GLIDE);
    assert!(browsing.contains("· Esc"), "{browsing}");
    assert!(!browsing.contains("Esc interrupt"), "{browsing}");
}

#[test]
fn the_composer_is_brightest_while_it_takes_input_and_never_filled() {
    for id in ["tide", "ember", "paper", "contrast", "plain"] {
        theme::with_test_palette(id, || {
            let t = theme::get();
            let mut app = app();
            app.effort = Some("high".into());
            let look = |app: &mut App| {
                let buffer = render_buffer(app, 60, 20);
                let top = (0..20)
                    .rev()
                    .find(|&y| buffer[(0, y)].symbol() == "╭")
                    .unwrap();
                (buffer[(0, top)].fg, buffer[(1, top + 1)].bg, buffer, top)
            };
            let (border, fill, buffer, top) = look(&mut app);
            assert_eq!(Some(border), t.focus_border().fg, "{id}");
            assert_eq!(fill, ratatui::style::Color::Reset, "{id}");
            // `fixture/fixture · high ╮`: the effort has its own colour.
            assert_eq!(buffer[(57, top)].symbol(), "h", "{id}");
            assert_eq!(buffer[(57, top)].fg, t.accent, "{id}");
            assert_eq!(buffer[(45, top)].fg, t.text, "{id}");

            app.plan_mode = true;
            assert_eq!(look(&mut app).0, t.warn, "{id}");
            app.plan_mode = false;

            app.modal = Some(crate::modal::Modal::Picker {
                picker: Box::new(crate::picker::Picker::new("Theme", "", "none").docked()),
                kind: crate::modal::PickerKind::DisplayModes,
            });
            let (border, fill, ..) = look(&mut app);
            assert_eq!(border, t.chrome, "{id}");
            assert_eq!(fill, ratatui::style::Color::Reset, "{id}");
        });
    }
}

#[test]
fn composer_recedes_while_reading_history() {
    let dim = |app: &mut App, at: Instant| {
        let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
        terminal
            .draw(|frame| {
                render_at(app, frame, at);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let row = (0..16).find(|&y| buffer[(0, y)].symbol() == "╭").unwrap();
        buffer[(0, row)].modifier.contains(Modifier::DIM)
    };
    // The palette is process-global: hold the test lock so a concurrent
    // contrast test cannot switch it mid-render.
    theme::with_test_palette("tide", || {
        let mut app = long_app();
        let now = Instant::now();
        assert!(!dim(&mut app, now));
        key_at(&mut app, KeyCode::PageUp, now);
        assert!(dim(&mut app, now + GLIDE));
        key_at(&mut app, KeyCode::Esc, now + GLIDE);
        assert!(!dim(&mut app, now + GLIDE), "Escape returns at once");
    });
    // High contrast avoids dim text by design.
    theme::with_test_palette("contrast", || {
        let mut app = long_app();
        let now = Instant::now();
        key_at(&mut app, KeyCode::PageUp, now);
        assert!(!dim(&mut app, now + GLIDE));
    });
}

#[test]
fn tool_jumps_and_resizes_snap_without_gliding() {
    let mut app = long_app();
    let now = Instant::now();
    screen_at(&mut app, 60, 16, now);
    key_at(&mut app, KeyCode::PageUp, now);
    screen_at(&mut app, 60, 16, now + Duration::from_millis(30));
    assert!(app.viewport.animating());
    // Height change mid-glide.
    screen_at(&mut app, 60, 20, now + Duration::from_millis(40));
    assert!(!app.viewport.animating());
    key_at(&mut app, KeyCode::PageUp, now + Duration::from_millis(50));
    screen_at(&mut app, 60, 20, now + Duration::from_millis(60));
    // Width change mid-glide reflows and snaps.
    screen_at(&mut app, 44, 20, now + Duration::from_millis(70));
    assert!(!app.viewport.animating());
    assert!(app.viewport.showing_history());
}

#[test]
fn composer_caret_stays_inside_the_box_at_every_width() {
    for width in 4..=14 {
        for draft in ["", "漢字漢字漢字", "word word word", "abcdefghijklmnop"] {
            let mut app = app();
            app.draft.set(draft);
            let mut terminal = Terminal::new(TestBackend::new(width, 12)).unwrap();
            terminal.draw(|frame| render(&mut app, frame)).unwrap();
            let position = terminal.get_cursor_position().unwrap();
            let buffer = terminal.backend().buffer();
            let top = (0..12).find(|&y| buffer[(0, y)].symbol() == "╭");
            if let Some(top) = top {
                assert!(
                    position.x >= 1 && position.x <= width - 2,
                    "{width} {draft:?} {position:?}"
                );
                assert!(position.y > top, "{width} {draft:?}");
                assert_ne!(buffer[(position.x, position.y)].symbol(), "│");
            }
        }
    }
}

#[test]
fn tiny_terminals_do_not_panic() {
    let mut base = app();
    for (width, height) in [(1, 1), (5, 3), (12, 6), (20, 4)] {
        screen(&mut base, width, height);
    }
    base.key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    screen(&mut base, 8, 4);

    let mut slash = app();
    slash.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    for (width, height) in [(1, 1), (5, 3), (12, 6), (20, 4), (20, 5), (60, 5)] {
        screen(&mut slash, width, height);
    }
}
fn render_buffer(app: &mut App, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render(app, frame)).unwrap();
    terminal.backend().buffer().clone()
}

fn assert_reverse_after_marker(
    buffer: &ratatui::buffer::Buffer,
    width: u16,
    height: u16,
    marker_row: &str,
    needle: char,
) {
    use ratatui::style::Modifier;
    let rows: Vec<String> = (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol().to_owned())
                .collect()
        })
        .collect();
    let y = rows
        .iter()
        .position(|row| row.contains(marker_row))
        .unwrap_or_else(|| panic!("no {marker_row:?} in {rows:#?}")) as u16;
    let marker = (0..width)
        .find(|&x| buffer[(x, y)].symbol() == "▌")
        .unwrap();
    let x = (marker + 1..width)
        .find(|&x| buffer[(x, y)].symbol() == needle.to_string())
        .unwrap();
    assert!(
        buffer[(marker, y)].modifier.contains(Modifier::REVERSED),
        "marker: {rows:#?}"
    );
    assert!(
        buffer[(x, y)].modifier.contains(Modifier::REVERSED),
        "needle {needle:?}: {rows:#?}"
    );
}

#[test]
fn narrow_slash_menus_keep_full_command_names() {
    let mut app = app();
    for ch in "/session".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let framed = screen(&mut app, 24, 10);
    assert!(framed.contains("/session "), "{framed}");
    assert!(framed.contains("/sessions"), "{framed}");
    assert!(!framed.contains("/sessio…"), "{framed}");

    for (width, height) in [(24, 5), (16, 5), (13, 5)] {
        let compact = screen(&mut app, width, height);
        assert!(compact.contains("/session"), "{width}x{height}: {compact}");
        assert!(!compact.contains("/sessio…"), "{width}x{height}: {compact}");
        app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        let compact = screen(&mut app, width, height);
        assert!(compact.contains("/sessions"), "{width}x{height}: {compact}");
        assert!(!compact.contains("/sessio…"), "{width}x{height}: {compact}");
        app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    }
}

#[test]
fn slash_menu_compact_fallback_keeps_selection_and_close_hint() {
    let mut app = app();
    app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    let framed = screen(&mut app, 80, 24);
    assert!(framed.contains("╭ Commands"), "{framed}");
    assert!(
        framed.contains("enter run") && framed.contains("esc close"),
        "{framed}"
    );
    let compact = screen(&mut app, 60, 6);
    assert!(!compact.contains("╭ Commands"), "{compact}");
    assert!(compact.contains("▌ /model"), "{compact}");
    assert!(compact.contains("esc close"), "{compact}");

    // With no transcript row left at all, the compact selection takes
    // over the footer row instead of becoming invisible.
    let footer_only = screen(&mut app, 60, 5);
    assert!(footer_only.contains("▌ /model"), "{footer_only}");
    assert!(footer_only.contains("esc close"), "{footer_only}");

    app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    let compact = screen(&mut app, 60, 6);
    assert!(compact.contains("▌ /sessions"), "{compact}");
    let framed = screen(&mut app, 80, 24);
    assert!(framed.contains("╭ Commands"), "{framed}");
    assert!(framed.contains("▌ /sessions"), "{framed}");
}

#[test]
fn shortcut_layout_breakpoints_and_height_report_clipping() {
    for (width, columns) in [(69, 1), (70, 2), (109, 2), (110, 3), (200, 3)] {
        let layout = shortcut_layout(width);
        assert_eq!(layout.columns, columns, "{width}");
        assert_eq!(
            layout.rows,
            crate::modal::SHORTCUTS.len().div_ceil(columns),
            "{width}"
        );
        assert_eq!(
            layout.cell * columns + layout.extra,
            usize::from(width),
            "{width}"
        );
    }

    let mut app = app();
    app.key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    let wide = screen(&mut app, 120, 24);
    assert!(wide.contains("╭ Shortcuts"), "{wide}");
    for key in [
        "ctrl+r",
        "ctrl+f",
        "ctrl+d",
        "esc close",
        "shift+tab",
        "alt+g",
        "alt+p",
    ] {
        assert!(wide.contains(key), "{key}: {wide}");
    }
    let short = screen(&mut app, 80, 10);
    assert!(short.contains("19 more shortcuts"), "{short}");
    assert!(short.contains("esc close"), "{short}");
    // 73 columns is the widest sheet with a single column; it must
    // report the clipping.
    let boundary = screen(&mut app, 73, 14);
    assert!(boundary.contains("17 more shortcuts"), "{boundary}");
    assert!(boundary.contains("esc close"), "{boundary}");
    let tiny = screen(&mut app, 40, 6);
    assert!(tiny.contains("shortcut"), "{tiny}");
    assert!(tiny.contains("esc close"), "{tiny}");
}

#[test]
fn selection_is_reverse_video_across_picker_slash_and_history() {
    use crate::{composer::Composer, modal::Modal, picker::Picker};
    for id in ["plain", "contrast"] {
        crate::theme::with_test_palette(id, || {
            let picker = Picker::new("Thinking", "enter choose", "").with_items(vec![
                crate::picker::Item {
                    search: String::new(),
                    label: "full".into(),
                    badge: None,
                    detail: "first".into(),
                    value: "full".into(),
                },
                crate::picker::Item {
                    search: String::new(),
                    label: "hidden".into(),
                    badge: None,
                    detail: "none".into(),
                    value: "hidden".into(),
                },
            ]);
            let buffer = render_buffer_with(|frame| picker.render(frame), 60, 12);
            assert_reverse_after_marker(&buffer, 60, 12, "▌ full", 'f');

            let mut app = app();
            app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
            let buffer = render_buffer(&mut app, 80, 24);
            assert_reverse_after_marker(&buffer, 80, 24, "▌ /model", 'm');

            let mut modal = Modal::History {
                query: Composer::default(),
                selected: 0,
            };
            let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
            terminal
                .draw(|frame| modal.render(frame, &["first prompt".into()]))
                .unwrap();
            let buffer = terminal.backend().buffer().clone();
            assert_reverse_after_marker(&buffer, 60, 20, "▌ first prompt", 'f');
        });
    }
}

fn render_buffer_with(
    render: impl FnOnce(&mut ratatui::Frame),
    width: u16,
    height: u16,
) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(render).unwrap();
    terminal.backend().buffer().clone()
}
#[test]
fn open_picker_survives_resizes_and_keeps_its_selection() {
    // The list opens on the current theme, which parallel tests change.
    theme::with_test_palette("tide", || {
        let mut app = app();
        for ch in "/theme".chars() {
            app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            app.modal,
            Some(crate::modal::Modal::Picker {
                kind: crate::modal::PickerKind::Themes { .. },
                ..
            })
        ));
        for (width, height) in [(100, 30), (80, 24), (44, 10), (20, 6), (80, 24)] {
            let text = screen(&mut app, width, height);
            assert!(text.contains("Theme"), "{width}x{height}: {text}");
            assert!(text.contains("Tide"), "{width}x{height}: {text}");
        }
    });
}
#[test]
fn dragging_over_a_reply_copies_clean_transcript_text() {
    let mut app = app();
    app.apply(Update::Reply(
            "First paragraph with two spaces and a path /Users/example/very/long/path/that/wraps/end-marker.\n\n```sh\nprintf 'a|b' | sed 's/x/y/'\n  --long-flag=value\n```\n\nLast line 漢字 🧠 e\u{301} done.".into(),
        ));
    let text = screen(&mut app, 100, 30);
    let rows: Vec<&str> = text.lines().collect();
    let view = app.selection.view().unwrap();
    let start_y = rows
        .iter()
        .position(|row| row.contains("First paragraph"))
        .unwrap() as u16;
    let end_y = rows.iter().position(|row| row.contains("done.")).unwrap() as u16;
    assert!(end_y < view.y + view.page as u16 - 1, "{text}");
    assert!(app.mouse_down(view.x, start_y));
    app.mouse_drag(view.x + view.width as u16 - 1, end_y, Instant::now());
    let Some(crate::app::Effect::Copy(copied)) = app.mouse_up() else {
        panic!("no copy effect: {text}");
    };
    assert_eq!(
        copied,
        "First paragraph with two spaces and a path /Users/example/very/long/path/that/wraps/end-marker.\n\nprintf 'a|b' | sed 's/x/y/'\n  --long-flag=value\n\nLast line 漢字 🧠 e\u{301} done."
    );
}

fn many_line_reply(count: usize) -> String {
    let mut text = String::from("```\n");
    for index in 0..count {
        text.push_str(&format!("line {index:03}\n"));
    }
    text.push_str("```");
    text
}

fn expected_lines(count: usize) -> String {
    (0..count)
        .map(|index| format!("line {index:03}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn drag_until_edge(
    app: &mut App,
    width: u16,
    height: u16,
    start_y: u16,
    end_y: u16,
    mut now: Instant,
) -> String {
    let view = app.selection.view().unwrap();
    let up = start_y > end_y;
    let (start_x, end_x) = if up {
        (view.x + view.width as u16 - 1, view.x)
    } else {
        (view.x, view.x + view.width as u16 - 1)
    };
    assert!(app.mouse_down(start_x, start_y));
    app.mouse_drag(end_x, end_y, now);
    screen_at(app, width, height, now);
    for _ in 0..300 {
        let view = app.selection.view().unwrap();
        let at_end = if up {
            view.top == 0
        } else {
            view.top + view.page >= view.total
        } || app.selection.deadline().is_none();
        if at_end {
            break;
        }
        now += Duration::from_millis(60);
        app.selection_tick(now);
        screen_at(app, width, height, now);
    }
    let view = app.selection.view().unwrap();
    assert!(
        if up {
            view.top == 0
        } else {
            view.top + view.page >= view.total
        },
        "{view:?}"
    );
    let Some(crate::app::Effect::Copy(text)) = app.mouse_up() else {
        panic!("no copy effect");
    };
    text
}

#[test]
fn dragging_across_pages_copies_all_rows_in_both_directions() {
    let width = 80;
    let height = 18;
    let count = 50;

    let mut up = app();
    up.apply(Update::Reply(many_line_reply(count)));
    screen(&mut up, width, height);
    let view = up.selection.view().unwrap();
    assert!(view.total > view.page * 3, "{view:?}");
    let text = drag_until_edge(
        &mut up,
        width,
        height,
        view.y + view.page as u16 - 1,
        view.y,
        Instant::now(),
    );
    assert_eq!(text, expected_lines(count));

    let mut down = app();
    down.apply(Update::Reply(many_line_reply(count)));
    let now = Instant::now();
    down.viewport.top(now);
    screen_at(&mut down, width, height, now + GLIDE);
    let view = down.selection.view().unwrap();
    assert_eq!(view.top, 0, "{view:?}");
    let text = drag_until_edge(
        &mut down,
        width,
        height,
        view.y,
        view.y + view.page as u16 - 1,
        now + GLIDE + Duration::from_millis(1),
    );
    assert_eq!(text, expected_lines(count));
}

#[test]
fn auto_scroll_stops_at_boundaries_and_on_release() {
    let width = 80;
    let height = 18;
    let mut app = app();
    app.apply(Update::Reply(many_line_reply(50)));
    screen(&mut app, width, height);
    let view = app.selection.view().unwrap();
    let now = Instant::now();
    assert!(app.mouse_down(view.x, view.y + view.page as u16 - 1));
    app.mouse_drag(view.x, view.y, now);
    for step in 1..=5 {
        app.selection_tick(now + Duration::from_millis(60 * step));
    }
    let first = app.selection.range().unwrap();
    app.mouse_up();
    assert!(!app.selection.dragging());
    assert!(app.selection.deadline().is_none());
    // A completed selection is kept for highlighting, but a repeated
    // release cannot copy it a second time.
    assert!(app.mouse_up().is_none());
    assert_eq!(app.selection.range(), Some(first));
}

#[test]
fn escape_cancels_selection_before_transcript_actions() {
    let mut app = app();
    app.apply(Update::Reply(many_line_reply(50)));
    screen(&mut app, 80, 18);
    let view = app.selection.view().unwrap();
    app.mouse_down(view.x, view.y + 2);
    app.mouse_drag(view.x + 20, view.y + 4, Instant::now());
    assert!(app.selection.active());
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.selection.active());
    assert!(app.draft.is_empty());
}

#[test]
fn plain_clicks_and_outside_mouse_down_do_not_copy() {
    let mut app = app();
    app.apply(Update::Reply(many_line_reply(2)));
    screen(&mut app, 80, 18);
    let view = app.selection.view().unwrap();
    assert!(app.mouse_down(view.x + 2, view.y + 2));
    assert!(app.mouse_up().is_none());
    assert!(!app.selection.active());
    assert!(!app.mouse_down(0, 0));
    assert!(app.mouse_up().is_none());
}
fn select_between_rows(app: &mut App, width: u16, height: u16, first: &str, last: &str) -> String {
    let text = screen(app, width, height);
    let rows: Vec<&str> = text.lines().collect();
    let start = rows.iter().position(|row| row.contains(first)).unwrap();
    let end = rows.iter().position(|row| row.contains(last)).unwrap();
    let view = app.selection.view().unwrap();
    assert!(app.mouse_down(view.x, start as u16));
    app.mouse_drag(view.x + view.width as u16 - 1, end as u16, Instant::now());
    screen(app, width, height);
    let Some(crate::app::Effect::Copy(text)) = app.mouse_up() else {
        panic!("no copy effect: {text}");
    };
    text
}

#[test]
fn soft_wrapped_prose_and_paths_rejoin_exactly() {
    let mut app = app();
    let source = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau";
    app.apply(Update::Reply(source.into()));
    assert_eq!(
        select_between_rows(&mut app, 36, 20, "alpha beta", "tau"),
        source
    );

    let mut path_app = self::app();
    let path = format!("/Users/example/{}/end-marker", "segment".repeat(12));
    path_app.apply(Update::Reply(format!("The path is {path}.")));
    assert_eq!(
        select_between_rows(&mut path_app, 36, 20, "The path is", "end-marker."),
        format!("The path is {path}.")
    );
}

#[test]
fn streaming_text_copies_without_the_cursor_and_stays_selectable() {
    let mut app = app();
    app.apply(Update::Stream(crate::transport::Stream::Start));
    app.apply(Update::Stream(crate::transport::Stream::Text(
        "streamed alpha beta gamma delta".into(),
    )));
    let copied = select_between_rows(&mut app, 50, 20, "streamed", "delta");
    assert_eq!(copied, "streamed alpha beta gamma delta");
    assert!(!copied.contains('▍'));
}

#[test]
fn copying_tool_output_uses_the_displayed_result_even_after_an_edit() {
    let mut app = app();
    // Tool output is shown inline in the Detailed view.
    app.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    app.apply(Update::ToolCall {
        id: "t1".into(),
        name: "bash".into(),
        arguments: "{}".into(),
    });
    let result = |output: &str| Update::ToolResult {
        id: "t1".into(),
        output: output.into(),
        error: false,
        diffs: None,
    };
    app.apply(result("  original result"));
    let first = screen(&mut app, 60, 18);
    let view = app.selection.view().unwrap();
    let y = first
        .lines()
        .position(|row| row.contains("original result"))
        .unwrap() as u16;
    assert!(app.mouse_down(view.x, y));
    app.apply(result("revised result\nextra row"));
    let during = screen(&mut app, 60, 18);
    assert_eq!(
        first.lines().nth(y as usize),
        during.lines().nth(y as usize)
    );
    assert_eq!(
        app.mouse_up_at(view.x + 50, y, Instant::now()),
        Some(crate::app::Effect::Copy("  original result".into()))
    );
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(screen(&mut app, 60, 18).contains("revised result"));
}

#[test]
fn tool_output_keeps_literal_pipes_and_drops_the_rail() {
    let mut app = app();
    // Tool output is shown inline in the Detailed view.
    app.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    app.apply(Update::ToolCall {
        id: "t1".into(),
        name: "bash".into(),
        arguments: "{\"command\":\"printf\"}".into(),
    });
    app.apply(Update::ToolResult {
        id: "t1".into(),
        output: "left │ right\nplain | pipe\n  indented".into(),
        error: false,
        diffs: None,
    });
    let copied = select_between_rows(&mut app, 70, 22, "left │ right", "indented");
    assert_eq!(copied, "left │ right\nplain | pipe\n  indented");
}

#[test]
fn opening_a_modal_clears_the_selection() {
    let mut app = app();
    app.apply(Update::Reply(many_line_reply(2)));
    screen(&mut app, 80, 18);
    let view = app.selection.view().unwrap();
    app.mouse_down(view.x, view.y + 2);
    app.mouse_drag(view.x + 5, view.y + 3, Instant::now());
    assert!(app.selection.active());
    app.key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert!(!app.selection.active());
}

#[test]
fn resize_cancels_selection_coordinates() {
    let mut app = app();
    app.apply(Update::Reply(many_line_reply(5)));
    screen(&mut app, 80, 18);
    let view = app.selection.view().unwrap();
    app.mouse_down(view.x, view.y + 2);
    app.mouse_drag(view.x + 5, view.y + 3, Instant::now());
    assert!(app.selection.active());
    screen(&mut app, 60, 18);
    assert!(!app.selection.active());
    assert_eq!(
        app.mouse_up_at(view.x + 5, view.y + 3, Instant::now()),
        None
    );
}

#[test]
fn selection_highlight_uses_each_palette_style() {
    use ratatui::style::Modifier;
    for id in ["tide", "ember", "paper", "contrast", "plain"] {
        crate::theme::with_test_palette(id, || {
            let t = crate::theme::get();
            let mut app = app();
            app.apply(Update::Reply("alpha beta gamma".into()));
            let text = screen(&mut app, 60, 18);
            let rows: Vec<&str> = text.lines().collect();
            let y = rows.iter().position(|row| row.contains("alpha")).unwrap();
            let view = app.selection.view().unwrap();
            assert!(app.mouse_down(view.x + 2, y as u16));
            app.mouse_drag(view.x + 7, y as u16, Instant::now());
            let buffer = render_buffer(&mut app, 60, 18);
            let x = (0..60)
                .find(|&x| buffer[(x, y as u16)].symbol() == "a")
                .unwrap();
            let style = buffer[(x, y as u16)].style();
            if t.reverse_selection() {
                assert!(
                    style.add_modifier.contains(Modifier::REVERSED),
                    "{id}: {style:?}"
                );
            } else {
                assert_eq!(style.bg, Some(t.band), "{id}: {style:?}");
                assert_eq!(style.fg, Some(t.accent), "{id}: {style:?}");
            }
        });
    }
}

#[test]
fn approval_takeover_clears_selection() {
    let mut app = app();
    app.apply(Update::Reply(many_line_reply(2)));
    screen(&mut app, 80, 18);
    let view = app.selection.view().unwrap();
    app.mouse_down(view.x, view.y + 2);
    app.mouse_drag(view.x + 5, view.y + 3, Instant::now());
    assert!(app.selection.active());
    app.apply(Update::Approval(crate::transport::Approval {
        ticket: 1,
        tool: "bash".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    assert!(!app.selection.active());
}

#[test]
fn eviction_invalidates_a_selection_that_lost_its_rows() {
    let mut app = app();
    for index in 0..520 {
        app.apply(Update::Notice(format!("notice {index:03}")));
    }
    let now = Instant::now();
    app.viewport.top(now);
    screen_at(&mut app, 80, 18, now + GLIDE);
    let view = app.selection.view().unwrap();
    assert!(view.top == 0, "{view:?}");
    app.mouse_down(view.x, view.y + 2);
    app.mouse_drag(view.x + 10, view.y + 3, now + GLIDE);
    assert!(app.selection.active());
    for index in 520..540 {
        app.apply(Update::Notice(format!("notice {index:03}")));
    }
    screen(&mut app, 80, 18);
    assert!(!app.selection.active());
}
#[test]
fn partial_line_selection_keeps_exact_columns() {
    let mut app = app();
    app.apply(Update::Reply("alpha beta gamma".into()));
    let text = screen(&mut app, 60, 18);
    let rows: Vec<&str> = text.lines().collect();
    let y = rows.iter().position(|row| row.contains("alpha")).unwrap();
    let view = app.selection.view().unwrap();
    assert!(app.mouse_down(view.x + 8, y as u16));
    app.mouse_drag(view.x + view.width as u16 - 1, y as u16, Instant::now());
    let Some(crate::app::Effect::Copy(copied)) = app.mouse_up() else {
        panic!("no copy");
    };
    assert_eq!(copied, "beta gamma");

    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.mouse_down(view.x + 2, y as u16));
    app.mouse_drag(view.x + 7, y as u16, Instant::now());
    let Some(crate::app::Effect::Copy(copied)) = app.mouse_up() else {
        panic!("no copy");
    };
    assert_eq!(copied, "alpha");
}

#[test]
fn composer_drags_copy_exact_cells_and_clicks_place_the_caret() {
    // Highlight detection reads palette colours; hold the palette lock.
    theme::with_test_palette("tide", composer_copy_highlights_exact_cells);
}

fn composer_copy_highlights_exact_cells() {
    use crate::app::Effect;
    let highlighted = |cell: &ratatui::buffer::Cell| {
        cell.bg != ratatui::style::Color::Reset || cell.modifier.contains(Modifier::REVERSED)
    };
    let mut app = app();
    app.draft.set("alpha beta  ");
    app.draft.home();
    screen(&mut app, 40, 16);
    let select::View { x, y, .. } = app.composer_selection.view().unwrap();
    let now = Instant::now();
    assert!(app.mouse_down_at(x + 6, y, now));
    assert!(app.mouse_drag(x + 12, y, now));
    let buffer = render_buffer(&mut app, 40, 16);
    for col in x - 2..=x + 12 {
        assert_eq!(
            highlighted(&buffer[(col, y)]),
            (x + 6..x + 12).contains(&col),
            "column {col}"
        );
    }
    assert_eq!(
        app.mouse_up_at(x + 12, y, now),
        Some(Effect::Copy("beta  ".into()))
    );
    assert!(highlighted(&render_buffer(&mut app, 40, 16)[(x + 6, y)]));
    assert!(app.mouse_down_at(x + 5, y, now));
    assert_eq!(
        app.mouse_up_at(x, y, now),
        Some(Effect::Copy("alpha".into()))
    );
    assert_eq!(
        app.draft.layout(34).cursor,
        (0, 0),
        "a drag leaves the caret"
    );
    assert!(app.mouse_down_at(x + 7, y, now));
    assert_eq!(app.mouse_up_at(x + 7, y, now), None);
    let second = now + Duration::from_millis(100);
    assert!(app.mouse_down_at(x + 8, y, second));
    assert_eq!(
        app.mouse_up_at(x + 8, y, second),
        Some(Effect::Copy("beta".into()))
    );
    assert_eq!(app.draft.text(), "alpha beta  ");
    assert_eq!(app.draft.layout(34).cursor, (0, 7), "a click places it");
    app.key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
    assert_eq!(app.draft.text(), "alpha !  ", "typing replaces the word");
    assert!(!app.composer_selection.active());
}

#[test]
fn composer_and_transcript_own_their_gestures_and_stream_independently() {
    use crate::{app::Effect, transport::Stream};
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Text("original response".into())));
    app.draft.set("draft message");
    screen(&mut app, 60, 18);
    let composer = app.composer_selection.view().unwrap();
    let transcript = app.selection.view().unwrap();
    let now = Instant::now();
    assert!(app.mouse_down_at(composer.x, composer.y, now));
    assert!(app.mouse_drag(composer.x + 5, transcript.y, now));
    assert!(!app.selection.active());
    app.apply(Update::Stream(Stream::Text(" with a new delta".into())));
    assert!(screen(&mut app, 60, 18).contains("with a new delta"));
    assert!(app.composer_selection.dragging());
    assert_eq!(
        app.mouse_up_at(composer.x + 5, transcript.y, now),
        Some(Effect::Copy("draft".into()))
    );

    assert!(app.mouse_down_at(transcript.x, transcript.y, now));
    assert!(app.mouse_drag(transcript.x + 6, composer.y, now));
    assert!(!app.composer_selection.active());
    assert!(app.selection.dragging());
    assert!(
        !matches!(app.mouse_up_at(transcript.x + 6, composer.y, now), Some(Effect::Copy(text)) if text.contains("draft"))
    );
}

#[test]
fn composer_selection_uses_the_clipped_page_and_scrolls_locally() {
    use crate::app::Effect;
    let mut app = app();
    let draft = (0..12)
        .map(|i| format!("draft {i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.draft.set(&draft);
    let tiny = render_buffer(&mut app, 24, 6);
    let view = app.composer_selection.view().unwrap();
    assert!((1..COMPOSER_ROWS).contains(&view.page), "{view:?}");
    assert_eq!(view.top + view.page, 12);
    let last_y = view.y + view.page as u16 - 1;
    assert_eq!(tiny[(view.x + 7, last_y)].symbol(), "1");
    let now = Instant::now();
    assert!(!app.mouse_down_at(view.x, last_y + 1, now));
    assert!(app.mouse_down_at(view.x + 8, last_y, now));
    assert!(app.mouse_drag(view.x, view.y - 1, now));
    for step in 1..=view.top {
        assert!(app.selection_tick(now + Duration::from_millis(61 * step as u64)));
        screen(&mut app, 24, 6);
    }
    assert_eq!(app.composer_selection.view().unwrap().top, 0);
    assert_eq!(
        app.mouse_up_at(view.x, view.y - 1, now + Duration::from_secs(2)),
        Some(Effect::Copy(draft.clone()))
    );
    assert!(app.selection_deadline().is_none());
    assert_eq!(app.draft.text(), draft);
    assert_eq!(app.draft.layout(18).cursor, (11, 8));
}

#[test]
fn composer_selection_escape_fences_repeats_and_leaves_history_and_draft_alone() {
    let mut app = app();
    app.apply(Update::Reply(many_line_reply(50)));
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    app.draft.set("keep draft");
    let now = Instant::now();
    app.viewport.top(now);
    screen_at(&mut app, 60, 18, now + GLIDE);
    assert!(app.viewport.showing_history());
    let scroll_top = app.viewport.displayed_top();
    let select::View { x, y, .. } = app.composer_selection.view().unwrap();
    assert!(app.mouse_down_at(x, y, now));
    for (kind, delay) in [
        (KeyEventKind::Press, 0),
        (KeyEventKind::Press, 50),
        (KeyEventKind::Repeat, 1000),
        (KeyEventKind::Release, 1100),
    ] {
        assert_eq!(
            app.key_at(
                KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, kind),
                now + Duration::from_millis(delay)
            ),
            None
        );
    }
    assert_eq!(app.mouse_up_at(x + 4, y, now), None);
    assert_eq!(app.viewport.displayed_top(), scroll_top);
    assert!(app.viewport.showing_history());
    assert!(app.running);
    assert_eq!(app.draft.text(), "keep draft");
}

#[test]
fn composer_selection_rejects_release_after_takeover_reflow_or_submission() {
    use crate::{app::Effect, modal::Modal, transport::Approval};
    for change in ["approval", "modal", "resize", "replacement", "accepted"] {
        let mut app = app();
        app.apply(Update::Bridge(true));
        app.draft.set("original draft");
        if change == "accepted" {
            assert_eq!(
                app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                Some(Effect::Submit("original draft".into()))
            );
        }
        screen(&mut app, 60, 18);
        let select::View { x, y, .. } = app.composer_selection.view().unwrap();
        let now = Instant::now();
        assert!(app.mouse_down_at(x, y, now));
        assert!(app.mouse_drag(x + 4, y, now));
        match change {
            "approval" => app.apply(Update::Approval(Approval {
                ticket: 1,
                tool: "fixture".into(),
                call: None,
                reason: None,
                child_session: None,
                arguments: None,
            })),
            "modal" => app.modal = Some(Modal::Help),
            "resize" => {
                screen(&mut app, 48, 16);
            }
            "replacement" => app.draft.set("another source"),
            "accepted" => {
                app.apply(Update::Accepted);
                assert!(app.draft.is_empty());
            }
            _ => unreachable!(),
        }
        assert_eq!(app.mouse_up_at(x + 4, y, now), None, "{change}");
        assert!(!app.composer_selection.active(), "{change}");
        if change == "approval" {
            assert!(app.approval_active());
        }
    }
}

#[cfg(feature = "voice")]
#[test]
fn finalized_dictation_invalidates_a_composer_drag() {
    use crate::voice::VoiceEvent;
    let mut app = app();
    app.draft.set("draft ");
    let generation = app.voice_start();
    screen(&mut app, 60, 18);
    let select::View { x, y, .. } = app.composer_selection.view().unwrap();
    let now = Instant::now();
    assert!(app.mouse_down_at(x, y, now));
    assert!(app.mouse_drag(x + 5, y, now));
    assert!(app.voice_event(generation, VoiceEvent::Partial("voice".into())));
    assert!(app.composer_selection.dragging());
    assert!(app.voice_event(generation, VoiceEvent::Final("voice".into())));
    assert_eq!(app.draft.text(), "draft voice ");
    assert!(!app.composer_selection.active());
    assert_eq!(app.mouse_up_at(x + 5, y, now), None);
}

#[test]
fn markdown_table_pipes_are_content() {
    let mut app = app();
    app.apply(Update::Reply("| a | bb |\n|---|---|\n| ccc | d |".into()));
    let copied = select_between_rows(&mut app, 60, 18, "a", "ccc");
    assert!(copied.contains("a   │ bb"), "{copied:?}");
    assert!(copied.contains("ccc │ d"), "{copied:?}");
    assert!(
        !copied.lines().any(|line| line.starts_with("│ ")),
        "{copied:?}"
    );
}
#[test]
fn selection_escape_owns_press_repeat_and_release() {
    let mut app = app();
    app.apply(Update::Reply(many_line_reply(50)));
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    app.draft.set("keep me");
    screen(&mut app, 80, 18);
    let view = app.selection.view().unwrap();
    app.mouse_down(view.x, view.y + 2);
    app.mouse_drag(view.x + 10, view.y + 3, Instant::now());
    assert!(app.selection.active());

    let now = Instant::now();
    assert_eq!(
        app.key_at(
            KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press),
            now
        ),
        None
    );
    assert!(!app.selection.active());
    assert!(app.running);
    assert_eq!(app.draft.text(), "keep me");

    assert_eq!(
        app.key_at(
            KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Repeat),
            now + Duration::from_millis(100)
        ),
        None
    );
    assert!(app.running);
    assert_eq!(app.draft.text(), "keep me");

    assert_eq!(
        app.key_at(
            KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Release),
            now + Duration::from_millis(200)
        ),
        None
    );
    assert!(app.running);

    let effect = app.key_at(
        KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press),
        now + Duration::from_millis(1000),
    );
    println!(
        "EFFECT={effect:?} running={} bridge={}",
        app.running, app.bridge
    );
    assert!(matches!(effect, Some(crate::app::Effect::Interrupt)));
}

#[test]
fn approval_takeover_does_not_let_escape_interrupt() {
    let mut app = app();
    app.apply(Update::Reply(many_line_reply(2)));
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    screen(&mut app, 80, 18);
    let view = app.selection.view().unwrap();
    app.mouse_down(view.x, view.y + 2);
    app.mouse_drag(view.x + 5, view.y + 3, Instant::now());
    app.apply(Update::Approval(crate::transport::Approval {
        ticket: 1,
        tool: "bash".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    assert!(!app.selection.active());
    assert!(!matches!(
        app.key_at(
            KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press),
            Instant::now()
        ),
        Some(crate::app::Effect::Interrupt)
    ));
}

#[test]
fn mouse_down_at_tail_holds_appends_until_a_plain_click_releases() {
    let mut app = app();
    app.apply(Update::Reply(many_line_reply(50)));
    let before = screen(&mut app, 50, 18);
    let view = app.selection.view().unwrap();
    let y = view.y + 2;
    assert!(app.mouse_down(view.x + 3, y));
    app.apply(Update::Reply("new tail entry".into()));
    let during = screen(&mut app, 50, 18);
    assert_eq!(app.selection.view(), Some(view));
    assert_eq!(
        before.lines().nth(y as usize),
        during.lines().nth(y as usize)
    );
    assert!(!during.contains("new tail entry"));
    assert_eq!(app.mouse_up_at(view.x + 3, y, Instant::now()), None);
    assert!(screen(&mut app, 50, 18).contains("new tail entry"));
}

#[test]
fn stationary_click_on_bottom_row_survives_new_activity() {
    let mut app = app();
    app.apply(Update::Ready);
    app.apply(Update::Reply(many_line_reply(50)));
    screen(&mut app, 50, 18);
    let view = app.selection.view().unwrap();
    let y = view.y + view.page as u16 - 1;
    assert!(app.mouse_down(view.x + 5, y));

    app.apply(Update::Running(true));
    screen(&mut app, 50, 18);
    assert_eq!(app.selection.view(), Some(view));
    assert!(app.selection.dragging());
    // The page no longer shrinks on start, and must not grow on finish.
    app.apply(Update::Running(false));
    screen(&mut app, 50, 18);
    assert_eq!(app.selection.view(), Some(view));
    assert!(app.selection.dragging());
    assert_eq!(app.mouse_up_at(view.x + 5, y, Instant::now()), None);
    assert!(!app.selection.active());
}

#[test]
fn live_selection_survives_reflow_commit_and_a_stable_page() {
    use crate::{app::Effect, transport::Stream};
    let mut app = app();
    app.apply(Update::Ready);
    app.apply(Update::Running(true));
    app.apply(Update::Reply(many_line_reply(50)));
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Text("original | 🧠 text".into())));
    let before = screen(&mut app, 50, 18);
    let view = app.selection.view().unwrap();
    let y = before
        .lines()
        .position(|row| row.contains("original |"))
        .unwrap() as u16;
    assert!(app.mouse_down(view.x + 2, y));

    app.apply(Update::Stream(Stream::Text(format!(
        " {}",
        "delta ".repeat(30)
    ))));
    let during = screen(&mut app, 50, 18);
    assert_eq!(app.selection.view(), Some(view));
    assert_eq!(
        before.lines().nth(y as usize),
        during.lines().nth(y as usize)
    );
    assert!(app.mouse_drag(view.x + 20, y, Instant::now()));

    app.apply(Update::Reply("canonical replacement".into()));
    app.apply(Update::Running(false));
    let committed = screen(&mut app, 50, 18);
    let current = app.selection.view().unwrap();
    // Activity geometry is constant now, so finishing a turn must not
    // grow the page (the old two-row busy state did).
    assert_eq!(current.page, view.page);
    assert_eq!(current.top, view.top);
    assert_eq!(
        before.lines().nth(y as usize),
        committed.lines().nth(y as usize)
    );
    assert!(!committed.contains("canonical replacement"));
    assert_eq!(
        app.mouse_up_at(view.x + 20, y, Instant::now()),
        Some(Effect::Copy("original | 🧠 text".into()))
    );
    assert_eq!(app.mouse_up_at(view.x + 20, y, Instant::now()), None);
    assert!(app.selection.active());
    assert!(screen(&mut app, 50, 18).contains("original |"));

    assert_eq!(
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        None
    );
    assert!(!app.selection.active());
    assert!(screen(&mut app, 50, 18).contains("canonical replacement"));
}

#[test]
fn drag_start_freezes_an_in_progress_glide() {
    let mut app = app();
    app.apply(Update::Reply(many_line_reply(50)));
    let now = Instant::now();
    screen_at(&mut app, 80, 18, now);
    app.key_at(
        KeyEvent::new_with_kind(KeyCode::PageUp, KeyModifiers::NONE, KeyEventKind::Press),
        now,
    );
    screen_at(&mut app, 80, 18, now + Duration::from_millis(30));
    assert!(app.viewport.animating());
    let view = app.selection.view().unwrap();
    assert!(app.mouse_down(view.x + 5, view.y + 2));
    assert!(!app.viewport.animating());
    let frozen = app.selection.view().unwrap().top;
    screen_at(&mut app, 80, 18, now + GLIDE);
    assert_eq!(app.selection.view().unwrap().top, frozen);
}

fn text_position(frame: &str, needle: &str) -> (u16, u16) {
    frame
        .lines()
        .enumerate()
        .find_map(|(y, line)| {
            let byte = line.find(needle)?;
            Some((line[..byte].width() as u16, y as u16))
        })
        .unwrap_or_else(|| panic!("missing {needle:?} in {frame}"))
}

fn click(app: &mut App, x: u16, y: u16, now: Instant) -> Option<crate::app::Effect> {
    assert!(app.mouse_down_at(x, y, now));
    app.mouse_up_at(x, y, now)
}

#[test]
fn double_click_copies_and_highlights_the_same_word_once() {
    let mut app = app();
    app.apply(Update::Reply("alpha parser_id99, beta".into()));
    let frame = screen(&mut app, 60, 18);
    let (x, y) = text_position(&frame, "parser_id99");
    let now = Instant::now();
    assert_eq!(click(&mut app, x + 2, y, now), None);
    assert!(!app.selection.active());
    assert!(app.mouse_down_at(x + 3, y, now + Duration::from_millis(150)));
    assert!(app.selection.dragging());
    assert_eq!(
        app.mouse_up_at(x + 3, y, now + Duration::from_millis(600)),
        Some(crate::app::Effect::Copy("parser_id99".into()))
    );
    let view = app.selection.view().unwrap();
    assert_eq!(
        app.selection.columns(view.top + usize::from(y - view.y)),
        Some((
            usize::from(x - view.x),
            usize::from(x - view.x) + "parser_id99".len()
        ))
    );
    assert_eq!(
        app.mouse_up_at(x + 3, y, now + Duration::from_millis(620)),
        None
    );
    assert_eq!(
        click(&mut app, x + 3, y, now + Duration::from_millis(650)),
        None
    );
}

#[test]
fn slow_distant_blank_and_cancelled_clicks_do_not_pair() {
    let mut app = app();
    app.apply(Update::Reply("long_identifier beta".into()));
    let frame = screen(&mut app, 60, 18);
    let (x, y) = text_position(&frame, "long_identifier");
    let t = Instant::now();
    let ms = |offset| t + Duration::from_millis(offset);
    assert_eq!(click(&mut app, x, y, ms(0)), None);
    assert_eq!(click(&mut app, x, y, ms(400)), None, "slow");
    assert_eq!(
        click(&mut app, x + 7, y, ms(410)),
        None,
        "distant, same word"
    );
    assert_eq!(click(&mut app, x + 15, y, ms(420)), None, "space");
    assert_eq!(click(&mut app, x + 7, y, ms(430)), None);
    app.cancel_selection(); // Same path as focus loss or resize.
    assert_eq!(click(&mut app, x + 7, y, ms(440)), None);
    assert!(app.mouse_down(x + 7, y));
    assert!(app.mouse_drag(x + 7, y, ms(450)));
    assert_eq!(app.mouse_up_at(x + 7, y, ms(460)), None);
    assert_eq!(click(&mut app, x + 7, y, ms(470)), None, "drag reset");
    assert!(!app.selection.active());
}

#[test]
fn word_click_keys_off_the_displayed_live_layout_not_pending_updates() {
    use crate::{app::Effect, transport::Stream};
    let mut app = app();
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Text("word initial".into())));
    let first = screen(&mut app, 60, 18);
    let (x, y) = text_position(&first, "word initial");
    let t = Instant::now();
    assert_eq!(click(&mut app, x, y, t), None);

    app.apply(Update::Stream(Stream::Text(" and changed".into())));
    assert!(screen(&mut app, 60, 18).contains("word initial and changed"));
    assert!(app.mouse_down_at(x, y, t + Duration::from_millis(120)));
    app.apply(Update::Reply("canonical replacement".into()));
    assert!(screen(&mut app, 60, 18).contains("word initial and changed"));
    assert_eq!(
        app.mouse_up_at(x, y, t + Duration::from_millis(160)),
        Some(Effect::Copy("word".into()))
    );
}

#[test]
fn a_replacement_word_at_the_same_position_is_not_a_double_click() {
    let mut app = app();
    // Tool output is shown inline in the Detailed view.
    app.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    app.apply(Update::ToolCall {
        id: "t1".into(),
        name: "bash".into(),
        arguments: "{}".into(),
    });
    let result = |output: &str| Update::ToolResult {
        id: "t1".into(),
        output: output.into(),
        error: false,
        diffs: None,
    };
    app.apply(result("first value"));
    let (x, y) = text_position(&screen(&mut app, 60, 18), "first value");
    let t = Instant::now();
    assert_eq!(click(&mut app, x, y, t), None);

    app.apply(result("other value"));
    assert_eq!(
        text_position(&screen(&mut app, 60, 18), "other value"),
        (x, y)
    );
    assert_eq!(click(&mut app, x, y, t + Duration::from_millis(80)), None);
    assert_eq!(
        click(&mut app, x, y, t + Duration::from_millis(160)),
        Some(crate::app::Effect::Copy("other".into()))
    );
}

#[test]
fn double_click_copies_a_soft_wrapped_identifier() {
    let mut app = app();
    let token = format!("long_identifier_{}", "segment_".repeat(6));
    app.apply(Update::Reply(format!("{token} end")));
    let frame = screen(&mut app, 30, 18);
    let (x, y) = text_position(&frame, "long_identifier_");
    let t = Instant::now();
    assert_eq!(click(&mut app, x, y, t), None);
    assert_eq!(
        click(&mut app, x, y, t + Duration::from_millis(80)),
        Some(crate::app::Effect::Copy(token))
    );
}

#[test]
fn mouse_up_uses_the_release_coordinates() {
    let mut app = app();
    app.apply(Update::Reply(many_line_reply(5)));
    let text = screen(&mut app, 60, 18);
    let rows: Vec<&str> = text.lines().collect();
    let view = app.selection.view().unwrap();
    let first = rows
        .iter()
        .position(|row| row.contains("line 000"))
        .unwrap();
    let third = rows
        .iter()
        .position(|row| row.contains("line 002"))
        .unwrap();
    let release = rows
        .iter()
        .position(|row| row.contains("line 001"))
        .unwrap();
    app.mouse_down(view.x, first as u16);
    app.mouse_drag(view.x + view.width as u16 - 1, third as u16, Instant::now());
    let Some(crate::app::Effect::Copy(copied)) = app.mouse_up_at(
        view.x + view.width as u16 - 1,
        release as u16,
        Instant::now(),
    ) else {
        panic!("no copy effect");
    };
    assert_eq!(copied, "line 000\nline 001");
}

#[test]
fn plan_review_drag_copies_exact_text_and_keeps_the_panel() {
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(plan_review(
        "Plan detail alpha.\n\nSecond plan detail beta.".into(),
    ));
    let frame = screen(&mut app, 80, 24);
    assert!(frame.contains("Harness asks"), "{frame}");
    let (x, y) = text_position(&frame, "Plan detail alpha.");
    let now = Instant::now();
    assert!(app.mouse_down_at(x, y, now));
    // Rendering while the button is held must not dismiss the plan or
    // cancel the selection.
    let held = screen_at(&mut app, 80, 24, now);
    assert!(app.selection.active());
    assert!(held.contains("Harness asks"), "{held}");

    assert!(app.mouse_drag(x + 4, y, now + Duration::from_millis(10)));
    let Some(crate::app::Effect::Copy(copied)) =
        app.mouse_up_at(x + 4, y, now + Duration::from_millis(20))
    else {
        panic!("no plan-review copy");
    };
    assert_eq!(copied, "Plan");
    assert_eq!(app.interactions.len(), 1);
    assert!(screen(&mut app, 80, 24).contains("Harness asks"));
    assert_eq!(
        app.mouse_up_at(x + 4, y, now + Duration::from_millis(30)),
        None,
        "a repeated release must not copy twice"
    );
}

#[test]
fn plan_review_double_click_copies_a_unicode_word() {
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(plan_review("Unicode 漢字e\u{301} done.".into()));
    let frame = screen(&mut app, 80, 24);
    let (x, y) = text_position(&frame, "漢");
    let now = Instant::now();
    assert_eq!(click(&mut app, x, y, now), None);
    assert!(app.mouse_down_at(x, y, now + Duration::from_millis(80)));
    // The plan panel may redraw between the two presses.
    assert!(screen_at(&mut app, 80, 24, now + Duration::from_millis(90)).contains("Harness asks"));
    assert_eq!(
        app.mouse_up_at(x, y, now + Duration::from_millis(120)),
        Some(crate::app::Effect::Copy("漢字e\u{301}".into()))
    );
    assert_eq!(app.interactions.len(), 1);
}

#[test]
fn plan_review_copy_scroll_copy_stays_off_the_tail() {
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(plan_review(format!("# Plan\n\n{}", many_line_reply(60))));
    let now = Instant::now();
    let frame = screen(&mut app, 80, 24);
    let (x, y) = text_position(&frame, "line 059");
    assert!(app.mouse_down_at(x, y, now));
    assert!(app.mouse_drag(x + 8, y, now + Duration::from_millis(1)));
    assert_eq!(
        app.mouse_up_at(x + 8, y, now + Duration::from_millis(2)),
        Some(crate::app::Effect::Copy("line 059".into()))
    );

    // Browse away from the copied tail without dismissing the plan. The
    // old highlight may go, but the panel and clipboard stay.
    let mut wheel_at = now + Duration::from_millis(3);
    // One row per report: enough reports to reach the plan's start.
    for _ in 0..90 {
        assert!(app.transcript_wheel(false, wheel_at));
        wheel_at += Duration::from_millis(1);
    }
    let scrolled = screen_at(&mut app, 80, 24, wheel_at);
    assert!(!app.selection.active());
    assert!(!scrolled.contains("line 059"), "{scrolled}");
    assert!(scrolled.contains("Harness asks"), "{scrolled}");

    let (x, y) = text_position(&scrolled, "line 000");
    assert!(app.mouse_down_at(x, y, wheel_at));
    assert!(app.mouse_drag(x + 8, y, wheel_at + Duration::from_millis(1)));
    assert_eq!(
        app.mouse_up_at(x + 8, y, wheel_at + Duration::from_millis(2)),
        Some(crate::app::Effect::Copy("line 000".into()))
    );
    let copied = screen_at(&mut app, 80, 24, wheel_at + Duration::from_millis(3));
    assert!(copied.contains("Harness asks"), "{copied}");
    assert!(
        !copied.contains("line 059"),
        "copying must not snap back to the tail: {copied}"
    );
    assert_eq!(app.interactions.len(), 1);
}

#[test]
fn plan_review_drag_auto_scrolls_and_keeps_the_panel() {
    let mut app = app();
    app.apply(Update::Running(true));
    let count = 50;
    app.apply(plan_review(format!("# Plan\n\n{}", many_line_reply(count))));
    let now = Instant::now();
    app.viewport.top(now);
    let frame = screen_at(&mut app, 80, 24, now + GLIDE);
    let view = app.selection.view().unwrap();
    let (_, start_y) = text_position(&frame, "line 000");
    let copied = drag_until_edge(
        &mut app,
        80,
        24,
        start_y,
        view.y + view.page as u16 - 1,
        now + GLIDE + Duration::from_millis(1),
    );
    assert_eq!(copied, expected_lines(count));
    assert_eq!(app.interactions.len(), 1);
    assert!(screen(&mut app, 80, 24).contains("Harness asks"));
}

#[test]
fn plan_review_selection_stays_in_the_transcript_and_keys_still_answer() {
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(plan_review("Plan detail alpha.".into()));
    let frame = screen(&mut app, 80, 24);
    let (x, y) = text_position(&frame, "Harness asks");
    let now = Instant::now();
    assert!(!app.mouse_down_at(x, y, now), "panel is not selectable");
    assert!(!app.selection.active());
    assert_eq!(app.interactions.len(), 1);

    let (x, y) = text_position(&frame, "Plan detail alpha.");
    assert!(app.mouse_down_at(x, y, now));
    assert!(app.mouse_drag(x + 4, y, now + Duration::from_millis(10)));
    let frame = screen(&mut app, 80, 24);
    assert!(
        frame.contains("Plan ready") && frame.contains("Esc cancel selection"),
        "the status row keeps the selection cue: {frame}"
    );
    // A resize reflows and cancels that selection, so select afresh at the
    // narrow width where the short label must leave room for the cue.
    let frame = screen(&mut app, 40, 24);
    let (x, y) = text_position(&frame, "Plan detail alpha.");
    assert!(app.mouse_down_at(x, y, now));
    assert!(app.mouse_drag(x + 3, y, now + Duration::from_millis(10)));
    let narrow = screen(&mut app, 40, 24);
    assert!(
        narrow.contains("Plan ready")
            && !narrow.contains("awaiting approval")
            && narrow.contains("Esc cancel selection"),
        "the short label leaves room for the cue: {narrow}"
    );
    assert!(app.decision_input_idle());
    app.key_at(
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        now + Duration::from_millis(20),
    );
    assert!(!app.selection.active());
    assert!(matches!(
        app.key_at(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            now + Duration::from_millis(30)
        ),
        Some(crate::app::Effect::Respond(7, crate::transport::Reply::Answers(answers)))
            if answers[0].selected == ["Keep planning"]
    ));
}

fn plan_escape(app: &mut App, kind: KeyEventKind, at: Instant) -> Option<crate::app::Effect> {
    app.key_at(
        KeyEvent::new_with_kind(KeyCode::Esc, KeyModifiers::NONE, kind),
        at,
    )
}

#[test]
fn plan_review_escape_cancels_a_drag_without_dismissing() {
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(plan_review("Plan detail alpha.".into()));
    let frame = screen(&mut app, 80, 24);
    let (x, y) = text_position(&frame, "Plan detail alpha.");
    let now = Instant::now();
    assert!(app.mouse_down_at(x, y, now));
    assert!(app.mouse_drag(x + 4, y, now + Duration::from_millis(5)));
    assert!(app.selection.dragging());

    assert_eq!(
        plan_escape(
            &mut app,
            KeyEventKind::Press,
            now + Duration::from_millis(10)
        ),
        None
    );
    assert!(!app.selection.active());
    assert_eq!(app.interactions.len(), 1);
    // A release for the cancelled drag cannot revive the copy.
    assert_eq!(
        app.mouse_up_at(x + 4, y, now + Duration::from_millis(20)),
        None
    );
    // Repeats and the release stay fenced to the consumed Escape.
    assert_eq!(
        plan_escape(
            &mut app,
            KeyEventKind::Repeat,
            now + Duration::from_millis(100)
        ),
        None
    );
    assert_eq!(
        plan_escape(
            &mut app,
            KeyEventKind::Release,
            now + Duration::from_millis(200)
        ),
        None
    );
    assert_eq!(app.interactions.len(), 1);
    assert!(screen(&mut app, 80, 24).contains("Harness asks"));
    assert!(matches!(
        plan_escape(
            &mut app,
            KeyEventKind::Press,
            now + Duration::from_millis(1000)
        ),
        Some(crate::app::Effect::Respond(
            7,
            crate::transport::Reply::Dismissed
        ))
    ));
}

#[test]
fn plan_review_escape_after_copy_at_the_tail_keeps_the_plan() {
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(plan_review("Plan detail alpha.".into()));
    let frame = screen(&mut app, 80, 24);
    let (x, y) = text_position(&frame, "Plan detail alpha.");
    let now = Instant::now();
    assert!(app.mouse_down_at(x, y, now));
    assert!(app.mouse_drag(x + 4, y, now + Duration::from_millis(5)));
    assert_eq!(
        app.mouse_up_at(x + 4, y, now + Duration::from_millis(10)),
        Some(crate::app::Effect::Copy("Plan".into()))
    );
    assert!(app.selection.active());

    assert_eq!(
        plan_escape(
            &mut app,
            KeyEventKind::Press,
            now + Duration::from_millis(20)
        ),
        None
    );
    assert!(!app.selection.active());
    assert_eq!(app.interactions.len(), 1);
    assert!(screen(&mut app, 80, 24).contains("Harness asks"));
    // A press inside the selection Escape guard is still absorbed.
    assert_eq!(
        plan_escape(
            &mut app,
            KeyEventKind::Press,
            now + Duration::from_millis(100)
        ),
        None
    );
    assert_eq!(app.interactions.len(), 1);
    plan_escape(
        &mut app,
        KeyEventKind::Release,
        now + Duration::from_millis(150),
    );
    // The next deliberate press dismisses the question.
    assert!(matches!(
        plan_escape(
            &mut app,
            KeyEventKind::Press,
            now + Duration::from_millis(20) + ESCAPE_GUARD
        ),
        Some(crate::app::Effect::Respond(
            7,
            crate::transport::Reply::Dismissed
        ))
    ));
}

#[test]
fn plan_review_escape_after_copy_in_history_returns_to_the_tail() {
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(plan_review(format!("# Plan\n\n{}", many_line_reply(60))));
    let now = Instant::now();
    screen(&mut app, 80, 24);
    let mut wheel_at = now + Duration::from_millis(1);
    // One row per report: enough reports to reach the plan's start.
    for _ in 0..90 {
        assert!(app.transcript_wheel(false, wheel_at));
        wheel_at += Duration::from_millis(1);
    }
    let top = screen_at(&mut app, 80, 24, wheel_at);
    assert!(top.contains("line 000"), "{top}");
    assert!(!top.contains("line 059"), "{top}");
    let (x, y) = text_position(&top, "line 000");
    assert!(app.mouse_down_at(x, y, wheel_at));
    assert!(app.mouse_drag(x + 8, y, wheel_at + Duration::from_millis(1)));
    assert_eq!(
        app.mouse_up_at(x + 8, y, wheel_at + Duration::from_millis(2)),
        Some(crate::app::Effect::Copy("line 000".into()))
    );

    let escaped = wheel_at + Duration::from_millis(10);
    assert_eq!(plan_escape(&mut app, KeyEventKind::Press, escaped), None);
    assert!(!app.selection.active());
    assert_eq!(app.interactions.len(), 1);
    let tail = screen_at(&mut app, 80, 24, escaped);
    assert!(tail.contains("line 059"), "{tail}");
    assert!(tail.contains("Harness asks"), "{tail}");
    assert!(matches!(
        plan_escape(&mut app, KeyEventKind::Press, escaped + ESCAPE_GUARD),
        Some(crate::app::Effect::Respond(
            7,
            crate::transport::Reply::Dismissed
        ))
    ));
}

#[test]
fn withdrawing_plan_review_cancels_an_active_selection() {
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(plan_review("Plan detail alpha.".into()));
    let frame = screen(&mut app, 80, 24);
    let (x, y) = text_position(&frame, "Plan detail alpha.");
    let now = Instant::now();
    assert!(app.mouse_down_at(x, y, now));
    assert!(app.mouse_drag(x + 4, y, now + Duration::from_millis(10)));
    assert!(app.selection.active());

    app.apply(Update::QuestionsWithdrawn {
        request: "plan".into(),
    });
    assert!(!app.selection.active());
    assert_eq!(
        app.mouse_up_at(x + 4, y, now + Duration::from_millis(20)),
        None,
        "a withdrawn plan cannot copy its stale rows"
    );
    assert!(app.interactions.is_empty());
}

fn chrome_highlighted(cell: &ratatui::buffer::Cell) -> bool {
    cell.bg != ratatui::style::Color::Reset || cell.modifier.contains(Modifier::REVERSED)
}

fn row_text(buffer: &ratatui::buffer::Buffer, y: u16) -> String {
    (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect()
}

/// The exact cells a chrome gesture tints on the next frame.
fn tinted(buffer: &ratatui::buffer::Buffer, y: u16) -> Vec<u16> {
    (0..buffer.area.width)
        .filter(|x| chrome_highlighted(&buffer[(*x, y)]))
        .collect()
}

fn drag(app: &mut App, y: u16, from: u16, to: u16, now: Instant) -> Option<crate::app::Effect> {
    assert!(app.mouse_down_at(from, y, now), "press at {from},{y}");
    assert!(app.mouse_drag(to, y, now));
    app.mouse_up_at(to, y, now)
}

fn footer_column(footer: &str, needle: &str) -> u16 {
    footer[..footer.find(needle).unwrap()].width() as u16
}

fn copy(text: &str) -> Option<crate::app::Effect> {
    Some(crate::app::Effect::Copy(text.into()))
}

#[test]
fn composer_title_selects_route_and_effort_from_drawn_cells() {
    theme::with_test_palette("tide", || {
        let mut app = app();
        app.info.model = "opencode-go/deepseek-v4.1-flash".into();
        app.effort = Some("max".into());
        let frame = screen(&mut app, 80, 16);
        let (x, y) = text_position(&frame, "opencode-go/");
        let label = "opencode-go/deepseek-v4.1-flash · max";
        // One padding space, then the corner: both stay outside the text.
        assert!(
            frame
                .lines()
                .nth(y.into())
                .unwrap()
                .ends_with(&format!("{label} ╮"))
        );
        let end = x + label.width() as u16;
        let now = Instant::now();

        // Forward over the route alone: highlight and copy are the same cells.
        assert!(app.mouse_down_at(x, y, now));
        assert!(app.mouse_drag(x + 31, y, now));
        let frozen = render_buffer(&mut app, 80, 16);
        assert_eq!(tinted(&frozen, y), (x..x + 31).collect::<Vec<_>>());
        assert_eq!(
            app.mouse_up_at(x + 31, y, now),
            copy("opencode-go/deepseek-v4.1-flash")
        );
        assert_eq!(
            tinted(&render_buffer(&mut app, 80, 16), y),
            (x..x + 31).collect::<Vec<_>>()
        );

        // Reverse from the padding past the end, over the corner and back:
        // the reasoning label alone.
        assert!(app.mouse_down_at(end, y, now));
        assert!(app.mouse_drag(79, y, now));
        assert!(app.mouse_drag(x + 34, y, now));
        assert_eq!(app.mouse_up_at(x + 34, y, now), copy("max"));
        // The whole label, dragged out over both borders, without them.
        assert_eq!(drag(&mut app, y, end, 0, now), copy(label));
        assert_eq!(drag(&mut app, y, x, 79, now), copy(label));
        assert_eq!(
            tinted(&render_buffer(&mut app, 80, 16), y),
            (x..end).collect::<Vec<_>>()
        );
        // Repeating the same selection copies it again.
        assert_eq!(drag(&mut app, y, x, 79, now), copy(label));

        // The border and the padding before the text never start one.
        app.cancel_selection();
        assert!(!app.mouse_down_at(x - 1, y, now));
        assert!(!app.mouse_down_at(0, y, now));
        assert!(!app.chrome_selection.active());

        // A plain click opens the picker for what it is on, once, and
        // changes neither the route nor the draft.
        app.draft.set("unsent");
        screen(&mut app, 80, 16);
        let later = now + Duration::from_secs(1);
        assert!(click(&mut app, x + 2, y, later).is_some());
        assert!(app.modal.is_some());
        screen(&mut app, 80, 16);
        // The second half of a double click reaches nothing.
        let second = later + Duration::from_millis(100);
        assert!(!app.mouse_down_at(x + 2, y, second));
        assert_eq!(app.mouse_up_at(x + 2, y, second), None);
        assert!(app.modal.is_some());
        assert_eq!(app.info.model, "opencode-go/deepseek-v4.1-flash");
        assert_eq!(app.effort.as_deref(), Some("max"));
        assert_eq!(app.draft.text(), "unsent");
    });
}

#[test]
fn composer_title_copies_the_visible_truncated_unicode_text() {
    theme::with_test_palette("tide", || {
        let mut app = app();
        app.info.model = "模型/🧠-route-with-a-much-longer-name".into();
        app.effort = Some("high".into());
        let buffer = render_buffer(&mut app, 40, 16);
        let y = composer_top(&buffer, 16);
        // Wide glyphs leave a blank continuation cell in the buffer.
        let shown = truncate("模型/🧠-route-with-a-much-longer-name · high", 20);
        assert!(shown.ends_with('…'), "{shown}");
        let row = row_text(&buffer, y);
        assert!(row.ends_with("-route-with-… ╮"), "{row}");
        let end = 38;
        let x = end - shown.width() as u16;
        let now = Instant::now();
        // Exactly what is drawn: never the full route or the hidden effort.
        assert_eq!(drag(&mut app, y, end, x, now), copy(&shown));
        // A drag that starts inside a wide glyph keeps the whole glyph.
        // Only a glyph's first cell reaches the terminal, which paints
        // the tint across both.
        assert!(app.mouse_down_at(x + 1, y, now));
        assert!(app.mouse_drag(x + 6, y, now));
        assert_eq!(
            tinted(&render_buffer(&mut app, 40, 16), y),
            [x, x + 2, x + 4, x + 5]
        );
        assert_eq!(app.mouse_up_at(x + 6, y, now), copy("模型/🧠"));
    });
}

fn sample_footer(app: &mut App) {
    use crate::app::Effect;
    use crate::transport::Control;
    app.permission = "ask".into();
    app.apply(Update::Usage {
        input: 1_200,
        output: 1_234,
        prompt_tokens: None,
        route: None,
    });
    app.advance_tokens(Instant::now() + CATCH_UP);
    app.apply(Update::Bridge(true));
    for ch in "/context".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    let Some(Effect::Control(Control::SessionInfo { request_id, .. })) =
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
    else {
        panic!("Dashboard did not request session info");
    };
    app.apply(Update::SessionInfo {
        request_id,
        result: Ok(Box::new(crate::transport::SessionInfo {
            route: Some("fixture/fixture".into()),
            projected: Some(407_000),
            measured: Some(407_000),
            context_window: Some(1_000_000),
            ..crate::transport::SessionInfo::default()
        })),
    });
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.modal.is_none());
}

#[test]
fn footer_copies_visible_fields_and_never_dropped_ones() {
    theme::with_test_palette("tide", || {
        let mut app = app();
        sample_footer(&mut app);
        let now = Instant::now();
        let frame = screen(&mut app, 140, 20);
        let y = 19;
        let footer = frame.lines().last().unwrap();
        let meter = footer[footer.find('━').unwrap()..].trim_end();
        assert!(meter.ends_with("407.0k of 1.00M (40%)"), "{footer}");
        let at = |needle| footer_column(footer, needle);
        let (cwd, tokens, glyphs, percent) = (at("~/work"), at("↑1.2k"), at("━"), at("(40%)"));
        // Adjacent fields with their visible separators, forward and back.
        assert_eq!(
            drag(&mut app, y, cwd, tokens + 5, now),
            copy("~/work • ↑1.2k")
        );
        assert_eq!(
            drag(&mut app, y, tokens + 11, tokens, now),
            copy("↑1.2k ↓1234")
        );
        // The whole meter with its glyphs, and just the percentage.
        assert_eq!(drag(&mut app, y, glyphs, 139, now), copy(meter));
        assert_eq!(
            drag(&mut app, y, percent + 1, percent + 4, now),
            copy("40%")
        );
        // Across the fill: the two clusters join with one space; the
        // outer padding and the fill are neither copied nor tinted.
        let (ready, ask) = (at("ready"), at("ask •"));
        assert!(app.mouse_down_at(ready, y, now));
        assert!(app.mouse_drag(ask + 3, y, now));
        let tint = tinted(&render_buffer(&mut app, 140, 20), y);
        assert!(tint.contains(&ready) && tint.contains(&(ask + 2)));
        assert!(!tint.contains(&(ask - 1)) && !tint.contains(&(ask + 3)));
        assert_eq!(
            app.mouse_up_at(ask + 3, y, now),
            copy("ready • Enter send  ? shortcuts ask")
        );
        assert_eq!(click(&mut app, ready, y, now), None);
        assert_eq!(app.permission, "ask");

        // Narrower: permission and cwd are dropped and the meter is
        // compact. Selecting the whole row copies only what is drawn.
        app.toast = None;
        let frame = screen(&mut app, 66, 20);
        let footer = frame.lines().last().unwrap();
        assert!(
            !footer.contains("ask") && !footer.contains("~/work"),
            "{footer}"
        );
        let Some(crate::app::Effect::Copy(text)) = drag(&mut app, y, 2, 65, now) else {
            panic!("no copy from {footer}");
        };
        assert!(text.ends_with("↑1.2k ↓1234 • ctx ~40%"), "{text}");
        assert!(!text.contains("ask") && !text.contains("~/work"), "{text}");
    });
}

#[test]
fn footer_selection_holds_its_snapshot_while_the_counter_moves() {
    theme::with_test_palette("tide", || {
        let mut app = app();
        sample_footer(&mut app);
        let y = 19;
        let before = row_text(&render_buffer(&mut app, 140, 20), y);
        let tokens = footer_column(&before, "↑1.2k ↓1234");
        let now = Instant::now();
        assert!(app.mouse_down_at(tokens, y, now));
        assert!(app.mouse_drag(tokens + 11, y, now));
        app.apply(Update::Usage {
            input: 0,
            output: 8_642,
            prompt_tokens: None,
            route: None,
        });
        app.advance_tokens(Instant::now() + CATCH_UP);
        // The pressed row stays as it was; the counter itself is live.
        let held = render_buffer(&mut app, 140, 20);
        assert_eq!(row_text(&held, y), before);
        assert_eq!(app.output_tokens_shown(), 9_876);
        assert_eq!(tinted(&held, y), (tokens..tokens + 11).collect::<Vec<_>>());
        assert_eq!(app.mouse_up_at(tokens + 11, y, now), copy("↑1.2k ↓1234"));
        // Released: the live row returns and the stale highlight is gone.
        let live = render_buffer(&mut app, 140, 20);
        assert!(row_text(&live, y).contains("↑1.2k ↓9876"));
        assert!(tinted(&live, y).is_empty());
        assert!(!app.chrome_selection.active());
        // The new value is selectable at once.
        assert_eq!(
            drag(&mut app, y, tokens, tokens + 11, now),
            copy("↑1.2k ↓9876")
        );
    });
}

#[test]
fn chrome_selection_cancels_on_resize_and_overlays_and_keeps_to_its_row() {
    theme::with_test_palette("tide", || {
        let mut app = app();
        let now = Instant::now();
        let frame = screen(&mut app, 80, 16);
        let (ready, y) = text_position(&frame, "ready");

        // Resize between press and release.
        assert!(app.mouse_down_at(ready, y, now));
        assert!(app.mouse_drag(ready + 5, y, now));
        screen(&mut app, 90, 16);
        assert!(!app.chrome_selection.active());
        assert_eq!(app.mouse_up_at(ready + 5, y, now), None);

        // A dialog takes over.
        screen(&mut app, 80, 16);
        assert!(app.mouse_down_at(ready, y, now));
        assert!(app.mouse_drag(ready + 5, y, now));
        app.modal = Some(crate::modal::Modal::Help);
        let help = render_buffer(&mut app, 80, 16);
        assert!(!app.chrome_selection.active());
        assert!(tinted(&help, y).is_empty());
        assert_eq!(app.mouse_up_at(ready + 5, y, now), None);
        app.modal = None;

        // A slash menu over the footer row: nothing there is selectable.
        app.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        screen(&mut app, 80, 4);
        assert!(!app.mouse_down_at(ready, 3, now));
        app.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));

        // A plan review replaces the composer and the footer.
        screen(&mut app, 80, 16);
        assert!(app.mouse_down_at(ready, y, now));
        app.apply(Update::Running(true));
        app.apply(plan_review("Plan detail.".into()));
        screen(&mut app, 80, 16);
        assert!(!app.chrome_selection.active());
        assert_eq!(app.mouse_up_at(ready + 5, y, now), None);
        app.apply(Update::QuestionsWithdrawn {
            request: "plan".into(),
        });
        app.apply(Update::Running(false));

        // A drag away from the row only moves along it.
        let frame = screen(&mut app, 80, 16);
        let (ready, y) = text_position(&frame, "ready");
        assert!(app.mouse_down_at(ready, y, now));
        assert!(app.mouse_drag(ready + 5, 2, now));
        assert_eq!(app.mouse_up_at(ready + 5, 2, now), copy("ready"));
        assert!(!app.selection.active());
        // A key releases the highlight and still reaches the draft.
        app.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert!(!app.chrome_selection.active());
        assert_eq!(app.draft.text(), "x");
    });
}

#[test]
fn chrome_draft_and_transcript_selections_are_isolated() {
    theme::with_test_palette("tide", || {
        let mut app = app();
        app.apply(Update::Reply("alpha transcript beta".into()));
        app.draft.set("draft words");
        app.draft.home();
        let frame = screen(&mut app, 80, 18);
        let (ready, footer) = text_position(&frame, "ready");
        let (word, row) = text_position(&frame, "transcript");
        let now = Instant::now();

        // Transcript, then chrome: the transcript highlight is released.
        assert_eq!(
            drag(&mut app, row, word, word + 10, now),
            copy("transcript")
        );
        assert!(app.selection.active());
        assert_eq!(drag(&mut app, footer, ready, ready + 5, now), copy("ready"));
        assert!(!app.selection.active());
        assert!(app.chrome_selection.active());

        // Draft, then chrome: each releases the other.
        let select::View { x, y, .. } = app.composer_selection.view().unwrap();
        assert_eq!(drag(&mut app, y, x, x + 5, now), copy("draft"));
        assert!(!app.chrome_selection.active());
        assert!(app.composer_selection.active());
        assert_eq!(drag(&mut app, footer, ready, ready + 5, now), copy("ready"));
        assert!(!app.composer_selection.active());
        assert_eq!(app.draft.text(), "draft words");
        assert_eq!(app.draft.layout(74).cursor, (0, 0));

        // A transcript drag that ends over chrome stays in the transcript.
        assert!(app.mouse_down_at(word, row, now));
        assert!(app.mouse_drag(word + 10, footer, now));
        assert!(!app.chrome_selection.active());
        assert_eq!(app.mouse_up_at(word + 10, footer, now), copy("transcript"));
    });
}

fn set_work(app: &mut App, session: &str, revision: u64, counts: (usize, usize, usize)) {
    use crate::work::model::{WorkCounts, WorkEvent};
    app.apply(Update::Work(WorkEvent::Changed {
        session: session.into(),
        revision,
        available: true,
        capabilities: Default::default(),
        counts: WorkCounts {
            workflows: counts.0,
            subagents: counts.1,
            jobs: counts.2,
            schedules: 0,
        },
        activity: false,
    }));
}

/// The footer row's text and the style of each of its cells. Every
/// footer glyph is one cell wide, so a char index is a column.
fn footer_row(app: &mut App, width: u16) -> (String, Vec<ratatui::style::Style>) {
    let height = 20;
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render(app, frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let cells: Vec<_> = (0..width).map(|x| &buffer[(x, height - 1)]).collect();
    assert!(cells.iter().all(|cell| cell.symbol().width() == 1));
    (
        cells.iter().map(|cell| cell.symbol()).collect(),
        cells.iter().map(|cell| cell.style()).collect(),
    )
}

fn column(row: &str, needle: &str) -> usize {
    let byte = row
        .find(needle)
        .unwrap_or_else(|| panic!("{needle:?} not in {row:?}"));
    row[..byte].chars().count()
}

/// Asserts the highlighted Work segment: an accent `◆` and bold accent
/// counts, with the optional `/work` affordance subdued.
fn assert_work_highlight(app: &mut App, width: u16, counts: &str, affordance: bool) {
    let t = theme::get();
    let (row, styles) = footer_row(app, width);
    let marker = column(&row, &format!("◆ {counts}"));
    assert_eq!(styles[marker].fg, t.accent().fg, "{width}: {row}");
    let start = marker + 2;
    for style in &styles[start..start + counts.chars().count()] {
        assert_eq!(style.fg, t.accent().fg, "{width}: {row}");
        assert!(
            style.add_modifier.contains(Modifier::BOLD),
            "{width}: {row}"
        );
    }
    assert_eq!(row.contains(" · /work"), affordance, "{width}: {row}");
    if affordance {
        let at = column(&row, " · /work") + 3;
        assert_eq!(styles[at].fg, t.subdued().fg, "{width}: {row}");
        assert!(!styles[at].add_modifier.contains(Modifier::BOLD));
    }
}

fn assert_no_work_highlight(app: &mut App, width: u16) {
    let (row, styles) = footer_row(app, width);
    assert!(
        !row.contains('◆') && !row.contains(" · /work"),
        "{width}: {row}"
    );
    assert!(
        styles
            .iter()
            .all(|style| !style.add_modifier.contains(Modifier::BOLD)),
        "{width}: {row}"
    );
}

#[test]
fn live_work_highlights_the_footer_at_every_width() {
    theme::with_test_palette("tide", || {
        let mut app = app();
        app.permission = "ask".into();
        app.apply(Update::Usage {
            input: 1_200,
            output: 3_400,
            prompt_tokens: None,
            route: None,
        });
        for width in [100, 78, 56, 40] {
            assert_no_work_highlight(&mut app, width);
        }
        // A workflow, a loose subagent (busy or idle between tasks: the
        // roster entry is what counts), a job, and their combinations.
        // Workflow-owned children arrive inside the workflow count, so
        // the compact total is a plain sum.
        let mut revision = 0;
        for (counts, label, total) in [
            ((1, 0, 0), "1 workflow", "1"),
            ((0, 1, 0), "1 subagent", "1"),
            ((0, 0, 1), "1 job", "1"),
            ((2, 0, 1), "2 workflows · 1 job", "3"),
            ((1, 3, 2), "1 workflow · 3 subagents · 2 jobs", "6"),
        ] {
            revision += 1;
            set_work(&mut app, "s1", revision, counts);
            assert_work_highlight(&mut app, 100, label, true);
            assert_work_highlight(&mut app, 78, label, true);
            assert_work_highlight(&mut app, 56, label, false);
            assert_work_highlight(&mut app, 55, total, false);
            assert_work_highlight(&mut app, 40, total, false);
            assert_work_highlight(&mut app, 16, total, false);
            // The marker takes the separator's place, so the highlight
            // spends no column.
            let (row, _) = footer_row(&mut app, 100);
            assert!(
                row.starts_with(&format!("  ● ready ◆ {label} · /work")),
                "{row}"
            );
        }
        // Between the thresholds a label too long for the row falls back
        // to the compact form instead of overflowing.
        app.connection = Connection::Connecting;
        revision += 1;
        set_work(&mut app, "s1", revision, (123, 456, 789));
        let (row, _) = footer_row(&mut app, 56);
        assert!(row.starts_with("  ○ connecting ◆ 1368"), "{row}");
        assert_work_highlight(&mut app, 56, "1368", false);
        let label = "123 workflows · 456 subagents · 789 jobs";
        assert_work_highlight(&mut app, 78, label, true);
        app.connection = Connection::Ready;

        // Zero counts on the next authoritative update clear it.
        set_work(&mut app, "s1", revision + 1, (0, 0, 0));
        for width in [100, 78, 56, 40] {
            assert_no_work_highlight(&mut app, width);
        }
    });
}

#[test]
fn compact_work_never_displaces_the_fitted_right_side() {
    theme::with_test_palette("tide", || {
        let mut app = app();
        app.permission = "ask".into();
        app.apply(Update::Usage {
            input: 1_200,
            output: 3_400,
            prompt_tokens: None,
            route: None,
        });
        let right = |row: &str| {
            ["ask", "~/work", "↑1.2k ↓3400"]
                .into_iter()
                .filter(|part| row.contains(part))
                .collect::<Vec<_>>()
        };
        let idle: Vec<_> = (16..56)
            .map(|width| footer_row(&mut app, width).0)
            .collect();
        set_work(&mut app, "s1", 1, (1, 3, 2));
        for (width, before) in (16..56).zip(&idle) {
            let (row, _) = footer_row(&mut app, width);
            assert_eq!(right(&row), right(before), "{width}: {row} / {before}");
            assert!(row.contains("● ready"), "{width}: {row}");
            // Only the key hints yield to it, from the end.
            if !row.contains("◆ 6") {
                assert_eq!(&row, before, "{width}");
            }
        }
        // Where both fit, the shortcut hint is the first to go.
        let (row, _) = footer_row(&mut app, 50);
        assert!(
            row.contains("◆ 6 • Enter send") && !row.contains("? shortcuts"),
            "{row}"
        );
        assert!(row.contains("↑1.2k ↓3400"), "{row}");
    });
}

#[test]
fn work_highlight_survives_footer_states_and_toasts() {
    theme::with_test_palette("tide", || {
        let mut app = app();
        set_work(&mut app, "s1", 1, (0, 2, 1));
        let label = "2 subagents · 1 job";
        app.plan_mode = true;
        assert_work_highlight(&mut app, 100, label, true);
        let (row, _) = footer_row(&mut app, 100);
        assert!(row.starts_with(&format!("  ● ready ◆ {label}")), "{row}");
        assert_work_highlight(&mut app, 40, "3", false);
        app.plan_mode = false;
        for (connection, status) in [
            (Connection::Connecting, "○ connecting"),
            (Connection::Lost, "✕ disconnected"),
        ] {
            app.connection = connection;
            let (row, _) = footer_row(&mut app, 100);
            assert!(row.starts_with(&format!("  {status} ◆ {label}")), "{row}");
            assert_work_highlight(&mut app, 100, label, true);
        }
        app.connection = Connection::Ready;
        // While a turn runs the activity row owns the status, so Work
        // leads the footer and keeps a separator before the hints.
        app.apply(Update::Running(true));
        let (row, _) = footer_row(&mut app, 100);
        assert!(row.starts_with(&format!("  ◆ {label} · /work • ")), "{row}");
        assert_work_highlight(&mut app, 100, label, true);
        let (row, styles) = footer_row(&mut app, 40);
        assert!(row.starts_with("  ◆ 3 • "), "{row}");
        assert_eq!(styles[5].fg, Some(theme::get().chrome), "{row}");
        assert_work_highlight(&mut app, 40, "3", false);
        app.apply(Update::Running(false));
        // A toast keeps the full segment where it fits and is truncated
        // after it. On a narrow row a short toast leaves room for the
        // compact form; a long one keeps the row until it clears.
        app.toast = Some(("Copied".into(), Tone::Info, Instant::now()));
        assert_work_highlight(&mut app, 100, label, true);
        let (row, styles) = footer_row(&mut app, 100);
        assert!(row.contains(&format!("{label} · /work • Copied")), "{row}");
        let copied = styles[column(&row, "Copied")];
        assert_eq!(copied.fg, theme::get().accent().fg);
        assert!(!copied.add_modifier.contains(Modifier::BOLD));
        let (row, _) = footer_row(&mut app, 40);
        assert!(row.starts_with("  ● ready ◆ 3 • Copied"), "{row}");
        assert_work_highlight(&mut app, 40, "3", false);
        let long = "Harness bridge disconnected · a custom provider change is unconfirmed";
        app.toast = Some((long.into(), Tone::Error, Instant::now()));
        let (row, styles) = footer_row(&mut app, 40);
        assert!(
            row.contains("Harness bridge") && !row.contains('◆'),
            "{row}"
        );
        assert_eq!(
            styles[column(&row, "Harness")].fg,
            Some(theme::get().bad),
            "{row}"
        );
        assert_work_highlight(&mut app, 100, label, true);
        app.toast = None;
        assert_work_highlight(&mut app, 40, "3", false);
    });
}

#[test]
fn work_highlight_uses_each_palettes_accent() {
    for id in ["tide", "ember", "paper", "contrast", "plain"] {
        theme::with_test_palette(id, || {
            let mut app = app();
            set_work(&mut app, "s1", 1, (1, 0, 0));
            assert_work_highlight(&mut app, 100, "1 workflow", true);
            assert_work_highlight(&mut app, 40, "1", false);
            let accent = theme::get().accent;
            match id {
                // Tide's accent is its blue.
                "tide" => {
                    assert!(matches!(accent, ratatui::style::Color::Rgb(r, g, b) if b > r && b > g))
                }
                // NO_COLOR: no color at all, so bold carries the weight.
                "plain" => assert_eq!(accent, ratatui::style::Color::Reset),
                _ => assert_ne!(accent, ratatui::style::Color::Reset),
            }
        });
    }
}

#[test]
fn no_stale_work_highlight_across_sessions_or_disconnects() {
    theme::with_test_palette("tide", || {
        let mut app = app();
        set_work(&mut app, "s1", 7, (1, 1, 1));
        assert_work_highlight(&mut app, 100, "1 workflow · 1 subagent · 1 job", true);

        // Session switch: cleared, and a late frame from the old session
        // cannot bring it back.
        app.apply(Update::SessionChanged {
            session: "s2".into(),
            resumed: false,
        });
        assert_no_work_highlight(&mut app, 100);
        set_work(&mut app, "s1", 8, (1, 1, 1));
        assert_no_work_highlight(&mut app, 100);
        // The new session starts its own revision sequence.
        set_work(&mut app, "s2", 1, (0, 1, 0));
        assert_work_highlight(&mut app, 100, "1 subagent", true);

        // Resume into another session.
        app.apply(Update::SessionChanged {
            session: "s3".into(),
            resumed: true,
        });
        assert_no_work_highlight(&mut app, 100);
        set_work(&mut app, "s3", 1, (0, 0, 1));
        assert_work_highlight(&mut app, 100, "1 job", true);

        // Bridge disconnect and reconnect: nothing until the new watch.
        app.apply(Update::Bridge(true));
        app.apply(Update::Bridge(false));
        assert_no_work_highlight(&mut app, 100);
        app.apply(Update::Bridge(true));
        assert_no_work_highlight(&mut app, 100);
        set_work(&mut app, "s3", 1, (0, 0, 1));
        assert_work_highlight(&mut app, 40, "1", false);

        // Harness disconnect.
        app.apply(Update::Disconnected("gone".into()));
        assert_no_work_highlight(&mut app, 100);
        assert_no_work_highlight(&mut app, 40);
    });
}

/// One Harness turn: a prompt, `calls` reads with six output lines each,
/// then a reply.
fn tool_turn(app: &mut App, prefix: &str, calls: usize) {
    app.apply(Update::TurnStarted);
    for n in 0..calls {
        let id = format!("{prefix}{n}");
        app.apply(Update::ToolCall {
            id: id.clone(),
            name: "read_file".into(),
            arguments: format!(r#"{{"path":"{id}.txt"}}"#),
        });
        app.apply(Update::ToolResult {
            id: id.clone(),
            output: (1..=6).map(|line| format!("{id}-line-{line}\n")).collect(),
            error: false,
            diffs: None,
        });
    }
    app.apply(Update::Reply(format!("{prefix} reply")));
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Running(false));
    app.apply(Update::Settled { error: None });
}

#[test]
fn clicks_toggle_runs_and_calls_in_place_without_copying() {
    let mut app = app();
    tool_turn(&mut app, "c", 3);
    let t = Instant::now();
    let frame = screen(&mut app, 70, 30);
    assert!(frame.contains("◇ Read 3 files"), "{frame}");
    assert!(!frame.contains("c1.txt"), "{frame}");

    // The summary opens the run; the second press of a double-click on
    // it does not undo that, a later click folds it again.
    let (x, y) = text_position(&frame, "Read 3 files");
    assert_eq!(click(&mut app, x, y, t), None);
    let open = screen(&mut app, 70, 30);
    assert!(open.contains("◇ Read File c1.txt"), "{open}");
    assert!(open.contains("⎿ Read 6 lines"), "{open}");
    assert_eq!(click(&mut app, x, y, t + Duration::from_millis(80)), None);
    assert!(screen(&mut app, 70, 30).contains("c1.txt"));
    assert_eq!(click(&mut app, x, y, t + Duration::from_secs(1)), None);
    assert!(!screen(&mut app, 70, 30).contains("c1.txt"));
    assert_eq!(click(&mut app, x, y, t + Duration::from_secs(2)), None);
    let open = screen(&mut app, 70, 30);
    assert!(open.contains("c1.txt"), "{open}");

    // A call's icon expands its output with the call's arguments; the
    // collapse row closes it again.
    let (x, y) = text_position(&open, "◇ Read File c1.txt");
    assert_eq!(click(&mut app, x, y, t + Duration::from_secs(3)), None);
    let expanded = screen(&mut app, 70, 30);
    assert!(expanded.contains("┆ path: c1.txt"), "{expanded}");
    assert!(expanded.contains("c1-line-6"), "{expanded}");
    let (x, y) = text_position(&expanded, "▴ collapse");
    assert_eq!(click(&mut app, x, y, t + Duration::from_secs(4)), None);
    let collapsed = screen(&mut app, 70, 30);
    assert!(!collapsed.contains("c1-line-6"), "{collapsed}");

    // Clicking the call's text is not a toggle; a double-click there
    // still copies the word under the pointer.
    let (x, y) = text_position(&collapsed, "c1.txt");
    let later = t + Duration::from_secs(5);
    assert_eq!(click(&mut app, x, y, later), None);
    assert!(matches!(
        click(&mut app, x, y, later + Duration::from_millis(80)),
        Some(crate::app::Effect::Copy(_))
    ));
    assert!(!screen(&mut app, 70, 30).contains("c1-line-6"));
}

#[test]
fn a_drag_starting_on_a_target_selects_instead_of_toggling() {
    let mut app = app();
    tool_turn(&mut app, "d", 2);
    // Open the run so its calls are on screen.
    let frame = screen(&mut app, 70, 30);
    let (x, y) = text_position(&frame, "Read 2 files");
    assert_eq!(
        click(&mut app, x, y, Instant::now() - Duration::from_secs(5)),
        None
    );
    let frame = screen(&mut app, 70, 30);
    let (x, y) = text_position(&frame, "◇ Read File d0.txt");
    let now = Instant::now();
    assert!(app.mouse_down_at(x, y, now));
    let (end_x, end_y) = text_position(&frame, "d reply");
    app.mouse_drag(end_x + 7, end_y, now);
    let Some(crate::app::Effect::Copy(copied)) = app.mouse_up_at(end_x + 7, end_y, now) else {
        panic!("no copy");
    };
    // Copy keeps the calls and the reply, never the heading or the
    // affordance rows, and nothing was expanded.
    assert!(
        copied.contains("Read File d1.txt") && copied.contains("d reply"),
        "{copied}"
    );
    assert!(!copied.contains("Read 2 files"), "{copied}");
    assert!(app.transcript.tool_outputs().all(|(_, expanded)| !expanded));
}

#[test]
fn new_content_is_counted_apart_from_history_rows() {
    let mut app = long_app();
    let now = Instant::now();
    screen_at(&mut app, 60, 16, now);
    key_at(&mut app, KeyCode::PageUp, now);
    let text = screen_at(&mut app, 60, 16, now + GLIDE);
    assert!(
        rule(&text).ends_with("more lines · Esc to latest"),
        "{text}"
    );
    assert!(!rule(&text).contains("new"), "{text}");
    let top = transcript_rows(&text)[0].clone();

    // A reply arrives: counted as a message; the page does not move.
    app.apply(Update::Reply("fresh reply".into()));
    let text = screen_at(&mut app, 60, 16, now + GLIDE * 2);
    assert!(rule(&text).contains("1 new message · ↓"), "{text}");
    assert_eq!(transcript_rows(&text)[0], top, "{text}");
    // A call and its result: the call is new, its result is an update.
    app.apply(Update::ToolCall {
        id: "t".into(),
        name: "bash".into(),
        arguments: "{}".into(),
    });
    app.apply(Update::ToolResult {
        id: "t".into(),
        output: "ok".into(),
        error: false,
        diffs: None,
    });
    app.apply(Update::Reply("second".into()));
    let text = screen_at(&mut app, 60, 16, now + GLIDE * 3);
    assert!(rule(&text).contains("2 new messages · ↓"), "{text}");
    // Narrow: the short form keeps the count.
    let narrow = screen_at(&mut app, 30, 16, now + GLIDE * 4);
    assert!(rule(&narrow).contains("2 new · ↓"), "{narrow}");

    // Returning to the latest content follows again and clears it.
    key_at(&mut app, KeyCode::Esc, now + GLIDE * 5);
    let text = screen_at(&mut app, 60, 16, now + GLIDE * 5);
    assert_eq!(rule(&text), "", "{text}");
    key_at(&mut app, KeyCode::PageUp, now + GLIDE * 6);
    let text = screen_at(&mut app, 60, 16, now + GLIDE * 7);
    assert!(!rule(&text).contains("new"), "{text}");

    // Only tool calls arrived: say so.
    app.apply(Update::ToolCall {
        id: "u".into(),
        name: "bash".into(),
        arguments: "{}".into(),
    });
    let text = screen_at(&mut app, 60, 16, now + GLIDE * 8);
    assert!(rule(&text).contains("1 new tool call · ↓"), "{text}");
}

#[test]
fn display_switches_keep_the_reader_on_the_same_row() {
    let mut app = app();
    for turn in 0..12 {
        app.apply(Update::Notice(format!("notice line {turn:02}")));
        tool_turn(&mut app, &format!("r{turn}x"), 3);
    }
    let now = Instant::now();
    screen_at(&mut app, 70, 20, now);
    key_at(&mut app, KeyCode::PageUp, now);
    key_at(&mut app, KeyCode::PageUp, now);
    let mut text = screen_at(&mut app, 70, 20, now + GLIDE);
    // Put a notice on the top row.
    // The clock stands still here; this is about where the page lands.
    app.viewport.set_smooth(false);
    while !text.lines().next().unwrap().contains("notice line") {
        app.transcript_wheel(false, now + GLIDE);
        text = screen_at(&mut app, 70, 20, now + GLIDE);
    }
    let top = text.lines().next().unwrap().trim_end().to_owned();
    for command in [
        "/view focus",
        "/view detailed",
        "/thinking hidden",
        "/view normal",
    ] {
        app.paste(command);
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let text = screen_at(&mut app, 70, 20, now + GLIDE * 2);
        assert_eq!(
            text.lines().next().unwrap().trim_end(),
            top,
            "{command}: {text}"
        );
        assert!(rule(&text).contains("↓"), "{command}: {text}");
    }
    // At the tail, a switch keeps following.
    key_at(&mut app, KeyCode::Esc, now + GLIDE * 3);
    app.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    let text = screen_at(&mut app, 70, 20, now + GLIDE * 3);
    assert!(text.contains("r11x reply"), "{text}");
    assert_eq!(rule(&text), "", "{text}");
}

/// A finished turn with one edit whose result applied a diff.
fn edit_turn(app: &mut App, prefix: &str) {
    app.apply(Update::TurnStarted);
    let id = format!("{prefix}e");
    app.apply(Update::ToolCall {
        id: id.clone(),
        name: "edit".into(),
        arguments: format!(r#"{{"file_path":"{prefix}.rs"}}"#),
    });
    app.apply(Update::ToolResult {
        id,
        output: "Edited".into(),
        error: false,
        diffs: Some(crate::transport::AppliedDiffs {
            hunks: vec![crate::transport::FileDiff {
                path: format!("{prefix}.rs"),
                old: Some(format!("{prefix} a\n{prefix} old\n{prefix} b")),
                new: format!("{prefix} a\n{prefix} new\n{prefix} b"),
            }],
            omitted: 0,
        }),
    });
    app.apply(Update::Reply(format!("{prefix} reply")));
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Running(false));
    app.apply(Update::Settled { error: None });
}

#[test]
fn diff_toggles_keep_the_reader_on_the_same_row() {
    let mut app = app();
    for turn in 0..12 {
        app.apply(Update::Notice(format!("notice line {turn:02}")));
        edit_turn(&mut app, &format!("t{turn:02}"));
    }
    let now = Instant::now();
    let text = screen_at(&mut app, 70, 20, now);
    // At the tail, the newest edit shows its diff under the call.
    assert!(text.contains("⎿ Added 1 line, removed 1 line"), "{text}");
    assert!(
        text.contains("- t11 old") && text.contains("+ t11 new"),
        "{text}"
    );
    key_at(&mut app, KeyCode::PageUp, now);
    key_at(&mut app, KeyCode::PageUp, now);
    let mut text = screen_at(&mut app, 70, 20, now + GLIDE);
    // The clock stands still here; this is about where the page lands.
    app.viewport.set_smooth(false);
    while !text.lines().next().unwrap().contains("notice line") {
        app.transcript_wheel(false, now + GLIDE);
        text = screen_at(&mut app, 70, 20, now + GLIDE);
    }
    let top = text.lines().next().unwrap().trim_end().to_owned();
    for (command, diffs) in [
        ("/diffs", false),
        ("/diffs on", true),
        ("/diffs off", false),
    ] {
        app.paste(command);
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let text = screen_at(&mut app, 70, 20, now + GLIDE * 2);
        assert_eq!(
            text.lines().next().unwrap().trim_end(),
            top,
            "{command}: {text}"
        );
        assert_eq!(text.contains(" old"), diffs, "{command}: {text}");
        assert!(rule(&text).contains("↓"), "{command}: {text}");
    }
    // Off, the edit is folded into its run summary as before.
    key_at(&mut app, KeyCode::Esc, now + GLIDE * 3);
    let text = screen_at(&mut app, 70, 20, now + GLIDE * 3);
    assert!(text.contains("◆ Edited 1 file"), "{text}");
    assert!(!text.contains("+1 −1"), "{text}");
    assert!(!text.contains("Added 1 line"), "{text}");
}

#[test]
fn expanding_a_diff_at_the_tail_pins_the_page() {
    let mut app = app();
    app.apply(Update::TurnStarted);
    app.apply(Update::ToolCall {
        id: "w".into(),
        name: "write".into(),
        arguments: r#"{"file_path":"new.rs"}"#.into(),
    });
    app.apply(Update::ToolResult {
        id: "w".into(),
        output: "Wrote".into(),
        error: false,
        diffs: Some(crate::transport::AppliedDiffs {
            hunks: vec![crate::transport::FileDiff {
                path: "new.rs".into(),
                old: None,
                new: (1..=60)
                    .map(|n| format!("row {n:02}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            }],
            omitted: 0,
        }),
    });
    app.apply(Update::Reply("written".into()));
    app.apply(Update::TurnEnded { problem: None });
    app.apply(Update::Running(false));
    app.apply(Update::Settled { error: None });
    let now = Instant::now();
    let text = screen_at(&mut app, 60, 16, now);
    assert!(text.contains("written"), "{text}");
    let rows: Vec<String> = text.lines().map(str::to_owned).collect();
    let (x, y) = text_position(&text, "click to expand");
    assert_eq!(click(&mut app, x, y, now), None);
    let after = screen_at(&mut app, 60, 16, now + GLIDE);
    let after_rows: Vec<&str> = after.lines().collect();
    // The page stays on the call instead of following the tail: the top
    // row keeps its place in the cell, which the expansion only moves
    // by the argument row it inserts above the diff (as for any call).
    let top = rows[0].trim_end();
    assert!(top.contains("+ row"), "{text}");
    assert_eq!(
        after_rows[1].trim_end_matches([' ', '│', '┃']),
        top,
        "{after}"
    );
    assert!(after.contains("+ row 19"), "{after}");
    assert!(!after.contains("written"), "{after}");
    assert!(rule(&after).contains("↓"), "{after}");
}

#[test]
fn run_headings_use_palette_tokens_in_every_theme() {
    for palette in ["tide", "ember", "paper", "contrast", "plain"] {
        theme::with_test_palette(palette, || {
            let mut app = app();
            app.apply(Update::TurnStarted);
            for (id, error) in [("ok", false), ("bad", true)] {
                app.apply(Update::ToolCall {
                    id: id.into(),
                    name: "bash".into(),
                    arguments: "{}".into(),
                });
                app.apply(Update::ToolResult {
                    id: id.into(),
                    output: format!("{id} output"),
                    error,
                    diffs: None,
                });
            }
            let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
            terminal.draw(|frame| render(&mut app, frame)).unwrap();
            let buffer = terminal.backend().buffer().clone();
            let text = screen(&mut app, 60, 20);
            let (x, y) = text_position(&text, "1 failed");
            let t = theme::get();
            assert_eq!(
                buffer[(x, y)].fg,
                t.fg(t.bad).fg.unwrap_or_default(),
                "{palette}"
            );
            assert!(text.contains("bad output"), "{palette}: {text}");
        });
    }
}
#[test]
fn eviction_of_a_runs_first_call_keeps_the_top_row() {
    // Header, a folded run of six calls, an anchor notice, then fillers
    // to the 512-cell bound. Evicting the header and then the run's
    // first call re-heads the run above the anchor.
    let mut app = app();
    app.apply(Update::TurnStarted);
    for id in 0..6 {
        app.apply(Update::ToolCall {
            id: id.to_string(),
            name: "bash".into(),
            arguments: "{}".into(),
        });
        app.apply(Update::ToolResult {
            id: id.to_string(),
            output: "ok".into(),
            error: false,
            diffs: None,
        });
    }
    app.apply(Update::Notice("anchor notice".into()));
    for n in 0..504 {
        app.apply(Update::Notice(format!("filler {n:03}")));
    }
    let now = Instant::now();
    screen_at(&mut app, 60, 16, now);
    app.key_at(KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL), now);
    let mut text = screen_at(&mut app, 60, 16, now + GLIDE);
    assert!(text.contains("❯ Ran 6 shell commands"), "{text}");
    // The clock stands still here; this is about where the page lands.
    app.viewport.set_smooth(false);
    while !text.lines().next().unwrap().contains("anchor notice") {
        app.transcript_wheel(true, now + GLIDE);
        text = screen_at(&mut app, 60, 16, now + GLIDE);
    }
    for n in 0..2 {
        app.apply(Update::Notice(format!("late {n}")));
        let text = screen_at(&mut app, 60, 16, now + GLIDE);
        assert!(
            text.lines().next().unwrap().contains("anchor notice"),
            "push {n}: {text}"
        );
    }
}

#[test]
fn a_streaming_thought_expands_by_its_marker_and_stays_expanded_when_committed() {
    use crate::transport::Stream;

    let mut app = app();
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(
        "first thought\nsecond thought".into(),
    )));
    let t = Instant::now();
    let frame = screen(&mut app, 60, 20);
    assert!(frame.contains("✻ second thought"), "{frame}");
    assert!(!frame.contains("first thought"), "{frame}");
    let (x, y) = text_position(&frame, "✻");
    assert_eq!(click(&mut app, x, y, t), None);
    let frame = screen(&mut app, 60, 20);
    assert!(frame.contains("✻ first thought"), "{frame}");
    assert!(frame.contains("second thought"), "{frame}");
    assert_eq!(app.thinking, Thinking::Collapsed);
    // Commit: the same thought stays expanded, now as a committed cell.
    app.apply(Update::Stream(Stream::Owned(2)));
    app.apply(Update::Stream(Stream::Clear));
    app.apply(Update::Stream(Stream::Commit(2)));
    app.apply(Update::Reasoning("first thought\nsecond thought".into()));
    let frame = screen(&mut app, 60, 20);
    assert!(frame.contains("second thought"), "{frame}");
    // And collapses by the same marker.
    let (x, y) = text_position(&frame, "✻");
    assert_eq!(click(&mut app, x, y, t + Duration::from_secs(1)), None);
    let frame = screen(&mut app, 60, 20);
    assert!(!frame.contains("second thought"), "{frame}");
    // A new stream starts collapsed.
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(
        "hidden part\nnext".into(),
    )));
    assert!(!screen(&mut app, 60, 20).contains("hidden part"));
}

#[test]
fn a_late_result_is_not_counted_as_new() {
    let mut app = long_app();
    let now = Instant::now();
    screen_at(&mut app, 60, 16, now);
    key_at(&mut app, KeyCode::PageUp, now);
    screen_at(&mut app, 60, 16, now + GLIDE);
    // Its call already left the bounded cache: a result-only cell.
    app.apply(Update::ToolResult {
        id: "evicted".into(),
        output: "late".into(),
        error: false,
        diffs: None,
    });
    let text = screen_at(&mut app, 60, 16, now + GLIDE * 2);
    assert!(!rule(&text).contains("new"), "{text}");
}
/// A streaming thought of `lines` lines, drawn once.
fn streaming_thought(app: &mut App, text: &str) {
    use crate::transport::Stream;
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(text.into())));
}

#[test]
fn a_click_whose_stream_ends_before_release_releases_the_hold() {
    use crate::transport::Stream;
    let mut app = app();
    streaming_thought(&mut app, "first\nold details");
    let frame = screen(&mut app, 60, 20);
    let (x, y) = text_position(&frame, "✻");
    let t = Instant::now();
    assert!(app.mouse_down_at(x, y, t));
    // Commit between press and release.
    app.apply(Update::Stream(Stream::Clear));
    app.apply(Update::Stream(Stream::Commit(2)));
    app.apply(Update::Reasoning("first\nold details".into()));
    assert_eq!(app.mouse_up_at(x, y, t), None);
    assert!(!app.selection.dragging() && !app.selection.active());
    let frame = screen(&mut app, 60, 20);
    assert!(frame.contains("✻ first …"), "{frame}");

    // A replacement stream at the same place is not toggled by a press
    // made on the previous one.
    streaming_thought(&mut app, "second\nnew details");
    let frame = screen(&mut app, 60, 20);
    let (x, y) = text_position(&frame, "✻ new details");
    let t = t + Duration::from_secs(1);
    assert!(app.mouse_down_at(x, y, t));
    streaming_thought(&mut app, "third\nnewest details");
    assert_eq!(app.mouse_up_at(x, y, t), None);
    assert!(!app.selection.active());
    assert!(!screen(&mut app, 60, 20).contains("third"));
}

#[test]
fn a_delayed_commit_does_not_take_a_newer_streams_expansion() {
    use crate::transport::Stream;
    let mut app = app();
    streaming_thought(&mut app, "second\nnew details");
    let frame = screen(&mut app, 60, 20);
    let (x, y) = text_position(&frame, "✻");
    assert_eq!(click(&mut app, x, y, Instant::now()), None);
    assert!(screen(&mut app, 60, 20).contains("new details"));
    // An older step's commit arrives while the newer stream is shown.
    app.apply(Update::Stream(Stream::Commit(1)));
    app.apply(Update::Reasoning("first\nold details".into()));
    let frame = screen(&mut app, 60, 20);
    assert!(
        frame.contains("✻ first …") && !frame.contains("old details"),
        "{frame}"
    );
    assert!(frame.contains("new details"), "{frame}");
    // Then the expanded stream's own commit.
    app.apply(Update::Stream(Stream::Owned(10)));
    app.apply(Update::Stream(Stream::Clear));
    app.apply(Update::Stream(Stream::Commit(10)));
    app.apply(Update::Reasoning("second\nnew details".into()));
    let frame = screen(&mut app, 60, 20);
    assert!(
        frame.contains("new details") && !frame.contains("old details"),
        "{frame}"
    );
}

#[test]
fn expanding_a_long_streaming_thought_keeps_its_marker_in_view() {
    let mut app = app();
    let text: Vec<_> = std::iter::once("start".to_owned())
        .chain((1..=40).map(|n| format!("reasoning line {n:02}")))
        .collect();
    streaming_thought(&mut app, &text.join("\n"));
    let frame = screen(&mut app, 60, 20);
    let (x, y) = text_position(&frame, "✻ reasoning line 40");
    assert_eq!(click(&mut app, x, y, Instant::now()), None);
    let frame = screen(&mut app, 60, 20);
    assert_eq!(text_position(&frame, "✻ start"), (x, y), "{frame}");
    assert!(frame.contains("reasoning line 01"), "{frame}");
    // Click the same marker again (after the double-click window) to collapse.
    assert_eq!(
        click(&mut app, x, y, Instant::now() + Duration::from_secs(1)),
        None
    );
    assert!(!screen(&mut app, 60, 20).contains("reasoning line 01"));
}

#[test]
fn eviction_under_a_held_selection_keeps_the_text_under_the_pointer() {
    let mut app = app();
    app.apply(Update::TurnStarted);
    for id in 0..6 {
        app.apply(Update::ToolCall {
            id: id.to_string(),
            name: "bash".into(),
            arguments: "{}".into(),
        });
        app.apply(Update::ToolResult {
            id: id.to_string(),
            output: "ok".into(),
            error: false,
            diffs: None,
        });
    }
    app.apply(Update::Reply("a reply".into()));
    for n in 0..504 {
        app.apply(Update::Notice(format!("notice {n:03}")));
    }
    // Header, six calls, the reply and the notices fill the bound.
    let now = Instant::now();
    screen_at(&mut app, 60, 16, now);
    app.key_at(KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL), now);
    let mut frame = screen_at(&mut app, 60, 16, now + GLIDE);
    assert!(frame.contains("❯ Ran 6 shell commands"), "{frame}");
    // Read from just below the folded run, as in a reported case.
    // The clock stands still here; this is about where the page lands.
    app.viewport.set_smooth(false);
    while !frame.lines().next().unwrap().contains("a reply") {
        app.transcript_wheel(true, now + GLIDE);
        frame = screen_at(&mut app, 60, 16, now + GLIDE);
    }
    let (x, y) = text_position(&frame, "notice 000");
    assert!(app.mouse_down_at(x, y, now + GLIDE));
    app.mouse_drag(x + 10, y, now + GLIDE);
    // Evict the header, then the folded lead, while the press holds.
    for n in 0..2 {
        app.apply(Update::Notice(format!("late {n}")));
        let held = screen_at(&mut app, 60, 16, now + GLIDE);
        assert_eq!(text_position(&held, "notice 000"), (x, y), "{held}");
    }
    let Some(crate::app::Effect::Copy(copied)) = app.mouse_up_at(x + 10, y, now + GLIDE) else {
        panic!("no copy");
    };
    assert_eq!(copied, "notice 000");
    // Releasing the hold relays out (the run of five is re-headed) and
    // relocates: the row stays under the pointer.
    app.cancel_selection();
    let frame = screen_at(&mut app, 60, 16, now + GLIDE);
    let top = app.transcript.rows(0, 1)[0].to_string();
    assert!(top.contains("❯ Ran 5 shell commands"), "{top}");
    assert_eq!(text_position(&frame, "notice 000"), (x, y), "{frame}");
}
#[test]
fn a_marker_drawn_for_a_replaced_stream_does_not_expand_its_successor() {
    let mut app = app();
    streaming_thought(&mut app, "alpha\nalpha details");
    let frame = screen(&mut app, 60, 20);
    let (x, y) = text_position(&frame, "✻ alpha details");
    // A new stream arrives, not drawn yet; the old marker is on screen.
    streaming_thought(&mut app, "beta\nbeta details");
    assert_eq!(click(&mut app, x, y, Instant::now()), None);
    assert!(!app.selection.active());
    let frame = screen(&mut app, 60, 20);
    assert!(frame.contains("✻ beta details"), "{frame}");
}

#[test]
fn identical_reasoning_of_an_older_step_does_not_take_the_expansion() {
    use crate::transport::Stream;
    let text = "same plan\nsame details";
    let mut app = app();
    streaming_thought(&mut app, text);
    // Step B starts with identical reasoning; only B is expanded.
    streaming_thought(&mut app, text);
    let frame = screen(&mut app, 60, 20);
    let (x, y) = text_position(&frame, "✻ same details");
    assert_eq!(click(&mut app, x, y, Instant::now()), None);
    // A's delayed commit: the transport does not end B for it.
    app.apply(Update::Stream(Stream::Commit(5)));
    app.apply(Update::Reasoning(text.into()));
    // Then B's own commit.
    app.apply(Update::Stream(Stream::Owned(10)));
    app.apply(Update::Stream(Stream::Clear));
    app.apply(Update::Stream(Stream::Commit(10)));
    app.apply(Update::Reasoning(text.into()));
    let frame = screen(&mut app, 60, 20);
    let rows: Vec<_> = frame
        .lines()
        .filter(|row| row.contains("same plan") || row.contains("same details"))
        .map(str::trim)
        .collect();
    assert_eq!(
        rows,
        ["✻ same plan …", "✻ same plan", "same details"],
        "{frame}"
    );
}

#[test]
fn an_expansion_ends_with_an_abandoned_attempt_or_a_session() {
    use crate::transport::Stream;
    let text = "retry plan\nretry details";
    let expand = |app: &mut App| {
        streaming_thought(app, text);
        let frame = screen(app, 60, 20);
        let (x, y) = text_position(&frame, "✻ retry details");
        assert_eq!(click(app, x, y, Instant::now()), None);
        assert!(screen(app, 60, 20).contains("✻ retry plan"));
    };
    // Abandoned, then a collapsed retry with the same text commits.
    let mut app = app();
    expand(&mut app);
    app.apply(Update::Stream(Stream::Clear));
    streaming_thought(&mut app, text);
    app.apply(Update::Stream(Stream::Clear));
    app.apply(Update::Stream(Stream::Commit(3)));
    app.apply(Update::Reasoning(text.into()));
    assert!(!screen(&mut app, 60, 20).contains("retry details"));
    // Expanded, then another session replays the same reasoning.
    let mut app = super::tests::app();
    expand(&mut app);
    app.apply(Update::Stream(Stream::Clear));
    app.session_started("s2".into());
    app.apply(Update::Reasoning(text.into()));
    assert!(!screen(&mut app, 60, 20).contains("retry details"));
}

#[test]
fn evicting_the_heading_at_the_top_lands_on_what_remains() {
    let mut app = app();
    app.apply(Update::TurnStarted);
    for id in 0..6 {
        app.apply(Update::ToolCall {
            id: id.to_string(),
            name: "bash".into(),
            arguments: "{}".into(),
        });
        app.apply(Update::ToolResult {
            id: id.to_string(),
            output: "ok".into(),
            error: false,
            diffs: None,
        });
    }
    app.apply(Update::Reply("a reply".into()));
    // One more than fills the bound: the header goes before any layout.
    for n in 0..505 {
        app.apply(Update::Notice(format!("notice {n:03}")));
    }
    let now = Instant::now();
    screen_at(&mut app, 60, 16, now);
    app.key_at(KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL), now);
    let frame = screen_at(&mut app, 60, 16, now + GLIDE);
    assert!(
        frame
            .lines()
            .next()
            .unwrap()
            .contains("❯ Ran 6 shell commands"),
        "{frame}"
    );
    // Evict the run's first call under the top row: the summary of the
    // five calls that remain is now the oldest content, and the top.
    app.apply(Update::Notice("late".into()));
    let frame = screen_at(&mut app, 60, 16, now + GLIDE);
    assert!(
        frame
            .lines()
            .next()
            .unwrap()
            .contains("❯ Ran 5 shell commands"),
        "{frame}"
    );
}
#[test]
fn a_finished_turn_leaves_a_summary_row_until_the_next_prompt() {
    use crate::transport::Stream;
    let mut app = app();
    let t0 = Instant::now();
    app.apply_at(Update::Running(true), t0);
    app.apply_at(Update::Stream(Stream::Start), t0);
    app.apply_at(Update::Stream(Stream::Reasoning("weighing".into())), t0);
    // Thinking for three seconds, then writing for one.
    app.apply_at(
        Update::Stream(Stream::Text("done".into())),
        t0 + Duration::from_secs(3),
    );
    app.apply_at(Update::Running(false), t0 + Duration::from_secs(4));
    app.apply_at(Update::Settled { error: None }, t0 + Duration::from_secs(4));
    let finished = app.finished.clone().expect("a finished row");
    assert_eq!(
        (finished.verb, finished.elapsed),
        (crate::app::Verb::Thinking, Duration::from_secs(4))
    );
    let (clock, meridiem) = finished.at.split_once(' ').unwrap();
    let (hour, minute) = clock.split_once(':').unwrap();
    assert!(
        (1..=12).contains(&hour.parse::<u32>().unwrap()),
        "{}",
        finished.at
    );
    assert!(minute.len() == 2 && minute.parse::<u32>().unwrap() < 60);
    assert!(matches!(meridiem, "AM" | "PM"), "{}", finished.at);

    let text = screen(&mut app, 60, 16);
    let row = rule(&text);
    assert!(
        row.starts_with(" ✻ Thought for 4s · done ") && row.ends_with(&finished.at),
        "{text}"
    );
    // Narrow: the clock gives way before the row is dropped.
    let narrow = screen(&mut app, 22, 16);
    assert_eq!(rule(&narrow), " ✻ Thought for 4s", "{narrow}");
    let tiny = screen(&mut app, 12, 16);
    assert!(!rule(&tiny).contains("Thought"), "{tiny}");

    // Typing the next prompt clears it.
    app.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    assert!(app.finished.is_none());
    assert!(!screen(&mut app, 60, 16).contains("Thought for"));
}

#[test]
fn a_finished_row_shares_its_row_with_the_history_cue() {
    let mut app = long_app();
    let t0 = Instant::now();
    app.apply_at(Update::Running(true), t0);
    app.apply_at(Update::Running(false), t0 + Duration::from_secs(90));
    assert_eq!(app.finished.as_ref().unwrap().verb.past(), "Worked");
    screen_at(&mut app, 80, 16, t0);
    key_at(&mut app, KeyCode::PageUp, t0);
    let text = screen_at(&mut app, 80, 16, t0 + GLIDE);
    let row = rule(&text);
    assert!(row.starts_with(" ✻ Worked for 1m 30s"), "{text}");
    assert!(row.ends_with("Esc to latest"), "{text}");
    // Too narrow for both: the way back wins.
    let text = screen_at(&mut app, 40, 16, t0 + GLIDE);
    assert!(!rule(&text).contains("Worked"), "{text}");
    assert!(rule(&text).contains("Esc"), "{text}");
}
#[test]
fn a_streaming_thought_does_not_reflow_the_active_run() {
    use crate::transport::Stream;
    let mut app = app();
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
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning("next step\nmore".into())));
    let streaming = screen(&mut app, 60, 16);
    assert!(streaming.contains("⎿ ✻ more"), "{streaming}");
    assert!(!streaming.contains("next step"), "{streaming}");
    // The thought commits into the run: no row moves, and the live line now
    // names the thought by its first line.
    let transcript = |text: &str| {
        text.lines()
            .take(10)
            .map(|row| row.replace("✻ more", "✻ next step"))
            .collect::<Vec<_>>()
    };
    app.apply(Update::Stream(Stream::Clear));
    app.apply(Update::Stream(Stream::Commit(4)));
    app.apply(Update::Reasoning("next step\nmore".into()));
    assert_eq!(
        transcript(&screen(&mut app, 60, 16)),
        transcript(&streaming)
    );
}

fn folded_run_app() -> App {
    let mut app = app();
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
    app
}

/// Transcript rows above the status row, so a commit can be compared
/// without the status verb's own changes.
fn transcript_above_status(app: &mut App, width: u16, height: u16) -> Vec<String> {
    let text = screen(app, width, height);
    let mut rows: Vec<String> = text.lines().map(str::to_owned).collect();
    let composer = rows.iter().position(|row| row.starts_with('╭')).unwrap();
    rows.truncate(composer.saturating_sub(1));
    rows
}

fn commit_thought(app: &mut App, text: &str) {
    use crate::transport::Stream;
    app.apply(Update::Stream(Stream::Clear));
    app.apply(Update::Stream(Stream::Commit(1)));
    app.apply(Update::Reasoning(text.into()));
}

#[test]
fn streaming_thoughts_stay_in_place_in_every_display_mode() {
    use crate::transport::Stream;
    const THOUGHT: &str = "next step\nmore detail";
    // A collapsed thought streams its latest row and commits as its first
    // line, on the same row.
    let as_committed = |rows: &[String], more: &str| {
        rows.iter()
            .map(|row| row.replace("✻ more detail", &format!("✻ next step{more}")))
            .collect::<Vec<_>>()
    };

    // Normal and Focus folded, default collapsed: absorbed into the hint
    // with zero transcript change on commit.
    for display in [Display::Normal, Display::Focus] {
        let mut app = folded_run_app();
        app.display = display;
        app.apply(Update::Stream(Stream::Start));
        app.apply(Update::Stream(Stream::Reasoning(THOUGHT.into())));
        let before = transcript_above_status(&mut app, 60, 16);
        let text = before.join("\n");
        assert!(text.contains("  ⎿ ✻ more detail"), "{display:?}: {text}");
        assert!(!text.contains("next step"), "{display:?}: {text}");
        commit_thought(&mut app, THOUGHT);
        let after = transcript_above_status(&mut app, 60, 16);
        assert_eq!(as_committed(&before, ""), after, "{display:?}");
    }

    // Detailed opens the run: the thought renders in place as its member
    // and its commit leaves every transcript row unchanged.
    let mut app = folded_run_app();
    app.display = Display::Detailed;
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(THOUGHT.into())));
    let before = transcript_above_status(&mut app, 60, 16);
    let text = before.join("\n");
    assert!(
        !text.contains("⎿ ✻") && text.contains("  ✻ more detail"),
        "{text}"
    );
    assert!(!text.contains("next step"), "{text}");
    commit_thought(&mut app, THOUGHT);
    let after = transcript_above_status(&mut app, 60, 16);
    assert_eq!(as_committed(&before, " …"), after);

    // Manually opened run in Normal behaves the same way.
    let mut app = folded_run_app();
    let frame = screen(&mut app, 60, 16);
    let (x, y) = text_position(&frame, "❯ Ran 1 shell command");
    assert_eq!(click(&mut app, x, y, Instant::now()), None);
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(THOUGHT.into())));
    let before = transcript_above_status(&mut app, 60, 16);
    let text = before.join("\n");
    assert!(
        !text.contains("⎿ ✻") && text.contains("  ✻ more detail"),
        "{text}"
    );
    commit_thought(&mut app, THOUGHT);
    assert_eq!(
        as_committed(&before, " …"),
        transcript_above_status(&mut app, 60, 16),
        "opened run commit reflowed"
    );

    // `/thinking full` keeps its visible rows on commit even in a folded
    // run, and they render in place as the run member will.
    let mut app = folded_run_app();
    app.thinking = Thinking::Full;
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(THOUGHT.into())));
    let before = transcript_above_status(&mut app, 60, 16);
    let text = before.join("\n");
    assert!(
        text.contains("  ✻ next step") && text.contains("    more detail"),
        "{text}"
    );
    commit_thought(&mut app, THOUGHT);
    let after = transcript_above_status(&mut app, 60, 16);
    assert_eq!(before, after);
    assert!(after.join("\n").contains("more detail"));
}

#[test]
fn clicking_the_absorbed_thought_marker_expands_the_stream_not_the_run() {
    use crate::transport::Stream;
    let mut app = folded_run_app();
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(
        "next step\nmore detail".into(),
    )));
    let frame = screen(&mut app, 60, 18);
    let (x, y) = text_position(&frame, "✻ more detail");
    assert_eq!(click(&mut app, x, y, Instant::now()), None);
    let expanded = screen(&mut app, 60, 18);
    assert!(expanded.contains("✻ next step"), "{expanded}");
    assert!(expanded.contains("    more detail"), "{expanded}");
    // The marker expanded the thought, not the folded run's call row.
    assert!(!expanded.contains("Bash make"), "{expanded}");
    // Its commit keeps the expansion (confirmed sequence).
    app.apply(Update::Stream(Stream::Owned(2)));
    app.apply(Update::Stream(Stream::Clear));
    app.apply(Update::Stream(Stream::Commit(2)));
    app.apply(Update::Reasoning("next step\nmore detail".into()));
    let committed = screen(&mut app, 60, 18);
    assert!(committed.contains("more detail"), "{committed}");
    assert!(!committed.contains("Bash make"), "{committed}");

    // A marker drawn for an old stream cannot expand its replacement.
    let mut app = folded_run_app();
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(
        "alpha\nalpha details".into(),
    )));
    let frame = screen(&mut app, 60, 18);
    let (x, y) = text_position(&frame, "✻ alpha details");
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(
        "beta\nbeta details".into(),
    )));
    assert_eq!(click(&mut app, x, y, Instant::now()), None);
    let frame = screen(&mut app, 60, 18);
    assert!(frame.contains("⎿ ✻ beta details"), "{frame}");
}

#[test]
fn absorbed_hint_marker_after_commit_or_a_new_stream_does_not_expand_the_wrong_stream() {
    use crate::transport::Stream;

    // A marker drawn while streaming is stale once the thought has
    // committed, even before the next frame redraws the hint.
    let mut app = folded_run_app();
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(
        "alpha\nalpha details".into(),
    )));
    let frame = screen(&mut app, 60, 18);
    let (x, y) = text_position(&frame, "✻ alpha details");
    app.apply(Update::Stream(Stream::Clear));
    app.apply(Update::Stream(Stream::Commit(1)));
    app.apply(Update::Reasoning("alpha\nalpha details".into()));
    assert_eq!(click(&mut app, x, y, Instant::now()), None);
    let frame = screen(&mut app, 60, 18);
    assert!(
        !frame.contains("alpha details"),
        "the committed thought must stay collapsed: {frame}"
    );

    // A replacement stream drawn nowhere yet must not take the old
    // marker's click either.
    let mut app = folded_run_app();
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(
        "alpha\nalpha details".into(),
    )));
    let frame = screen(&mut app, 60, 18);
    let (x, y) = text_position(&frame, "✻ alpha details");
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(
        "beta\nbeta details".into(),
    )));
    assert_eq!(click(&mut app, x, y, Instant::now()), None);
    let frame = screen(&mut app, 60, 18);
    assert!(frame.contains("⎿ ✻ beta details"), "{frame}");

    // Neither does a marker whose stream committed before a successor
    // started, all before the next redraw.
    let mut app = folded_run_app();
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(
        "alpha\nalpha details".into(),
    )));
    let frame = screen(&mut app, 60, 18);
    let (x, y) = text_position(&frame, "✻ alpha details");
    app.apply(Update::Stream(Stream::Clear));
    app.apply(Update::Stream(Stream::Commit(1)));
    app.apply(Update::Reasoning("alpha\nalpha details".into()));
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning(
        "beta\nbeta details".into(),
    )));
    assert_eq!(click(&mut app, x, y, Instant::now()), None);
    let frame = screen(&mut app, 60, 18);
    assert!(!frame.contains("alpha details"), "{frame}");
    assert!(frame.contains("⎿ ✻ beta details"), "{frame}");
}

/// A running turn whose run has one call still running, at `t0`.
fn running_call(t0: Instant) -> App {
    let mut app = app();
    app.apply_at(Update::TurnStarted, t0);
    app.apply_at(Update::Running(true), t0);
    app.started = Some(t0);
    app.apply_at(
        Update::ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments: r#"{"command":"make"}"#.into(),
        },
        t0,
    );
    app
}

/// A live run whose single Bash call has finished, with the model still
/// processing before its next output.
fn finished_call(t0: Instant, error: bool) -> App {
    let mut app = running_call(t0);
    app.apply_at(
        Update::ToolResult {
            id: "1".into(),
            output: if error { "boom".into() } else { "ok".into() },
            error,
            diffs: None,
        },
        t0,
    );
    app
}

/// The foreground colour of the `●` on the row containing `fragment`.
fn dot_on_row_containing(
    app: &mut App,
    width: u16,
    height: u16,
    now: Instant,
    fragment: &str,
) -> Option<ratatui::style::Color> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            render_at(app, frame, now);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..height).find_map(|y| {
        let row: String = (0..width)
            .map(|x| buffer[(x, y)].symbol().to_owned())
            .collect();
        row.contains(fragment).then(|| {
            (0..width)
                .find(|&x| matches!(buffer[(x, y)].symbol(), "●" | "❯"))
                .map(|x| buffer[(x, y)].fg)
        })?
    })
}

/// Foreground colours of every `●` or shell-run `❯` on screen, and whether any cell
/// relies on the terminal to blink.
fn dots_at(app: &mut App, now: Instant) -> (Vec<(u16, Option<ratatui::style::Color>)>, bool) {
    let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
    terminal
        .draw(|frame| {
            render_at(app, frame, now);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let mut dots = Vec::new();
    let mut blink = false;
    for y in 0..16 {
        for x in 0..60 {
            let cell = &buffer[(x, y)];
            blink |= cell
                .modifier
                .intersects(Modifier::SLOW_BLINK | Modifier::RAPID_BLINK);
            if cell.symbol() == "●" || (x == 1 && cell.symbol() == "❯") {
                dots.push((y, Some(cell.fg)));
            }
        }
    }
    (dots, blink)
}

#[test]
fn live_summary_dot_pulses_while_the_model_continues_after_a_call() {
    use crate::transport::Stream;
    theme::with_test_palette("tide", || {
        let t = theme::get();
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        for error in [false, true] {
            let mut app = finished_call(t0, error);
            app.apply_at(Update::Stream(Stream::Start), t0);
            app.apply_at(Update::Stream(Stream::Reasoning("next step".into())), t0);
            let text = screen_at(&mut app, 60, 16, t0);
            assert!(text.contains("❯ Ran 1 shell command"), "{error}: {text}");
            if error {
                assert!(text.contains("· 1 failed"), "{text}");
            }
            let renders = app.transcript.renders();
            let (bright, blink) = dots_at(&mut app, at(0));
            assert!(!blink, "{error}: {bright:?}");
            assert_eq!(bright.len(), 1, "{error}: {bright:?}");
            assert_eq!(bright[0].1, Some(t.text), "{error}: {bright:?}");
            assert_ne!(bright[0].1, Some(t.bad));
            assert_ne!(bright[0].1, Some(t.good));
            let (dim, blink) = dots_at(&mut app, at(600));
            assert!(!blink, "{error}: {dim:?}");
            assert_eq!(dim, vec![(bright[0].0, Some(t.muted))], "{error}: {dim:?}");
            assert_eq!(dots_at(&mut app, at(1200)).0, bright);
            assert_eq!(screen_at(&mut app, 60, 16, at(600)), text);
            assert_eq!(app.transcript.renders(), renders);
        }
    });
}

#[test]
fn live_summary_dot_pulses_across_a_thought_and_the_next_call() {
    use crate::transport::Stream;
    theme::with_test_palette("tide", || {
        let t = theme::get();
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let assert_pulsing = |app: &mut App| {
            let (bright, blink) = dots_at(app, t0);
            assert!(!blink && bright.len() == 1, "{bright:?}");
            assert_eq!(bright[0].1, Some(t.text), "{bright:?}");
            let (dim, blink) = dots_at(app, at(600));
            assert!(!blink && dim.len() == 1, "{dim:?}");
            assert_eq!(dim[0].1, Some(t.muted), "{dim:?}");
        };

        let mut app = finished_call(t0, false);
        app.apply_at(Update::Stream(Stream::Start), t0);
        app.apply_at(Update::Stream(Stream::Reasoning("plan next".into())), t0);
        let streaming = screen_at(&mut app, 60, 16, t0);
        assert!(streaming.contains("❯ Ran 1 shell command"), "{streaming}");
        assert!(streaming.contains("⎿ ✻ plan next"), "{streaming}");
        assert_pulsing(&mut app);

        // The thought commits between calls: still the live tail run.
        app.apply(Update::Stream(Stream::Clear));
        app.apply(Update::Stream(Stream::Commit(1)));
        app.apply(Update::Reasoning("plan next\nmore".into()));
        let committed = screen_at(&mut app, 60, 16, t0);
        assert!(committed.contains("❯ Ran 1 shell command"), "{committed}");
        assert_pulsing(&mut app);

        // The next call starts: the pulse continues unchanged.
        app.apply(Update::ToolCall {
            id: "2".into(),
            name: "bash".into(),
            arguments: r#"{"command":"make"}"#.into(),
        });
        let next = screen_at(&mut app, 60, 16, t0);
        assert!(next.contains("❯ Running 2 shell commands…"), "{next}");
        assert_pulsing(&mut app);
    });
}

#[test]
fn live_summary_dot_is_static_while_waiting_or_compacting() {
    use crate::interaction::Interaction;
    use crate::transport::{Approval, AuthPrompt, Compaction, Question, Questions};
    theme::with_test_palette("tide", || {
        let t = theme::get();
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let question = |plan_review| {
            Update::Questions(Questions {
                ticket: 3,
                request: "q".into(),
                items: vec![Question {
                    id: "pick".into(),
                    header: None,
                    question: "Which one?".into(),
                    detail: None,
                    options: vec![("A".into(), None)],
                    multi: false,
                    plan_review,
                }],
            })
        };
        type Wait<'a> = (&'a str, Box<dyn FnOnce(&mut App) + 'a>);
        let waits: Vec<Wait<'_>> = vec![
            (
                "approval",
                Box::new(|app| {
                    app.apply(Update::Approval(Approval {
                        ticket: 1,
                        tool: "bash".into(),
                        call: None,
                        reason: None,
                        child_session: None,
                        arguments: None,
                    }))
                }),
            ),
            ("question", Box::new(|app| app.apply(question(false)))),
            ("plan review", Box::new(|app| app.apply(question(true)))),
            (
                "sign-in",
                Box::new(|app| {
                    app.interactions.push_back(Interaction::auth(AuthPrompt {
                        attempt: 1,
                        prompt: 1,
                        kind: "secret".into(),
                        message: "API key".into(),
                        placeholder: None,
                        options: Vec::new(),
                    }))
                }),
            ),
            (
                "modal",
                Box::new(|app| app.modal = Some(crate::modal::Modal::Help)),
            ),
            (
                "compaction",
                Box::new(|app| {
                    app.apply(Update::Compaction(Compaction::Started {
                        id: "a".into(),
                        turn: Some(1),
                    }))
                }),
            ),
        ];
        for (label, apply) in waits {
            let mut app = finished_call(t0, true);
            assert!(pulse_phase(&app, t0).is_some(), "{label}");
            apply(&mut app);
            assert_eq!(pulse_phase(&app, t0), None, "{label}");
            let view = app.transcript_view();
            let height = app.transcript.height(60, view);
            let lines = app.transcript.rows(0, height);
            let cached_dot = lines.iter().find_map(|line| {
                let dot = line.spans.first()?;
                ["● ", "❯ "]
                    .contains(&dot.content.as_ref())
                    .then_some(dot.style.fg)
                    .flatten()
            });
            assert_eq!(cached_dot, t.subdued().fg, "{label}");
            if label == "modal" {
                // The Help overlay covers the transcript; the cached
                // summary dot stays subdued when it returns.
                continue;
            }
            assert_eq!(
                dot_on_row_containing(&mut app, 60, 16, t0, "Ran 1 shell command"),
                Some(t.subdued().fg.unwrap()),
                "{label}"
            );
            assert_eq!(
                dot_on_row_containing(&mut app, 60, 16, at(600), "Ran 1 shell command"),
                Some(t.subdued().fg.unwrap()),
                "{label}"
            );
            let (dots, blink) = dots_at(&mut app, t0);
            assert!(!blink, "{label}");
            assert!(
                dots.iter().all(|(_, fg)| *fg == t.subdued().fg),
                "{label}: {dots:?}"
            );
        }

        let assert_static_subdued = |app: &mut App, label: &str| {
            assert_eq!(pulse_phase(app, t0), None, "{label}");
            for now in [t0, at(600)] {
                assert_eq!(
                    dot_on_row_containing(app, 60, 16, now, "Ran 1 shell command"),
                    Some(t.subdued().fg.unwrap()),
                    "{label}"
                );
            }
        };

        // A pending sign-in suppresses the pulse even without a panel.
        let mut pending_sign_in = finished_call(t0, true);
        assert!(pulse_phase(&pending_sign_in, t0).is_some());
        pending_sign_in.set_pending_sign_in();
        assert!(pending_sign_in.interactions.is_empty());
        assert_static_subdued(&mut pending_sign_in, "pending sign-in");

        // History replay suppresses it while the live turn stays active.
        let mut replaying = finished_call(t0, false);
        assert!(pulse_phase(&replaying, t0).is_some());
        replaying.apply_at(Update::HistoryStart, t0);
        assert!(replaying.replaying());
        assert_static_subdued(&mut replaying, "history replay");
    });
}

#[test]
fn summary_dot_settles_at_turn_end_and_running_before_turn_start_does_not_revive_it() {
    theme::with_test_palette("tide", || {
        let t = theme::get();
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);

        // The turn ends before the idle status arrives: the completed call
        // settles at once instead of pulsing as a live run.
        let mut ended = finished_call(t0, true);
        assert!(pulse_phase(&ended, t0).is_some());
        let height = ended.transcript.height(60, ended.transcript_view());
        assert!(!ended.transcript.pulses(0, height).is_empty());
        ended.apply_at(Update::TurnEnded { problem: None }, t0);
        let height = ended.transcript.height(60, ended.transcript_view());
        assert!(ended.transcript.pulses(0, height).is_empty());
        for now in [t0, at(600)] {
            assert_eq!(
                dot_on_row_containing(&mut ended, 60, 16, now, "Ran 1 shell command"),
                Some(t.bad),
                "turn-end settled dot"
            );
        }

        // The idle status, then a running status before the next
        // `TurnStarted`: the finished run stays settled and never pulses.
        ended.apply_at(Update::Running(false), t0);
        ended.apply_at(Update::Settled { error: None }, t0);
        ended.apply_at(Update::Running(true), t0);
        let height = ended.transcript.height(60, ended.transcript_view());
        assert!(ended.transcript.pulses(0, height).is_empty());
        assert_eq!(
            dot_on_row_containing(&mut ended, 60, 16, t0, "Ran 1 shell command"),
            Some(t.bad)
        );
        ended.apply_at(Update::TurnStarted, t0);
        let height = ended.transcript.height(60, ended.transcript_view());
        assert!(ended.transcript.pulses(0, height).is_empty());
        assert_eq!(
            dot_on_row_containing(&mut ended, 60, 16, t0, "Ran 1 shell command"),
            Some(t.bad)
        );

        // A pending call interrupted by the turn ending (which appends an
        // error cell after its run) settles subdued, with no pulse.
        let mut interrupted = running_call(t0);
        interrupted.apply_at(
            Update::TurnEnded {
                problem: Some("Interrupted.".into()),
            },
            t0,
        );
        let height = interrupted
            .transcript
            .height(60, interrupted.transcript_view());
        assert!(interrupted.transcript.pulses(0, height).is_empty());
        let text = screen_at(&mut interrupted, 60, 16, t0);
        assert!(text.contains("Ran 1 shell command"), "{text}");
        assert!(!text.contains("Running 1 shell command"), "{text}");
        for now in [t0, at(600)] {
            assert_eq!(
                dot_on_row_containing(&mut interrupted, 60, 16, now, "Ran 1 shell command"),
                Some(t.subdued().fg.unwrap()),
                "interrupted pending call"
            );
        }
    });
}

#[test]
fn settled_summary_dot_shows_its_outcome_and_idle_schedules_nothing() {
    theme::with_test_palette("tide", || {
        let t = theme::get();
        let t0 = Instant::now();

        // Settled failure: red dot, red historical suffix, no pulse or frame.
        let mut failed = finished_call(t0, true);
        failed.apply_at(Update::TurnEnded { problem: None }, t0);
        failed.apply_at(Update::Running(false), t0);
        failed.apply_at(Update::Settled { error: None }, t0);
        assert_eq!(
            dot_on_row_containing(&mut failed, 60, 16, t0, "Ran 1 shell command"),
            Some(t.bad)
        );
        assert!(screen_at(&mut failed, 60, 16, t0).contains("· 1 failed"));
        assert_eq!(pulse_phase(&failed, t0), None);
        assert_eq!(activity_frames(&mut failed, 60, 16, t0).next, None);

        // Failure followed by success: green dot, failure suffix preserved.
        let mut recovered = finished_call(t0, true);
        recovered.apply_at(
            Update::ToolCall {
                id: "2".into(),
                name: "bash".into(),
                arguments: r#"{"command":"make"}"#.into(),
            },
            t0,
        );
        recovered.apply_at(
            Update::ToolResult {
                id: "2".into(),
                output: "ok".into(),
                error: false,
                diffs: None,
            },
            t0,
        );
        recovered.apply_at(Update::TurnEnded { problem: None }, t0);
        recovered.apply_at(Update::Running(false), t0);
        assert_eq!(
            dot_on_row_containing(&mut recovered, 60, 16, t0, "Ran 2 shell commands"),
            Some(t.good)
        );
        let text = screen_at(&mut recovered, 60, 16, t0);
        assert!(text.contains("· 1 failed"), "{text}");

        // A later failure in the run again settles red.
        let mut recovered_again = finished_call(t0, true);
        for (id, output, error) in [("2", "ok", false), ("3", "boom", true)] {
            recovered_again.apply_at(
                Update::ToolCall {
                    id: id.into(),
                    name: "bash".into(),
                    arguments: r#"{"command":"make"}"#.into(),
                },
                t0,
            );
            recovered_again.apply_at(
                Update::ToolResult {
                    id: id.into(),
                    output: output.into(),
                    error,
                    diffs: None,
                },
                t0,
            );
        }
        recovered_again.apply_at(Update::TurnEnded { problem: None }, t0);
        assert_eq!(
            dot_on_row_containing(&mut recovered_again, 60, 16, t0, "Ran 3 shell commands"),
            Some(t.bad)
        );
        let text = screen_at(&mut recovered_again, 60, 16, t0);
        assert!(text.contains("· 2 failed"), "{text}");

        // A call with no recorded result after the turn ends is subdued.
        let mut missing = running_call(t0);
        missing.apply_at(Update::TurnEnded { problem: None }, t0);
        missing.apply_at(Update::Running(false), t0);
        missing.apply_at(Update::Settled { error: None }, t0);
        assert_eq!(
            dot_on_row_containing(&mut missing, 60, 16, t0, "Ran 1 shell command"),
            Some(t.subdued().fg.unwrap())
        );
        assert_eq!(pulse_phase(&missing, t0), None);
        assert_eq!(activity_frames(&mut missing, 60, 16, t0).next, None);
    });
}

#[test]
fn running_dots_pulse_by_colour_without_blink_or_cache_churn() {
    theme::with_test_palette("tide", || {
        let t = theme::get();
        let t0 = Instant::now();
        let mut app = running_call(t0);
        let at = |ms| t0 + Duration::from_millis(ms);
        let text = screen_at(&mut app, 60, 16, at(0));
        assert!(text.contains("❯ Running 1 shell command…"), "{text}");
        assert!(
            text.lines().any(|line| line.starts_with(" Working • ")),
            "{text}"
        );
        let renders = app.transcript.renders();
        let (bright, blink) = dots_at(&mut app, at(0));
        assert!(!blink);
        // Only the run summary's dot: the status row carries none.
        assert_eq!(bright.len(), 1, "{bright:?}");
        assert!(
            bright.iter().all(|(_, fg)| *fg == Some(t.text)),
            "{bright:?}"
        );
        // Still bright just before the boundary, dim after it, bright again
        // a phase later. Rows never move and nothing else changes.
        assert_eq!(dots_at(&mut app, at(599)).0, bright);
        let (dim, blink) = dots_at(&mut app, at(600));
        assert!(!blink);
        assert_eq!(
            dim.iter().map(|(row, _)| *row).collect::<Vec<_>>(),
            bright.iter().map(|(row, _)| *row).collect::<Vec<_>>()
        );
        assert!(dim.iter().all(|(_, fg)| *fg == Some(t.muted)), "{dim:?}");
        assert_eq!(dots_at(&mut app, at(1200)).0, bright);
        assert_eq!(screen_at(&mut app, 60, 16, at(600)), text);
        // The pulse is painted over the cached rows at draw time.
        assert_eq!(app.transcript.renders(), renders);
    });
}

/// When the transcript page alone, without any pulse, asks to be drawn next.
fn next_second(app: &mut App, width: u16, height: u16, now: Instant) -> Option<Instant> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let mut next = None;
    terminal
        .draw(|frame| next = transcript(app, frame, frame.area(), now, None))
        .unwrap();
    next
}

/// Foreground colour of the first cell drawing `symbol`.
fn colour_of(app: &mut App, symbol: &str, now: Instant) -> Option<ratatui::style::Color> {
    let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
    terminal
        .draw(|frame| {
            render_at(app, frame, now);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..16)
        .flat_map(|y| (0..60).map(move |x| (x, y)))
        .find(|&(x, y)| buffer[(x, y)].symbol() == symbol)
        .map(|(x, y)| buffer[(x, y)].fg)
}

#[test]
fn the_pulse_runs_only_while_a_turn_runs_in_colour_and_in_view() {
    use crate::transport::{Approval, AuthPrompt, Question, Questions};
    theme::with_test_palette("tide", || {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let mut app = running_call(t0);
        assert_eq!(pulse_phase(&app, at(1)), Some((true, at(600))));
        assert_eq!(pulse_phase(&app, at(600)), Some((false, at(1200))));
        // The transcript's own request: the next phase while a running
        // dot is on the page, none once it has scrolled out.
        let pulsing = |app: &mut App, now| {
            let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
            let mut pulsing = None;
            terminal
                .draw(|frame| {
                    let pulse = pulse_phase(app, now);
                    pulsing = transcript(app, frame, frame.area(), now, pulse);
                })
                .unwrap();
            pulsing
        };
        assert_eq!(pulsing(&mut app, at(1)), Some(at(600)));
        // The call's time asks for its own frames.
        assert_eq!(pulsing(&mut app, at(700)), Some(at(1000)));
        let next = activity_frames(&mut app, 60, 16, at(1)).next;
        assert!(next.is_some_and(|next| next <= at(600)), "{next:?}");
        for index in 0..20 {
            app.transcript
                .push(crate::transcript::Cell::Notice(format!("notice {index}")));
        }
        assert_eq!(pulsing(&mut app, at(1)), None);

        // An open dialog suspends it, as does any panel waiting for the
        // user's decision: nothing runs meanwhile.
        let question = |plan_review| {
            Update::Questions(Questions {
                ticket: 3,
                request: "q".into(),
                items: vec![Question {
                    id: "pick".into(),
                    header: None,
                    question: "Which one?".into(),
                    detail: None,
                    options: vec![("A".into(), None), ("B".into(), None)],
                    multi: false,
                    plan_review,
                }],
            })
        };
        let approval = Update::Approval(Approval {
            ticket: 1,
            tool: "bash".into(),
            call: None,
            reason: None,
            child_session: None,
            arguments: None,
        });
        for waiting in [
            Some(approval),
            Some(question(false)),
            Some(question(true)),
            None,
        ] {
            let mut app = running_call(t0);
            match waiting {
                Some(update) => app.apply(update),
                None => app.modal = Some(crate::modal::Modal::Help),
            }
            assert_eq!(pulse_phase(&app, at(1)), None);
            assert_eq!(pulsing(&mut app, at(1)), None);
        }
        // A sign-in panel waiting for a choice, text or a secret.
        let mut app = running_call(t0);
        assert!(pulse_phase(&app, at(1)).is_some());
        app.interactions
            .push_back(crate::interaction::Interaction::auth(AuthPrompt {
                attempt: 1,
                prompt: 1,
                kind: "secret".into(),
                message: "API key".into(),
                placeholder: None,
                options: Vec::new(),
            }));
        assert_eq!(pulse_phase(&app, at(1)), None);
        assert_eq!(pulsing(&mut app, at(1)), None);
        // Idle: nothing runs, nothing pulses, no frames.
        let mut app = running_call(t0);
        app.apply_at(Update::Running(false), at(5));
        app.apply_at(Update::Settled { error: None }, at(5));
        assert_eq!(pulse_phase(&app, at(10)), None);
        assert_eq!(activity_frames(&mut app, 60, 16, at(10)).next, None);
    });
    // High contrast pulses by colour only.
    theme::with_test_palette("contrast", || {
        let t0 = Instant::now();
        let mut app = running_call(t0);
        assert_eq!(colour_of(&mut app, "❯", t0), Some(theme::get().text));
        let dim = colour_of(&mut app, "❯", t0 + Duration::from_millis(600));
        assert_eq!(dim, Some(theme::get().muted));
    });
    // Without colour the dot is static and never blinks.
    theme::with_test_palette("plain", || {
        let t0 = Instant::now();
        let mut app = running_call(t0);
        assert_eq!(pulse_phase(&app, t0), None);
        let (dots, blink) = dots_at(&mut app, t0);
        assert!(!blink && !dots.is_empty());
        assert_eq!(dots_at(&mut app, t0 + Duration::from_millis(600)).0, dots);
    });
}

#[test]
fn a_pending_calls_icon_pulses_in_detailed_mode() {
    theme::with_test_palette("tide", || {
        let t = theme::get();
        let t0 = Instant::now();
        let mut app = running_call(t0);
        app.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
        assert_eq!(app.display, crate::transcript::Display::Detailed);
        let text = screen_at(&mut app, 60, 16, t0);
        assert!(text.contains("❯ Bash"), "{text}");
        let renders = app.transcript.renders();
        assert_eq!(colour_of(&mut app, "❯", t0), Some(t.text));
        assert_eq!(
            colour_of(&mut app, "❯", t0 + Duration::from_millis(600)),
            Some(t.muted)
        );
        assert_eq!(app.transcript.renders(), renders);
    });
}

#[test]
fn the_first_call_of_a_turn_is_prepared_on_a_row_the_run_takes_over() {
    use crate::transport::Stream;
    theme::with_test_palette("tide", || {
        let t = theme::get();
        let t0 = Instant::now();
        let mut app = app();
        app.apply_at(Update::TurnStarted, t0);
        app.apply_at(Update::Running(true), t0);
        app.started = Some(t0);
        app.apply(Update::Stream(Stream::Start));
        app.apply(Update::Stream(Stream::Reasoning("plan".into())));
        app.apply(Update::Stream(Stream::Tool {
            index: 0,
            name: Some("bash".into()),
            bytes: 12_288,
        }));
        let preparing = screen_at(&mut app, 60, 16, t0);
        let rows: Vec<&str> = preparing.lines().collect();
        let row = rows
            .iter()
            .position(|line| line.contains("❯ Preparing Bash… · 12.0 KB"))
            .unwrap_or_else(|| panic!("{preparing}"));
        assert!(preparing.contains(" Working • "), "{preparing}");
        assert!(
            preparing
                .lines()
                .all(|line| !line.starts_with(" Preparing"))
        );
        // Its dot pulses with the others.
        let dot = |app: &mut App, ms| {
            let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
            terminal
                .draw(|frame| {
                    render_at(app, frame, t0 + Duration::from_millis(ms));
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            (0..60)
                .find(|&x| buffer[(x, row as u16)].symbol() == "❯")
                .map(|x| buffer[(x, row as u16)].fg)
        };
        assert_eq!(dot(&mut app, 0), Some(t.text));
        assert_eq!(dot(&mut app, 600), Some(t.muted));

        // The call commits: its run's summary takes the row in place,
        // and nothing above it moves.
        app.apply(Update::Stream(Stream::Clear));
        app.apply(Update::Stream(Stream::Commit(4)));
        app.apply(Update::Reasoning("plan".into()));
        app.apply(Update::ToolCall {
            id: "1".into(),
            name: "bash".into(),
            arguments: r#"{"command":"make"}"#.into(),
        });
        let committed = screen_at(&mut app, 60, 16, t0);
        let after: Vec<&str> = committed.lines().collect();
        assert_eq!(after[..row], rows[..row], "{committed}");
        assert!(
            after[row].contains("❯ Running 1 shell command…"),
            "{committed}"
        );
        assert!(!committed.contains("Preparing"), "{committed}");
    });
}

#[test]
fn preparing_status_is_generic_while_the_transcript_names_the_call() {
    use crate::transport::Stream;
    let mut app = long_app();
    let t0 = Instant::now();
    app.apply_at(Update::Running(true), t0);
    app.started = Some(t0);
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Tool {
        index: 0,
        name: Some("str_replace_editor".into()),
        bytes: 1,
    }));
    let wide = screen_at(&mut app, 80, 16, t0);
    assert!(
        wide.contains("◆ Preparing Str Replace Editor… · 1 B"),
        "{wide}"
    );
    assert!(
        wide.lines().any(|line| line.starts_with(" Working • 0s")),
        "{wide}"
    );
    assert!(!wide.contains(" Preparing Str Replace Editor • "), "{wide}");
    screen_at(&mut app, 40, 16, t0);
    key_at(&mut app, KeyCode::PageUp, t0);
    for width in [40, 34] {
        let text = screen_at(&mut app, width, 16, t0 + GLIDE);
        let row = rule(&text);
        assert!(row.starts_with(" Working • "), "{text}");
        assert!(row.contains(" • ↓ 10 · Esc"), "{text}");
        assert!(!text.contains("Str Replace"), "{text}");
    }
}

#[test]
fn streamed_call_arguments_read_as_preparing_the_call() {
    use crate::transport::Stream;
    let t0 = Instant::now();
    let mut app = running_call(t0);
    app.apply(Update::ToolResult {
        id: "1".into(),
        output: "ok".into(),
        error: false,
        diffs: None,
    });
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning("write the file".into())));
    let thinking = screen_at(&mut app, 60, 16, t0);
    assert!(thinking.contains("⎿ ✻ write the file"), "{thinking}");
    assert!(thinking.contains(" Thinking • "), "{thinking}");
    let tool = |index, name: Option<&str>, bytes| {
        Update::Stream(Stream::Tool {
            index,
            name: name.map(str::to_owned),
            bytes,
        })
    };
    app.apply(tool(0, Some("write"), 0));
    let named = screen_at(&mut app, 60, 16, t0);
    assert!(named.contains("⎿ Preparing Write"), "{named}");
    assert!(named.contains(" Working • "), "{named}");
    assert!(
        named
            .lines()
            .all(|line| !line.starts_with(" Preparing Write"))
    );
    assert!(!named.contains("Thinking"), "{named}");
    // Later frames may omit the name; the size grows.
    app.apply(tool(0, None, 12_288));
    let sized = screen_at(&mut app, 60, 16, t0);
    assert!(sized.contains("⎿ Preparing Write… · 12.0 KB"), "{sized}");
    // A delayed frame for an earlier call never brings it back.
    app.apply(tool(1, Some("edit"), 10));
    app.apply(tool(0, Some("write"), 20_000));
    let next = screen_at(&mut app, 60, 16, t0);
    assert!(next.contains("⎿ Preparing Edit… · 10 B"), "{next}");
    // The geometry is the thought's: only the hint's words changed.
    let rows = |text: &str| text.lines().take(6).count();
    assert_eq!(rows(&next), rows(&thinking));

    // The commit retires it with the rest of the preview.
    app.apply(Update::Stream(Stream::Clear));
    let cleared = screen_at(&mut app, 60, 16, t0);
    assert!(!cleared.contains("Preparing"), "{cleared}");
    assert!(cleared.contains(" Working • "), "{cleared}");
    // A frame outside any attempt is ignored.
    app.apply(tool(0, Some("write"), 1));
    assert!(!screen_at(&mut app, 60, 16, t0).contains("Preparing"));
}

#[test]
fn the_verb_follows_the_latest_kind_of_output() {
    use crate::transport::Stream;
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(Update::Stream(Stream::Start));
    let verb = |app: &App| app.working_verb().unwrap();
    assert_eq!(verb(&app), Verb::Working);
    app.apply(Update::Stream(Stream::Reasoning("think".into())));
    assert_eq!(verb(&app), Verb::Thinking);
    app.apply(Update::Stream(Stream::Text("reply".into())));
    assert_eq!(verb(&app), Verb::Writing);
    app.apply(Update::Stream(Stream::Reasoning("again".into())));
    assert_eq!(verb(&app), Verb::Thinking);
    // An empty delta says nothing new.
    app.apply(Update::Stream(Stream::Text(String::new())));
    assert_eq!(verb(&app), Verb::Thinking);
    let tool = |name: Option<&str>, bytes| {
        Update::Stream(Stream::Tool {
            index: 0,
            name: name.map(str::to_owned),
            bytes,
        })
    };
    app.apply(tool(Some("write"), 5));
    assert_eq!(verb(&app), Verb::Preparing);
    // Newer text or reasoning wins over a frame that reports nothing
    // new about the call, by arrival order.
    app.apply(Update::Stream(Stream::Text("more".into())));
    assert_eq!(verb(&app), Verb::Writing);
    app.apply(tool(Some("write"), 5));
    app.apply(tool(None, 5));
    assert_eq!(verb(&app), Verb::Writing);
    app.apply(tool(None, 6));
    assert_eq!(verb(&app), Verb::Preparing);
    app.apply(Update::Stream(Stream::Reasoning("hmm".into())));
    assert_eq!(verb(&app), Verb::Thinking);
    app.apply(tool(None, 6));
    assert_eq!(verb(&app), Verb::Thinking);
    // A name learnt later is news.
    app.apply(tool(Some("edit"), 6));
    assert_eq!(verb(&app), Verb::Preparing);
    app.apply(Update::Stream(Stream::Start));
    assert_eq!(verb(&app), Verb::Working);
}

#[test]
fn preparing_a_call_counts_as_writing_in_the_finished_row() {
    use crate::transport::Stream;
    let mut app = app();
    let t0 = Instant::now();
    let at = |secs| t0 + Duration::from_secs(secs);
    app.apply_at(Update::Running(true), t0);
    app.apply_at(Update::Stream(Stream::Start), t0);
    // Thinking for three seconds, writing for two, preparing for two.
    app.apply_at(Update::Stream(Stream::Reasoning("plan".into())), t0);
    app.apply_at(Update::Stream(Stream::Text("ok".into())), at(3));
    let tool = Stream::Tool {
        index: 0,
        name: Some("write".into()),
        bytes: 9,
    };
    app.apply_at(Update::Stream(tool), at(5));
    app.apply_at(Update::Running(false), at(7));
    app.apply_at(Update::Settled { error: None }, at(7));
    let finished = app.finished.clone().expect("a finished row");
    assert_eq!(finished.verb.past(), "Wrote");
    assert_eq!(finished.elapsed, Duration::from_secs(7));
}

#[test]
fn a_refused_prompt_leaves_no_finished_turn() {
    let mut app = app();
    app.paste("hello");
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.admitting);
    let later = Instant::now() + Duration::from_secs(5);
    app.apply_at(Update::Rejected("busy".into()), later);
    assert!(app.finished.is_none());
    // Sending time does not count toward a turn that does run.
    let t0 = Instant::now() + Duration::from_secs(10);
    app.apply_at(Update::Running(true), t0 + Duration::from_secs(3));
    app.apply_at(Update::Running(false), t0 + Duration::from_secs(5));
    assert_eq!(
        app.finished.as_ref().unwrap().elapsed,
        Duration::from_secs(2)
    );
}

fn find_scene() -> App {
    use crate::transcript::{Cell, Tool};
    let mut app = app();
    app.transcript.push(Cell::User("prompt alpha".into()));
    let mut output = String::new();
    for n in 1..=30 {
        if n == 20 {
            output.push_str("tool-only-token E0425 folded error\n");
        } else {
            output.push_str(&format!("output line {n}\n"));
        }
    }
    app.transcript.push(Cell::Tool(Tool {
        id: "call-1".into(),
        name: "bash".into(),
        arguments: r#"{"command":"cargo check"}"#.into(),
        output: Some(output),
        error: false,
        diff: None,
    }));
    app.transcript
        .push(Cell::Assistant("later reply E0425".into()));
    app
}

fn type_keys(app: &mut App, text: &str) {
    for ch in text.chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
}

#[test]
fn find_bar_labels_scope_counts_no_hits_wraparound_and_stays_narrow_safe() {
    let mut app = find_scene();
    app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    let view = screen(&mut app, 80, 24);
    assert!(view.contains("recent transcript"), "{view}");
    assert!(view.contains("type to search"), "{view}");
    assert!(view.contains("0/0"), "{view}");
    assert!(view.contains("esc close"), "{view}");
    type_keys(&mut app, "e0425");
    let view = screen(&mut app, 80, 24);
    assert!(view.contains("recent transcript: e0425"), "{view}");
    assert!(view.contains("1/2"), "{view}");
    assert!(
        view.contains("enter next") && view.contains("esc close"),
        "{view}"
    );
    assert!(view.contains("tool-only-token E0425"), "{view}");
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let view = screen(&mut app, 80, 24);
    assert!(view.contains("2/2"), "{view}");
    assert!(view.contains("later reply E0425"), "{view}");
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let view = screen(&mut app, 80, 24);
    assert!(view.contains("1/2") && view.contains("wrapped"), "{view}");
    // A query with no matches reports no hits.
    for _ in 0..5 {
        app.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    }
    type_keys(&mut app, "zzz");
    let view = screen(&mut app, 80, 24);
    assert!(view.contains("no hits"), "{view}");
    // Narrow terminals do not panic; the scope and status survive.
    for (width, height) in [(40, 10), (28, 8), (16, 6)] {
        let narrow = screen(&mut app, width, height);
        assert!(!narrow.is_empty());
    }
}

#[test]
fn find_reveals_only_the_matching_run_and_esc_restores_folds_draft_and_tail() {
    use crate::transcript::Cell;
    let mut app = find_scene();
    // A second call, explicitly expanded by the user before find opens.
    app.transcript.push(Cell::Assistant("between".into()));
    app.transcript.push(Cell::Tool(crate::transcript::Tool {
        id: "call-2".into(),
        name: "bash".into(),
        arguments: r#"{"command":"echo pinned"}"#.into(),
        output: Some("pinned output line".into()),
        error: false,
        diff: None,
    }));
    app.transcript.toggle_tool("call-2".into());
    let expanded_before: Vec<_> = app
        .transcript
        .tool_outputs()
        .map(|(tool, expanded)| (tool.id.clone(), expanded))
        .collect();
    app.draft.set("half draft");
    app.staged.push(crate::attachments::Image {
        name: "keep.png".into(),
        mime: "image/gif",
        bytes: 6,
        data: String::from("R0lGODlh").into(),
        file: None,
    });
    let before = screen(&mut app, 80, 24);
    assert!(before.contains("half draft"), "{before}");
    assert!(!before.contains("tool-only-token"), "{before}");
    assert!(before.contains("pinned output line"), "{before}");

    app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    type_keys(&mut app, "E0425");
    let open = screen(&mut app, 80, 24);
    assert!(open.contains("recent transcript: E0425"), "{open}");
    assert!(
        open.contains("tool-only-token E0425 folded error"),
        "{open}"
    );
    assert!(open.contains("▴ collapse"), "{open}");
    assert!(
        !open.contains("pinned output line"),
        "the prior pin is suppressed while find reveals the match: {open}"
    );
    assert_eq!(app.draft.text(), "half draft");
    assert_eq!(app.staged.len(), 1);
    assert_eq!(app.transcript.find_matches("E0425").len(), 2);

    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let after = screen(&mut app, 80, 24);
    assert!(!after.contains("recent transcript"), "{after}");
    assert!(!after.contains("tool-only-token"), "{after}");
    assert!(
        after.contains("pinned output line"),
        "the prior pin returns when find closes: {after}"
    );
    assert!(after.contains("half draft"), "{after}");
    assert!(after.contains("keep.png"), "{after}");
    assert!(app.viewport.following_tail());
    assert_eq!(
        expanded_before,
        app.transcript
            .tool_outputs()
            .map(|(tool, expanded)| (tool.id.clone(), expanded))
            .collect::<Vec<_>>(),
        "user folds/pins are unchanged by find"
    );
    // The screen returns to the exact prior composition.
    assert_eq!(before, after);
}

#[test]
fn find_from_tail_does_not_follow_new_arrivals_and_esc_restores_tail() {
    use crate::transcript::Cell;
    let mut app = app();
    for n in 0..30 {
        let text = match n {
            5 => "early E0425 target".to_owned(),
            18 => "middle E0425 target".to_owned(),
            _ => format!("filler line {n}"),
        };
        app.transcript.push(Cell::Assistant(text));
    }
    let _ = screen(&mut app, 80, 16);
    assert!(app.viewport.following_tail());
    app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    type_keys(&mut app, "E0425");
    let open = screen(&mut app, 80, 16);
    assert!(open.contains("1/2"), "{open}");
    assert!(open.contains("early E0425 target"), "{open}");
    assert!(!app.viewport.following_tail(), "match jump reads history");
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let second = screen(&mut app, 80, 16);
    assert!(second.contains("2/2"), "{second}");
    assert!(second.contains("middle E0425 target"), "{second}");
    // New output while finding does not force the tail or steal focus.
    app.apply(Update::Reply("late arrival after find".into()));
    let arrived = screen(&mut app, 80, 16);
    assert!(arrived.contains("recent transcript: E0425"), "{arrived}");
    assert!(arrived.contains("2/2"), "{arrived}");
    assert!(!app.viewport.following_tail(), "{arrived}");
    assert!(!arrived.contains("late arrival after find"), "{arrived}");
    // Esc restores the original follow-tail intent and shows the arrival.
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let closed = screen(&mut app, 80, 16);
    assert!(!closed.contains("recent transcript"), "{closed}");
    assert!(app.viewport.following_tail());
    assert!(closed.contains("late arrival after find"), "{closed}");
}

#[test]
fn find_while_reading_history_restores_exact_anchor_and_draft() {
    use crate::transcript::Cell;
    let mut app = app();
    for n in 0..40 {
        let text = match n {
            4 => "old E0425 target".to_owned(),
            18 => "mid E0425 target".to_owned(),
            _ => format!("reading filler {n}"),
        };
        app.transcript.push(Cell::Assistant(text));
    }
    app.draft.set("draft stays");
    let _ = screen(&mut app, 80, 16);
    app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
    let before = screen(&mut app, 80, 16);
    let top_before = app.viewport.displayed_top();
    assert!(app.viewport.showing_history());
    app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    type_keys(&mut app, "E0425");
    let open = screen(&mut app, 80, 16);
    assert!(
        open.contains("1/2") && open.contains("old E0425 target"),
        "{open}"
    );
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let open = screen(&mut app, 80, 16);
    assert!(
        open.contains("2/2") && open.contains("mid E0425 target"),
        "{open}"
    );
    assert!(!app.viewport.following_tail());
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let after = screen(&mut app, 80, 16);
    assert!(!app.viewport.following_tail());
    assert_eq!(app.viewport.displayed_top(), top_before);
    assert!(after.contains("draft stays"), "{after}");
    let before_without_bar = before.lines().zip(after.lines()).all(|(a, b)| a == b);
    assert!(before_without_bar, "before:\n{before}\nafter:\n{after}");
}

#[test]
fn find_resize_relayout_keeps_the_match_row_tracked() {
    use crate::transcript::Cell;
    let mut app = app();
    app.transcript.push(Cell::Assistant(
        "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu\nE0425 target".into(),
    ));
    for n in 0..30 {
        app.transcript
            .push(Cell::Notice(format!("after match filler {n}")));
    }
    app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    type_keys(&mut app, "E0425");
    let wide = screen(&mut app, 80, 18);
    assert!(wide.contains("E0425"), "{wide}");
    let m = app.find.as_ref().unwrap().current_match().unwrap();
    let row_wide = app.transcript.find_row(&m).unwrap();
    assert_eq!(app.find.as_ref().unwrap().pinned_row, Some(row_wide));
    assert_eq!(app.viewport.displayed_top(), row_wide);
    let narrow = screen(&mut app, 34, 18);
    let row_narrow = app.transcript.find_row(&m).unwrap();
    assert!(
        narrow.contains("E0425"),
        "narrow screen lost match: {narrow}"
    );
    assert_eq!(app.find.as_ref().unwrap().pinned_row, Some(row_narrow));
    assert_eq!(app.viewport.displayed_top(), row_narrow);
    assert_ne!(row_wide, row_narrow, "width change should reflow rows");
}

#[test]
fn find_keeps_a_short_transcript_match_visible_through_arrivals_and_escape_restores_tail() {
    use crate::transcript::Cell;
    let mut control = app();
    for n in 0..6 {
        let text = match n {
            3 => "short E0425 target".to_owned(),
            _ => format!("short filler {n}"),
        };
        control.transcript.push(Cell::Assistant(text));
    }
    let _ = screen(&mut control, 80, 22);
    for n in 0..20 {
        control.apply(Update::Reply(format!("late reply {n}")));
    }
    let followed = screen(&mut control, 80, 22);
    assert!(control.viewport.following_tail());
    assert!(followed.contains("late reply 19"), "{followed}");

    let mut app = app();
    for n in 0..6 {
        let text = match n {
            3 => "short E0425 target".to_owned(),
            _ => format!("short filler {n}"),
        };
        app.transcript.push(Cell::Assistant(text));
    }
    let _ = screen(&mut app, 80, 22);
    assert!(app.viewport.following_tail());
    app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    type_keys(&mut app, "E0425");
    let open = screen(&mut app, 80, 22);
    assert!(open.contains("1/1"), "{open}");
    assert!(open.contains("short E0425 target"), "{open}");
    assert!(!app.viewport.following_tail());
    let m = app.find.as_ref().unwrap().current_match().unwrap();
    let row = app.transcript.find_row(&m).unwrap();
    assert_eq!(
        app.viewport.displayed_top(),
        0,
        "short transcript has no rows above the match: {open}"
    );
    assert!(
        row > 0 && row < 16,
        "match row {row} should be short: {open}"
    );

    // Late output must not pull the viewport to the tail or hide the match.
    for n in 0..20 {
        app.apply(Update::Reply(format!("late reply {n}")));
    }
    let arrived = screen(&mut app, 80, 22);
    assert!(arrived.contains("1/1"), "{arrived}");
    assert!(
        arrived.contains("short E0425 target"),
        "match scrolled off: {arrived}"
    );
    assert!(!arrived.contains("late reply 19"), "{arrived}");
    assert_eq!(
        app.viewport.displayed_top(),
        0,
        "arrivals should not move a short pinned page: {arrived}"
    );
    assert!(!app.viewport.following_tail());

    // Esc restores the prior follow-tail intent and shows the arrivals.
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let closed = screen(&mut app, 80, 22);
    assert!(!closed.contains("recent transcript"), "{closed}");
    assert!(app.viewport.following_tail());
    assert!(closed.contains("late reply 19"), "{closed}");
}

#[test]
fn find_keeps_a_last_page_match_visible_through_resize_reflow_and_stepping() {
    use crate::transcript::Cell;
    let mut app = app();
    for n in 0..6 {
        let text = match n {
            3 => "match E0425 target".to_owned(),
            _ => format!(
                "wide filler {n} that wraps differently at thirty columns when the terminal narrows"
            ),
        };
        app.transcript.push(Cell::Assistant(text));
    }
    app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    type_keys(&mut app, "E0425");
    let wide = screen(&mut app, 120, 16);
    assert!(wide.contains("1/1") && wide.contains("E0425"), "{wide}");
    let m = app.find.as_ref().unwrap().current_match().unwrap();
    let row_wide = app.transcript.find_row(&m).unwrap();

    // Narrowing wraps the filler below, growing the transcript while the
    // match row stays near the top. It must stay on screen.
    let narrow = screen(&mut app, 30, 16);
    assert!(narrow.contains("1/1"), "{narrow}");
    assert!(
        narrow.contains("E0425"),
        "match scrolled off after reflow: {narrow}"
    );
    let row_narrow = app.transcript.find_row(&m).unwrap();
    let top_narrow = app.viewport.displayed_top();
    assert!(
        row_narrow >= top_narrow && row_narrow < top_narrow + 16,
        "match row {row_narrow} outside page at {top_narrow}: {narrow}"
    );

    // Stepping still pins the selected match across another resize and
    // new arrivals, including a match in the last page.
    app.transcript
        .push(Cell::Assistant("second E0425 target".into()));
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let stepped = screen(&mut app, 30, 16);
    assert!(stepped.contains("2/2"), "{stepped}");
    assert!(stepped.contains("second E0425 target"), "{stepped}");
    app.apply(Update::Reply("arrival after stepping".into()));
    let after_arrival = screen(&mut app, 30, 16);
    assert!(after_arrival.contains("2/2"), "{after_arrival}");
    assert!(
        after_arrival.contains("second E0425 target"),
        "stepped match scrolled off: {after_arrival}"
    );
    assert!(!after_arrival.contains("arrival after stepping"));
    let m2 = app.find.as_ref().unwrap().current_match().unwrap();
    let row2 = app.transcript.find_row(&m2).unwrap();
    assert!(row2 >= app.viewport.displayed_top());
    assert!(row2 < app.viewport.displayed_top() + 16);
    assert_ne!(row_wide, row_narrow, "width change should reflow rows");
}

#[test]
fn find_manual_browsing_is_not_yanked_back_on_arrivals() {
    use crate::transcript::Cell;
    let mut app = app();
    for n in 0..30 {
        let text = match n {
            18 => "late E0425 target".to_owned(),
            _ => format!("browse filler {n}"),
        };
        app.transcript.push(Cell::Assistant(text));
    }
    let _ = screen(&mut app, 80, 16);
    app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    type_keys(&mut app, "E0425");
    let open = screen(&mut app, 80, 16);
    assert!(
        open.contains("1/1") && open.contains("late E0425 target"),
        "{open}"
    );
    let pinned_top = app.viewport.displayed_top();
    // Shift+Up is explicit browsing while find stays open.
    app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
    let browsed = screen(&mut app, 80, 16);
    let browsed_top = app.viewport.displayed_top();
    assert_ne!(browsed_top, pinned_top, "{browsed}");
    app.apply(Update::Reply("new output while browsing".into()));
    let after = screen(&mut app, 80, 16);
    assert_eq!(app.viewport.displayed_top(), browsed_top, "{after}");
    assert!(after.contains("recent transcript"), "{after}");
    // Stepping explicitly returns to the match and pins it again.
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let stepped = screen(&mut app, 80, 16);
    assert!(
        stepped.contains("late E0425 target"),
        "stepping should return to the match: {stepped}"
    );
}

#[test]
fn find_selection_cancel_and_resize_release_pin_and_close_restores_anchor() {
    use crate::transcript::Cell;
    let mut app = app();
    for n in 0..40 {
        let text = match n {
            38 => "tail E0425 target".to_owned(),
            _ => format!(
                "reading filler {n} with enough words to wrap at forty columns for the anchor test"
            ),
        };
        app.transcript.push(Cell::Assistant(text));
    }
    app.draft.set("draft stays");
    let _ = screen(&mut app, 80, 16);
    app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
    let before = screen(&mut app, 80, 16);
    let top_before = app.viewport.displayed_top();
    assert!(app.viewport.showing_history());

    app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    type_keys(&mut app, "E0425");
    let open = screen(&mut app, 80, 16);
    assert!(open.contains("1/1"), "{open}");
    assert!(open.contains("tail E0425 target"), "{open}");
    assert!(app.viewport.find_pinned());
    let m = app.find.as_ref().unwrap().current_match().unwrap();

    // Starting a selection freezes the viewport as browsing; cancelling
    // it must not restore find's ownership.
    let view = app.selection.view().unwrap();
    let x = view.x + 2;
    let y = view.y + 2;
    assert!(app.mouse_down(x, y));
    assert!(app.selection.active());
    assert!(!app.viewport.find_pinned());
    let _ = app.mouse_up_at(x, y, Instant::now());
    assert!(!app.selection.active());
    assert!(
        !app.viewport.find_pinned(),
        "cancelling selection must not resurrect find pin"
    );

    // Resizing after the cancelled selection keeps the reader's place
    // instead of jumping back to the find match.
    let narrow = screen(&mut app, 40, 16);
    assert!(!app.viewport.find_pinned());
    let row_narrow = app.transcript.find_row(&m).unwrap();
    let view = app.selection.view().unwrap();
    let bottom = view.total.saturating_sub(view.page);
    let find_pin = row_narrow.min(bottom);
    assert_ne!(
        app.viewport.displayed_top(),
        find_pin,
        "resize jumped back to find match: {narrow}"
    );

    // Closing find restores the exact prior reading anchor and draft.
    let _ = screen(&mut app, 80, 16);
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let after = screen(&mut app, 80, 16);
    assert!(!after.contains("recent transcript"), "{after}");
    assert_eq!(app.viewport.displayed_top(), top_before);
    assert_eq!(after, before);
    assert_eq!(app.draft.text(), "draft stays");
}

#[test]
fn find_stepping_after_browsing_wraps_and_pins_last_page_matches() {
    use crate::transcript::Cell;
    let mut app = app();
    for n in 0..30 {
        let text = match n {
            5 => "first E0425 target".to_owned(),
            18 => "second E0425 target".to_owned(),
            27 => "third E0425 target".to_owned(),
            _ => format!("step filler {n} with words to wrap at thirty columns"),
        };
        app.transcript.push(Cell::Assistant(text));
    }
    let _ = screen(&mut app, 80, 16);
    app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    type_keys(&mut app, "E0425");
    let open = screen(&mut app, 80, 16);
    assert!(
        open.contains("1/3") && open.contains("first E0425 target"),
        "{open}"
    );
    assert!(app.viewport.find_pinned());
    let now = Instant::now();

    // Shift+Up and the wheel are explicit browsing and release the pin.
    app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
    let browsed = screen(&mut app, 80, 16);
    assert!(!app.viewport.find_pinned(), "{browsed}");
    let before_wheel = app.viewport.displayed_top();
    app.transcript_wheel(false, now);
    let wheeled = screen(&mut app, 80, 16);
    assert!(!app.viewport.find_pinned(), "{wheeled}");
    assert_ne!(app.viewport.displayed_top(), before_wheel, "{wheeled}");

    // Enter steps forward from the browsed position and pins again.
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let second = screen(&mut app, 80, 16);
    assert!(
        second.contains("2/3") && second.contains("second E0425 target"),
        "{second}"
    );
    assert!(app.viewport.find_pinned());

    // Wheel away, then Shift-Enter steps backward and pins again.
    app.transcript_wheel(false, now);
    let wheeled = screen(&mut app, 80, 16);
    assert!(!app.viewport.find_pinned(), "{wheeled}");
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    let first = screen(&mut app, 80, 16);
    assert!(
        first.contains("1/3") && first.contains("first E0425 target"),
        "{first}"
    );
    assert!(!first.contains("wrapped"), "{first}");
    assert!(app.viewport.find_pinned());

    // Ctrl-N advances to the last-page match, clamped inside the page.
    app.key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
    assert!(
        screen(&mut app, 80, 16).contains("2/3"),
        "Ctrl-N should advance to the second match"
    );
    app.key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
    let third = screen(&mut app, 80, 16);
    assert!(
        third.contains("3/3") && third.contains("third E0425 target"),
        "{third}"
    );
    assert!(app.viewport.find_pinned());
    let m3 = app.find.as_ref().unwrap().current_match().unwrap();
    let row3 = app.transcript.find_row(&m3).unwrap();
    let view = app.selection.view().unwrap();
    let bottom3 = view.total.saturating_sub(view.page);
    assert!(
        row3 >= bottom3,
        "third match row {row3} should be on the last page (bottom {bottom3}): {third}"
    );
    assert_eq!(
        app.viewport.displayed_top(),
        bottom3,
        "last-page match clamps to page top: {third}"
    );

    // Browse away, then Ctrl-P steps back, and wraps from the first match
    // to the last-page match.
    app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
    let browsed = screen(&mut app, 80, 16);
    assert!(!app.viewport.find_pinned(), "{browsed}");
    app.key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    let second = screen(&mut app, 80, 16);
    assert!(
        second.contains("2/3") && second.contains("second E0425 target"),
        "{second}"
    );
    assert!(app.viewport.find_pinned());
    app.key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    assert!(
        screen(&mut app, 80, 16).contains("1/3"),
        "Ctrl-P should step back to the first match"
    );
    app.key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    let wrapped = screen(&mut app, 80, 16);
    assert!(
        wrapped.contains("3/3")
            && wrapped.contains("wrapped")
            && wrapped.contains("third E0425 target"),
        "{wrapped}"
    );
    assert!(app.viewport.find_pinned());
    let pinned_top = app.viewport.displayed_top();

    // Arrivals and resize after stepping keep the match pinned and visible.
    for n in 0..5 {
        app.apply(Update::Reply(format!("stepped arrival {n}")));
    }
    let arrived = screen(&mut app, 80, 16);
    assert!(arrived.contains("3/3"), "{arrived}");
    assert!(
        arrived.contains("third E0425 target"),
        "arrival lost stepped match: {arrived}"
    );
    assert!(!arrived.contains("stepped arrival 4"), "{arrived}");
    assert_eq!(app.viewport.displayed_top(), pinned_top);
    assert!(app.viewport.find_pinned());

    let narrow = screen(&mut app, 30, 16);
    assert!(narrow.contains("3/3"), "{narrow}");
    assert!(
        narrow.contains("third E0425 target"),
        "resize lost stepped match: {narrow}"
    );
    assert!(app.viewport.find_pinned());
    let row_narrow = app.transcript.find_row(&m3).unwrap();
    let view = app.selection.view().unwrap();
    assert!(
        row_narrow >= view.top && row_narrow < view.top + view.page,
        "stepped match row {row_narrow} outside {}..{}: {narrow}",
        view.top,
        view.top + view.page
    );
}

#[test]
fn find_click_toggle_keeps_pin_through_arrivals() {
    use crate::transcript::Cell;
    let mut app = app();
    for n in 0..12 {
        app.transcript
            .push(Cell::Assistant(format!("history filler {n}")));
    }
    tool_turn(&mut app, "click", 3);
    app.transcript
        .push(Cell::Assistant("tail E0425 target".into()));
    let now = Instant::now();
    let _ = screen(&mut app, 80, 16);
    app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    type_keys(&mut app, "E0425");
    let open = screen(&mut app, 80, 16);
    assert!(open.contains("1/1"), "{open}");
    assert!(open.contains("tail E0425 target"), "{open}");
    assert!(app.viewport.find_pinned());
    let (x, y) = text_position(&open, "Read 3 files");
    assert_eq!(click(&mut app, x, y, now), None);
    let toggled = screen(&mut app, 80, 16);
    assert!(
        toggled.contains("tail E0425 target"),
        "match lost after inline toggle: {toggled}"
    );
    assert!(
        app.viewport.find_pinned(),
        "inline toggle dropped find pin: {toggled}"
    );
    assert!(
        !toggled.contains("recent transcript: E0425       "),
        "{toggled}"
    );
    app.apply(Update::Reply("late toggle output".into()));
    let arrived = screen(&mut app, 80, 16);
    assert!(arrived.contains("1/1"), "{arrived}");
    assert!(
        arrived.contains("tail E0425 target"),
        "match lost after arrival following toggle: {arrived}"
    );
    assert!(!arrived.contains("late toggle output"), "{arrived}");
    assert!(app.viewport.find_pinned());
}

#[test]
fn find_long_result_excerpt_is_bounded_and_scrolled_to() {
    use crate::transcript::Cell;
    let mut app = app();
    let mut output = String::new();
    for n in 0..500 {
        if n == 450 {
            output.push_str("matched E0425 inside a long output\n");
        } else {
            output.push_str(&format!("ordinary result line {n}\n"));
        }
    }
    app.transcript.push(Cell::Tool(crate::transcript::Tool {
        id: "long".into(),
        name: "bash".into(),
        arguments: r#"{"command":"check"}"#.into(),
        output: Some(output),
        error: false,
        diff: None,
    }));
    for n in 0..15 {
        app.transcript
            .push(Cell::Notice(format!("after excerpt filler {n}")));
    }
    app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    type_keys(&mut app, "E0425");
    let screen = screen(&mut app, 80, 20);
    assert!(
        screen.contains("matched E0425 inside a long output"),
        "{screen}"
    );
    assert!(screen.contains("matched excerpt"), "{screen}");
    assert!(screen.contains("1/1"), "{screen}");
    let m = app.find.as_ref().unwrap().current_match().unwrap();
    assert_eq!(
        app.viewport.displayed_top(),
        app.transcript.find_row(&m).unwrap()
    );
    assert!(app.transcript.height(50, app.transcript_view()) < 80);
}

#[test]
fn find_highlights_plain_theme_with_reverse_video_in_the_rendered_buffer() {
    use crate::transcript::Cell;
    use ratatui::style::Modifier;
    crate::theme::with_test_palette("plain", || {
        let mut app = app();
        app.transcript
            .push(Cell::User("E0425 first E0425 second".into()));
        app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
        type_keys(&mut app, "E0425");
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let buffer = render_buffer(&mut app, 60, 16);
        let rows: Vec<String> = (0..16)
            .map(|y| {
                (0..60)
                    .map(|x| buffer[(x, y)].symbol().to_owned())
                    .collect::<String>()
            })
            .collect();
        let y = rows
            .iter()
            .position(|row| row.contains("E0425 first E0425 second"))
            .expect("prompt row");
        let row = &rows[y];
        let matches: Vec<usize> = row
            .match_indices("E0425")
            .map(|(byte, _)| row[..byte].chars().count())
            .collect();
        let first = matches[0];
        let second = matches[1];
        for offset in 0..5 {
            let x = second + offset;
            assert!(
                buffer[(x as u16, y as u16)]
                    .modifier
                    .contains(Modifier::REVERSED),
                "second E0425 cell {offset} should be reverse: {row}"
            );
        }
        assert!(
            !buffer[(first as u16, y as u16)]
                .modifier
                .contains(Modifier::REVERSED),
            "first E0425 should not be highlighted: {row}"
        );
    });
}

fn steer_pending(text: &str, state: PendingSteerState) -> crate::steer::PendingSteer {
    crate::steer::PendingSteer {
        uid: 0,
        key: Some(1),
        id: Some("id".into()),
        text: text.into(),
        state,
    }
}

fn app_with_steers(steers: Vec<crate::steer::PendingSteer>) -> App {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    app.steers.set_entries(steers);
    app
}

fn row_of(text: &str, needle: &str) -> usize {
    text.lines()
        .position(|row| row.contains(needle))
        .unwrap_or_else(|| panic!("missing {needle:?} in:\n{text}"))
}

fn composer_row(text: &str) -> usize {
    text.lines()
        .position(|row| row.starts_with('╭'))
        .unwrap_or_else(|| panic!("missing composer in:\n{text}"))
}

#[test]
fn pending_steer_rows_sit_between_output_and_activity_above_the_composer() {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    app.apply(Update::Reply("committed reply".into()));
    let base = screen(&mut app, 80, 24);
    let base_composer = composer_row(&base);
    let base_activity = row_of(&base, "Working");
    assert_eq!(base_activity, base_composer - 1, "{base}");

    app.apply(Update::SteerInserted {
        key: 1,
        id: Some("id-1".into()),
        text: "PLEASE-STEER".into(),
        before: None,
    });
    let text = screen(&mut app, 80, 24);
    let reply = row_of(&text, "committed reply");
    let pending = row_of(&text, "PLEASE-STEER");
    let activity = row_of(&text, "Working");
    let composer = composer_row(&text);
    assert!(reply < pending, "{text}");
    assert_eq!(
        pending + 1,
        activity,
        "pending is immediately above activity:\n{text}"
    );
    assert!(activity < composer, "{text}");
    assert!(text.contains("↳ steer · pending"), "{text}");
    // The pending text is drawn once here and never echoed into the
    // transcript before consumption.
    assert_eq!(text.matches("PLEASE-STEER").count(), 1, "{text}");
    assert_eq!(composer, base_composer, "{text}");
    assert_eq!(activity, base_activity, "{text}");
    assert!(
        !text.contains("↳ steer · pending  PLEASE-STEER ↳ steer"),
        "{text}"
    );

    // Submitting and pending are distinguished by text, not color or blink.
    app.steers.push(steer_pending(
        "WAITING-STEER",
        PendingSteerState::Submitting,
    ));
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("↳ steer · pending  PLEASE-STEER"), "{text}");
    assert!(
        text.contains("↳ steer · submitting  WAITING-STEER"),
        "{text}"
    );
    assert!(row_of(&text, "PLEASE-STEER") < row_of(&text, "WAITING-STEER"));
    assert_eq!(row_of(&text, "WAITING-STEER") + 1, row_of(&text, "Working"));
    assert!(row_of(&text, "Working") < composer_row(&text));
}

#[test]
fn pending_steer_stays_anchored_through_stream_growth_tools_resize_and_drafts() {
    use crate::transport::Stream;
    let mut app = app_with_steers(vec![steer_pending(
        "STEER-ANCHOR",
        PendingSteerState::Pending,
    )]);
    let text = screen(&mut app, 80, 24);
    let anchored_row = row_of(&text, "STEER-ANCHOR");
    assert_eq!(anchored_row + 1, row_of(&text, "Working"));
    let composer = composer_row(&text);

    // Provisional stream growth in the old turn does not move the row.
    app.apply(Update::Stream(Stream::Start));
    let mut body = String::new();
    for line in 0..12 {
        body.push_str(&format!("streamed output {line}\n"));
    }
    app.apply(Update::Stream(Stream::Text(body)));
    let grown = screen(&mut app, 80, 24);
    assert_eq!(row_of(&grown, "STEER-ANCHOR"), anchored_row, "{grown}");
    assert_eq!(row_of(&grown, "Writing"), anchored_row + 1, "{grown}");
    assert_eq!(composer_row(&grown), composer, "{grown}");
    assert!(
        row_of(&grown, "streamed output 11") < anchored_row,
        "{grown}"
    );
    assert_eq!(grown.matches("STEER-ANCHOR").count(), 1, "{grown}");

    // Committing and tool activity keep the same anchor.
    app.apply(Update::Stream(Stream::Clear));
    app.apply(Update::Reply(
        "long committed reply\n\nwith paragraphs".into(),
    ));
    app.apply(Update::TurnStarted);
    app.apply(Update::ToolCall {
        id: "c1".into(),
        name: "bash".into(),
        arguments: r#"{"command":"make"}"#.into(),
    });
    let running = screen(&mut app, 80, 24);
    assert_eq!(row_of(&running, "STEER-ANCHOR"), anchored_row, "{running}");
    assert!(
        row_of(&running, "Working") == anchored_row + 1
            || row_of(&running, "Writing") == anchored_row + 1,
        "{running}"
    );
    app.apply(Update::ToolResult {
        id: "c1".into(),
        output: "make ok\nmake done".into(),
        error: false,
        diffs: None,
    });
    let tools = screen(&mut app, 80, 24);
    assert_eq!(row_of(&tools, "STEER-ANCHOR"), anchored_row, "{tools}");
    assert!(
        row_of(&tools, "Working") == anchored_row + 1
            || row_of(&tools, "Writing") == anchored_row + 1,
        "{tools}"
    );

    // Resizing keeps the pending row above activity and the composer.
    for (width, height) in [(100, 30), (60, 16), (34, 12), (24, 10)] {
        let text = screen(&mut app, width, height);
        let pending = row_of(&text, "↳");
        let activity = row_of(&text, "Working");
        let composer = composer_row(&text);
        assert!(pending < activity, "{width}x{height}: {text}");
        assert!(
            activity < composer,
            "{width}x{height}: activity above composer\n{text}"
        );
        assert!(text.contains("STEER-ANCHOR"), "{width}x{height}: {text}");
        assert_eq!(
            text.matches("STEER-ANCHOR").count(),
            1,
            "{width}x{height}: {text}"
        );
        assert!(text.contains("pending"), "{width}x{height}: {text}");
    }

    // Draft edits and the slash menu leave the pending row anchored.
    app.draft.set("a draft being edited");
    let edited = screen(&mut app, 80, 24);
    assert!(edited.contains("a draft being edited"), "{edited}");
    assert!(
        edited.contains("↳ steer · pending  STEER-ANCHOR"),
        "{edited}"
    );
    assert_eq!(row_of(&edited, "STEER-ANCHOR"), anchored_row, "{edited}");
    assert!(row_of(&edited, "STEER-ANCHOR") < composer_row(&edited));

    app.draft.set("/mo");
    let menu = screen(&mut app, 80, 24);
    assert!(menu.contains("↳ steer · pending  STEER-ANCHOR"), "{menu}");
    assert!(row_of(&menu, "STEER-ANCHOR") < row_of(&menu, "› /mo"));

    // A multiline draft keeps the composer visible and bounded above it.
    app.draft
        .set("line one\nline two\nline three\nline four\nline five");
    let tall = screen(&mut app, 60, 14);
    assert!(tall.contains("↳ steer · pending"), "{tall}");
    assert!(tall.contains('╭'), "{tall}");
    let pending = row_of(&tall, "STEER-ANCHOR");
    assert!(pending < row_of(&tall, "Working") || !tall.contains("Working"));
    assert!(pending < composer_row(&tall), "{tall}");
}

#[test]
fn long_and_multiple_pending_steers_are_bounded_and_ordered() {
    let long = format!("STEER-1 {}", "x".repeat(200));
    let mut app = app_with_steers(vec![
        steer_pending(&long, PendingSteerState::Submitting),
        steer_pending(
            &format!("STEER-2 {}", "y".repeat(40)),
            PendingSteerState::Pending,
        ),
        steer_pending("STEER-3 hidden", PendingSteerState::Pending),
        steer_pending("STEER-4 hidden", PendingSteerState::Pending),
        steer_pending("STEER-5 hidden", PendingSteerState::Pending),
    ]);
    let text = screen(&mut app, 80, 24);
    let first = row_of(&text, "STEER-1");
    let second = row_of(&text, "STEER-2");
    let summary = row_of(&text, "+3 more steering");
    let activity = row_of(&text, "Working");
    assert!(
        first < second && second < summary && summary + 1 == activity,
        "{text}"
    );
    assert!(!text.contains("STEER-3"), "{text}");
    assert!(!text.contains("STEER-4"), "{text}");
    assert!(!text.contains("STEER-5"), "{text}");
    assert_eq!(text.matches("STEER-1").count(), 1, "{text}");
    assert_eq!(text.matches("STEER-2").count(), 1, "{text}");
    let first_row = text.lines().nth(first).unwrap();
    assert!(
        first_row.trim_end().ends_with('…'),
        "long steer must end with an ellipsis: {first_row:?}"
    );
    assert!(first_row.chars().count() <= 80, "{first_row:?}");
    assert!(text.contains("↳ steer · submitting"), "{text}");
    assert!(text.contains("↳ steer · pending"), "{text}");

    // Narrow: the short label keeps the state word and some text without
    // wrapping or pushing the composer away.
    let narrow = screen(&mut app, 24, 16);
    assert!(narrow.contains("submitting"), "{narrow}");
    assert!(narrow.contains("pending"), "{narrow}");
    assert!(narrow.contains("STEER-1"), "{narrow}");
    assert!(
        narrow.lines().all(|row| row.chars().count() <= 24),
        "{narrow}"
    );
    assert!(narrow.contains('╭'), "{narrow}");
    assert!(row_of(&narrow, "+3 more steering") + 1 == row_of(&narrow, "Working"));

    // A newline in pending text does not wrap into a second row.
    let mut single = app_with_steers(vec![steer_pending("one\ntwo", PendingSteerState::Pending)]);
    let text = screen(&mut single, 80, 20);
    assert!(text.contains("one; two"), "{text}");
    assert_eq!(row_of(&text, "one; two") + 1, row_of(&text, "Working"));

    // Tall multiline draft plus pending never squeezes out the composer.
    let mut crowded = app_with_steers(vec![
        steer_pending("STEER-1", PendingSteerState::Pending),
        steer_pending("STEER-2", PendingSteerState::Pending),
        steer_pending("STEER-3", PendingSteerState::Pending),
    ]);
    crowded
        .draft
        .set("line one\nline two\nline three\nline four\nline five");
    let text = screen(&mut crowded, 60, 12);
    assert!(text.contains('╭'), "{text}");
    assert!(text.contains("line one"), "{text}");
    assert!(text.contains("+2 more steering"), "{text}");
    assert!(!text.contains("STEER-3"), "{text}");
}

#[test]
fn pending_steering_labels_work_in_plain_without_color_or_blink() {
    use ratatui::style::Modifier;
    theme::with_test_palette("plain", || {
        let mut app = app_with_steers(vec![
            steer_pending("SUBMITTING-TEXT", PendingSteerState::Submitting),
            steer_pending("PENDING-TEXT", PendingSteerState::Pending),
            steer_pending("CLAIMED-TEXT", PendingSteerState::Claimed),
        ]);
        let buffer = render_buffer(&mut app, 80, 24);
        let text: String = (0..24)
            .map(|y| {
                (0..80)
                    .map(|x| buffer[(x, y)].symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("↳ steer · submitting  SUBMITTING-TEXT"),
            "{text}"
        );
        assert!(text.contains("↳ steer · pending  PENDING-TEXT"), "{text}");
        assert!(text.contains("↳ steer · claimed  CLAIMED-TEXT"), "{text}");
        let t = theme::get();
        assert_eq!(t.muted().fg, Some(ratatui::style::Color::Reset));
        for needle in [
            "↳ steer · submitting",
            "↳ steer · pending",
            "↳ steer · claimed",
        ] {
            let (x, y) = text_position(&text, needle);
            let style = buffer[(x, y)].style();
            assert_eq!(style.fg, t.muted().fg, "{needle}: {style:?}");
            assert!(
                !style.add_modifier.contains(Modifier::SLOW_BLINK)
                    && !style.add_modifier.contains(Modifier::RAPID_BLINK),
                "{needle}: {style:?}"
            );
        }
    });
}

#[test]
fn reading_history_hides_pending_steers_without_moving_the_reader() {
    let mut app = long_app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    let now = Instant::now();
    app.apply(Update::SteerInserted {
        key: 1,
        id: Some("id-1".into()),
        text: "PENDING-DURING-READ".into(),
        before: None,
    });
    let tail = screen_at(&mut app, 60, 16, now);
    assert!(tail.contains("PENDING-DURING-READ"), "{tail}");
    assert!(row_of(&tail, "PENDING-DURING-READ") < row_of(&tail, "Working"));

    key_at(&mut app, KeyCode::PageUp, now);
    let scrolled = screen_at(&mut app, 60, 16, now + GLIDE);
    assert!(app.viewport.showing_history(), "{scrolled}");
    assert!(!scrolled.contains("PENDING-DURING-READ"), "{scrolled}");
    let top = scrolled
        .lines()
        .find(|line| line.contains("notice line"))
        .unwrap()
        .to_owned();
    assert!(
        scrolled.contains("Esc to latest") || scrolled.contains("Esc"),
        "{scrolled}"
    );

    // A pending arrival while reading never replaces the transcript page
    // or pulls the reader to the tail.
    let hidden = app.viewport.hidden_below();
    app.apply(Update::SteerInserted {
        key: 2,
        id: Some("id-2".into()),
        text: "ANOTHER-PENDING".into(),
        before: None,
    });
    let still = screen_at(&mut app, 60, 16, now + GLIDE * 2);
    assert!(app.viewport.showing_history(), "{still}");
    assert_eq!(app.viewport.hidden_below(), hidden, "{still}");
    assert_eq!(
        still
            .lines()
            .find(|line| line.contains("notice line"))
            .unwrap(),
        top,
        "{still}"
    );
    assert!(!still.contains("PENDING-DURING-READ") && !still.contains("ANOTHER-PENDING"));

    // Consumption while reading appends one final cell below without
    // pulling the reader or revealing the pending rows prematurely.
    app.apply(Update::SteerClaimed { key: 1 });
    app.apply(Update::SteerClaimed { key: 2 });
    app.apply(Update::SteerConfirmed {
        key: 1,
        text: "PENDING-DURING-READ".into(),
    });
    app.apply(Update::SteerConfirmed {
        key: 2,
        text: "ANOTHER-PENDING".into(),
    });
    let after = screen_at(&mut app, 60, 16, now + GLIDE * 3);
    assert!(app.viewport.showing_history(), "{after}");
    assert_eq!(
        after
            .lines()
            .find(|line| line.contains("notice line"))
            .unwrap(),
        top,
        "{after}"
    );
    assert!(!after.contains("PENDING-DURING-READ ↳ steer"), "{after}");
    assert!(!after.contains("↳ steer · pending"), "{after}");
    assert!(after.contains("new"), "{after}");

    // Returning to the tail shows both final transcript copies once and
    // no pending row.
    key_at(&mut app, KeyCode::Esc, now + GLIDE * 4);
    let back = screen_at(&mut app, 60, 16, now + GLIDE * 5);
    assert!(!app.viewport.showing_history(), "{back}");
    assert!(back.contains("PENDING-DURING-READ ↳ steer"), "{back}");
    assert!(back.contains("ANOTHER-PENDING ↳ steer"), "{back}");
    assert_eq!(
        back.matches("PENDING-DURING-READ ↳ steer").count(),
        1,
        "{back}"
    );
    assert_eq!(back.matches("ANOTHER-PENDING ↳ steer").count(), 1, "{back}");
    assert!(!back.contains("↳ steer · pending"), "{back}");
}

#[test]
fn review_more_timeout() {
    let mut app = long_app();
    let now = Instant::now();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    app.steer = true;
    app.draft.set("again");
    key_at(&mut app, KeyCode::Enter, now);
    assert!(app.admitting);
    app.apply(Update::SteerInserted {
        key: 1,
        id: Some("p".into()),
        text: "again".into(),
        before: None,
    });
    screen_at(&mut app, 60, 16, now);
    key_at(&mut app, KeyCode::PageUp, now);
    screen_at(&mut app, 60, 16, now + GLIDE);
    assert!(app.viewport.showing_history());
    app.apply(Update::SubmissionUncertain("timeout".into()));
    screen_at(&mut app, 60, 16, now + GLIDE * 3);
    assert!(app.viewport.showing_history());
}
#[test]
fn review_probe_history_drag() {
    let mut app = long_app();
    let now = Instant::now();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    app.apply(Update::SteerInserted {
        key: 1,
        id: Some("p".into()),
        text: "pending1".into(),
        before: None,
    });
    screen_at(&mut app, 60, 16, now);
    key_at(&mut app, KeyCode::PageUp, now);
    screen_at(&mut app, 60, 16, now + GLIDE);
    screen_at(&mut app, 60, 16, now + GLIDE * 2);
    assert!(app.viewport.showing_history());
    let v = app.selection.view().unwrap();
    let y = v.y + v.page as u16 - 1;
    assert!(app.mouse_down_at(v.x + 2, y, now + GLIDE * 2));
    assert!(app.selection.active());
    let s = screen_at(&mut app, 60, 16, now + GLIDE * 3);
    assert!(app.selection.active(), "cancelled after redraw: {s}");
}
#[test]
fn dragging_a_selection_hides_pending_rows_and_never_cancels_the_drag() {
    let mut app = long_app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    let now = Instant::now();
    app.apply(Update::SteerInserted {
        key: 1,
        id: Some("id-1".into()),
        text: "PENDING-DRAG".into(),
        before: None,
    });
    let text = screen_at(&mut app, 60, 16, now);
    assert!(text.contains("PENDING-DRAG"), "{text}");
    let view = app.selection.view().unwrap();
    let y = text
        .lines()
        .position(|line| line.contains("notice line"))
        .unwrap() as u16;
    let top = app.viewport.displayed_top();
    assert!(app.mouse_down_at(view.x + 2, y, now));
    assert!(app.selection.active());
    let dragging = screen_at(&mut app, 60, 16, now + GLIDE);
    assert!(app.selection.active(), "{dragging}");
    assert!(!dragging.contains("PENDING-DRAG"), "{dragging}");
    assert_eq!(app.viewport.displayed_top(), top, "{dragging}");
    assert!(
        dragging
            .lines()
            .nth(y as usize)
            .unwrap()
            .contains("notice line"),
        "{dragging}"
    );
    assert!(app.mouse_drag(view.x + 10, y, now + GLIDE));
    assert!(app.selection.active());
    let _ = screen_at(&mut app, 60, 16, now + GLIDE * 2);
    assert!(app.selection.active());
    let Some(crate::app::Effect::Copy(copied)) = app.mouse_up_at(view.x + 10, y, now + GLIDE * 2)
    else {
        panic!("drag did not copy");
    };
    assert!(copied.contains("notice"), "{copied:?}");
    let highlighted = screen_at(&mut app, 60, 16, now + GLIDE * 3);
    assert!(!highlighted.contains("PENDING-DRAG"), "{highlighted}");

    // Leaving the selection restores the pending row at the tail.
    key_at(&mut app, KeyCode::Esc, now + GLIDE * 4);
    assert!(!app.selection.active());
    let restored = screen_at(&mut app, 60, 16, now + GLIDE * 5);
    assert!(restored.contains("PENDING-DRAG"), "{restored}");
    assert!(row_of(&restored, "PENDING-DRAG") < row_of(&restored, "Working"));
    assert!(row_of(&restored, "Working") < composer_row(&restored));
}

#[test]
fn early_enter_before_ready_survives_ready_redraws_without_auto_submit() {
    use crate::app::Effect;
    let mut app = App::new(Info {
        model: "fixture/fixture".into(),
        cwd: "~".into(),
        session: "s1".into(),
    });
    let prompt = "early draft @src/vi";
    for ch in prompt.chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_eq!(
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        None
    );
    let connecting = screen(&mut app, 80, 20);
    assert!(connecting.contains("connecting"), "{connecting}");
    assert!(
        connecting.contains("Still connecting to Harness"),
        "{connecting}"
    );
    assert!(connecting.contains(prompt), "{connecting}");
    assert!(!connecting.contains("● early"), "{connecting}");

    // Ready plus ordinary and narrow redraws keep the draft and send
    // nothing until a fresh deliberate Enter.
    app.apply(Update::Ready);
    let ready = screen(&mut app, 80, 20);
    assert!(ready.contains("● ready"), "{ready}");
    assert!(ready.contains(prompt), "{ready}");
    assert!(!ready.contains("● early"), "{ready}");
    let narrow = screen(&mut app, 32, 14);
    assert!(narrow.contains(prompt), "{narrow}");
    assert_eq!(app.draft.text(), prompt);
    assert!(app.take_effects().is_empty());

    assert_eq!(
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Some(Effect::Submit(prompt.into()))
    );
    assert_eq!(
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        None
    );
    assert!(app.take_effects().is_empty());
    let sending = screen(&mut app, 80, 20);
    assert!(sending.contains("sending"), "{sending}");
    assert!(sending.contains(prompt), "{sending}");

    app.apply(Update::Accepted);
    let idle = screen(&mut app, 80, 20);
    assert!(idle.contains("Type a message"), "{idle}");
    assert!(!idle.contains(prompt), "{idle}");
}

#[test]
fn embedded_path_edit_has_no_completion_popup_and_submits_once() {
    use crate::app::Effect;
    let mut app = app();
    let prompt = "compare @src/vi with @tests/other 漢字e\u{301} @\"My Notes/plan final.md\"";
    app.draft.set(prompt);
    app.draft.home();
    for _ in 0..14 {
        app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    }
    app.key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
    let edited = "compare @src/v2i with @tests/other 漢字e\u{301} @\"My Notes/plan final.md\"";
    app.draft.end();
    app.draft.insert(' ');
    app.paste("line one\nline two\n3\n4");
    let pasted = format!("{edited} line one\nline two\n3\n4");
    app.staged.push(crate::attachments::Image {
        name: "shot one.png".into(),
        mime: "image/png",
        bytes: 8,
        data: Default::default(),
        file: None,
    });
    app.draft.home();
    for _ in 0..14 {
        app.key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    }
    let before = screen(&mut app, 80, 24);
    assert!(!before.contains("Commands"), "{before}");
    for needle in [
        "@src/v2i",
        "@tests/other",
        "Notes/plan",
        "final.md",
        "Pasted",
        "text 1: 4 lines]",
        "shot one.png",
    ] {
        assert!(before.contains(needle), "missing {needle:?}:\n{before}");
    }
    let cursor = app.draft.layout(74).cursor;
    assert_eq!(
        app.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
        None
    );
    let after = screen(&mut app, 80, 24);
    assert_eq!(after, before);
    assert_eq!(app.draft.text(), pasted);
    assert_eq!(app.draft.layout(74).cursor, cursor);
    assert_eq!(app.staged.len(), 1);
    assert_eq!(
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Some(Effect::Submit(pasted))
    );
}

fn overlay_app() -> App {
    let mut app = app();
    app.apply(Update::Bridge(true));
    app.apply(Update::Running(true));
    app.apply(Update::Reply(many_line_reply(30)));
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
    app
}

#[test]
fn picker_and_approval_takeover_cancel_transcript_gestures_without_copy() {
    use crate::app::Effect;
    use crate::transport::Approval;
    let mut app = overlay_app();
    let now = Instant::now();
    let frame = screen(&mut app, 80, 20);
    let (x, start_y) = text_position(&frame, "line 025");
    let view = app.selection.view().unwrap();

    // Begin selecting visible transcript text, then open a picker over it
    // before release.
    assert!(app.mouse_down_at(x, start_y, now));
    assert!(app.mouse_drag(x + 8, start_y + 1, now + Duration::from_millis(1)));
    assert!(app.selection.dragging());
    assert_eq!(
        app.key_at(
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
            now + Duration::from_millis(2)
        ),
        None
    );
    assert!(!app.selection.active());
    assert!(matches!(
        app.modal,
        Some(crate::modal::Modal::Picker {
            kind: crate::modal::PickerKind::ToolOutputs,
            ..
        })
    ));
    let overlay = screen_at(&mut app, 80, 20, now + Duration::from_millis(3));
    assert!(overlay.contains("Tool results"), "{overlay}");
    assert_eq!(
        app.mouse_up_at(x + 8, start_y + 1, now + Duration::from_millis(4)),
        None
    );
    // A new press under the dialog owns nothing.
    assert!(!app.mouse_down_at(view.x + 2, start_y, now + Duration::from_millis(5)));
    assert_eq!(
        app.mouse_up_at(view.x + 2, start_y, now + Duration::from_millis(6)),
        None
    );
    assert!(!app.selection.active());

    // Closing the picker between the original press and release must not
    // revive the selection.
    assert_eq!(
        app.key_at(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            now + Duration::from_millis(7)
        ),
        None
    );
    assert!(app.modal.is_none());
    assert_eq!(
        app.mouse_up_at(x + 8, start_y + 1, now + Duration::from_millis(8)),
        None
    );

    // A fresh gesture copies only the intended visible line.
    let frame = screen_at(&mut app, 80, 20, now + Duration::from_millis(9));
    let (x, y) = text_position(&frame, "line 025");
    assert!(app.mouse_down_at(x, y, now + Duration::from_millis(10)));
    assert!(app.mouse_drag(x + 8, y, now + Duration::from_millis(11)));
    assert_eq!(
        app.mouse_up_at(x + 8, y, now + Duration::from_millis(12)),
        Some(Effect::Copy("line 025".into()))
    );
    assert!(app.selection.active() && !app.selection.dragging());

    // With a selection already active, the picker clears it and a stale
    // release cannot copy the highlighted line again.
    assert_eq!(
        app.key_at(
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
            now + Duration::from_millis(13)
        ),
        None
    );
    assert!(!app.selection.active());
    assert_eq!(
        app.mouse_up_at(x + 8, y, now + Duration::from_millis(14)),
        None
    );
    assert_eq!(
        app.key_at(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            now + Duration::from_millis(15)
        ),
        None
    );
    assert!(app.modal.is_none());

    // An approval arriving during a drag cancels it; the old release or
    // press cannot copy obscured text while the panel owns the screen.
    let frame = screen_at(&mut app, 80, 20, now + Duration::from_millis(16));
    let (x, y) = text_position(&frame, "line 024");
    let view = app.selection.view().unwrap();
    assert!(app.mouse_down_at(x, y, now + Duration::from_millis(17)));
    assert!(app.mouse_drag(x + 8, y, now + Duration::from_millis(18)));
    app.apply(Update::Approval(Approval {
        ticket: 1,
        tool: "fixture-write".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    assert!(!app.selection.active());
    assert!(app.approval_active());
    let panel = screen_at(&mut app, 80, 20, now + Duration::from_millis(19));
    assert!(panel.contains("Allow fixture-write?"), "{panel}");
    assert_eq!(
        app.mouse_up_at(x + 8, y, now + Duration::from_millis(20)),
        None
    );
    assert!(!app.mouse_down_at(view.x + 2, view.y + 2, now + Duration::from_millis(21)));
    assert_eq!(
        app.mouse_up_at(view.x + 2, view.y + 2, now + Duration::from_millis(22)),
        None
    );

    // The overlay closes before the original release: nothing revives.
    app.apply(Update::ApprovalSettled { ticket: 1 });
    assert!(!app.approval_active());
    assert_eq!(
        app.mouse_up_at(x + 8, y, now + Duration::from_millis(23)),
        None
    );
    assert!(!app.selection.active());
    assert_eq!(app.draft.text(), "keep this draft");

    // A selection already active is also cleared when an approval takes
    // focus; no stale release copies and no Enter/Esc leaks to the draft
    // or interrupt path.
    let frame = screen_at(&mut app, 80, 20, now + Duration::from_millis(24));
    let (x, y) = text_position(&frame, "line 026");
    assert!(app.mouse_down_at(x, y, now + Duration::from_millis(25)));
    assert!(app.mouse_drag(x + 8, y, now + Duration::from_millis(26)));
    assert_eq!(
        app.mouse_up_at(x + 8, y, now + Duration::from_millis(27)),
        Some(Effect::Copy("line 026".into()))
    );
    assert!(app.selection.active());
    app.apply(Update::Approval(Approval {
        ticket: 2,
        tool: "fixture-write".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    assert!(!app.selection.active());
    assert_eq!(
        app.mouse_up_at(x + 8, y, now + Duration::from_millis(28)),
        None
    );
    assert_eq!(
        app.key_at(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            now + Duration::from_millis(29)
        ),
        None
    );
    assert!(app.approval_active());
    assert_eq!(app.draft.text(), "keep this draft");
    app.apply(Update::ApprovalSettled { ticket: 2 });
    assert!(app.selection.view().is_some());
    assert!(!app.selection.active());
}

#[test]
fn selection_gesture_boundaries_hold_through_output_resize_and_cancel() {
    use crate::app::Effect;
    use crate::transport::Approval;
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(Update::Reply(many_line_reply(50)));
    let now = Instant::now();
    let frame = screen_at(&mut app, 80, 20, now);
    let (x, y) = text_position(&frame, "line 049");

    // Incoming output while a drag is held stays out of the copied
    // snapshot and does not move the held page.
    assert!(app.mouse_down_at(x, y, now));
    assert!(app.mouse_drag(x + 8, y, now + Duration::from_millis(1)));
    app.apply(Update::Reply("incoming output during gesture".into()));
    let held = screen_at(&mut app, 80, 20, now + Duration::from_millis(2));
    assert!(held.contains("line 049"), "{held}");
    assert!(!held.contains("incoming output during gesture"), "{held}");
    assert_eq!(
        app.mouse_up_at(x + 8, y, now + Duration::from_millis(3)),
        Some(Effect::Copy("line 049".into()))
    );
    assert_eq!(
        app.key_at(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            now + Duration::from_millis(4)
        ),
        None
    );
    let tail = screen_at(&mut app, 80, 20, now + Duration::from_millis(5));
    assert!(tail.contains("incoming output during gesture"), "{tail}");

    // Incoming output followed by an approval cancels the gesture without
    // copying; the release and scroll holds are gone and the new output
    // appears once the overlay settles.
    let frame = screen_at(&mut app, 80, 20, now + Duration::from_millis(6));
    let (x, y) = text_position(&frame, "incoming output during gesture");
    assert!(app.mouse_down_at(x, y, now + Duration::from_millis(7)));
    assert!(app.mouse_drag(x + 10, y, now + Duration::from_millis(8)));
    app.apply(Update::Reply("second incoming output".into()));
    app.apply(Update::Approval(Approval {
        ticket: 1,
        tool: "fixture-write".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    assert!(!app.selection.active());
    assert_eq!(
        app.mouse_up_at(x + 10, y, now + Duration::from_millis(9)),
        None
    );
    assert!(app.selection_deadline().is_none());
    app.apply(Update::ApprovalSettled { ticket: 1 });
    app.viewport.follow_tail();
    let settled = screen_at(&mut app, 80, 20, now + Duration::from_millis(10));
    assert!(settled.contains("second incoming output"), "{settled}");

    // An edge drag arms auto-scroll; approval cancellation releases both
    // the selection and its scroll hold.
    app.viewport.top(now + Duration::from_millis(11));
    let frame = screen_at(&mut app, 80, 20, now + Duration::from_millis(11) + GLIDE);
    let view = app.selection.view().unwrap();
    let (x, y) = text_position(&frame, "line 000");
    assert!(app.mouse_down_at(x, y, now + Duration::from_millis(12) + GLIDE));
    assert!(app.mouse_drag(
        x + 8,
        view.y + view.page as u16 - 1,
        now + Duration::from_millis(13) + GLIDE
    ));
    assert!(app.selection.dragging());
    assert!(app.selection_deadline().is_some());
    app.apply(Update::Approval(Approval {
        ticket: 2,
        tool: "fixture-write".into(),
        call: None,
        reason: None,
        child_session: None,
        arguments: None,
    }));
    assert!(!app.selection.active());
    assert!(app.selection_deadline().is_none());
    app.apply(Update::ApprovalSettled { ticket: 2 });
    app.viewport.follow_tail();
    let tail = screen_at(
        &mut app,
        80,
        20,
        now + Duration::from_millis(14) + GLIDE * 2,
    );
    assert!(tail.contains("second incoming output"), "{tail}");

    // A narrow resize cancels the drag coordinates and its release
    // cannot copy stale rows.
    let frame = screen_at(
        &mut app,
        80,
        20,
        now + Duration::from_millis(15) + GLIDE * 2,
    );
    let (x, y) = text_position(&frame, "second incoming output");
    assert!(app.mouse_down_at(x, y, now + Duration::from_millis(16) + GLIDE * 2));
    assert!(app.mouse_drag(x + 12, y, now + Duration::from_millis(17) + GLIDE * 2));
    let narrow = screen_at(
        &mut app,
        40,
        20,
        now + Duration::from_millis(18) + GLIDE * 2,
    );
    assert!(!app.selection.active());
    assert_eq!(
        app.mouse_up_at(x + 12, y, now + Duration::from_millis(19) + GLIDE * 2),
        None
    );
    assert!(narrow.contains("second incoming"), "{narrow}");
    assert_eq!(app.selection_deadline(), None);
}

#[test]
fn plan_review_keeps_deliberate_browsing_and_selection_across_narrow_resize() {
    use crate::app::Effect;
    let mut app = app();
    app.apply(Update::Running(true));
    app.apply(plan_review(format!("# Plan\n\n{}", many_line_reply(50))));
    let now = Instant::now();
    let mut at = now + Duration::from_millis(1);
    let frame = screen_at(&mut app, 80, 24, at);
    assert!(frame.contains("Harness asks"), "{frame}");
    assert!(
        frame.contains("Plan review") || frame.contains("Approve"),
        "{frame}"
    );

    // Deliberate wheel browsing stays inside the transcript while the
    // decision panel remains anchored.
    for _ in 0..60 {
        assert!(app.transcript_wheel(false, at));
        at += Duration::from_millis(1);
    }
    let top = screen_at(&mut app, 80, 24, at);
    assert!(top.contains("Harness asks"), "{top}");
    let (x, y) = text_position(&top, "line 000");

    // Selection and copy work during plan review, and the panel remains.
    assert!(app.mouse_down_at(x, y, at + Duration::from_millis(1)));
    assert!(app.mouse_drag(x + 8, y, at + Duration::from_millis(2)));
    assert_eq!(
        app.mouse_up_at(x + 8, y, at + Duration::from_millis(3)),
        Some(Effect::Copy("line 000".into()))
    );
    assert!(app.selection.active());
    assert_eq!(app.interactions.len(), 1);
    let copied = screen_at(&mut app, 80, 24, at + Duration::from_millis(4));
    assert!(copied.contains("Harness asks"), "{copied}");
    assert!(copied.contains("line 000"), "{copied}");

    // Incoming output does not dismiss the panel or snap deliberate
    // browsing back to the tail while the selection holds the page.
    app.apply(Update::Reply("incoming during plan review".into()));
    let held = screen_at(&mut app, 80, 24, at + Duration::from_millis(5));
    assert!(held.contains("Harness asks"), "{held}");
    assert!(held.contains("line 000"), "{held}");
    assert!(!held.contains("incoming during plan review"), "{held}");

    // A narrow resize cancels the selection coordinates but preserves the
    // panel and still allows a fresh deliberate selection.
    let narrow = screen_at(&mut app, 48, 24, at + Duration::from_millis(6));
    assert!(!app.selection.active());
    assert_eq!(app.interactions.len(), 1);
    assert!(narrow.contains("Plan ready"), "{narrow}");
    let (x, y) = text_position(&narrow, "line 000");
    assert!(app.mouse_down_at(x, y, at + Duration::from_millis(7)));
    assert!(app.mouse_drag(x + 8, y, at + Duration::from_millis(8)));
    assert_eq!(
        app.mouse_up_at(x + 8, y, at + Duration::from_millis(9)),
        Some(Effect::Copy("line 000".into()))
    );
    assert_eq!(app.interactions.len(), 1);
    assert!(app.transcript_wheel(true, at + Duration::from_millis(10)));
    assert_eq!(app.interactions.len(), 1);
}

#[test]
fn find_keeps_ownership_when_a_diff_budget_temporarily_hides_the_match() {
    use crate::transport::{AppliedDiffs, FileDiff};
    let mut app = app();
    app.apply(Update::TurnStarted);
    let old: String = (0..220)
        .map(|n| format!("old {n} {}\n", "x".repeat(68)))
        .collect();
    let mut output = String::new();
    for n in 0..1000 {
        if n == 50 {
            output.push_str("line 50 NEEDLE marker\n");
        } else {
            output.push_str(&format!("out {n}\n"));
        }
    }
    app.apply(Update::ToolCall {
        id: "e".into(),
        name: "edit".into(),
        arguments: r#"{"path":"a.rs"}"#.into(),
    });
    app.apply(Update::ToolResult {
        id: "e".into(),
        output,
        error: false,
        diffs: Some(AppliedDiffs {
            hunks: vec![FileDiff {
                path: "a.rs".into(),
                old: Some(old),
                new: String::new(),
            }],
            omitted: 0,
        }),
    });
    app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    type_keys(&mut app, "NEEDLE");
    let narrow = screen(&mut app, 50, 24);
    assert!(narrow.contains("1/1"), "{narrow}");
    let m = app.find.as_ref().unwrap().current_match().unwrap();
    assert!(
        app.transcript.find_row(&m).is_none(),
        "the diff consumes all 400 rows at this width"
    );
    assert!(
        app.viewport.find_owned(),
        "temporary invisibility must not release find ownership"
    );
    assert!(!narrow.contains("line 50 NEEDLE"), "{narrow}");

    // Widening lets the output fit again: find must regain the match.
    let wide = screen(&mut app, 100, 24);
    assert!(wide.contains("1/1"), "{wide}");
    let row = app.transcript.find_row(&m).expect("match is drawn again");
    let view = app.selection.view().unwrap();
    assert!(
        row >= view.top && row < view.top + view.page,
        "match row {row} outside {}..{}: {wide}",
        view.top,
        view.top + view.page
    );
    assert!(wide.contains("line 50 NEEDLE"), "{wide}");
    assert!(app.viewport.find_pinned(), "{wide}");

    // Narrowing again hides it without losing ownership; a second widen
    // still brings it back.
    let _ = screen(&mut app, 50, 24);
    assert!(app.transcript.find_row(&m).is_none());
    assert!(app.viewport.find_owned());
    let again = screen(&mut app, 100, 24);
    assert!(again.contains("line 50 NEEDLE"), "{again}");
}

#[test]
fn closing_find_restores_a_reading_position_inside_a_live_reply() {
    use crate::transport::Stream;
    let mut app = app();
    app.apply(Update::TurnStarted);
    app.apply(Update::Stream(Stream::Start));
    let reply: String = (0..90)
        .map(|n| format!("streaming paragraph {n} with wrapping words to fill rows"))
        .collect::<Vec<_>>()
        .join("\n\n");
    app.apply(Update::Stream(Stream::Text(reply)));
    let t0 = Instant::now();
    let _ = screen_at(&mut app, 60, 16, t0);
    for _ in 0..3 {
        app.key_at(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE), t0);
    }
    let before = screen_at(&mut app, 60, 16, t0 + GLIDE);
    let top = app.viewport.displayed_top();
    let view = app.selection.view().unwrap();
    assert!(!app.viewport.following_tail());
    assert!(
        top >= view.committed,
        "top {top} committed {}",
        view.committed
    );
    assert!(before.contains("streaming paragraph"), "{before}");

    let opened_at = t0 + 2 * GLIDE;
    app.key_at(
        KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
        opened_at,
    );
    let open = screen_at(&mut app, 60, 16, opened_at + GLIDE);
    assert!(open.contains("recent transcript"), "{open}");
    assert_eq!(app.viewport.displayed_top(), top);
    assert!(app.find.as_ref().unwrap().origin.live_anchor.is_some());

    let closed_at = opened_at + 2 * GLIDE;
    app.key_at(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), closed_at);
    let closed = screen_at(&mut app, 60, 16, closed_at + GLIDE);
    assert!(!closed.contains("recent transcript"), "{closed}");
    assert_eq!(
        app.viewport.displayed_top(),
        top,
        "Esc restores the live reading offset: {closed}"
    );
    assert_eq!(before, closed);
}

#[test]
fn a_thought_stays_in_view_below_many_edits_of_one_turn() {
    use crate::transport::Stream;
    let mut app = app();
    app.apply(Update::TurnStarted);
    app.apply(Update::Running(true));
    for n in 0..6 {
        app.apply(Update::ToolCall {
            id: n.to_string(),
            name: "edit".into(),
            arguments: r#"{"file_path":"a.rs"}"#.into(),
        });
        app.apply(Update::ToolResult {
            id: n.to_string(),
            output: "Edited".into(),
            error: false,
            diffs: Some(crate::transport::AppliedDiffs {
                hunks: vec![crate::transport::FileDiff {
                    path: "a.rs".into(),
                    old: Some(format!("old {n}")),
                    new: format!("new {n}"),
                }],
                omitted: 0,
            }),
        });
        app.apply(Update::Stream(Stream::Start));
        app.apply(Update::Stream(Stream::Reasoning(format!("thought {n}"))));
        let text = screen(&mut app, 70, 18);
        assert!(text.contains(&format!("⎿ ✻ thought {n}")), "{text}");
        assert!(text.contains(&format!("+ new {n}")), "{text}");
        app.apply(Update::Stream(Stream::Tool {
            index: 0,
            name: Some("edit".into()),
            bytes: 10,
        }));
        let text = screen(&mut app, 70, 18);
        assert!(text.contains("⎿ Preparing Edit… · 10 B"), "{text}");
        app.apply(Update::Stream(Stream::Clear));
    }
}

#[test]
fn a_call_prepared_after_visible_thinking_or_text_is_named_below_it() {
    use crate::transport::Stream;
    let mut app = folded_run_app();
    app.thinking = Thinking::Full;
    let prepare = || {
        Update::Stream(Stream::Tool {
            index: 1,
            name: Some("bash".into()),
            bytes: 10,
        })
    };
    app.apply(Update::Stream(Stream::Start));
    app.apply(Update::Stream(Stream::Reasoning("weigh it".into())));
    app.apply(prepare());
    let text = screen(&mut app, 60, 18);
    let at = |text: &str, needle: &str| text_position(text, needle).1;
    assert_eq!(
        at(&text, "  ⎿ Preparing Bash"),
        at(&text, "✻ weigh it") + 1,
        "{text}"
    );
    // Text ends the run, so the call it leads to starts another.
    app.apply(Update::Stream(Stream::Text("Running it.".into())));
    app.apply(Update::Stream(Stream::Tool {
        index: 2,
        name: Some("bash".into()),
        bytes: 10,
    }));
    let text = screen(&mut app, 60, 18);
    assert!(
        at(&text, "❯ Preparing Bash") > at(&text, "Running it."),
        "{text}"
    );
    assert!(!text.contains("⎿ Preparing"), "{text}");
}

#[test]
fn a_collapsed_thought_shows_what_is_being_written() {
    use crate::transport::Stream;
    for in_run in [false, true] {
        let mut app = if in_run { folded_run_app() } else { app() };
        app.apply(Update::Stream(Stream::Start));
        let mut before = String::new();
        // Every step is visible, on one row that never moves.
        let mut row = None;
        for delta in ["Look at the", " parser.", "\n\n", "Then its", " callers"] {
            app.apply(Update::Stream(Stream::Reasoning(delta.into())));
            let frame = screen(&mut app, 60, 16);
            assert_eq!(frame == before, delta.trim().is_empty(), "{frame}");
            let at = text_position(&frame, "✻");
            assert_eq!(*row.get_or_insert(at), at, "{frame}");
            before = frame;
        }
        assert!(before.contains("✻ Then its callers"), "{before}");
        // A line longer than the row continues on it, at a word.
        app.apply(Update::Stream(Stream::Reasoning(
            " and whoever else reads the tokens that it has returned today".into(),
        )));
        let frame = screen(&mut app, 60, 16);
        assert!(frame.contains("returned today"), "{frame}");
        assert!(!frame.contains("Then its callers"), "{frame}");
    }
}

#[test]
fn a_thought_shows_its_time_where_there_is_room() {
    use crate::transport::{Stream, Thought};
    let t0 = Instant::now();
    let at = |ms| t0 + Duration::from_millis(ms);
    for in_run in [false, true] {
        let mut app = if in_run { folded_run_app() } else { app() };
        app.apply_at(Update::Running(true), t0);
        app.apply_at(Update::Stream(Stream::Start), t0);
        app.apply_at(Update::Stream(Stream::Reasoning("one two".into())), t0);
        let frame = screen_at(&mut app, 80, 16, at(900));
        assert!(frame.contains("✻ one two"), "{frame}");
        // The frame that changes the seconds is asked for, and no text is.
        assert_eq!(next_second(&mut app, 80, 16, at(900)), Some(at(1000)));
        let frame = screen_at(&mut app, 80, 16, at(12_000));
        assert!(frame.contains("✻ Thinking 12s · one two"), "{frame}");
        // A call's arguments are not thinking.
        let tool = Stream::Tool {
            index: 1,
            name: Some("bash".into()),
            bytes: 3,
        };
        app.apply_at(Update::Stream(tool), at(12_500));
        assert_eq!(next_second(&mut app, 80, 16, at(13_000)), None);
        app.apply_at(Update::Stream(Stream::Clear), at(20_000));
        app.apply_at(
            Update::Reasoning(Thought {
                text: "one two\nthree".into(),
                elapsed: Some(Duration::from_millis(12_500)),
            }),
            at(20_000),
        );
        let frame = screen_at(&mut app, 80, 16, at(20_000));
        assert!(
            frame.contains("✻ Thought for 12s · one two"),
            "{in_run}: {frame}"
        );
        // Too narrow for both: the text wins.
        let frame = screen_at(&mut app, 40, 16, at(20_000));
        assert!(frame.contains("✻ one two"), "{in_run}: {frame}");
    }
}

#[test]
fn a_time_that_is_not_shown_asks_for_no_frames() {
    use crate::transport::Stream;
    let t0 = Instant::now();
    let at = |ms| t0 + Duration::from_millis(ms);
    for in_run in [false, true] {
        let mut app = if in_run { folded_run_app() } else { app() };
        app.apply_at(Update::Stream(Stream::Start), t0);
        app.apply_at(Update::Stream(Stream::Reasoning(" \n".into())), t0);
        assert_eq!(next_second(&mut app, 80, 16, at(900)), None);
        app.apply_at(Update::Stream(Stream::Reasoning("one".into())), t0);
        assert_eq!(next_second(&mut app, 80, 16, at(900)), Some(at(1000)));
        assert_eq!(next_second(&mut app, 40, 16, at(900)), None);
        // It is on the last row: a page one row shorter shows it at the tail
        // and not from the top.
        let committed = app.transcript.height(77, app.transcript_view());
        let rows = u16::try_from(committed + app.live_rows.lines.len()).unwrap();
        let next = |app: &mut App| next_second(app, 80, rows - 1, at(900));
        assert_eq!(next(&mut app), Some(at(1000)));
        app.viewport.set_smooth(false);
        app.viewport.top(at(900));
        assert_eq!(next(&mut app), None);
    }
}

#[test]
fn a_running_call_shows_its_time_without_the_wait_for_an_approval() {
    let t0 = Instant::now();
    let at = |secs| t0 + Duration::from_secs(secs);
    let mut app = running_call(t0);
    let shows = |app: &mut App, secs, text: &str| {
        let frame = screen_at(app, 60, 24, at(secs));
        assert!(frame.contains(text), "{secs}s: {frame}");
    };
    let bare = |app: &mut App, secs| {
        let frame = screen_at(app, 60, 24, at(secs));
        assert!(!frame.contains("make · "), "{frame}");
    };
    bare(&mut app, 0);
    shows(&mut app, 5, "⎿ make · 5s");
    app.apply_at(
        Update::Approval(crate::transport::Approval {
            ticket: 1,
            tool: "bash".into(),
            call: Some("1".into()),
            reason: None,
            child_session: None,
            arguments: None,
        }),
        at(6),
    );
    assert_eq!(next_second(&mut app, 60, 24, at(30)), None);
    app.apply_at(Update::ApprovalSettled { ticket: 1 }, at(60));
    shows(&mut app, 62, "⎿ make · 8s");
    // Finished: Harness's own record, also on the opened call.
    app.apply_at(
        Update::ToolResult {
            id: "1".into(),
            output: "ok".into(),
            error: false,
            diffs: None,
        },
        at(63),
    );
    app.apply_at(
        Update::ToolTook {
            id: "1".into(),
            elapsed: Duration::from_secs(9),
        },
        at(63),
    );
    shows(&mut app, 90, "⎿ ✓ make · 9s");
    assert_eq!(next_second(&mut app, 60, 24, at(90)), None);
    app.display = Display::Detailed;
    shows(&mut app, 90, "❯ Bash make · 9s");
}

#[test]
fn shell_mode_shows_the_command_and_its_output() {
    use crate::{
        shell::State,
        transcript::{Cell, Shell},
    };
    let mut app = App::new(Info::default());
    app.apply(Update::Ready);
    app.apply(Update::Bridge(true));
    app.whale_enabled = false;
    for ch in "!make".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let typing = screen(&mut app, 80, 24);
    assert!(
        typing.contains(" Shell ") && typing.contains("Enter run"),
        "{typing}"
    );
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let running = screen(&mut app, 80, 24);
    assert!(running.contains(" ! make"), "{running}");
    assert!(
        running.contains("⎿ running…") && running.contains("Esc stop"),
        "{running}"
    );
    let output: String = (1..=20).map(|line| format!("line {line}\n")).collect();
    let show = |app: &mut App, result: serde_json::Value| {
        app.transcript.clear();
        app.transcript.push(Cell::Shell(Shell {
            run: 1,
            command: "make".into(),
            state: State::finished(&result, &output),
        }));
        screen(app, 80, 40)
    };
    let passed = show(&mut app, serde_json::json!({"exitCode": 0}));
    assert!(
        passed.contains("⎿ line 1\n") && passed.contains("… 8 lines") && passed.contains("line 20"),
        "{passed}"
    );
    assert!(!passed.contains("exit code"), "{passed}");
    // A failure explains itself at the end.
    let failed = show(
        &mut app,
        serde_json::json!({"exitCode": 2, "unrecorded": true}),
    );
    assert!(failed.contains("⎿ … 8 earlier lines"), "{failed}");
    assert!(
        failed.contains("line 20") && failed.contains("exit code 2"),
        "{failed}"
    );
    assert!(failed.contains("the model will not see it"), "{failed}");
    // Ctrl+O shows all of it.
    app.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    let open = screen(&mut app, 80, 40);
    assert!(
        open.contains("line 1\n") && open.contains("line 20"),
        "{open}"
    );
}

#[test]
fn the_composer_is_red_only_in_shell_mode() {
    for id in ["tide", "ember", "paper", "contrast"] {
        crate::theme::with_test_palette(id, || {
            let mut app = App::new(Info::default());
            app.apply(Update::Ready);
            app.apply(Update::Bridge(true));
            let red = crate::theme::get().bad;
            // The colors of the box's corner and of its prompt marker.
            let colors = |app: &mut App| {
                let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
                terminal.draw(|frame| render(app, frame)).unwrap();
                let buffer = terminal.backend().buffer();
                ["╰", "›"].map(|symbol| {
                    let cell = buffer
                        .content()
                        .iter()
                        .rfind(|cell| cell.symbol() == symbol);
                    cell.unwrap().fg
                })
            };
            assert!(!colors(&mut app).contains(&red));
            app.key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
            assert_eq!(colors(&mut app), [red, red]);
            app.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
            assert!(!colors(&mut app).contains(&red));
        });
    }
}

#[test]
fn a_running_plugin_command_shows_how_to_stop_it() {
    let mut app = app();
    app.apply(Update::PluginCommands(vec![(
        "autotree".into(),
        String::new(),
    )]));
    for ch in "/autotree x".chars() {
        app.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let text = screen(&mut app, 100, 24);
    assert!(text.contains("Running") && text.contains(" stop"), "{text}");
    app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let text = screen(&mut app, 100, 24);
    assert!(
        text.contains("Stopping…") && !text.contains(" stop"),
        "{text}"
    );
}
