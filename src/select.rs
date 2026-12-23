//! Mouse selection over transcript rows and clean text copying.
//!
//! Selection points are transcript-relative `(row, column)` pairs, not
//! screen cells. The view reports the geometry it just drew; the mouse maps
//! into that geometry, and scrolling or a streaming append changes the mapping
//! without moving the anchor. Copy text comes from the same row metadata that
//! produced the drawn line, so prefixes and padding can be removed without
//! guessing from the terminal buffer.
use crate::wrap::RowCopy;
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Time between auto-scroll steps while the pointer stays at an edge.
const AUTO_SCROLL_STEP: Duration = Duration::from_millis(60);
/// A missing mouse release must not scroll forever.
const AUTO_SCROLL_MAX: Duration = Duration::from_secs(15);

pub fn nearby_click(current: ((u16, u16), Instant), previous: ((u16, u16), Instant)) -> bool {
    let ((x, y), at) = current;
    let ((px, py), before) = previous;
    at.saturating_duration_since(before) <= Duration::from_millis(350)
        && x.abs_diff(px) <= 2
        && y.abs_diff(py) <= 1
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Point {
    pub row: usize,
    pub col: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub x: u16,
    pub y: u16,
    pub width: usize,
    pub page: usize,
    pub top: usize,
    pub total: usize,
    /// Rows of the whole transcript that are committed; the rest are live.
    pub committed: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
}

#[derive(Clone, Copy, Debug)]
struct AutoScroll {
    direction: Direction,
    pointer_y: u16,
    next: Instant,
    started: Instant,
}

#[derive(Default)]
pub struct Selection {
    anchor: Option<Point>,
    end: Point,
    dragging: bool,
    auto: Option<AutoScroll>,
    view: Option<View>,
}

impl Selection {
    pub fn active(&self) -> bool {
        self.anchor.is_some()
    }

    pub fn dragging(&self) -> bool {
        self.dragging
    }

    pub fn view(&self) -> Option<View> {
        self.view
    }

    /// The view records the transcript rectangle and scroll position it drew.
    /// A width change invalidates row/column coordinates; cancel rather than
    /// copy text that no longer corresponds to the highlight.
    pub fn set_view(&mut self, view: View) {
        if let Some(previous) = self.view
            && self.active()
            && previous.width != view.width
        {
            self.clear();
        }
        if let Some((_, end)) = self.range()
            && end.row >= view.total
        {
            self.clear();
        }
        if self.auto.is_some_and(|auto| {
            let bottom = view.y.saturating_add(view.page as u16).saturating_sub(1);
            match auto.direction {
                Direction::Up => auto.pointer_y > view.y,
                Direction::Down => auto.pointer_y < bottom,
            }
        }) {
            self.stop_auto();
        }
        self.view = Some(view);
    }

    /// A point inside the transcript, for starting a selection.
    pub fn point_at(&self, x: u16, y: u16) -> Option<Point> {
        let view = self.view?;
        if x < view.x
            || x >= view.x.saturating_add(view.width as u16)
            || y < view.y
            || y >= view.y.saturating_add(view.page as u16)
        {
            return None;
        }
        let row = view.top + usize::from(y - view.y);
        (row < view.total).then_some(Point {
            row,
            col: usize::from(x - view.x),
        })
    }

    /// A point clamped to the transcript, for extending an existing drag.
    pub fn point_clamped(&self, x: u16, y: u16) -> Option<(Point, Option<Direction>)> {
        let view = self.view?;
        if view.page == 0 || view.total == 0 {
            return None;
        }
        let top = view.y;
        let bottom = view.y.saturating_add(view.page as u16).saturating_sub(1);
        let direction = if y <= top {
            Some(Direction::Up)
        } else if y >= bottom {
            Some(Direction::Down)
        } else {
            None
        };
        let row = if y < top {
            view.top
        } else if y > bottom {
            view.top + view.page - 1
        } else {
            view.top + usize::from(y - top)
        };
        let col = if x < view.x {
            0
        } else {
            usize::from(x - view.x).min(view.width)
        };
        Some((
            Point {
                row: row.min(view.total.saturating_sub(1)),
                col,
            },
            direction,
        ))
    }

    pub fn begin(&mut self, point: Point) {
        self.anchor = Some(point);
        self.end = point;
        self.dragging = true;
        self.auto = None;
    }

    pub fn extend(&mut self, point: Point, edge: Option<(Direction, u16)>, now: Instant) {
        if !self.dragging {
            return;
        }
        self.end = point;
        match edge {
            Some((direction, pointer_y)) => match &mut self.auto {
                Some(auto) if auto.direction == direction => auto.pointer_y = pointer_y,
                _ => {
                    self.auto = Some(AutoScroll {
                        direction,
                        pointer_y,
                        next: now + AUTO_SCROLL_STEP,
                        started: now,
                    });
                }
            },
            None => self.auto = None,
        }
    }

    /// Finish a drag. A plain click (or a drag inside one cell) is not a copy.
    pub fn finish(&mut self) -> Option<(Point, Point)> {
        let range = self.range();
        self.dragging = false;
        self.auto = None;
        match range {
            Some((start, end)) if start != end => Some((start, end)),
            _ => {
                self.clear();
                None
            }
        }
    }

    pub fn cancel(&mut self) {
        self.clear();
    }

    pub fn clear(&mut self) {
        self.anchor = None;
        self.end = Point { row: 0, col: 0 };
        self.dragging = false;
        self.auto = None;
    }

    /// Normalized range; the end column is exclusive.
    pub fn range(&self) -> Option<(Point, Point)> {
        let anchor = self.anchor?;
        if (anchor.row, anchor.col) <= (self.end.row, self.end.col) {
            Some((anchor, self.end))
        } else {
            Some((self.end, anchor))
        }
    }

    /// Selected display columns for one absolute transcript row.
    pub fn columns(&self, row: usize) -> Option<(usize, usize)> {
        let (start, end) = self.range()?;
        let width = self.view?.width;
        if row < start.row || row > end.row {
            return None;
        }
        Some(match (row == start.row, row == end.row) {
            (true, true) => (start.col.min(end.col), start.col.max(end.col)),
            (true, false) => (start.col, width),
            (false, true) => (0, end.col),
            (false, false) => (0, width),
        })
    }

    /// Scroll due on the next wakeup, if the pointer is still at an edge.
    pub fn auto_due(&mut self, now: Instant) -> Option<Direction> {
        let auto = self.auto?;
        if now.saturating_duration_since(auto.started) >= AUTO_SCROLL_MAX {
            self.auto = None;
            return None;
        }
        (now >= auto.next).then_some(auto.direction)
    }

    pub fn continue_auto(&mut self, now: Instant) {
        if let Some(auto) = &mut self.auto {
            auto.next = now + AUTO_SCROLL_STEP;
        }
    }

    pub fn stop_auto(&mut self) {
        self.auto = None;
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.auto.map(|auto| auto.next)
    }

    /// Move the endpoint to the edge after the viewport scrolled one row.
    pub fn keep_edge(&mut self, direction: Direction) {
        if !self.dragging {
            return;
        }
        let Some(view) = self.view else {
            return;
        };
        self.end.row = match direction {
            Direction::Up => view.top.saturating_sub(1),
            Direction::Down => (view.top + view.page).min(view.total.saturating_sub(1)),
        }
        .min(view.total.saturating_sub(1));
    }

    /// The bounded transcript evicted rows from the top.
    pub fn shift_up(&mut self, rows: usize, total: usize) {
        if rows == 0 {
            return;
        }
        let Some(anchor) = &mut self.anchor else {
            return;
        };
        if anchor.row < rows || self.end.row < rows {
            self.clear();
            return;
        }
        anchor.row -= rows;
        self.end.row = self.end.row.saturating_sub(rows);
        if self.end.row >= total {
            self.clear();
        }
    }
}

/// A terminal word is a run of alphanumerics/underscore, or one punctuation
/// or symbol grapheme. Blank cells, gutters and non-copyable rows have no word.
/// Only wraps with no dropped whitespace can continue an identifier.
pub fn word_at(rows: &[RowCopy], point: Point) -> Option<(Point, Point)> {
    let row = rows.get(point.row).filter(|row| row.selectable)?;
    if point.col < row.start {
        return None;
    }
    let mut col = row.start;
    for (index, grapheme) in row.text.grapheme_indices(true) {
        let width = grapheme.width();
        let next = col + width;
        if point.col < next {
            if grapheme.starts_with(char::is_whitespace) {
                return None;
            }
            let mut start = Point {
                row: point.row,
                col,
            };
            let mut end = Point {
                row: point.row,
                col: next,
            };
            if identifier(grapheme) {
                start.col -= identifier_width(row.text[..index].graphemes(true).rev());
                end.col += identifier_width(row.text[index + grapheme.len()..].graphemes(true));
                while start.col == rows[start.row].start
                    && let Some(previous) = start.row.checked_sub(1)
                {
                    let row = &rows[previous];
                    if !(row.selectable && row.soft && row.join.is_empty()) {
                        break;
                    }
                    let width = identifier_width(row.text.graphemes(true).rev());
                    if width == 0 {
                        break;
                    }
                    start = Point {
                        row: previous,
                        col: row.start + grapheme_columns(&row.text) - width,
                    };
                }
                while let Some(next) = rows.get(end.row + 1).filter(|row| row.selectable) {
                    let row = &rows[end.row];
                    if !(row.soft
                        && row.join.is_empty()
                        && end.col == row.start + grapheme_columns(&row.text))
                    {
                        break;
                    }
                    let width = identifier_width(next.text.graphemes(true));
                    if width == 0 {
                        break;
                    }
                    end = Point {
                        row: end.row + 1,
                        col: next.start + width,
                    };
                }
            }
            return Some((start, end));
        }
        col = next;
    }
    None
}

/// Identify the displayed text through the end of the word. Material appended
/// afterward should not break a double-click on the same unchanged target.
pub fn word_fingerprint(rows: &[RowCopy], start: Point, end: Point) -> u64 {
    let mut hash = DefaultHasher::new();
    for row in &rows[start.row..end.row] {
        row.start.hash(&mut hash);
        row.text.hash(&mut hash);
    }
    let row = &rows[end.row];
    let (_, byte) = boundaries(&row.text, 0, end.col.saturating_sub(row.start));
    row.start.hash(&mut hash);
    row.text[..byte].hash(&mut hash);
    hash.finish()
}

pub(crate) fn identifier(grapheme: &str) -> bool {
    grapheme.starts_with(|ch: char| ch == '_' || ch.is_alphanumeric())
}

fn identifier_width<'a>(graphemes: impl Iterator<Item = &'a str>) -> usize {
    graphemes
        .take_while(|g| identifier(g))
        .map(UnicodeWidthStr::width)
        .sum()
}

