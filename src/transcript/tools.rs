//! Renders one tool call: header, arguments, output, applied diff and find excerpts.

use super::{
    FindField, Hint, Hit, Kind, Level, NameSegment, Presentation, Pulse, RenderedContent, Toggle,
    Tool, ToolFacts, cut_to_columns, display_name_mapped, fit_line, kind, locate_line_range,
    locate_source_line, name_highlight, preview_row, push_lines_budgeted, result_lines,
    row_has_highlight, search::TARGET_KEYS, summary_rows, take_prefix_width, tool_target_text,
    truncate, window_text,
};
use crate::{
    diff::{Applied, Mark, line_count},
    highlight, theme,
    wrap::RowCopy,
};
use ratatui::{
    style::Modifier,
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// The longer preview of Detailed mode.
pub(super) const DETAILED_PREVIEW: usize = 8;

/// An expanded call lays out at most this many output rows. The bound is on
/// rendered (wrapped) rows, not source lines: one 40,000-character line of
/// minified JSON must not lay out a thousand rows on the UI thread.
pub(super) const TOOL_FULL: usize = 400;

/// An expanded call lays out at most this many rendered argument rows.
pub(super) const ARGUMENT_ROWS: usize = 24;

/// dshline's icons by call kind, so a glance separates reading from writing.
fn tool_icon(name: &str) -> &'static str {
    let name = name.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
    if name.starts_with("schedule_") {
        "❯"
    } else if has(&["delete", "remove", "rm"]) {
        "✕"
    } else if has(&["edit", "write", "replace", "patch", "create", "apply"]) {
        "◆"
    } else if has(&["grep", "glob", "search", "find", "list"]) {
        "⌕"
    } else if has(&["fetch", "web", "http", "download", "browse"]) {
        "↓"
    } else if has(&["move", "rename"]) {
        "→"
    } else if has(&["read", "view", "cat", "open"]) {
        "◇"
    } else if has(&["agent", "task", "subagent"]) {
        "◈"
    } else if has(&["plan"]) {
        "▤"
    } else {
        "❯"
    }
}

/// Collapse text when an expanded diff used every output row.
fn diff_used_all_rows(lines: usize) -> String {
    format!(
        "▴ collapse · {} of output not shown: the diff used this call's {TOOL_FULL} rows · /diffs off shows it",
        line_count(lines)
    )
}

/// Collapse text for a bounded excerpt that drew `drawn` rows from `total`
/// output lines.
pub(super) fn matched_excerpt(drawn: usize, total: usize) -> String {
    format!(
        "▴ collapse · matched excerpt · {drawn} {} of {}",
        if drawn == 1 { "row" } else { "rows" },
        line_count(total)
    )
}

/// Pretty `key  value` rows for an expanded call's arguments.
fn argument_rows(arguments: &str) -> Vec<String> {
    let mut rows = Vec::new();
    match serde_json::from_str::<serde_json::Value>(arguments) {
        Ok(serde_json::Value::Object(object)) => {
            for (key, value) in object {
                let text = match value {
                    serde_json::Value::String(text) => text,
                    other => other.to_string(),
                };
                for (index, line) in text.split('\n').enumerate() {
                    rows.push(if index == 0 {
                        format!("{key}: {line}")
                    } else {
                        format!("  {line}")
                    });
                }
            }
        }
        Ok(serde_json::Value::Null) => {}
        Ok(other) => rows.push(other.to_string()),
        Err(_) => rows.extend(arguments.lines().map(str::to_owned)),
    }
    rows
}

/// Width of the `  ⎿ ` gutter in front of a call's result.
pub(super) const RESULT_GUTTER: usize = 4;

