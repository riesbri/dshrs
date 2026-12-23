//! The shared look of floating dialogs: sized to their content, centered,
//! rounded, titled, with the key hints set into the bottom border and the
//! screen behind them dimmed so they read as a layer.
use crate::{theme, transcript::truncate};
use ratatui::{
    Frame,
    layout::{Margin, Rect},
    style::{Color, Modifier},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear},
};
use unicode_width::UnicodeWidthStr;

/// Narrowest dialog worth drawing; below this the screen is used as is.
pub const MIN_WIDTH: u16 = 44;

/// A `width` × `height` rect centered in `area`, a third of the way down.
pub fn place(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 3,
        width,
        height,
    )
}

/// A docked popup: the full width of `area` and at the bottom of it, directly
/// above the composer's rows.
pub fn dock(area: Rect, height: u16) -> Rect {
    let height = height.min(area.height);
    Rect::new(area.x, area.bottom() - height, area.width, height)
}

/// Width for content `wanted` columns wide (borders and padding included),
/// kept between [`MIN_WIDTH`] and `max` and within `area`.
pub fn fit_width(area: Rect, wanted: usize, max: u16) -> u16 {
    let wanted = u16::try_from(wanted + 4).unwrap_or(u16::MAX);
    wanted
        .clamp(MIN_WIDTH, max.max(MIN_WIDTH))
        .min(area.width.saturating_sub(2).max(1))
}

/// Recolors everything already drawn in a muted tone so the dialog stands
/// out. Palettes that avoid grey (high contrast) or color (plain) keep the
/// screen as it is.
pub fn backdrop(frame: &mut Frame) {
    let t = theme::get();
    if matches!(t.id, "plain" | "contrast") {
        return;
    }
    let area = frame.area();
    let buffer = frame.buffer_mut();
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &mut buffer[(x, y)];
            cell.set_fg(t.chrome);
            cell.set_bg(Color::Reset);
            cell.modifier.remove(Modifier::BOLD);
        }
    }
}

/// Clears `rect`, draws the frame and returns the padded inner area.
/// `counter` sits at the top right (for example `3/12`); `hint` is set
/// into the bottom border.
pub fn frame(
    frame: &mut Frame,
    rect: Rect,
    title: &str,
    counter: Option<&str>,
    hint: &str,
) -> Rect {
    let t = theme::get();
    frame.render_widget(Clear, rect);
    let room = usize::from(rect.width.saturating_sub(4));
    let title_width = title.trim().width() + 2;
    let counter = counter.filter(|counter| title_width + counter.width() + 2 <= room);
    let title_room = room.saturating_sub(counter.map_or(0, |counter| counter.width() + 2));
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(t.focus_border())
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                truncate(title.trim(), title_room.saturating_sub(2)),
                t.accent().add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
        ]));
    if let Some(counter) = counter {
        block = block.title(Line::styled(format!(" {counter} "), t.muted()).right_aligned());
    }
    let hint = hint_line(hint, room.saturating_sub(2));
    if !hint.spans.is_empty() {
        if rect.height > 1 {
            crate::mouse::hints(rect.x + 1, rect.bottom() - 1, rect.right() - 1, &hint);
        }
        block = block.title_bottom(hint);
    }
    let inner = block.inner(rect).inner(Margin::new(1, 0));
    crate::mouse::surface(inner);
    frame.render_widget(block, rect);
    inner
}

/// Styles `enter choose · esc close` as keys and actions, dropping trailing
/// parts that do not fit in `room`. Text that is not a key hint (a status
/// such as "Loading…") is shown muted as a whole.
///
/// When the line is too narrow for everything, close/cancel and filtering
/// parts are kept before ordinary actions: losing either would hide how to
/// leave a dialog or discover that a short list can be filtered.
pub fn hint_line(hint: &str, room: usize) -> Line<'static> {
    let parts: Vec<_> = hint
        .split(" · ")
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(HintPart::parse)
        .collect();
    if parts.is_empty() {
        return Line::default();
    }
    let (line, included) = render_hint(&parts, room);
    let missing_important = parts.iter().enumerate().any(|(index, part)| {
        (part.close || part.confirm || part.filter) && !included.contains(&index)
    });
    if !missing_important {
        return line;
    }
    // Keep close, confirm and filter hints first in their original order,
    // then the rest.
    let important =
        |index: &usize| parts[*index].close || parts[*index].confirm || parts[*index].filter;
    let order: Vec<_> =
        (0..parts.len())
            .filter(|index| parts[*index].close)
            .chain((0..parts.len()).filter(|index| parts[*index].confirm && !parts[*index].close))
            .chain((0..parts.len()).filter(|index| {
                parts[*index].filter && !parts[*index].close && !parts[*index].confirm
            }))
            .chain((0..parts.len()).filter(|index| !important(index)))
            .collect();
    let reordered: Vec<_> = order.iter().map(|index| parts[*index]).collect();
    let (line, included) = render_hint(&reordered, room);
    // What fits is shown in the order it was written, so keys do not trade
    // places as a terminal is resized.
    let mut kept: Vec<_> = included.iter().map(|index| order[*index]).collect();
    if kept.len() < 2 {
        return line;
    }
    kept.sort_unstable();
    let kept: Vec<_> = kept.into_iter().map(|index| parts[index]).collect();
    render_hint(&kept, room).0
}