fn grapheme_columns(text: &str) -> usize {
    text.graphemes(true).map(UnicodeWidthStr::width).sum()
}

/// Extract the selected text. Rows are joined at hard breaks with `\n` and at
/// soft wraps with a space only when the wrapper dropped one. Partial first
/// and last rows keep their selected substrings and leading indentation.
pub fn extract(rows: &[RowCopy], start: Point, end: Point) -> Option<String> {
    if start.row >= rows.len() {
        return None;
    }
    let end_row = end.row.min(rows.len().saturating_sub(1));
    let mut out = String::new();
    let mut started = false;
    let mut previous: Option<(usize, &RowCopy)> = None;
    for (row, copy) in rows
        .iter()
        .enumerate()
        .skip(start.row)
        .take(end_row - start.row + 1)
    {
        if !copy.selectable {
            continue;
        }
        let (from, to) = match (row == start.row, row == end.row) {
            (true, true) => (start.col.min(end.col), start.col.max(end.col)),
            (true, false) => (start.col, usize::MAX),
            (false, true) => (0, end.col),
            (false, false) => (0, usize::MAX),
        };
        let from = from.saturating_sub(copy.start);
        let to = to.saturating_sub(copy.start).max(from);
        let part = slice_columns(&copy.text, from, to);
        if started && let Some((previous_row, previous_copy)) = previous {
            if previous_copy.soft && previous_row + 1 == row {
                if !part.is_empty() {
                    out.push_str(&previous_copy.join);
                }
            } else {
                out.push('\n');
            }
        }
        if !part.is_empty() {
            started = true;
        }
        out.push_str(&part);
        previous = Some((row, copy));
    }
    let text: String = out
        .chars()
        .filter(|ch| *ch == '\n' || !ch.is_control())
        .collect();
    (!text.trim().is_empty()).then_some(text)
}

