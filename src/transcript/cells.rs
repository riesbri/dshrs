//! Renders one committed cell: prompts, replies, reasoning, notices and subagents.

use super::{
    Cell, FindField, FindMatch, Hit, Info, Level, Presentation, RenderedContent, Thinking, Toggle,
    ToolFacts, preview_row, render_tool, row_has_highlight, shell::render_shell, thought_level,
    truncate, window_text,
};
use crate::{
    attachments, highlight, markdown,
    shell::State,
    stopwatch::whole_seconds,
    theme,
    transport::{SubagentOutcome, TodoStatus},
    wrap::{RowCopy, wrap_rows},
};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::time::Duration;
use unicode_width::UnicodeWidthStr;

/// Provisional (streaming) reasoning. It follows only its own setting — no
/// display mode expands it — or the user's click on its `✻` (`expanded`),
/// which carries over to the committed thought. `indent` puts it in place as
/// a member of a tool run.
pub fn reasoning_rows_indented(
    text: &str,
    width: usize,
    thinking: Thinking,
    expanded: bool,
    indent: usize,
) -> RenderedContent {
    thought_rows(
        "",
        text,
        width,
        thought_level(thinking, expanded),
        indent,
        expanded,
    )
}

/// Columns kept for a streaming thought's time, up to `Thinking 59m 59s · `,
/// so that its row breaks at the same words while the time grows. The text
/// follows the time directly, shifting as it gains a digit: padding the time
/// instead would leave a gap, widest before the first second.
const THINKING_TIME: usize = 19;

/// Whether a thought with `room` columns shows its time: in fewer, its text
/// needs them.
pub fn thought_shows_time(room: usize) -> bool {
    room >= 45
}

/// `Thought for 12s · ` before a thought with `room` columns, or nothing
/// without a whole second to show.
pub(super) fn thought_time(elapsed: Option<Duration>, room: usize) -> String {
    elapsed
        .filter(|_| thought_shows_time(room))
        .and_then(whole_seconds)
        .map(|time| format!("Thought for {time} · "))
        .unwrap_or_default()
}

/// The time and text columns of a thought streaming through one row with
/// `room` columns: `Thinking 12s · ` and what is left for its text.
pub fn streaming_thought_time(elapsed: Duration, room: usize) -> (String, usize) {
    if !thought_shows_time(room) {
        return (String::new(), room);
    }
    let time = whole_seconds(elapsed)
        .map(|time| format!("Thinking {time} · "))
        .unwrap_or_default();
    (time, room - THINKING_TIME)
}

/// The row a collapsed thought streams through: what the model is writing
/// now. Its `✻` opens the whole thought.
pub fn streaming_thought_row(
    time: &str,
    row: &str,
    width: usize,
    indent: usize,
) -> RenderedContent {
    let mut content = thought_rows(time, row, width, Level::Line, indent, false);
    if !content.lines.is_empty() {
        content.targets = vec![Hit {
            row: 0,
            cols: (0, indent + 2),
            toggle: Toggle::Expand,
        }];
    }
    content
}

/// Further lines of a thought shown in full: what `reasoning_rows_indented`
/// draws for them below its first.
pub fn more_reasoning_rows(text: &str, width: usize, indent: usize) -> RenderedContent {
    let style = theme::get().subdued().add_modifier(Modifier::ITALIC);
    let lead = [Span::raw(" ".repeat(indent + 2))];
    let mut content = RenderedContent::new();
    for row in text.split('\n') {
        content.push_wrapped(wrap_rows(
            &[Span::styled(row.to_owned(), style)],
            width,
            &lead,
            &lead,
        ));
    }
    content
}