/// Rows of one expanded output shown without find; bounded by rendered rows.
fn push_result_find_rows(
    content: &mut RenderedContent,
    rows: &[&str],
    style: ratatui::style::Style,
    width: usize,
    indent: usize,
    mut budget: usize,
    find: Option<(usize, usize, usize)>,
) -> (bool, Option<usize>, bool) {
    let t = theme::get();
    let pad = " ".repeat(indent);
    let room = width.saturating_sub(indent + RESULT_GUTTER).max(1);
    let rest = Span::styled(format!("{pad}    "), t.muted());
    let mut first = Some(Span::styled(format!("{pad}  ⎿ "), t.muted()));
    let mut find_row = None;
    let mut reached = find.is_none();
    for (index, line) in rows.iter().enumerate() {
        if budget == 0 {
            return (true, find_row, reached);
        }
        let columns = room.saturating_mul(budget);
        let mut used = 0usize;
        let mut end = line.len();
        for (at, grapheme) in line.grapheme_indices(true) {
            used += if grapheme == "\t" {
                4
            } else {
                grapheme.width()
            };
            if used > columns {
                end = at;
                break;
            }
        }
        let is_match = find.is_some_and(|(line_index, ..)| line_index == index);
        let mut local_hl = None;
        let mut shown = line[..end].replace('\t', "    ");
        if is_match
            && let Some((_, start, finish)) = find
            && start < end
            && finish <= end
        {
            let (expanded, mapped) = highlight::expand_tabs(&line[..end], Some(start..finish));
            shown = expanded;
            local_hl = mapped;
        }
        let highlighted = local_hl.is_some();
        let spans = match local_hl {
            Some(range) => highlight::spans(vec![Span::styled(shown, style)], range),
            None => vec![Span::styled(shown, style)],
        };
        let lead = first
            .take()
            .unwrap_or_else(|| Span::styled(format!("{pad}    "), t.muted()));
        let (wrapped, more) = crate::wrap::wrap_rows_limited(
            &spans,
            width,
            std::slice::from_ref(&lead),
            std::slice::from_ref(&rest),
            budget,
        );
        let before = content.lines.len();
        let local_row = wrapped.iter().position(|row| row_has_highlight(&row.line));
        if local_row.is_some() && find_row.is_none() {
            find_row = Some(before + local_row.unwrap_or(0));
        }
        if is_match {
            reached = local_row.is_some() && highlighted;
        }
        let count = wrapped.len();
        let cut_here = more || end < line.len();
        content.push_wrapped(wrapped);
        budget = budget.saturating_sub(count);
        if cut_here {
            return (true, find_row, reached);
        }
    }
    (false, find_row, reached)
}

/// A bounded excerpt around a result match past the inline row cap. Context
/// lines are capped at two rows each and the match line at sixteen, with the
/// long-line window centred on the occurrence so the highlight is drawn.
fn push_result_excerpt(
    content: &mut RenderedContent,
    rows: &[&str],
    style: ratatui::style::Style,
    width: usize,
    indent: usize,
    find: (usize, usize, usize),
    budget: usize,
) -> Option<usize> {
    let (match_line, local_start, local_end) = find;
    let local = (local_start, local_end);
    let t = theme::get();
    let pad = " ".repeat(indent);
    let room = width.saturating_sub(indent + RESULT_GUTTER).max(1);
    let rest = Span::styled(format!("{pad}    "), t.muted());
    let mut first = Some(Span::styled(format!("{pad}  ⎿ "), t.muted()));
    let budget = budget.min(24);
    if budget == 0 {
        return None;
    }
    let window_start = match_line.saturating_sub(3);
    let window_end = (match_line + 4).min(rows.len());
    // Notices take rows from the same budget; keep one row for the match.
    let notices = budget >= 3;
    let prefix = notices && window_start > 0;
    let suffix = notices && window_end < rows.len();
    let mut remaining = budget - usize::from(prefix) - usize::from(suffix);
    if prefix {
        content.push_hidden(Line::from(vec![
            Span::styled(format!("{pad}  ┆ "), t.muted()),
            Span::styled(
                truncate(&format!("… {} earlier lines", window_start), room),
                t.muted(),
            ),
        ]));
    }
    let mut find_row = None;
    let mut match_done = false;
    for (index, row) in rows.iter().enumerate().take(window_end).skip(window_start) {
        if remaining == 0 {
            break;
        }
        let is_match = index == match_line;
        // Do not let context before the match consume the last row.
        let reserve = usize::from(!is_match && !match_done);
        let max_rows = if is_match {
            remaining.min(16)
        } else {
            remaining.saturating_sub(reserve).min(2)
        };
        if max_rows == 0 {
            continue;
        }
        // The matched line is windowed to one row so the exact occurrence can
        // never be split across a wrapped row boundary; context lines keep up
        // to two rows.
        let columns = if is_match {
            room
        } else {
            room.saturating_mul(max_rows)
        };
        let (shown, local_hl) = if is_match {
            window_text(row, columns, Some(local))
        } else {
            window_text(row, columns, None)
        };
        let spans = match local_hl {
            Some(range) => highlight::spans(vec![Span::styled(shown, style)], range),
            None => vec![Span::styled(shown, style)],
        };
        let lead = first.take().unwrap_or_else(|| rest.clone());
        let (wrapped, _more) = crate::wrap::wrap_rows_limited(
            &spans,
            width,
            std::slice::from_ref(&lead),
            std::slice::from_ref(&rest),
            max_rows,
        );
        let before = content.lines.len();
        if is_match
            && find_row.is_none()
            && let Some(row) = wrapped.iter().position(|row| row_has_highlight(&row.line))
        {
            find_row = Some(before + row);
        }
        if is_match {
            match_done = true;
        }
        remaining = remaining.saturating_sub(wrapped.len());
        content.push_wrapped(wrapped);
    }
    if suffix {
        content.push_hidden(Line::from(vec![
            Span::styled(format!("{pad}  ┆ "), t.muted()),
            Span::styled(
                truncate(&format!("… {} more lines", rows.len() - window_end), room),
                t.muted(),
            ),
        ]));
    }
    find_row
}

