use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// One rendered row's contribution to copied text.
///
/// `text` is the document text after the row's decorative prefix, and `start`
/// is the display column where it begins. `soft` means the next row continues
/// the same logical line; `join` is the exact whitespace removed at that wrap
/// boundary. `selectable` is false for renderer-only rows such as a code-fence
/// language label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowCopy {
    pub text: String,
    pub start: usize,
    pub soft: bool,
    pub join: String,
    pub selectable: bool,
}

impl Default for RowCopy {
    fn default() -> Self {
        Self {
            text: String::new(),
            start: 0,
            soft: false,
            join: String::new(),
            selectable: true,
        }
    }
}

impl RowCopy {
    pub fn text(text: impl Into<String>, start: usize) -> Self {
        Self {
            text: text.into(),
            start,
            ..Self::default()
        }
    }

    pub fn hidden() -> Self {
        Self {
            selectable: false,
            ..Self::default()
        }
    }
}

/// A rendered row and the copy metadata derived from the same layout.
#[derive(Clone, Debug)]
pub struct WrappedRow {
    pub line: Line<'static>,
    pub copy: RowCopy,
}

/// Word-wraps styled spans to `width` columns. The first row starts with
/// `first` and continuation rows with `rest`, which gives hanging indents.
/// Leading whitespace survives on the first row (code indentation) but not
/// after a soft break; words wider than a row are split between graphemes.
pub fn wrap(
    spans: &[Span<'static>],
    width: usize,
    first: &[Span<'static>],
    rest: &[Span<'static>],
) -> Vec<Line<'static>> {
    wrap_rows(spans, width, first, rest)
        .into_iter()
        .map(|row| row.line)
        .collect()
}

/// Like [`wrap`], but keeps the content text and whether each break was a
/// soft wrap. The prefix spans in `first` and `rest` are decoration and never
/// enter `text`.
pub fn wrap_rows(
    spans: &[Span<'static>],
    width: usize,
    first: &[Span<'static>],
    rest: &[Span<'static>],
) -> Vec<WrappedRow> {
    wrap_rows_limited(spans, width, first, rest, usize::MAX).0
}

/// Like [`wrap_rows`], but stops at `limit` rows instead of wrapping the rest:
/// the work and the rows allocated are bounded by `limit`, not by the input.
/// The flag is true when content was left unwrapped.
pub fn wrap_rows_limited(
    spans: &[Span<'static>],
    width: usize,
    first: &[Span<'static>],
    rest: &[Span<'static>],
    limit: usize,
) -> (Vec<WrappedRow>, bool) {
    if limit == 0 {
        return (
            Vec::new(),
            spans.iter().any(|span| !span.content.is_empty()),
        );
    }
    let mut wrapper = Wrapper {
        rows: Vec::new(),
        row: first.to_vec(),
        content: String::new(),
        used: spans_width(first),
        start: spans_width(first),
        fresh: true,
        soft: false,
        indent: spans_width(rest),
        width: width.max(spans_width(rest) + 1),
        rest: rest.to_vec(),
        limit,
        stopped: false,
    };
    // Tokenize across span boundaries so a style change (for example a find
    // highlight split inside a word or URL) never changes where rows wrap.
    let mut segments: Vec<(&str, Style)> = Vec::new();
    let mut token_blank: Option<bool> = None;
    let mut stopped = false;
    'spans: for span in spans {
        if span.content.is_empty() {
            continue;
        }
        for part in tokens(&span.content) {
            let blank = part.chars().next().is_some_and(char::is_whitespace);
            if let Some(previous) = token_blank {
                if previous == blank {
                    segments.push((part, span.style));
                    continue;
                }
                if wrapper.token(&segments, previous) {
                    stopped = true;
                    break 'spans;
                }
                segments.clear();
            }
            token_blank = Some(blank);
            segments.push((part, span.style));
        }
    }
    if stopped {
        return (wrapper.rows, true);
    }
    if let Some(blank) = token_blank
        && wrapper.token(&segments, blank)
    {
        return (wrapper.rows, true);
    }
    wrapper.flush_row(false, String::new());
    (wrapper.rows, false)
}

struct Wrapper {
    rows: Vec<WrappedRow>,
    row: Vec<Span<'static>>,
    content: String,
    used: usize,
    start: usize,
    fresh: bool,
    soft: bool,
    indent: usize,
    width: usize,
    rest: Vec<Span<'static>>,
    limit: usize,
    stopped: bool,
}

impl Wrapper {
    fn push_segments(&mut self, segments: &[(&str, Style)]) {
        for &(text, style) in segments {
            push(&mut self.row, text, style);
            self.content.push_str(text);
        }
    }

    fn token_width(segments: &[(&str, Style)]) -> usize {
        segments.iter().map(|(text, _)| text.width()).sum()
    }

    /// Ends the current row; sets `stopped` once `limit` rows are emitted.
    fn flush_row(&mut self, soft: bool, join: String) {
        self.rows.push(WrappedRow {
            line: Line::from(std::mem::replace(&mut self.row, self.rest.clone())),
            copy: RowCopy {
                text: std::mem::take(&mut self.content),
                start: self.start,
                soft,
                join,
                selectable: true,
            },
        });
        if self.rows.len() >= self.limit {
            self.stopped = true;
        }
    }

    /// Processes one whitespace or non-whitespace token; returns `stopped`.
    fn token(&mut self, segments: &[(&str, Style)], blank: bool) -> bool {
        let token_width = Self::token_width(segments);
        if blank {
            if self.soft && self.fresh {
                return false;
            }
            if self.used + token_width > self.width {
                trim_end(&mut self.row);
                let mut join = take_trailing_whitespace(&mut self.content);
                for &(text, _) in segments {
                    join.push_str(text);
                }
                self.flush_row(true, join);
                if self.stopped {
                    return true;
                }
                self.used = self.indent;
                self.start = spans_width(&self.rest);
                self.fresh = true;
                self.soft = true;
                return false;
            }
            self.push_segments(segments);
            self.used += token_width;
            return false;
        }
        if self.used + token_width > self.width && !self.fresh {
            trim_end(&mut self.row);
            let join = take_trailing_whitespace(&mut self.content);
            self.flush_row(true, join);
            if self.stopped {
                return true;
            }
            self.used = self.indent;
            self.start = spans_width(&self.rest);
            self.soft = true;
        }
        if self.used + token_width <= self.width {
            self.push_segments(segments);
            self.used += token_width;
        } else {
            let mut piece = String::new();
            let mut piece_style = Style::default();
            for &(text, style) in segments {
                for grapheme in text.graphemes(true) {
                    let grapheme_width = grapheme.width();
                    if self.used + grapheme_width > self.width && self.used > self.indent {
                        if !piece.is_empty() {
                            push(&mut self.row, &piece, piece_style);
                            self.content.push_str(&piece);
                            piece.clear();
                        }
                        self.flush_row(true, String::new());
                        if self.stopped {
                            return true;
                        }
                        self.used = self.indent;
                        self.start = spans_width(&self.rest);
                        self.soft = true;
                    }
                    if !piece.is_empty() && piece_style != style {
                        push(&mut self.row, &piece, piece_style);
                        self.content.push_str(&piece);
                        piece.clear();
                    }
                    piece.push_str(grapheme);
                    piece_style = style;
                    self.used += grapheme_width;
                }
            }
            if !piece.is_empty() {
                push(&mut self.row, &piece, piece_style);
                self.content.push_str(&piece);
            }
        }
        self.fresh = false;
        false
    }
}

/// Removes and returns the trailing whitespace from a row's copy text.
fn take_trailing_whitespace(text: &mut String) -> String {
    let len = text.trim_end().len();
    let whitespace = text[len..].to_owned();
    text.truncate(len);
    whitespace
}

/// Drops whitespace left at the end of a row by a soft break.
fn trim_end(row: &mut Vec<Span<'static>>) {
    while let Some(last) = row.last_mut() {
        let trimmed = last.content.trim_end().len();
        if trimmed > 0 {
            last.content.to_mut().truncate(trimmed);
            return;
        }
        row.pop();
    }
}

pub fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(|span| span.content.width()).sum()
}

fn push(row: &mut Vec<Span<'static>>, text: &str, style: ratatui::style::Style) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = row.last_mut()
        && last.style == style
    {
        last.content.to_mut().push_str(text);
        return;
    }
    row.push(Span::styled(text.to_owned(), style));
}

/// Splits into alternating whitespace and non-whitespace runs.
fn tokens(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let first = rest.chars().next()?;
        let blank = first.is_whitespace();
        let end = rest
            .char_indices()
            .find(|(_, ch)| ch.is_whitespace() != blank)
            .map_or(rest.len(), |(index, _)| index);
        let (token, tail) = rest.split_at(end);
        rest = tail;
        Some(token)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|line| line.to_string()).collect()
    }

    #[test]
    fn wraps_words_with_hanging_indent() {
        let lines = wrap(
            &[Span::raw("alpha beta gamma delta")],
            12,
            &[Span::raw("● ")],
            &[Span::raw("  ")],
        );
        assert_eq!(plain(&lines), ["● alpha beta", "  gamma", "  delta"]);
    }

    #[test]
    fn splits_long_words_and_wide_characters() {
        let lines = wrap(&[Span::raw("漢漢漢漢漢")], 6, &[], &[]);
        assert_eq!(plain(&lines), ["漢漢漢", "漢漢"]);
        let lines = wrap(
            &[Span::raw("abcdefghij")],
            4,
            &[Span::raw("> ")],
            &[Span::raw("  ")],
        );
        assert_eq!(plain(&lines), ["> ab", "  cd", "  ef", "  gh", "  ij"]);
    }

    #[test]
    fn keeps_leading_indentation_only_on_the_first_row() {
        let lines = wrap(&[Span::raw("    let x = 1;")], 9, &[], &[]);
        assert_eq!(plain(&lines), ["    let x", "= 1;"]);
    }

    #[test]
    fn empty_input_yields_the_prefix_row() {
        assert_eq!(plain(&wrap(&[], 10, &[Span::raw("› ")], &[])), ["› "]);
    }
}

#[cfg(test)]
mod copy_tests {
    use super::*;

    fn plain(rows: &[WrappedRow]) -> Vec<String> {
        rows.iter().map(|row| row.line.to_string()).collect()
    }

    #[test]
    fn copy_skips_prefixes_and_records_soft_word_breaks() {
        let rows = wrap_rows(
            &[Span::raw("alpha beta gamma")],
            10,
            &[Span::raw("● ")],
            &[Span::raw("  ")],
        );
        assert_eq!(plain(&rows), ["● alpha", "  beta", "  gamma"]);
        assert_eq!(
            rows.iter()
                .map(|row| row.copy.text.as_str())
                .collect::<Vec<_>>(),
            ["alpha", "beta", "gamma"]
        );
        assert!(rows.iter().all(|row| row.copy.start == 2));
        assert!(rows[0].copy.soft && rows[0].copy.join == " ");
        assert!(rows[1].copy.soft && rows[1].copy.join == " ");
        assert!(!rows[2].copy.soft);
    }

    #[test]
    fn copy_distinguishes_split_tokens_from_word_wraps() {
        let rows = wrap_rows(&[Span::raw("abcdefghij")], 4, &[], &[]);
        assert_eq!(plain(&rows), ["abcd", "efgh", "ij"]);
        assert!(rows[0].copy.soft);
        assert!(rows[0].copy.join.is_empty());
        assert!(rows[1].copy.soft);
        assert!(rows[1].copy.join.is_empty());
    }

    #[test]
    fn copy_keeps_leading_code_indentation() {
        let rows = wrap_rows(&[Span::raw("    let x = 1;")], 9, &[], &[]);
        assert_eq!(plain(&rows), ["    let x", "= 1;"]);
        assert_eq!(rows[0].copy.text, "    let x");
        assert_eq!(rows[1].copy.text, "= 1;");
    }
    #[test]
    fn copy_does_not_insert_spaces_at_style_boundaries() {
        let spans = [
            Span::raw("  --path=/"),
            Span::raw("Users"),
            Span::raw("/example/a/very/long/path"),
        ];
        let rows = wrap_rows(&spans, 24, &[], &[]);
        let joined: String = rows.iter().map(|row| row.copy.text.as_str()).collect();
        assert_eq!(joined, "  --path=/Users/example/a/very/long/path");
        assert!(
            rows.iter()
                .filter(|row| row.copy.soft)
                .all(|row| row.copy.join.is_empty())
        );
    }
    fn reconstruct(rows: &[WrappedRow]) -> String {
        let mut text = String::new();
        for row in rows {
            text.push_str(&row.copy.text);
            if row.copy.soft {
                text.push_str(&row.copy.join);
            }
        }
        text
    }

    #[test]
    fn copy_preserves_multiple_spaces_across_soft_wraps() {
        let source = "alpha   beta   gamma   delta";
        let rows = wrap_rows(
            &[Span::raw(source)],
            14,
            &[Span::raw("  ")],
            &[Span::raw("  ")],
        );
        assert!(rows.len() > 1);
        assert_eq!(reconstruct(&rows), source);

        let source = "    indented   code   with   gaps   here";
        let rows = wrap_rows(
            &[Span::raw(source)],
            16,
            &[Span::raw("│ ")],
            &[Span::raw("  ")],
        );
        assert!(rows.len() > 1);
        assert_eq!(reconstruct(&rows), source);

        let source = "echo 'quoted   arguments   stay   spaced'";
        let rows = wrap_rows(&[Span::raw(source)], 18, &[], &[]);
        assert!(rows.len() > 1);
        assert_eq!(reconstruct(&rows), source);
    }

    #[test]
    fn long_paths_still_join_without_invented_spaces() {
        let source = "/Users/example/a/very/long/path/that/wraps/on/narrow/terminals/end";
        let rows = wrap_rows(&[Span::raw(source)], 20, &[], &[]);
        assert!(rows.len() > 1);
        assert_eq!(reconstruct(&rows), source);
        assert!(rows.iter().all(|row| row.copy.join.is_empty()));
    }
}