/// One thought at `level`, indented by `indent` columns inside a tool run.
/// `time` is drawn before its text and is not part of it.
/// `expanded` marks a thought the user opened, which can be closed again.
fn thought_rows(
    time: &str,
    text: &str,
    width: usize,
    level: Level,
    indent: usize,
    expanded: bool,
) -> RenderedContent {
    let text = text.trim();
    if level == Level::Hidden || text.is_empty() {
        return RenderedContent::new();
    }
    let t = theme::get();
    let style = t.subdued().add_modifier(Modifier::ITALIC);
    let pad = " ".repeat(indent);
    let lead = [
        Span::raw(pad.clone()),
        Span::styled("✻ ", t.subdued()),
        Span::styled(time.to_owned(), t.muted()),
    ];
    let toggle = |row| Hit {
        row,
        cols: (0, indent + 2),
        toggle: Toggle::Expand,
    };
    if level == Level::Line {
        let mut lines = text.lines();
        let first = lines.next().unwrap_or_default();
        let more = lines.next().is_some();
        let summary = format!("{first}{}", if more { " …" } else { "" });
        let start = indent + 2 + time.width();
        let room = width.saturating_sub(start);
        let shown = truncate(&summary, room);
        let mut spans = Vec::with_capacity(4);
        if indent > 0 {
            spans.push(lead[0].clone());
        }
        spans.push(lead[1].clone());
        if !time.is_empty() {
            spans.push(lead[2].clone());
        }
        spans.push(Span::styled(shown.clone(), style));
        let clickable = more || shown != summary;
        return RenderedContent {
            lines: vec![Line::from(spans)],
            copy: vec![RowCopy::text(shown, start)],
            targets: clickable.then(|| toggle(0)).into_iter().collect(),
            find_row: None,
            pulses: Vec::new(),
        };
    }
    let first_lead = &lead[usize::from(indent == 0)..3 - usize::from(time.is_empty())];
    let (first, more) = match text.split_once('\n') {
        Some((first, more)) => (first, Some(more)),
        None => (text, None),
    };
    let mut content = RenderedContent::from_wrapped(wrap_rows(
        &[Span::styled(first.to_owned(), style)],
        width,
        first_lead,
        &[Span::raw(format!("{pad}  "))],
    ));
    if let Some(more) = more {
        content.append(more_reasoning_rows(more, width, indent));
    }
    if expanded {
        content.targets.push(toggle(0));
    }
    content
}

/// A pasted prompt larger than this is drawn as a short preview; Harness still
/// receives every byte. Without the bound one paste could lay out millions of
/// transcript rows on the UI thread.
pub(super) const USER_PREVIEW_BYTES: usize = 64 * 1024;

pub(super) const USER_PREVIEW_LINES: usize = 8;

impl Cell {
    /// Rough size of the text a render walks, to decide whether a layout is
    /// worth spreading across threads.
    pub(super) fn source_bytes(&self) -> usize {
        match self {
            Cell::User(text)
            | Cell::Told { text, .. }
            | Cell::Assistant(text)
            | Cell::Notice(text)
            | Cell::Error(text) => text.len(),
            Cell::Thinking(thought) => thought.text.len(),
            Cell::Tool(tool) => tool.arguments.len() + tool.output.as_ref().map_or(0, String::len),
            Cell::Shell(shell) => match &shell.state {
                State::Running(output) => output.len(),
                State::Done(done) => done.output.len(),
                State::Failed(_) => 0,
            },
            Cell::SubagentSettled { summary, .. } => summary.len(),
            Cell::Header(_) | Cell::Todos(_) | Cell::SubagentStarted { .. } => 0,
        }
    }

    pub(super) fn render(
        &self,
        width: usize,
        presentation: &Presentation,
        facts: Option<&ToolFacts>,
    ) -> RenderedContent {
        let mut content = self.render_own(width, presentation, facts);
        if presentation.live_line {
            content.push_hidden(Line::default());
        }
        content
    }