pub(super) fn render_tool(
    tool: &Tool,
    facts: Option<&ToolFacts>,
    width: usize,
    presentation: &Presentation,
) -> RenderedContent {
    let t = theme::get();
    let mut content = RenderedContent::new();
    if let Some(summary) = &presentation.heading {
        for (index, line) in summary_rows(summary, width).into_iter().enumerate() {
            let row = content.lines.len();
            if index == 0 && summary.live() && !line.spans.is_empty() {
                content.pulses.push(Pulse { row, span: 0 });
            }
            content.push_hidden(line);
            if index == 1 && matches!(summary.hint, Some(Hint::StreamingThought(_))) {
                // The thought marker expands the live stream; the rest of
                // the hint row still opens or folds the run.
                content.targets.push(Hit {
                    row,
                    cols: (4, 6),
                    toggle: Toggle::Stream,
                });
            }
            content.targets.push(Hit {
                row,
                cols: (0, usize::MAX),
                toggle: Toggle::Group,
            });
        }
    }
    let level = presentation.level;
    if level == Level::Hidden {
        return content;
    }
    let indent = presentation.indent;
    let pad = " ".repeat(indent);
    let icon_style = match (&tool.output, tool.error) {
        // Pulsed by the view while running (see `pulses`).
        (None, _) if presentation.pending => t.subdued(),
        (None, _) => t.muted(),
        (Some(_), false) => t.fg(t.good),
        (Some(_), true) => t.fg(t.bad),
    };
    let reveal = presentation.reveal;
    let rows: Vec<&str> = tool.output.as_deref().map(result_lines).unwrap_or_default();
    let (full_target, label, segments): (
        std::borrow::Cow<'_, str>,
        std::borrow::Cow<'_, str>,
        std::borrow::Cow<'_, [NameSegment]>,
    ) = match facts {
        Some(facts) => (
            std::borrow::Cow::Borrowed(facts.full_target.as_str()),
            std::borrow::Cow::Borrowed(facts.label.as_str()),
            std::borrow::Cow::Borrowed(facts.name_segments.as_slice()),
        ),
        None => {
            let (label, segments) = display_name_mapped(&tool.name);
            (
                std::borrow::Cow::Owned(tool_target_text(&tool.arguments)),
                std::borrow::Cow::Owned(label),
                std::borrow::Cow::Owned(segments),
            )
        }
    };
    let context_line = full_target.lines().next().unwrap_or_default();
    let name_reveal = reveal.filter(|m| m.field == FindField::ToolName);
    let (name, name_range) = match name_reveal {
        Some(m) => {
            if let Some(range) = name_highlight(&segments, m.start, m.end) {
                (label.to_string(), Some(range.0..range.1))
            } else {
                // The matched canonical characters have no direct rendered
                // glyph (for example a dropped leading separator): show the
                // raw canonical name windowed around the exact match.
                let raw = tool.name.clone();
                let room = width.saturating_sub(indent + 8).max(1);
                let (shown, mapped) = window_text(&raw, room, Some((m.start, m.end)));
                (shown, mapped)
            }
        }
        None => (label.to_string(), None),
    };
    let room = width.saturating_sub(indent + name.width() + 3);
    let target_reveal = reveal.filter(|m| m.field == FindField::ToolTarget);
    let (context, context_hl) = match target_reveal {
        Some(m) => match locate_source_line(&full_target, m.start, m.end) {
            Some((line, start, end)) => window_text(line, room, Some((start, end))),
            None => window_text(&full_target, room, Some((m.start, m.end))),
        },
        None => (truncate(context_line, room), None),
    };
    let mut head = Vec::with_capacity(4);
    if indent > 0 {
        head.push(Span::raw(pad.clone()));
    }
    head.push(Span::styled(
        format!("{} ", tool_icon(&tool.name)),
        icon_style,
    ));
    highlight::push(
        &mut head,
        &name,
        t.text().add_modifier(Modifier::BOLD),
        name_range,
    );
    if !context.is_empty() {
        head.push(Span::styled(" ", t.subdued()));
        highlight::push(&mut head, &context, t.subdued(), context_hl);
    }
    let header = content.lines.len();
    let icon = usize::from(indent > 0);
    let head = fit_line(head, width);
    if tool.output.is_none() && presentation.pending && head.len() > icon {
        content.pulses.push(Pulse {
            row: header,
            span: icon,
        });
    }
    content.lines.push(Line::from(head));
    content.copy.push(RowCopy::text(
        if context.is_empty() {
            name
        } else {
            format!("{name} {context}")
        },
        indent + 2,
    ));
    if reveal.is_some_and(|m| matches!(m.field, FindField::ToolName | FindField::ToolTarget)) {
        content.find_row = Some(header);
    }
    // The icon column carries no copy text: clicking it never starts a copy.
    content.targets.push(Hit {
        row: header,
        cols: (0, indent + 2),
        toggle: Toggle::Expand,
    });
    // An applied diff replaces the output preview; expanded, it follows the
    // arguments and precedes the raw output, sharing one row budget with it.
    let diff = tool.diff.as_ref().filter(|_| presentation.diff);
    if let Some(diff) = diff
        && level != Level::Full
    {
        diff_rows(&mut content, diff, width, indent, DIFF_ROWS, false);
        return content;
    }
    let gutter = |mark: &str| Span::styled(format!("{pad}  {mark} "), t.muted());
    let room = width.saturating_sub(indent + RESULT_GUTTER);
    let status = |content: &mut RenderedContent, mark: &str, text: &str, style, toggle: bool| {
        content.push_status(indent, width, mark, text, style, toggle);
    };
    // A row of real output: copyable, so only its gutter toggles.
    let output_row =
        |content: &mut RenderedContent, mark: &str, text: &str, style, suffix: &str| {
            let row = content.lines.len();
            let text = truncate(&preview_row(text, room).replace('\t', "    "), room);
            let mut spans = vec![gutter(mark), Span::styled(text.clone(), style)];
            let rest = room.saturating_sub(text.width());
            if !suffix.is_empty() && rest > 0 {
                spans.push(Span::styled(truncate(suffix, rest), t.muted()));
            }
            content.lines.push(Line::from(spans));
            content
                .copy
                .push(RowCopy::text(text, indent + RESULT_GUTTER));
            content.expand_target(row, (0, indent + RESULT_GUTTER));
        };
    if level == Level::Full {
        let cut = push_lines_budgeted(
            &mut content,
            argument_rows(&tool.arguments),
            t.muted(),
            width,
            gutter("┆"),
            gutter("┆"),
            ARGUMENT_ROWS,
        );
        if cut {
            status(
                &mut content,
                "┆",
                &format!("… arguments truncated at {ARGUMENT_ROWS} rows"),
                t.muted(),
                false,
            );
        }
    }
    let output_budget = match diff {
        Some(diff) => TOOL_FULL.saturating_sub(diff_rows(
            &mut content,
            diff,
            width,
            indent,
            TOOL_FULL,
            true,
        )),
        None => TOOL_FULL,
    };
    if tool.output.is_none() {
        status(
            &mut content,
            "⎿",
            if presentation.pending {
                "running…"
            } else {
                "no result recorded"
            },
            t.muted().add_modifier(Modifier::ITALIC),
            false,
        );
        return content;
    }
    let style = if tool.error { t.fg(t.bad) } else { t.subdued() };
    let first = rows.iter().position(|row| !row.trim().is_empty());
    match level {
        Level::Hidden => {}
        Level::Line => match first {
            None => status(&mut content, "⎿", "no output", t.muted(), false),
            Some(_) if !tool.error && kind(&tool.name) == Kind::Read => status(
                &mut content,
                "⎿",
                &format!("Read {}", line_count(rows.len())),
                t.muted(),
                true,
            ),
            Some(index) => {
                let more = if rows.len() > 1 {
                    format!(" · {}", line_count(rows.len()))
                } else {
                    String::new()
                };
                output_row(&mut content, "⎿", rows[index], style, &more);
            }
        },
        Level::Preview(limit) => {
            if first.is_none() {
                status(&mut content, "⎿", "no output", t.muted(), false);
                return content;
            }
            for (index, row) in rows.iter().take(limit).enumerate() {
                output_row(
                    &mut content,
                    if index == 0 { "⎿" } else { " " },
                    row,
                    style,
                    "",
                );
            }
            if rows.len() > limit {
                status(
                    &mut content,
                    " ",
                    &format!("… +{} · click to expand", line_count(rows.len() - limit)),
                    t.muted(),
                    true,
                );
            }
        }
        Level::Full => {
            if first.is_none() {
                status(&mut content, "⎿", "no output", t.muted(), false);
            } else if let Some(reveal) = reveal.filter(|m| m.field == FindField::ToolResult)
                && let Some((match_line, start, end)) =
                    locate_line_range(&rows, reveal.start, reveal.end)
            {
                // The diff already took its share of the call's row budget;
                // everything the output renders, excerpt included, must fit
                // what is left of it.
                if output_budget == 0 {
                    status(
                        &mut content,
                        " ",
                        &diff_used_all_rows(rows.len()),
                        t.muted(),
                        true,
                    );
                    return content;
                }
                // A match far past the inline row cap (or beyond the columns a
                // single line can occupy inside it) can never be reached by the
                // full expansion: skip building that temp layout and go straight
                // to the bounded excerpt.
                let inline_columns = width
                    .saturating_sub(indent + RESULT_GUTTER)
                    .max(1)
                    .saturating_mul(output_budget);
                let inline_reachable = match_line < output_budget
                    && end <= take_prefix_width(rows[match_line], inline_columns);
                if inline_reachable {
                    let mut temp = RenderedContent::new();
                    let (cut, find_row, reached) = push_result_find_rows(
                        &mut temp,
                        &rows,
                        style,
                        width,
                        indent,
                        output_budget,
                        Some((match_line, start, end)),
                    );
                    if reached && find_row.is_some() {
                        let drawn = temp.lines.len();
                        let offset = content.lines.len();
                        content.lines.extend(temp.lines);
                        content.copy.extend(temp.copy);
                        content.find_row = find_row.map(|row| offset + row);
                        status(
                            &mut content,
                            " ",
                            &if cut {
                                format!(
                                    "▴ collapse · truncated at {drawn} rows of {}",
                                    line_count(rows.len())
                                )
                            } else {
                                format!("▴ collapse · {}", line_count(rows.len()))
                            },
                            t.muted(),
                            true,
                        );
                        return content;
                    }
                }
                let before = content.lines.len();
                let row = push_result_excerpt(
                    &mut content,
                    &rows,
                    style,
                    width,
                    indent,
                    (match_line, start, end),
                    24.min(output_budget),
                );
                if let Some(row) = row {
                    content.find_row = Some(row);
                }
                let drawn = content.lines.len() - before;
                status(
                    &mut content,
                    " ",
                    &if drawn == 0 {
                        diff_used_all_rows(rows.len())
                    } else {
                        matched_excerpt(drawn, rows.len())
                    },
                    t.muted(),
                    true,
                );
                return content;
            } else {
                let before = content.lines.len();
                let cut = push_lines_budgeted(
                    &mut content,
                    &rows,
                    style,
                    width,
                    gutter("⎿"),
                    gutter(" "),
                    output_budget,
                );
                // The rows actually drawn: a diff above takes its share of
                // the call's budget first.
                let drawn = content.lines.len() - before;
                status(
                    &mut content,
                    " ",
                    &if cut && drawn == 0 {
                        diff_used_all_rows(rows.len())
                    } else if cut {
                        format!(
                            "▴ collapse · truncated at {drawn} rows of {}",
                            line_count(rows.len())
                        )
                    } else {
                        format!("▴ collapse · {}", line_count(rows.len()))
                    },
                    t.muted(),
                    true,
                );
                return content;
            }
            status(&mut content, " ", "▴ collapse", t.muted(), true);
        }
    }
    content
}

