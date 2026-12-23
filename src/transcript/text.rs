//! Fitting text to columns: measuring, windowing, truncating and row budgets.

use super::RenderedContent;
use crate::highlight;
use ratatui::{
    style::Modifier,
    text::{Line, Span},
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// The retained output lines of a tool call, in the order find matches and
/// the renderer both see them.
pub(super) fn result_lines(output: &str) -> Vec<&str> {
    output.trim_end().lines().collect()
}

pub(super) fn row_has_highlight(line: &Line<'static>) -> bool {
    line.spans
        .iter()
        .any(|span| span.style.add_modifier.contains(Modifier::REVERSED))
}

fn grapheme_display_width(grapheme: &str) -> usize {
    if grapheme == "\t" {
        4
    } else {
        grapheme.width()
    }
}

/// Display width of a source slice with tabs expanded to four spaces, without
/// allocating the expanded string.
fn tabs_width(text: &str) -> usize {
    text.graphemes(true).map(grapheme_display_width).sum()
}

pub(super) fn take_prefix_width(text: &str, columns: usize) -> usize {
    let mut used = 0usize;
    let mut end = 0usize;
    for (index, grapheme) in text.grapheme_indices(true) {
        let width = grapheme_display_width(grapheme);
        if used + width > columns {
            break;
        }
        used += width;
        end = index + grapheme.len();
    }
    end
}

fn take_suffix_width(text: &str, columns: usize) -> usize {
    let mut used = 0usize;
    let mut start = text.len();
    for (index, grapheme) in text.grapheme_indices(true).rev() {
        let width = grapheme_display_width(grapheme);
        if used + width > columns {
            break;
        }
        used += width;
        start = index;
    }
    start
}

/// Bounds one logical line to `columns` display columns, expanding tabs and
/// centering a long line on its highlighted range when one is given.
///
/// The source window is selected first, by grapheme and tab-aware display
/// width, and only that window is tab-expanded: a huge single-line JSON result
/// or tab-heavy diagnostic never allocates an expanded copy of the whole line
/// to show a bounded excerpt.
pub(super) fn window_text(
    text: &str,
    columns: usize,
    range: Option<(usize, usize)>,
) -> (String, Option<Range<usize>>) {
    let columns = columns.max(1);
    let range = range.and_then(|(start, end)| highlight::clamp(text, start..end));
    let mut used = 0usize;
    let mut fits = true;
    for (_, grapheme) in text.grapheme_indices(true) {
        used += grapheme_display_width(grapheme);
        if used > columns {
            fits = false;
            break;
        }
    }
    if fits {
        return highlight::expand_tabs(text, range);
    }
    let Some(Range {
        start: hl_start,
        end: hl_end,
    }) = range
    else {
        let budget = columns.saturating_sub(1);
        let end = take_prefix_width(text, budget);
        let (mut out, _) = highlight::expand_tabs(&text[..end], None);
        if end < text.len() {
            out.push('…');
        }
        return (out, None);
    };
    let hl_width = tabs_width(&text[hl_start..hl_end]);
    if hl_width >= columns.saturating_sub(1) {
        let budget = columns.saturating_sub(1).max(1);
        let mut end = take_prefix_width(&text[hl_start..hl_end], budget);
        if end == 0 {
            end = text[hl_start..hl_end]
                .graphemes(true)
                .next()
                .map_or(0, str::len);
        }
        let body = &text[hl_start..hl_start + end];
        let (mut out, mapped) = highlight::expand_tabs(body, Some(0..body.len()));
        let mapped = mapped.or_else(|| (!body.is_empty()).then_some(0..out.len()));
        if hl_start + end < text.len() && out.width() < columns {
            out.push('…');
        }
        return (out, mapped);
    }
    let before_budget = columns.saturating_sub(hl_width + 2).saturating_sub(1) / 2;
    let start = take_suffix_width(&text[..hl_start], before_budget);
    let prefix = if start > 0 { "…" } else { "" };
    let before_width = tabs_width(&text[start..hl_start]);
    let after_budget = columns
        .saturating_sub(prefix.width() + before_width + hl_width)
        .saturating_sub(1);
    let after_len = take_prefix_width(&text[hl_end..], after_budget);
    let source_end = hl_end + after_len;
    let source = &text[start..source_end];
    let local_range = hl_start - start..hl_end - start;
    let (expanded, mapped) = highlight::expand_tabs(source, Some(local_range));
    let mut out = String::new();
    out.push_str(prefix);
    let body_start = out.len();
    out.push_str(&expanded);
    let mapped = mapped.map(|range| body_start + range.start..body_start + range.end);
    if source_end < text.len() {
        out.push('…');
    }
    (out, mapped)
}

/// Byte range of the source line containing `start..end`, with the local
/// offsets in that line. Used to render target lines and fallback excerpts.
pub(super) fn locate_source_line(
    text: &str,
    start: usize,
    end: usize,
) -> Option<(&str, usize, usize)> {
    let mut base = 0usize;
    for line in text.split('\n') {
        let line_end = base + line.len();
        if start >= base && end <= line_end {
            return Some((line, start - base, end - base));
        }
        base = line_end + 1;
    }
    None
}

pub(super) fn locate_line_range(
    lines: &[&str],
    start: usize,
    end: usize,
) -> Option<(usize, usize, usize)> {
    let mut base = 0usize;
    for (index, line) in lines.iter().enumerate() {
        let line_end = base + line.len();
        if start >= base && end <= line_end {
            return Some((index, start - base, end - base));
        }
        base = line_end + 1;
    }
    None
}

/// Wraps `lines` after `gutter` into at most `budget` rendered rows. Each
/// line is cut, by grapheme, to the columns the remaining rows can hold
/// before its tabs are expanded, and the row-limited wrapper stops at the
/// budget, so both the copying and the rows are bounded by the budget rather
/// than by the input. True when anything was left out.
pub(super) fn push_lines_budgeted<S: AsRef<str>>(
    content: &mut RenderedContent,
    lines: impl IntoIterator<Item = S>,
    style: ratatui::style::Style,
    width: usize,
    first: Span<'static>,
    gutter: Span<'static>,
    mut budget: usize,
) -> bool {
    let mut first = Some(first);
    let room = width.saturating_sub(gutter.width()).max(1);
    for line in lines {
        let line = line.as_ref();
        if budget == 0 {
            return true;
        }
        let end = cut_to_columns(line, room.saturating_mul(budget));
        let shown = line[..end].replace('\t', "    ");
        let lead = first.take().unwrap_or_else(|| gutter.clone());
        let (rows, more) = crate::wrap::wrap_rows_limited(
            &[Span::styled(shown, style)],
            width,
            std::slice::from_ref(&lead),
            std::slice::from_ref(&gutter),
            budget,
        );
        budget -= rows.len();
        content.push_wrapped(rows);
        if more || end < line.len() {
            return true;
        }
    }
    false
}

/// At most `width` columns of a preview row, without measuring the whole row.
pub(super) fn preview_row(row: &str, width: usize) -> String {
    let prefix: String = row.chars().take(width.saturating_add(1)).collect();
    truncate(&prefix, width)
}

/// Spans that fit `width` columns: later segments are truncated, then dropped.
pub(super) fn fit(
    segments: Vec<(String, ratatui::style::Style)>,
    width: usize,
) -> Vec<Span<'static>> {
    let mut used = 0;
    let mut spans = Vec::with_capacity(segments.len());
    for (text, style) in segments {
        let room = width.saturating_sub(used);
        if room == 0 {
            break;
        }
        let shown = truncate(&text, room);
        used += shown.width();
        let cut = shown != text;
        spans.push(Span::styled(shown, style));
        if cut {
            break;
        }
    }
    spans
}

/// The byte end of the graphemes of `line` that fit `columns` columns.
pub(super) fn cut_to_columns(line: &str, columns: usize) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    let mut used = 0;
    for (index, grapheme) in line.grapheme_indices(true) {
        used += if grapheme == "\t" {
            4
        } else {
            grapheme.width()
        };
        if used > columns {
            return index;
        }
    }
    line.len()
}

/// Truncates the last spans of a row so it fits `width` columns.
pub(super) fn fit_line(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
    fit(
        spans
            .into_iter()
            .map(|span| (span.content.into_owned(), span.style))
            .collect(),
        width,
    )
}

/// Shortens `text` to `width` columns with an ellipsis.
pub fn truncate(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if text.width() <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    for ch in text.chars() {
        if out.width() + unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0) + 1 > width {
            break;
        }
        out.push(ch);
    }
    // An ellipsis right after a space reads as a separate mark.
    out.truncate(out.trim_end().len());
    out.push('…');
    out
}