/// Apply the selection tint only to the content columns of a drawn row.
/// Cached lines are cloned by the view before this is called.
pub fn highlight(line: &mut Line<'static>, copy: &RowCopy, from: usize, to: usize, style: Style) {
    if !copy.selectable || from >= to {
        return;
    }
    let content_start = copy.start;
    let content_end = content_start + grapheme_columns(&copy.text);
    let requested_from = from;
    let requested_to = to;
    let from = from.max(content_start);
    let to = to.min(content_end);
    if from >= to {
        if copy.text.is_empty() && requested_to > requested_from {
            line.spans.push(Span::styled(
                " ".repeat(requested_to - requested_from),
                style,
            ));
        }
        return;
    }
    let mut rebuilt = Vec::new();
    let mut column = 0;
    for span in std::mem::take(&mut line.spans) {
        let width = grapheme_columns(&span.content);
        if width == 0 {
            rebuilt.push(span);
            continue;
        }
        if column + width <= from || column >= to {
            rebuilt.push(span);
            column += width;
            continue;
        }
        let (before, selected, after) = split_span(
            &span.content,
            from.saturating_sub(column).min(width),
            to.saturating_sub(column).min(width),
        );
        if !before.is_empty() {
            rebuilt.push(Span::styled(before, span.style));
        }
        if !selected.is_empty() {
            rebuilt.push(Span::styled(selected, span.style.patch(style)));
        }
        if !after.is_empty() {
            rebuilt.push(Span::styled(after, span.style));
        }
        column += width;
    }
    line.spans = rebuilt;
}

