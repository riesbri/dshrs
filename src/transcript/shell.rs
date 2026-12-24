//! A shell command the user ran, with its output.

use super::{
    Cell, FindField, FindMatch, Level, RenderedContent, Transcript,
    text::{
        locate_line_range, push_lines_budgeted, result_lines, row_has_highlight, take_prefix_width,
    },
    tools::{TOOL_FULL, push_result_match},
};
use crate::{
    diff::line_count,
    highlight,
    shell::{End, State},
    stopwatch::whole_seconds,
    theme,
    wrap::wrap_rows,
};
use ratatui::{style::Modifier, text::Span};
use std::{borrow::Cow, time::Duration};
use unicode_width::UnicodeWidthStr;

/// Output lines shown before the command is opened.
const PREVIEW: usize = 12;
/// How many of them come from the start of a command that worked.
const HEAD: usize = 3;
/// Newest lines shown while it runs.
const LIVE: usize = 6;
/// Rows one long line may take before and after the command is opened.
const LINE_ROWS: usize = 2;
const LINE_ROWS_FULL: usize = 40;

pub struct Shell {
    pub run: u64,
    pub command: String,
    pub state: State,
}

impl Transcript {
    /// Changes a shown command; false when it is not here.
    pub fn update_shell(&mut self, run: u64, state: State) -> bool {
        for entry in self.cells.iter_mut().rev() {
            if let Cell::Shell(shell) = &mut entry.cell
                && shell.run == run
            {
                if !state.running() {
                    entry.find_version = entry.find_version.wrapping_add(1);
                }
                shell.state = state;
                entry.dirty = true;
                self.revision = self.revision.wrapping_add(1);
                self.touch();
                return true;
            }
        }
        false
    }
}

/// How many of the newest lines there is room for below the first `head`.
fn newest_that_fit(rows: &[&str], head: usize, width: usize, columns: usize) -> usize {
    let room = width.saturating_sub(4).max(1);
    let used = |row: &&str| match row[..take_prefix_width(row, columns)].width() {
        shown if shown <= room => 1,
        // Words wrap early, so a long line may need more rows than its width.
        shown => shown.div_ceil(room) * 5 / 4 + 1,
    };
    // One row says how much is hidden.
    let mut left = (TOOL_FULL - 1).saturating_sub(rows.iter().take(head).map(used).sum());
    rows.iter()
        .rev()
        .take_while(|row| {
            let used = used(row);
            let fits = used <= left;
            left = left.saturating_sub(used);
            fits
        })
        .count()
}