    fn render_own(
        &self,
        width: usize,
        presentation: &Presentation,
        facts: Option<&ToolFacts>,
    ) -> RenderedContent {
        let t = theme::get();
        // A member of a folded run (Focus folds a turn's interim replies).
        if presentation.level == Level::Hidden && !matches!(self, Cell::Tool(_)) {
            return RenderedContent::new();
        }
        match self {
            Cell::Header(info) => {
                let mut content = RenderedContent::new();
                for line in header(info, width) {
                    content.push_hidden(line);
                }
                content
            }
            Cell::User(text) => user_rows(text, None, width, presentation.reveal),
            Cell::Told { from, text } => user_rows(text, Some(from), width, presentation.reveal),
            Cell::Assistant(text) => {
                let reveal = presentation.reveal.filter(|m| m.field == FindField::Reply);
                let (lines, copy) = match reveal {
                    Some(m) => markdown::render_with_highlight(
                        text,
                        width,
                        &[Span::styled("● ", t.accent())],
                        &[Span::raw("  ")],
                        Some(m.start..m.end),
                    ),
                    None => markdown::render_with_copy(
                        text,
                        width,
                        &[Span::styled("● ", t.accent())],
                        &[Span::raw("  ")],
                    ),
                };
                let find_row = lines.iter().position(row_has_highlight);
                if let Some(m) = reveal
                    && find_row.is_none()
                {
                    // The match is in Markdown syntax (or a source construct
                    // with no rendered glyph): show an exact bounded source
                    // excerpt rather than silently landing on the first row.
                    let mut content = RenderedContent {
                        lines,
                        copy,
                        targets: Vec::new(),
                        find_row: None,
                        pulses: Vec::new(),
                    };
                    content.find_row =
                        push_reply_source_excerpt(&mut content, text, m.start, m.end, width);
                    return content;
                }
                RenderedContent {
                    lines,
                    copy,
                    find_row,
                    ..RenderedContent::default()
                }
            }
            Cell::Thinking(thought) => thought_rows(
                &thought_time(
                    thought.elapsed,
                    width.saturating_sub(presentation.indent + 2),
                ),
                &thought.text,
                width,
                presentation.level,
                presentation.indent,
                presentation.expanded,
            ),
            Cell::Tool(tool) => render_tool(tool, facts, width, presentation),
            Cell::Shell(shell) => {
                render_shell(shell, width, presentation.level, presentation.reveal)
            }
            Cell::Todos(todos) => {
                let done = todos
                    .iter()
                    .filter(|todo| todo.status == TodoStatus::Done)
                    .count();
                let mut content = RenderedContent::new();
                content.lines.push(Line::from(vec![
                    // Not ☰ (U+2630): Unicode 16 made trigrams wide, which desyncs
                    // terminals that follow it from our one-cell layout.
                    Span::styled("≡ ", t.tool()),
                    Span::styled("Todos", t.tool().add_modifier(Modifier::BOLD)),
                    Span::styled(format!("  {done}/{}", todos.len()), t.muted()),
                ]));
                content
                    .copy
                    .push(RowCopy::text(format!("Todos  {done}/{}", todos.len()), 2));
                for todo in todos {
                    let (mark, style) = match todo.status {
                        TodoStatus::Done => ("✓ ", t.fg(t.good).add_modifier(Modifier::DIM)),
                        TodoStatus::Active => ("▸ ", t.accent().add_modifier(Modifier::BOLD)),
                        TodoStatus::Pending => ("○ ", t.subdued()),
                    };
                    let text_style = match todo.status {
                        TodoStatus::Done => t.muted().add_modifier(Modifier::CROSSED_OUT),
                        TodoStatus::Active => t.text().add_modifier(Modifier::BOLD),
                        TodoStatus::Pending => t.subdued(),
                    };
                    content.push_wrapped(wrap_rows(
                        &[Span::styled(todo.text.clone(), text_style)],
                        width,
                        &[Span::styled("  │ ", t.chrome()), Span::styled(mark, style)],
                        &[Span::styled("  │   ", t.chrome())],
                    ));
                }
                content
            }
            Cell::Notice(text) => led_rows(
                text,
                t.subdued(),
                Span::styled("· ", t.muted()),
                false,
                width,
            ),
            Cell::SubagentStarted {
                name, label, model, ..
            } => subagent_started_rows(name, model.as_deref(), label.as_deref(), width),
            Cell::SubagentSettled { summary, outcome } => {
                subagent_settled_rows(summary, *outcome, width)
            }
            Cell::Error(text) => RenderedContent::from_wrapped(wrap_rows(
                &[Span::styled(text.clone(), t.fg(t.bad))],
                width,
                &[Span::styled("✕ ", t.fg(t.bad).add_modifier(Modifier::BOLD))],
                &[Span::raw("  ")],
            )),
        }
    }
}

/// `text` line by line after `lead`, with wrapped and later lines under a
/// gutter as wide as the lead. When `copy_lead`, the lead is part of the
/// first row's copied text. A row too narrow for the lead and one column of
/// text (widths 1–2 for a two-column lead) shows a single row: the lead and
/// the first line truncated to fit. Later lines are deliberately dropped
/// there; nothing readable fits.
fn led_rows(
    text: &str,
    style: Style,
    lead: Span<'static>,
    copy_lead: bool,
    width: usize,
) -> RenderedContent {
    let first_line = text.split('\n').next().unwrap_or_default();
    if width <= lead.width() {
        let shown = truncate(&format!("{}{first_line}", lead.content), width);
        let copied = if copy_lead {
            shown.clone()
        } else {
            String::new()
        };
        return RenderedContent {
            lines: vec![Line::from(Span::styled(shown, lead.style))],
            copy: vec![RowCopy::text(copied, 0)],
            targets: Vec::new(),
            find_row: None,
            pulses: Vec::new(),
        };
    }
    let gutter = Span::raw(" ".repeat(lead.width()));
    let mut content = RenderedContent::new();
    for (index, row) in text.split('\n').enumerate() {
        let first = if index == 0 { &lead } else { &gutter };
        let mut rows = wrap_rows(
            &[Span::styled(row.to_owned(), style)],
            width,
            std::slice::from_ref(first),
            std::slice::from_ref(&gutter),
        );
        if index == 0
            && copy_lead
            && let Some(row) = rows.first_mut()
        {
            row.copy.text.insert_str(0, &lead.content);
            row.copy.start = 0;
        }
        content.push_wrapped(rows);
    }
    content
}