/// Rendered rows a collapsed diff shows in all: its result row, its lines
/// and the `+N lines · click to expand` row.
pub(super) const DIFF_ROWS: usize = 20;

/// A call's applied diff, Claude Code style: a `⎿ Added 3 lines, removed 1
/// line` result row, then each hunk's lines (see `diff_lines`), then, when
/// they did not all fit, `… +N lines · click to expand` (collapsed) or a
/// truncation notice (expanded). At most `budget` rendered rows in all,
/// which this returns as used, so an expanded call's raw output gets what is
/// left of the same budget.
fn diff_rows(
    content: &mut RenderedContent,
    diff: &Applied,
    width: usize,
    indent: usize,
    budget: usize,
    expanded: bool,
) -> usize {
    let t = theme::get();
    let before = content.lines.len();
    content.push_status(indent, width, "⎿", &diff.summary(), t.subdued(), true);
    // Lay the lines out in what the result row leaves; if they do not all
    // fit, again with one row less, for the affordance.
    let (mut body, mut shown, cut) = diff_lines(diff, width, indent, budget.saturating_sub(1));
    if cut {
        (body, shown, _) = diff_lines(diff, width, indent, budget.saturating_sub(2));
    }
    content.append(body);
    if cut {
        let rest = line_count(diff.line_count().saturating_sub(shown));
        let text = if expanded {
            format!("… diff truncated at {TOOL_FULL} rows · +{rest}")
        } else {
            format!("… +{rest} · click to expand")
        };
        content.push_status(indent, width, " ", &text, t.muted(), !expanded);
    }
    content.lines.len() - before
}