pub(super) fn render_shell(
    shell: &Shell,
    width: usize,
    level: Level,
    reveal: Option<FindMatch>,
) -> RenderedContent {
    let t = theme::get();
    let mut content = RenderedContent::new();
    let lines: Vec<_> = shell.command.split('\n').collect();
    let found = reveal
        .filter(|m| m.field == FindField::ToolTarget)
        .and_then(|m| locate_line_range(&lines, m.start, m.end));
    for (index, line) in lines.into_iter().enumerate() {
        let range = found
            .filter(|found| found.0 == index)
            .map(|(_, start, end)| start..end);
        let mut spans = Vec::new();
        highlight::push(&mut spans, line, t.text(), range);
        let lead = if index == 0 { "! " } else { "  " };
        content.push_wrapped(wrap_rows(
            &spans,
            width.saturating_sub(1),
            &[
                Span::raw(" "),
                Span::styled(lead, t.tool().add_modifier(Modifier::BOLD)),
            ],
            &[Span::raw("   ")],
        ));
    }
    content.find_row = content.lines.iter().position(row_has_highlight);
    let (output, status, failed) = match &shell.state {
        State::Running(output) => (output.as_str(), None, false),
        State::Done(done) => {
            let status = match &done.end {
                End::Exited(0) => None,
                End::Exited(code) => Some(format!("exit code {code}")),
                End::Killed(signal) => Some(format!("killed by {signal}")),
                End::Stopped => Some("stopped".into()),
            };
            let failed = !matches!(done.end, End::Exited(0) | End::Stopped);
            (done.output.as_str(), status, failed)
        }
        State::Failed(reason) => ("", Some(reason.clone()), true),
    };
    let rows = result_lines(output);
    let running = shell.state.running();
    let limit = match level {
        Level::Full => rows.len(),
        _ if running => LIVE,
        _ => PREVIEW,
    };
    let full = level == Level::Full;
    let columns = width.saturating_sub(4).max(1) * if full { LINE_ROWS_FULL } else { LINE_ROWS };
    let long = |row: &str| take_prefix_width(row, columns) < row.len();
    let opens = rows.len() > PREVIEW || rows.iter().any(|row| long(row));
    // What went wrong is at the end; so is what is happening now.
    // The start of an output that was cut is somewhere in its middle.
    let cut = matches!(&shell.state, State::Done(done) if done.cut.is_some());
    let head = if running || failed || cut { 0 } else { HEAD };
    let tail = limit
        .saturating_sub(head)
        .min(newest_that_fit(&rows, head, width, columns));
    let hidden = rows.len().saturating_sub(head + tail);
    let (first, last) = match hidden {
        0 => (&rows[..], &[][..]),
        _ => (&rows[..head], &rows[head + hidden..]),
    };
    let command = content.lines.len();
    let mark = |content: &RenderedContent| {
        if content.lines.len() == command {
            "⎿"
        } else {
            " "
        }
    };
    let draw = |content: &mut RenderedContent, rows: &[&str]| {
        let gutter = |mark: &str| Span::styled(format!("  {mark} "), t.muted());
        let first = mark(content);
        let budget = TOOL_FULL.saturating_sub(content.lines.len() - command);
        let lines = rows
            .iter()
            .map(|row| match take_prefix_width(row, columns) {
                end if end < row.len() => format!("{}…", &row[..end]).into(),
                _ => Cow::Borrowed(*row),
            });
        if push_lines_budgeted(
            content,
            lines,
            t.subdued(),
            width,
            gutter(first),
            gutter(" "),
            budget,
        ) {
            let text = format!("… output not shown past {TOOL_FULL} rows");
            content.push_status(0, width, " ", &text, t.muted(), false);
        }
    };
    let found = reveal
        .filter(|m| m.field == FindField::ToolResult)
        .and_then(|m| locate_line_range(&rows, m.start, m.end));
    if let Some(found) = found {
        push_result_match(&mut content, &rows, t.subdued(), width, 0, TOOL_FULL, found);
    } else {
        draw(&mut content, first);
        if hidden > 0 {
            let action = if full { "not shown" } else { "click to expand" };
            let mut what = line_count(hidden);
            if head == 0 {
                what = what.replace("line", "earlier line");
            }
            let text = format!("… {what} · {action}");
            let mark = mark(&content);
            content.push_status(0, width, mark, &text, t.muted(), !full);
        }
        draw(&mut content, last);
    }
    if full && found.is_none() && opens {
        content.push_status(0, width, " ", "▴ collapse", t.muted(), true);
    } else if !full && hidden == 0 && opens {
        let text = "… long lines cut · click to expand";
        content.push_status(0, width, " ", text, t.muted(), true);
    }
    // Wrapped, not cut: a path or a reason is only useful whole.
    let mut status_row = |text: &str, style| {
        let lead = Span::styled(format!("  {} ", mark(&content)), t.muted());
        content.push_wrapped(wrap_rows(
            &[Span::styled(text.to_owned(), style)],
            width,
            &[lead],
            &[Span::raw("    ")],
        ));
    };
    let took = match &shell.state {
        State::Done(done) => done
            .took
            .and_then(|took| whole_seconds(Duration::from_millis(took))),
        _ => None,
    }
    .map(|took| format!("took {took}"));
    let with_time = |text: &str| match &took {
        Some(took) => format!("{text} · {took}"),
        None => text.to_owned(),
    };
    match status {
        Some(text) if failed => status_row(&with_time(&text), t.fg(t.bad)),
        Some(text) => status_row(&with_time(&text), t.muted()),
        None if running && rows.is_empty() => {
            status_row("running…", t.muted().add_modifier(Modifier::ITALIC));
        }
        None if rows.is_empty() => status_row(&with_time("no output"), t.muted()),
        None => {
            if let Some(took) = &took {
                status_row(took, t.muted());
            }
        }
    }
    if let State::Done(done) = &shell.state {
        match done.cut.as_deref() {
            None => {}
            Some("") => status_row("only the end of the output was kept", t.muted()),
            Some(path) => {
                status_row(
                    "only the end of the output was kept · all of it:",
                    t.muted(),
                );
                status_row(path, t.muted());
            }
        }
        if done.unrecorded {
            status_row(
                "not saved to the conversation: the model will not see it",
                t.fg(t.warn),
            );
        }
    }
    content
}