/// Columns a label needs after its indent before it continues under the
/// name; with less, words would wrap a few characters at a time.
const LABEL_ROOM: usize = 20;

/// The hanging indent of narrow rows: the same two columns every other cell
/// uses after its mark.
const NARROW_GUTTER: usize = 2;

/// A subagent start: `◈ Subagent <name>` in bold accent (bold alone in
/// Plain), then ` · <model>` subdued and ` · <label>` in body text, each when
/// known. The heading never wraps: a name that does not fit is truncated with
/// `…`. What does not fit after it wraps under the name, or after a two-column gutter when that would
/// leave too little room. The heading is part of the copied text.
fn subagent_started_rows(
    name: &str,
    model: Option<&str>,
    label: Option<&str>,
    width: usize,
) -> RenderedContent {
    const PREFIX: &str = "◈ Subagent";
    let t = theme::get();
    let heading = t.accent().add_modifier(Modifier::BOLD);
    let full = if name.is_empty() {
        PREFIX.to_owned()
    } else {
        format!("{PREFIX} {name}")
    };
    let head = if width <= 2 {
        truncate("◈", width)
    } else {
        truncate(&full, width)
    };
    let under_name = PREFIX.width() + 1;
    let indent = if width >= under_name + LABEL_ROOM {
        under_name
    } else {
        NARROW_GUTTER.min(width.saturating_sub(1))
    };
    let gutter = [Span::raw(" ".repeat(indent))];
    let heading_row = |content: &mut RenderedContent| {
        content
            .lines
            .push(Line::from(Span::styled(head.clone(), heading)));
        content.copy.push(RowCopy::text(head.clone(), 0));
    };
    let mut content = RenderedContent::new();
    let mut facts = Vec::new();
    for (fact, style) in [(model, t.subdued()), (label, t.text())] {
        if let Some(fact) = fact {
            facts.push(Span::styled(" · ", t.muted()));
            facts.push(Span::styled(fact.to_owned(), style));
        }
    }
    let Some(first) = model.or(label) else {
        heading_row(&mut content);
        return content;
    };
    let first_word = first.split(' ').next().unwrap_or_default().width();
    if head == full && head.width() + 3 + first_word <= width {
        let mut rows = wrap_rows(
            &facts,
            width,
            &[Span::styled(head.clone(), heading)],
            &gutter,
        );
        if let Some(row) = rows.first_mut() {
            row.copy.text.insert_str(0, &head);
            row.copy.start = 0;
        }
        content.push_wrapped(rows);
    } else {
        heading_row(&mut content);
        content.push_wrapped(wrap_rows(&facts[1..], width, &gutter, &gutter));
    }
    content
}

/// A settled subagent: the same `◈`, bold and coloured by the outcome
/// Harness recorded (neutral when it recorded none), then its summary.
fn subagent_settled_rows(summary: &str, outcome: SubagentOutcome, width: usize) -> RenderedContent {
    let t = theme::get();
    let colour = match outcome {
        SubagentOutcome::Completed => t.fg(t.good),
        SubagentOutcome::Failed => t.fg(t.bad),
        SubagentOutcome::Stopped => t.fg(t.warn),
        SubagentOutcome::Unknown => t.subdued(),
    };
    let summary = if summary.trim().is_empty() {
        "Subagent settled."
    } else {
        summary
    };
    led_rows(
        summary,
        t.text(),
        Span::styled("◈ ", colour.add_modifier(Modifier::BOLD)),
        true,
        width,
    )
}

