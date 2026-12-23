use super::*;
use crate::transport::TodoStatus;
use ratatui::{Terminal, backend::TestBackend};

fn todo(text: &str, status: TodoStatus) -> Todo {
    Todo {
        text: text.into(),
        status,
    }
}

fn screen(panel: &mut Inspection, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            crate::theme::with_test_palette("tide", || {
                panel.render(frame, frame.area());
            });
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
        .collect()
}

/// Mirrors `view::render_at`: query the desired height, then render the
/// panel at the area the layout reserved.
fn draw_with_height_query(
    panel: &mut Inspection,
    terminal: &mut Terminal<TestBackend>,
    width: u16,
) -> Vec<String> {
    terminal
        .draw(|frame| {
            let height = panel.desired_height(width).min(frame.area().height);
            panel.render(frame, Rect::new(0, 0, width, height));
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    let area = buffer.area;
    (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buffer[(x, y)].symbol().to_owned())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

#[test]
fn scrolling_is_offered_only_when_there_is_more_to_see() {
    let todos = (0..6)
        .map(|index| todo(&format!("step {index}"), TodoStatus::Pending))
        .collect();
    let mut panel = Inspection::observed_todos(Some(todos));
    let all = screen(&mut panel, 60, 12).join("\n");
    assert!(!all.contains("scroll"), "{all}");
    assert!(all.contains("esc/ctrl+c close"), "{all}");
    let cut = screen(&mut panel, 60, 5).join("\n");
    assert!(cut.contains("↑↓ scroll · esc/ctrl+c close"), "{cut}");
}

#[test]
fn raw_inspection_text_is_sanitized_when_drawn() {
    let raw = "route provider/\u{202e}model\u{2028}\u{2029}\x1b\x07";
    let mut panel = Inspection::observed_todos(Some(vec![todo(raw, TodoStatus::Pending)]));
    let rows = screen(&mut panel, 80, MAX_HEIGHT);
    let text = rows.join("\n");
    assert!(
        !text
            .chars()
            .any(|ch| ch != '\n' && crate::display::is_terminal_control(ch)),
        "{text:#?}"
    );
    assert!(text.contains("route provider/"), "{text:#?}");
    assert!(text.contains('\u{fffd}'), "{text:#?}");

    panel.set_error(format!("boom {raw}"));
    let rows = screen(&mut panel, 80, MAX_HEIGHT);
    let text = rows.join("\n");
    assert!(
        !text
            .chars()
            .any(|ch| ch != '\n' && crate::display::is_terminal_control(ch)),
        "{text:#?}"
    );
    assert!(text.contains("boom"), "{text:#?}");

    panel.set_lines(vec![raw.into()]);
    let rows = screen(&mut panel, 80, MAX_HEIGHT);
    let text = rows.join("\n");
    assert!(
        !text
            .chars()
            .any(|ch| ch != '\n' && crate::display::is_terminal_control(ch)),
        "{text:#?}"
    );
    assert!(text.contains("provider/"), "{text:#?}");
    assert!(matches!(
        panel.state(),
        State::Lines(lines) if lines[0] == raw
    ));
}

#[test]
fn multiline_inspection_text_keeps_lines_without_replacement() {
    let mut panel = Inspection::observed_todos(None);
    panel.set_error("first line\nsecond line".into());
    let rows = screen(&mut panel, 80, MAX_HEIGHT);
    let text = rows.join("\n");
    assert!(text.contains("first line"), "{text:#?}");
    assert!(text.contains("second line"), "{text:#?}");
    assert!(!text.contains('\u{fffd}'), "{text:#?}");
}

#[test]
fn todos_keep_markers_count_and_bound_long_lists_with_scrolling() {
    let mut todos: Vec<_> = (0..20)
        .map(|index| {
            let status = match index {
                0 => TodoStatus::Done,
                1 => TodoStatus::Active,
                _ => TodoStatus::Pending,
            };
            todo(&format!("task-{index:02}"), status)
        })
        .collect();
    let mut panel = Inspection::observed_todos(Some(std::mem::take(&mut todos)));
    let rows = screen(&mut panel, 80, MAX_HEIGHT);
    let text = rows.join("\n");
    assert!(text.contains("Todos"), "{text}");
    assert!(text.contains("1/20"), "{text}");
    assert!(text.contains("✓ task-00"), "{text}");
    assert!(text.contains("▸ task-01"), "{text}");
    assert!(text.contains("○ task-02"), "{text}");
    assert!(text.contains("esc/ctrl+c close"), "{text}");
    assert!(!text.contains("task-19"), "{text}");
    assert_eq!(rows.len(), usize::from(MAX_HEIGHT));

    let before = panel.scroll;
    panel.scroll_by(-1);
    assert_eq!(panel.scroll, before);
    panel.scroll_by(SCROLL_STEP as isize);
    let scrolled = screen(&mut panel, 80, MAX_HEIGHT).join("\n");
    assert!(!scrolled.contains("task-00"), "{scrolled}");
    assert!(scrolled.contains("task-10"), "{scrolled}");

    panel.scroll_by(1000);
    let end = screen(&mut panel, 80, MAX_HEIGHT).join("\n");
    assert!(end.contains("task-19"), "{end}");
    assert!(end.contains("esc/ctrl+c close"), "{end}");
}

#[test]
fn narrow_and_short_panels_keep_the_close_hint() {
    let mut panel = Inspection::observed_todos(Some(vec![
        todo(
            "a long todo item that wraps across narrow widths",
            TodoStatus::Active,
        ),
        todo("second", TodoStatus::Pending),
    ]));
    for (width, height) in [(80, 12), (40, 6), (24, 5), (20, 4), (16, 3), (12, 2)] {
        let rows = screen(&mut panel, width, height);
        let text = rows.join("\n");
        assert!(
            text.contains("esc") || text.contains("ctrl+c"),
            "{width}x{height}: {text}"
        );
        assert!(
            !text.contains("second") || height >= 4,
            "{width}x{height}: {text}"
        );
    }
    // With one row available the compact fallback still carries the hint.
    let one = screen(&mut panel, 40, 1).join("\n");
    assert!(one.contains("esc/ctrl+c close"), "{one}");
}

#[test]
fn loading_empty_unavailable_and_error_are_distinct() {
    let mut loading = Inspection::loading(Kind::Todos, 1);
    let text = screen(&mut loading, 60, 3).join("\n");
    assert!(text.contains("Loading todos from Harness…"), "{text}");
    assert!(text.contains("esc/ctrl+c close"), "{text}");

    let mut panel = Inspection::loading(Kind::Todos, 1);
    panel.set_empty("Harness todo list is empty.".into());
    let empty = screen(&mut panel, 60, 3).join("\n");
    panel.set_unavailable("Harness todo projection unavailable.".into());
    let unavailable = screen(&mut panel, 60, 3).join("\n");
    panel.set_error("/todos: read failed".into());
    let error = screen(&mut panel, 60, 3).join("\n");
    assert!(empty.contains("Harness todo list is empty."), "{empty}");
    assert!(
        unavailable.contains("Harness todo projection unavailable."),
        "{unavailable}"
    );
    assert!(error.contains("/todos: read failed"), "{error}");
    assert_ne!(empty, unavailable);
    assert_ne!(unavailable, error);
}

#[test]
fn repeated_height_and_render_calls_reuse_cached_rows_and_render_a_bounded_window() {
    crate::theme::with_test_palette("tide", || {
        let todos: Vec<_> = (0..40)
            .map(|index| {
                todo(
                    &format!("task-{index:02} with a description that wraps at narrow widths"),
                    TodoStatus::Pending,
                )
            })
            .collect();
        let mut panel = Inspection::observed_todos(Some(todos));
        let width = 28;
        let mut terminal = Terminal::new(TestBackend::new(width, MAX_HEIGHT)).unwrap();
        let first = draw_with_height_query(&mut panel, &mut terminal, width);
        assert_eq!(panel.metrics.builds, 1);
        assert_eq!(panel.metrics.rendered_rows, usize::from(MAX_HEIGHT - 2));
        assert!(
            panel.metrics.wrapped_rows > 80,
            "narrow wrapping should produce many rows: {}",
            panel.metrics.wrapped_rows
        );
        assert!(first.iter().any(|line| line.contains("task-00")));
        assert!(!first.iter().any(|line| line.contains("task-39")));

        // Height queries alone reuse the cached presentation.
        let height = panel.desired_height(width);
        assert_eq!(panel.desired_height(width), height);
        assert_eq!(panel.metrics.builds, 1);

        // Repeated frames rebuild nothing and render only the visible rows.
        let wrapped = panel.metrics.wrapped_rows;
        let rendered = panel.metrics.rendered_rows;
        for _ in 0..8 {
            let _ = draw_with_height_query(&mut panel, &mut terminal, width);
        }
        assert_eq!(panel.metrics.builds, 1);
        assert_eq!(panel.metrics.wrapped_rows, wrapped);
        assert_eq!(
            panel.metrics.rendered_rows,
            rendered + usize::from(MAX_HEIGHT - 2) * 8
        );

        // Scrolling changes only which cached rows are shown.
        panel.scroll_end();
        let end = draw_with_height_query(&mut panel, &mut terminal, width);
        assert_eq!(panel.metrics.builds, 1);
        assert_eq!(panel.metrics.wrapped_rows, wrapped);
        assert_eq!(
            panel.metrics.rendered_rows,
            rendered + usize::from(MAX_HEIGHT - 2) * 9
        );
        assert!(end.iter().any(|line| line.contains("task-39")), "{end:?}");
    });
}

#[test]
fn presentation_cache_invalidates_on_state_width_and_theme_change() {
    crate::theme::with_test_palette("tide", || {
        let todos: Vec<_> = (0..30)
            .map(|index| todo(&format!("task-{index:02}"), TodoStatus::Pending))
            .collect();
        let mut panel = Inspection::observed_todos(Some(todos));
        let mut terminal = Terminal::new(TestBackend::new(60, MAX_HEIGHT)).unwrap();
        let _ = draw_with_height_query(&mut panel, &mut terminal, 60);
        assert_eq!(panel.metrics.builds, 1);
        let _ = draw_with_height_query(&mut panel, &mut terminal, 60);
        assert_eq!(panel.metrics.builds, 1);

        // Width changes rebuild once and are then reused.
        let wrapped = panel.metrics.wrapped_rows;
        let _ = draw_with_height_query(&mut panel, &mut terminal, 40);
        assert_eq!(panel.metrics.builds, 2);
        assert!(panel.metrics.wrapped_rows > wrapped);
        let narrow = panel.metrics.wrapped_rows;
        let _ = draw_with_height_query(&mut panel, &mut terminal, 40);
        assert_eq!(panel.metrics.builds, 2);
        assert_eq!(panel.metrics.wrapped_rows, narrow);

        // Every snapshot mutation invalidates once.
        panel.set_todos(vec![todo("replacement", TodoStatus::Active)], false);
        let _ = draw_with_height_query(&mut panel, &mut terminal, 40);
        assert_eq!(panel.metrics.builds, 3);
        let _ = draw_with_height_query(&mut panel, &mut terminal, 40);
        assert_eq!(panel.metrics.builds, 3);

        panel.set_lines(vec!["usage line".into()]);
        let _ = draw_with_height_query(&mut panel, &mut terminal, 40);
        assert_eq!(panel.metrics.builds, 4);

        panel.set_empty("empty".into());
        let _ = draw_with_height_query(&mut panel, &mut terminal, 40);
        assert_eq!(panel.metrics.builds, 5);

        panel.set_unavailable("unavailable".into());
        let _ = draw_with_height_query(&mut panel, &mut terminal, 40);
        assert_eq!(panel.metrics.builds, 6);

        panel.set_error("error".into());
        let _ = draw_with_height_query(&mut panel, &mut terminal, 40);
        assert_eq!(panel.metrics.builds, 7);
        let error = panel.metrics.wrapped_rows;
        let _ = draw_with_height_query(&mut panel, &mut terminal, 40);
        assert_eq!(panel.metrics.builds, 7);
        assert_eq!(panel.metrics.wrapped_rows, error);

        // Palette changes invalidate the styled rows once.
        assert!(crate::theme::set("ember"));
        let _ = draw_with_height_query(&mut panel, &mut terminal, 40);
        assert_eq!(panel.metrics.builds, 8);
        let ember = panel.metrics.wrapped_rows;
        let _ = draw_with_height_query(&mut panel, &mut terminal, 40);
        assert_eq!(panel.metrics.builds, 8);
        assert_eq!(panel.metrics.wrapped_rows, ember);
    });
}