/// A substring chosen by display columns, keeping whole graphemes.
pub fn slice_columns(text: &str, start: usize, end: usize) -> String {
    let (start, end) = boundaries(text, start, end);
    text.get(start..end).unwrap_or_default().to_owned()
}

fn split_span(text: &str, start: usize, end: usize) -> (String, String, String) {
    let (start, end) = boundaries(text, start, end);
    (
        text.get(..start).unwrap_or_default().to_owned(),
        text.get(start..end).unwrap_or_default().to_owned(),
        text.get(end..).unwrap_or_default().to_owned(),
    )
}

pub(crate) fn boundaries(text: &str, start: usize, end: usize) -> (usize, usize) {
    let mut start_byte = text.len();
    let mut end_byte = text.len();
    let mut column = 0;
    for (index, grapheme) in text.grapheme_indices(true) {
        let width = grapheme.width();
        if start_byte == text.len() && column + width > start {
            start_byte = index;
        }
        if column >= end {
            end_byte = index;
            break;
        }
        column += width;
    }
    if start_byte > end_byte {
        start_byte = end_byte;
    }
    (start_byte, end_byte)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wrap::RowCopy;
    use ratatui::style::Color;

    fn view() -> View {
        View {
            x: 0,
            y: 0,
            width: 20,
            page: 5,
            top: 10,
            total: 30,
            committed: 20,
        }
    }

    fn soft(text: &str, join: &str) -> RowCopy {
        RowCopy {
            soft: true,
            join: join.to_owned(),
            ..RowCopy::text(text, 0)
        }
    }

    #[test]
    fn partial_rows_and_hard_breaks_are_kept() {
        let rows = [
            RowCopy::text("alpha", 0),
            RowCopy::default(),
            RowCopy::text("beta", 0),
        ];
        let start = Point { row: 0, col: 2 };
        let end = Point { row: 2, col: 2 };
        assert_eq!(extract(&rows, start, end).as_deref(), Some("pha\n\nbe"));
    }

    #[test]
    fn soft_wrap_rejoins_words_and_split_tokens() {
        let rows = [
            soft("alpha", " "),
            soft("beta", ""),
            RowCopy::text("gamma", 0),
        ];
        let start = Point { row: 0, col: 0 };
        let end = Point { row: 2, col: 5 };
        assert_eq!(
            extract(&rows, start, end).as_deref(),
            Some("alpha betagamma")
        );
    }

    #[test]
    fn pipes_indentation_and_content_whitespace_stay() {
        let rows = [RowCopy::text("    printf 'a|b'   | cat", 0)];
        let start = Point { row: 0, col: 0 };
        let end = Point { row: 0, col: 100 };
        assert_eq!(
            extract(&rows, start, end).as_deref(),
            Some("    printf 'a|b'   | cat")
        );
        let trailing = [RowCopy::text("code   ", 0)];
        assert_eq!(extract(&trailing, start, end).as_deref(), Some("code   "));
    }

    #[test]
    fn control_sequences_are_never_emitted() {
        let rows = [RowCopy::text("alpha\x1b[31mred", 0)];
        let start = Point { row: 0, col: 0 };
        let end = Point { row: 0, col: 20 };
        assert_eq!(extract(&rows, start, end).as_deref(), Some("alpha[31mred"));
    }

    #[test]
    fn wide_and_combining_graphemes_do_not_split() {
        let rows = [RowCopy::text("漢🧠e\u{301}z", 0)];
        let select = |from, to| {
            extract(
                &rows,
                Point { row: 0, col: from },
                Point { row: 0, col: to },
            )
        };
        assert_eq!(select(0, 2).as_deref(), Some("漢"));
        assert_eq!(select(2, 4).as_deref(), Some("🧠"));
        assert_eq!(select(4, 6).as_deref(), Some("e\u{301}z"));
        assert_eq!(select(3, 5).as_deref(), Some("🧠e\u{301}"));
    }

    #[test]
    fn word_boundaries_keep_identifiers_and_whole_symbol_graphemes() {
        let rows = [RowCopy::text("log_id42. 漢字e\u{301} 👩‍💻!", 3)];
        let word = |col| {
            let (start, end) = word_at(&rows, Point { row: 0, col })?;
            extract(&rows, start, end)
        };
        assert_eq!(word(2), None, "gutter");
        assert_eq!(word(6).as_deref(), Some("log_id42"));
        assert_eq!(word(11).as_deref(), Some("."));
        assert_eq!(word(12), None, "space");
        assert_eq!(
            word(14).as_deref(),
            Some("漢字e\u{301}"),
            "inside a wide glyph"
        );
        assert_eq!(
            word(17).as_deref(),
            Some("漢字e\u{301}"),
            "inside a combining grapheme"
        );
        assert_eq!(word(20).as_deref(), Some("👩‍💻"));
        assert_eq!(word(21).as_deref(), Some("!"));
        assert_eq!(word(22), None, "padding");
        assert!(word_at(&[RowCopy::hidden()], Point { row: 0, col: 0 }).is_none());
    }

    #[test]
    fn words_join_across_split_tokens_but_not_across_spaces_or_hard_breaks() {
        let rows = [
            soft("before abc_", ""),
            soft("def_", ""),
            soft("ghi", " "),
            RowCopy::text("different", 0),
            RowCopy::text("next", 0),
        ];
        let word = |row, col| {
            let (start, end) = word_at(&rows, Point { row, col })?;
            extract(&rows, start, end)
        };
        assert_eq!(word(0, 9).as_deref(), Some("abc_def_ghi"));
        assert_eq!(word(1, 2).as_deref(), Some("abc_def_ghi"));
        assert_eq!(word(2, 0).as_deref(), Some("abc_def_ghi"));
        assert_eq!(word(3, 0).as_deref(), Some("different"));
        assert_eq!(word(4, 0).as_deref(), Some("next"));

        // Some adjacent graphemes measure differently as a whole string.
        // Keep the word range in the same per-grapheme columns as extraction.
        let rows = [soft("بلا", ""), RowCopy::text("لغة", 0)];
        let (start, end) = word_at(&rows, Point { row: 1, col: 0 }).unwrap();
        assert_eq!(extract(&rows, start, end).as_deref(), Some("بلالغة"));
    }

    #[test]
    fn forced_wrap_does_not_split_the_selected_emoji() {
        let rows: Vec<_> = crate::wrap::wrap_rows(&[Span::raw("abcd👩‍💻efgh")], 6, &[], &[])
            .into_iter()
            .map(|row| row.copy)
            .collect();
        let (start, end) = word_at(&rows, Point { row: 0, col: 4 }).unwrap();
        assert_eq!(extract(&rows, start, end).as_deref(), Some("👩‍💻"));
    }

    #[test]
    fn forward_backward_and_same_row_ranges_normalize() {
        let mut selection = Selection::default();
        selection.set_view(view());
        selection.begin(Point { row: 12, col: 8 });
        selection.extend(Point { row: 12, col: 3 }, None, Instant::now());
        assert_eq!(
            selection.range(),
            Some((Point { row: 12, col: 3 }, Point { row: 12, col: 8 }))
        );
        assert_eq!(selection.columns(12), Some((3, 8)));
        assert!(selection.finish().is_some());

        selection.begin(Point { row: 12, col: 5 });
        selection.extend(Point { row: 11, col: 7 }, None, Instant::now());
        assert_eq!(selection.columns(11), Some((7, 20)));
        assert_eq!(selection.columns(12), Some((0, 5)));
        selection.finish();
        assert_eq!(selection.columns(12), Some((0, 5)));
    }

    #[test]
    fn clicks_and_empty_selections_do_not_finish() {
        let mut selection = Selection::default();
        selection.set_view(view());
        selection.begin(Point { row: 12, col: 4 });
        assert!(selection.finish().is_none());
        assert!(!selection.active());

        selection.begin(Point { row: 12, col: 4 });
        selection.extend(Point { row: 12, col: 4 }, None, Instant::now());
        assert!(selection.finish().is_none());
        assert!(!selection.active());
    }

    #[test]
    fn auto_scroll_is_deadline_driven_and_bounded() {
        let now = Instant::now();
        let mut selection = Selection::default();
        selection.set_view(view());
        selection.begin(Point { row: 14, col: 2 });
        selection.extend(Point { row: 14, col: 2 }, Some((Direction::Down, 4)), now);
        assert_eq!(selection.deadline(), Some(now + AUTO_SCROLL_STEP));
        assert_eq!(selection.auto_due(now), None);
        assert_eq!(
            selection.auto_due(now + AUTO_SCROLL_STEP),
            Some(Direction::Down)
        );
        selection.continue_auto(now + AUTO_SCROLL_STEP);
        assert_eq!(
            selection.auto_due(now + AUTO_SCROLL_MAX),
            None,
            "a lost release cannot scroll forever"
        );
        assert_eq!(selection.deadline(), None);
    }

    #[test]
    fn auto_scroll_stops_when_a_growing_page_moves_the_edge_away() {
        let now = Instant::now();
        let mut selection = Selection::default();
        selection.set_view(view());
        selection.begin(Point { row: 12, col: 2 });
        selection.extend(Point { row: 14, col: 4 }, Some((Direction::Down, 4)), now);
        assert!(selection.deadline().is_some());

        selection.set_view(View { page: 6, ..view() });
        assert_eq!(selection.deadline(), None);
        assert_eq!(selection.range().unwrap().1.row, 14);
    }

    #[test]
    fn resize_or_smaller_transcript_cancels_coordinates() {
        let mut selection = Selection::default();
        selection.set_view(view());
        selection.begin(Point { row: 12, col: 0 });
        selection.extend(Point { row: 12, col: 4 }, None, Instant::now());
        let mut resized = view();
        resized.width = 21;
        selection.set_view(resized);
        assert!(!selection.active());

        selection.begin(Point { row: 12, col: 0 });
        selection.extend(Point { row: 12, col: 4 }, None, Instant::now());
        let mut shorter = view();
        shorter.total = 12;
        selection.set_view(shorter);
        assert!(!selection.active());
    }

    #[test]
    fn highlight_splits_only_the_selected_content() {
        let style = Style::default().bg(Color::Red);
        let copy = RowCopy::text("abcdef", 0);
        let mut line = Line::from("abcdef");
        highlight(&mut line, &copy, 1, 5, style);
        assert_eq!(line.to_string(), "abcdef");
        let tinted: String = line
            .spans
            .iter()
            .filter(|span| span.style.bg == Some(Color::Red))
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(tinted, "bcde");

        let mut blank = Line::default();
        highlight(&mut blank, &RowCopy::default(), 2, 6, style);
        assert_eq!(blank.to_string(), "    ");
    }
}