/// One prompt as transcript rows, under the name of the agent that wrote it if
/// it was not the user. Small prompts render in full; a very
/// large one shows its first few lines plus a size summary, so a deliberate
/// paste cannot stall the UI. The full text is still submitted to Harness.
fn user_rows(
    text: &str,
    from: Option<&str>,
    width: usize,
    reveal: Option<FindMatch>,
) -> RenderedContent {
    let t = theme::get();
    let (first_lead, lead) = match from {
        Some(_) => (
            Span::styled("│ ", t.chrome()),
            Span::styled("│ ", t.chrome()),
        ),
        None => (
            Span::styled("› ", t.accent().add_modifier(Modifier::BOLD)),
            Span::raw("  "),
        ),
    };
    let highlight = reveal
        .filter(|m| m.field == FindField::Prompt)
        .map(|m| (m.start, m.end));
    let preview = text.len() > USER_PREVIEW_BYTES;
    let mut content = RenderedContent::new();
    if let Some(from) = from {
        content.push_hidden(Line::from(vec![
            Span::styled(" From ", t.muted()),
            Span::styled(
                truncate(from, width.saturating_sub(6)),
                t.accent().patch(t.bold()),
            ),
        ]));
    }
    if preview && let Some(range) = highlight {
        let mut base = 0usize;
        let mut target = None;
        for (index, row) in text.split('\n').enumerate() {
            let end = base + row.len();
            if range.0 >= base && range.1 <= end {
                target = Some((index, range.0 - base, range.1 - base));
                break;
            }
            base = end + 1;
        }
        if let Some((target, local_start, local_end)) = target {
            let start_line = target.saturating_sub(3);
            let end_line = target.saturating_add(4);
            let room = width.saturating_sub(4);
            if start_line > 0 {
                content.push_hidden(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(
                        truncate(
                            &format!("… {start_line} earlier lines"),
                            width.saturating_sub(3),
                        ),
                        t.muted(),
                    ),
                ]));
            }
            let mut base = 0usize;
            let mut first = true;
            for (index, row) in text.split('\n').enumerate() {
                let row_base = base;
                base += row.len() + 1;
                let _ = row_base;
                if index < start_line {
                    continue;
                }
                if index >= end_line {
                    break;
                }
                let lead = if first {
                    first_lead.clone()
                } else {
                    lead.clone()
                };
                let (shown, shown_hl) = if index == target {
                    window_text(row, room, Some((local_start, local_end)))
                } else {
                    (preview_row(row, room), None)
                };
                let mut spans = vec![Span::raw(" "), lead];
                highlight::push(&mut spans, &shown, t.text(), shown_hl);
                if index == target {
                    content.find_row = Some(content.lines.len());
                }
                content.lines.push(Line::from(spans));
                content.copy.push(RowCopy::text(shown, 3));
                first = false;
            }
            let summary = format!(
                "{} · sent to Harness in full",
                attachments::size(text.len() as u64)
            );
            content.push_hidden(Line::from(vec![
                Span::styled("  … ", t.muted()),
                Span::styled(
                    truncate(&summary, width.saturating_sub(4)),
                    t.muted().add_modifier(Modifier::ITALIC),
                ),
            ]));
        } else {
            // The range should always fall on a line; fall back to the summary.
            let shown = text.split('\n').take(USER_PREVIEW_LINES);
            for (index, row) in shown.enumerate() {
                let lead = if index == 0 {
                    first_lead.clone()
                } else {
                    lead.clone()
                };
                let row = preview_row(row, width.saturating_sub(4));
                content.lines.push(Line::from(vec![
                    Span::raw(" "),
                    lead,
                    Span::styled(row.clone(), t.text()),
                ]));
                content.copy.push(RowCopy::text(row, 3));
            }
        }
    } else {
        let shown = if preview {
            USER_PREVIEW_LINES
        } else {
            usize::MAX
        };
        let mut base = 0usize;
        for (index, row) in text.split('\n').take(shown).enumerate() {
            let row_base = base;
            base += row.len() + 1;
            let next_lead = lead.clone();
            let lead = if index == 0 {
                first_lead.clone()
            } else {
                lead.clone()
            };
            if preview {
                let row = preview_row(row, width.saturating_sub(4));
                content.lines.push(Line::from(vec![
                    Span::raw(" "),
                    lead,
                    Span::styled(row.clone(), t.text()),
                ]));
                content.copy.push(RowCopy::text(row, 3));
            } else {
                let local = highlight.and_then(|(start, end)| {
                    (start >= row_base && end <= row_base + row.len())
                        .then_some(start - row_base..end - row_base)
                });
                let mut spans = Vec::new();
                let matched = local.is_some();
                highlight::push(&mut spans, row, t.text(), local);
                let before = content.lines.len();
                content.push_wrapped(wrap_rows(
                    &spans,
                    width.saturating_sub(1),
                    &[Span::raw(" "), lead],
                    &[Span::raw(" "), next_lead],
                ));
                if matched
                    && content.find_row.is_none()
                    && let Some(offset) = content.lines[before..].iter().position(row_has_highlight)
                {
                    content.find_row = Some(before + offset);
                }
            }
        }
        if preview {
            let summary = format!(
                "{} · sent to Harness in full",
                attachments::size(text.len() as u64)
            );
            content.push_hidden(Line::from(vec![
                Span::styled("  … ", t.muted()),
                Span::styled(
                    truncate(&summary, width.saturating_sub(4)),
                    t.muted().add_modifier(Modifier::ITALIC),
                ),
            ]));
        }
    }
    // A full-width band, so prompts stand apart from replies.
    for line in &mut content.lines {
        let pad = width.saturating_sub(line.width());
        let mut spans = std::mem::take(&mut line.spans);
        spans.push(Span::raw(" ".repeat(pad)));
        *line = Line::from(spans).style(t.band());
    }
    content
}

