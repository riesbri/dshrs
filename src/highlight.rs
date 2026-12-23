//! Marks the active find match inside styled text without changing its layout.

use ratatui::{
    style::{Modifier, Style},
    text::Span,
};
use std::ops::Range;

/// The style of a highlighted run of text.
pub fn highlighted(style: Style) -> Style {
    style.add_modifier(Modifier::REVERSED)
}

/// Clamps `range` to character boundaries of `text`; `None` once it is empty.
pub fn clamp(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    let mut start = range.start.min(text.len());
    let mut end = range.end.min(text.len());
    while start > 0 && !text.is_char_boundary(start) {
        start -= 1;
    }
    while end > start && !text.is_char_boundary(end) {
        end -= 1;
    }
    (start < end).then_some(start..end)
}

/// Appends `text` with `range` highlighted, preserving its content.
pub fn push(spans: &mut Vec<Span<'static>>, text: &str, style: Style, range: Option<Range<usize>>) {
    let Some(range) = range.and_then(|range| clamp(text, range)) else {
        spans.push(Span::styled(text.to_owned(), style));
        return;
    };
    if range.start > 0 {
        spans.push(Span::styled(text[..range.start].to_owned(), style));
    }
    spans.push(Span::styled(
        text[range.clone()].to_owned(),
        highlighted(style),
    ));
    if range.end < text.len() {
        spans.push(Span::styled(text[range.end..].to_owned(), style));
    }
}

/// Highlights `range`, in concatenated byte offsets, across spans while
/// preserving every span's base style.
pub fn spans(spans: Vec<Span<'static>>, range: Range<usize>) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut at = 0usize;
    for span in spans {
        let start = range.start.max(at);
        let len = span.content.len();
        let end = range.end.min(at + len);
        if start < end {
            push(
                &mut out,
                &span.content,
                span.style,
                Some(start - at..end - at),
            );
        } else {
            out.push(span);
        }
        at += len;
    }
    out
}

/// Expands tabs to four spaces and maps a byte range of `text` to the result.
pub fn expand_tabs(text: &str, range: Option<Range<usize>>) -> (String, Option<Range<usize>>) {
    let mut out = String::with_capacity(text.len());
    let mut start_at = None;
    let mut end_at = None;
    for (index, ch) in text.char_indices() {
        let out_pos = out.len();
        if let Some(range) = &range {
            if start_at.is_none() && index >= range.start {
                start_at = Some(out_pos);
            }
            if end_at.is_none() && index >= range.end {
                end_at = Some(out_pos);
            }
        }
        if ch == '\t' {
            out.push_str("    ");
        } else {
            out.push(ch);
        }
    }
    let mapped = range.and_then(|_| {
        let start = start_at?;
        let end = end_at.unwrap_or(out.len());
        (start < end).then_some(start..end)
    });
    (out, mapped)
}