/// A diff's hunks as at most `budget` rendered rows: each line with a
/// `-`/`+`/` ` marker that stays readable without colour; added and removed
/// lines are body text on the palette's tint (across the row) with a green
/// or red marker, or green or red text where the palette has no tint;
/// context is muted. Long lines wrap under their marker. A path row precedes
/// each file when the hunks touch several, and `⋮` separates hunks of one
/// file. Lines copy without their marker, like output rows without their
/// gutter, and the path row is copyable; `⋮` is hidden from copy. The gutter
/// and marker of a line toggle the call; its text does not. Returns the rows,
/// the diff lines shown in full, and whether anything was left out.
fn diff_lines(
    diff: &Applied,
    width: usize,
    indent: usize,
    mut budget: usize,
) -> (RenderedContent, usize, bool) {
    let t = theme::get();
    let mut content = RenderedContent::new();
    let room = width.saturating_sub(indent + RESULT_GUTTER);
    let gutter = indent + RESULT_GUTTER;
    let lead = " ".repeat(gutter);
    let several = diff.paths.len() > 1;
    let mut shown = 0;
    for (index, hunk) in diff.hunks.iter().enumerate() {
        let new_file = index == 0 || diff.hunks[index - 1].path != hunk.path;
        if (several && new_file) || !new_file {
            if budget == 0 {
                return (content, shown, true);
            }
            budget -= 1;
            if new_file {
                let path = truncate(&hunk.path, room);
                content.lines.push(Line::from(vec![
                    Span::raw(lead.clone()),
                    Span::styled(path.clone(), t.subdued().add_modifier(Modifier::BOLD)),
                ]));
                content.copy.push(RowCopy::text(path, gutter));
            } else {
                content.push_status(indent, width, " ", "⋮", t.muted(), false);
            }
        }
        for (mark, text) in &hunk.lines {
            if budget == 0 {
                return (content, shown, true);
            }
            let (line_style, marker_style) = match mark {
                Mark::Added => (t.diff_line(true), t.diff_marker(true)),
                Mark::Removed => (t.diff_line(false), t.diff_marker(false)),
                Mark::Context => (t.muted(), t.muted()),
            };
            let text_room = room.saturating_sub(2).max(1);
            let end = cut_to_columns(text, text_room.saturating_mul(budget));
            let first = [
                Span::raw(lead.clone()),
                Span::styled(format!("{} ", mark.symbol()), marker_style),
            ];
            let rest = [Span::raw(lead.clone()), Span::styled("  ", line_style)];
            let (rows, more) = crate::wrap::wrap_rows_limited(
                &[Span::styled(text[..end].replace('\t', "    "), line_style)],
                width,
                &first,
                &rest,
                budget,
            );
            budget -= rows.len();
            for mut row in rows {
                if line_style.bg.is_some() {
                    let fill = width.saturating_sub(row.line.width());
                    row.line
                        .spans
                        .push(Span::styled(" ".repeat(fill), line_style));
                }
                let index = content.lines.len();
                content.lines.push(row.line);
                content.copy.push(row.copy);
                // Gutter, marker and its space: none of it is copied.
                content.expand_target(index, (0, gutter + 2));
            }
            if more || end < text.len() {
                return (content, shown, true);
            }
            shown += 1;
        }
    }
    let cut = diff.unstored > 0;
    (content, shown, cut)
}