/// A bounded source excerpt around a Markdown reply match whose occurrence
/// has no rendered glyph (for example markup syntax). The matched line is
/// windowed around the exact range and highlighted; context lines are capped
/// at two rows each and the whole excerpt at 24 rows.
fn push_reply_source_excerpt(
    content: &mut RenderedContent,
    text: &str,
    start: usize,
    end: usize,
    width: usize,
) -> Option<usize> {
    let t = theme::get();
    let (match_line, local_start, local_end) = {
        let mut found = None;
        let mut base = 0usize;
        for (index, line) in text.split('\n').enumerate() {
            let line_end = base + line.len();
            if start >= base && end <= line_end {
                found = Some((index, start - base, end - base));
                break;
            }
            base = line_end + 1;
        }
        found?
    };
    let style = t.text();
    let rest = Span::styled("    ", t.muted());
    let mut first = Some(Span::styled("  ┆ ", t.muted()));
    let room = width.saturating_sub(4).max(1);
    let start_line = match_line.saturating_sub(3);
    let end_line = match_line + 4;
    if start_line > 0 {
        content.push_hidden(Line::from(vec![
            Span::styled("  ┆ ", t.muted()),
            Span::styled(
                truncate(
                    &format!("… {start_line} earlier lines"),
                    width.saturating_sub(4),
                ),
                t.muted(),
            ),
        ]));
    }
    let mut budget = 24usize;
    let mut find_row = None;
    for (index, row) in text
        .split('\n')
        .enumerate()
        .skip(start_line)
        .take(end_line - start_line)
    {
        if budget == 0 {
            break;
        }
        let is_match = index == match_line;
        let max_rows = if is_match {
            budget.min(16)
        } else {
            budget.min(2)
        };
        let columns = if is_match {
            room
        } else {
            room.saturating_mul(max_rows)
        };
        let (shown, local) = if is_match {
            window_text(row, columns, Some((local_start, local_end)))
        } else {
            window_text(row, columns, None)
        };
        let spans = match local {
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
        budget = budget.saturating_sub(wrapped.len());
        content.push_wrapped(wrapped);
    }
    let remaining = text.split('\n').skip(end_line).count();
    if remaining > 0 {
        content.push_hidden(Line::from(vec![
            Span::styled("  ┆ ", t.muted()),
            Span::styled(
                truncate(
                    &format!("… {remaining} more lines"),
                    width.saturating_sub(4),
                ),
                t.muted(),
            ),
        ]));
    }
    find_row
}

pub(super) fn header(info: &Info, width: usize) -> Vec<Line<'static>> {
    let t = theme::get();
    if width < 12 {
        return vec![Line::styled(truncate("dshrs", width), t.accent())];
    }
    let mut title = vec![Span::styled("›_ ", t.accent().add_modifier(Modifier::BOLD))];
    title.extend(t.gradient("dshrs"));
    if width >= 17 && !info.cwd.is_empty() {
        let cwd = crate::display::single_line(&info.cwd);
        title.push(Span::styled("  ·  ", t.muted()));
        title.push(Span::styled(truncate(&cwd, width - 15), t.muted()));
    }
    vec![Line::from(title), Line::raw("")]
}