#[derive(Clone, Copy)]
struct HintPart<'a> {
    text: &'a str,
    key: &'a str,
    action: &'a str,
    close: bool,
    confirm: bool,
    filter: bool,
}

impl<'a> HintPart<'a> {
    fn parse(text: &'a str) -> Self {
        let (key, action) = match text.split_once(' ') {
            Some((key, action)) if is_key(key) => (key, action),
            _ if is_key(text) => (text, ""),
            _ => ("", text),
        };
        let lower = text.to_ascii_lowercase();
        let key_has = |wanted: &str| key.split('/').any(|key| key.eq_ignore_ascii_case(wanted));
        // Ctrl+D is a bulk action in list pickers, not a close key.
        let close = key_has("esc") || key_has("q") || key_has("ctrl+c");
        let confirm = key_has("ctrl+s");
        Self {
            text,
            key,
            action,
            close,
            confirm,
            filter: lower.contains("filter") || lower.starts_with("type "),
        }
    }
}

fn render_hint(parts: &[HintPart], room: usize) -> (Line<'static>, Vec<usize>) {
    let t = theme::get();
    let mut spans = Vec::new();
    let mut included = Vec::new();
    let mut used = 2;
    for (index, part) in parts.iter().enumerate() {
        let width = part.text.width() + if spans.is_empty() { 0 } else { 3 };
        if used + width > room {
            if spans.is_empty() {
                let cut = truncate(part.text, room.saturating_sub(2));
                if !cut.is_empty() {
                    spans.push(Span::styled(cut, t.muted()));
                    included.push(index);
                }
            }
            break;
        }
        if !spans.is_empty() {
            spans.push(Span::styled(" · ", t.chrome()));
        }
        if !part.key.is_empty() {
            // Popups name keys in lower case, however the hint was written.
            spans.push(Span::styled(part.key.to_lowercase(), t.accent()));
        }
        if !part.action.is_empty() {
            let gap = if part.key.is_empty() { "" } else { " " };
            spans.push(Span::styled(format!("{gap}{}", part.action), t.muted()));
        }
        used += width;
        included.push(index);
    }
    if spans.is_empty() {
        return (Line::default(), included);
    }
    spans.insert(0, Span::raw(" "));
    spans.push(Span::raw(" "));
    (Line::from(spans), included)
}