/// One line describing tool arguments: the first line of the full explicit
/// target text (the most telling field, else compact JSON).
pub(super) fn summarize(arguments: &str) -> String {
    tool_target_text(arguments)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// One part of a tool call as an approval shows it, in full and unescaped;
/// the presenter neutralizes control characters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallDetail {
    /// What the call acts on: the command, path, URL or query.
    Target(String),
    /// Text an edit takes out or puts in.
    Removed(String),
    Added(String),
    /// Any other argument, by name.
    Argument(String, String),
}

/// Splits a call's arguments for an approval. Nothing is dropped: an argument
/// this does not recognize is shown under its own name.
pub(super) fn call_details(arguments: &str) -> Vec<CallDetail> {
    let mut object = match serde_json::from_str(arguments) {
        Ok(serde_json::Value::Object(object)) => object,
        _ if arguments.trim().is_empty() => return Vec::new(),
        _ => return vec![CallDetail::Target(arguments.to_owned())],
    };
    let mut details = Vec::new();
    let mut take = |key: &str, part: fn(String) -> CallDetail| match object.remove(key) {
        Some(serde_json::Value::String(text)) => {
            details.push(part(text));
            true
        }
        Some(other) => {
            object.insert(key.to_owned(), other);
            false
        }
        None => false,
    };
    // The first target names the call; later ones are ordinary arguments.
    let _found = TARGET_KEYS
        .iter()
        .any(|key| *key != "description" && take(key, CallDetail::Target));
    for key in ["old_string", "old_str"] {
        take(key, CallDetail::Removed);
    }
    for key in ["new_string", "new_str", "content"] {
        take(key, CallDetail::Added);
    }
    details.extend(object.into_iter().map(|(key, value)| {
        let value = match value {
            serde_json::Value::String(text) => text,
            other => other.to_string(),
        };
        CallDetail::Argument(key, value)
    }));
    details
}