/// Whether `token` names keys, such as `enter`, `↑↓`, `ctrl+c` or `esc/ctrl+c`.
pub fn is_key(token: &str) -> bool {
    token.split('/').all(|key| {
        let key = key.to_ascii_lowercase();
        matches!(
            key.as_str(),
            "enter"
                | "esc"
                | "tab"
                | "space"
                | "↑↓"
                | "←→"
                | "pgup"
                | "pgdn"
                | "home"
                | "end"
                | "["
                | "]"
                | "l"
                | "k"
                | "?"
        ) || key.starts_with("ctrl+")
            || key.starts_with("shift+")
            || key.starts_with("alt+")
            || (key.starts_with('f') && key.len() <= 3 && key[1..].parse::<u8>().is_ok())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: &Line) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn hints_style_keys_and_keep_plain_status_text() {
        theme::with_test_palette("tide", || {
            let t = theme::get();
            let line = hint_line("enter choose · esc/ctrl+c restore", 80);
            assert_eq!(text(&line), " enter choose · esc/ctrl+c restore ");
            assert_eq!(line.spans[1].style, t.accent());
            assert_eq!(line.spans[2].style, t.muted());
            let status = hint_line("Loading models from Harness…", 80);
            assert_eq!(text(&status), " Loading models from Harness… ");
            assert!(status.spans.iter().all(|span| span.style != t.accent()));
        });
    }

    #[test]
    fn hints_drop_parts_that_do_not_fit() {
        let line = hint_line("enter choose · esc close · ctrl+r refresh", 26);
        assert_eq!(text(&line), " enter choose · esc close ");
        assert!(hint_line("", 40).spans.is_empty());
    }

    #[test]
    fn narrow_hints_keep_close_and_filter() {
        let line = hint_line("enter choose · esc close · type to filter", 30);
        let shown = text(&line);
        assert!(shown.contains("esc close"), "{shown}");
        assert!(shown.contains("type to filter"), "{shown}");
        assert!(!shown.contains("enter choose"), "{shown}");

        // Everything but the extra shortcut fits: the order stays.
        let line = hint_line(
            "enter choose · esc close · ctrl+o detail · type to filter",
            46,
        );
        assert_eq!(text(&line), " enter choose · esc close · type to filter ");

        let line = hint_line("enter choose · esc close", 12);
        assert!(text(&line).contains("esc"), "{line:?}");
        let line = hint_line("↑↓ preview · enter keep · esc/ctrl+c restore", 20);
        assert!(text(&line).contains("esc/ctrl+c"), "{line:?}");
    }

    #[test]
    fn narrow_hints_keep_close_and_confirm_and_ctrl_d_is_not_close() {
        let line = hint_line(
            "enter toggle · ctrl+d all · ctrl+s confirm · esc cancel",
            36,
        );
        let shown = text(&line);
        assert!(shown.contains("esc cancel"), "{shown}");
        assert!(shown.contains("ctrl+s confirm"), "{shown}");
        assert!(!shown.contains("ctrl+d"), "{shown}");

        let wide = hint_line(
            "enter toggle · ctrl+d all · ctrl+s confirm · esc cancel",
            80,
        );
        let shown = text(&wide);
        for part in ["enter toggle", "ctrl+d all", "ctrl+s confirm", "esc cancel"] {
            assert!(shown.contains(part), "missing {part:?} in {shown:?}");
        }
    }

    #[test]
    fn confirm_priority_keeps_the_full_order_and_narrow_escape_and_save() {
        let line = hint_line("enter choose · ctrl+s save · esc close", 80);
        assert_eq!(
            text(&line),
            " enter choose · ctrl+s save · esc close ",
            "a hint that fits keeps its authored order"
        );
        let narrow = hint_line("enter choose · ctrl+s save · esc close", 26);
        let shown = text(&narrow);
        assert!(shown.contains("esc close"), "{shown}");
        assert!(shown.contains("ctrl+s save"), "{shown}");
        assert!(!shown.contains("enter choose"), "{shown}");
    }

    #[test]
    fn tiny_frames_stay_inside_their_rect() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(20, 8)).unwrap();
        for width in 1..=12 {
            for height in 1..=5 {
                terminal
                    .draw(|f| {
                        let rect = Rect::new(0, 0, width, height);
                        let inner =
                            frame(f, rect, "Title", Some("1/9"), "enter choose · esc close");
                        assert!(inner.right() <= rect.right(), "{width}x{height} {inner:?}");
                        assert!(
                            inner.bottom() <= rect.bottom(),
                            "{width}x{height} {inner:?}"
                        );
                    })
                    .unwrap();
            }
        }
    }

    #[test]
    fn counter_fits_remaining_title_space_at_narrow_widths() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(28, 6)).unwrap();
        terminal
            .draw(|f| {
                frame(
                    f,
                    Rect::new(0, 0, 28, 6),
                    "Context",
                    Some("1-8/17"),
                    "esc close · ↑↓ scroll",
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let top: String = (0..28).map(|x| buffer[(x, 0)].symbol()).collect();
        assert!(top.contains("Context"), "{top}");
        assert!(top.contains("1-8/17"), "counter was suppressed: {top}");
    }

    #[test]
    fn width_fits_content_within_bounds() {
        let area = Rect::new(0, 0, 120, 40);
        assert_eq!(fit_width(area, 10, 96), MIN_WIDTH);
        assert_eq!(fit_width(area, 60, 96), 64);
        assert_eq!(fit_width(area, 200, 96), 96);
        assert_eq!(fit_width(Rect::new(0, 0, 30, 10), 60, 96), 28);
    }
}
