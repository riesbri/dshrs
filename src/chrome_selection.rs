//! Read-only mouse selection over composer chrome: the model/effort title
//! and the footer row.
//!
//! The view says where each row's text was laid out; the text itself is read
//! back from the final frame, after overlays, so only drawn cells are ever
//! selectable. A press snapshots its row. Until release that row is drawn
//! from the snapshot, so a counter ticking underneath cannot move text under
//! the highlight, and the copy is taken from the same snapshot. Nothing else
//! is held back: Harness state and the rest of the frame stay live. After
//! release the highlight stays only while the live cells still match.
use crate::{
    select::{Point, boundaries, nearby_click, slice_columns, word_at},
    wrap::RowCopy,
};
use ratatui::{
    buffer::{Buffer, Cell},
    layout::Rect,
    style::Style,
};
use std::{ops::Range, time::Instant};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

type Press = ((u16, u16), Instant);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chrome {
    Title,
    Footer,
}

/// Where one chrome row's text was laid out. `runs` are absolute screen
/// columns; borders, outer padding and the fill between runs are not text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub kind: Chrome,
    pub area: Rect,
    pub runs: Vec<Range<u16>>,
}

/// One row as drawn: its cells (to redraw it unchanged during a drag) and
/// the text of each run, starting at an absolute column.
#[derive(Clone)]
struct Row {
    kind: Chrome,
    area: Rect,
    cells: Vec<Cell>,
    runs: Vec<(u16, String)>,
}

struct Held {
    row: Row,
    anchor: u16,
    end: u16,
    dragging: bool,
}

#[derive(Default)]
pub struct ChromeSelection {
    rows: Vec<Row>,
    held: Option<Held>,
    press: Option<Press>,
    last_word: Option<(Press, Chrome, Range<u16>, String)>,
}

impl ChromeSelection {
    pub fn active(&self) -> bool {
        self.held.is_some()
    }

    pub fn dragging(&self) -> bool {
        self.held.as_ref().is_some_and(|held| held.dragging)
    }

    /// The highlighted text, if any.
    pub fn text(&self) -> Option<String> {
        let held = self.held.as_ref()?;
        held.row.text(held.range())
    }

    pub fn cancel(&mut self) {
        self.held = None;
        self.reset_clicks();
    }

    pub fn reset_clicks(&mut self) {
        self.press = None;
        self.last_word = None;
    }

    /// Record the rows of the final frame, then draw the held selection on
    /// it. A row that moved, resized or disappeared ends the selection.
    pub fn present(&mut self, buffer: &mut Buffer, targets: &[Target], style: Style) {
        self.rows = targets
            .iter()
            .filter_map(|target| Row::read(buffer, target))
            .collect();
        let Some(held) = &self.held else {
            return;
        };
        let live = self
            .rows
            .iter()
            .any(|row| row.kind == held.row.kind && row.area == held.row.area);
        let range = held.range();
        let keep = live
            && if held.dragging {
                held.row.restore(buffer);
                true
            } else {
                held.row.unchanged(buffer, range.clone())
            };
        if keep {
            for cells in held.row.columns(range) {
                buffer.set_style(cells, style);
            }
        } else {
            self.cancel();
        }
    }

    /// A press on a drawn row's text, or just past the end of a run to
    /// start a reverse drag, owns the gesture.
    pub fn down(&mut self, x: u16, y: u16, now: Instant) -> bool {
        let Some(row) = self.rows.iter().find(|row| {
            row.area.y == y
                && row
                    .runs
                    .iter()
                    .any(|(start, text)| (*start..=start + width(text)).contains(&x))
        }) else {
            self.cancel();
            return false;
        };
        let row = row.clone();
        if self.dragging() {
            self.reset_clicks();
        }
        self.press = Some(((x, y), now));
        self.held = Some(Held {
            row,
            anchor: x,
            end: x,
            dragging: true,
        });
        true
    }

    /// The row is its own target: only the column moves the endpoint.
    pub fn extend(&mut self, x: u16) {
        self.reset_clicks();
        if let Some(held) = self.held.as_mut().filter(|held| held.dragging) {
            held.end = held.row.clamp(x);
        }
    }

    /// Finish the gesture with the text to copy. A plain click copies
    /// nothing; a second click on the same word copies that word.
    pub fn up(&mut self, x: u16, y: u16) -> Option<String> {
        let mut held = self.held.take().filter(|held| held.dragging)?;
        held.dragging = false;
        if let Some(press) = self.press.take().filter(|press| press.0 == (x, y)) {
            let previous = self.last_word.take();
            let word = held.row.word_at(x)?;
            let text = held.row.text(word.clone())?;
            // The same word drawn the same way: a counter that ticked
            // between the clicks is a different target.
            if previous.is_some_and(|(before, kind, range, copied)| {
                nearby_click(press, before)
                    && kind == held.row.kind
                    && range == word
                    && copied == text
            }) {
                held.anchor = word.start;
                held.end = word.end;
                self.held = Some(held);
                return Some(text);
            }
            self.last_word = Some((press, held.row.kind, word, text));
            return None;
        }
        self.reset_clicks();
        held.end = held.row.clamp(x);
        let range = held.range();
        if range.is_empty() {
            return None;
        }
        let text = held.row.text(range)?;
        self.held = Some(held);
        Some(text)
    }
}

impl Held {
    fn range(&self) -> Range<u16> {
        self.anchor.min(self.end)..self.anchor.max(self.end)
    }
}

impl Row {
    fn read(buffer: &Buffer, target: &Target) -> Option<Self> {
        let area = Rect {
            height: 1,
            ..target.area
        }
        .intersection(buffer.area);
        if area.is_empty() {
            return None;
        }
        let runs = target
            .runs
            .iter()
            .filter_map(|run| {
                let end = run.end.min(area.right());
                let mut x = run.start.max(area.x);
                let start = x;
                let mut text = String::new();
                while x < end {
                    let symbol = buffer[(x, area.y)].symbol();
                    text.push_str(symbol);
                    x = x.saturating_add(symbol.width().max(1) as u16);
                }
                (!text.is_empty()).then_some((start, text))
            })
            .collect::<Vec<_>>();
        (!runs.is_empty()).then(|| Self {
            kind: target.kind,
            area,
            cells: (area.x..area.right())
                .map(|x| buffer[(x, area.y)].clone())
                .collect(),
            runs,
        })
    }

    fn clamp(&self, x: u16) -> u16 {
        x.clamp(self.area.x, self.area.right())
    }

    fn restore(&self, buffer: &mut Buffer) {
        for (x, cell) in (self.area.x..).zip(&self.cells) {
            buffer[(x, self.area.y)] = cell.clone();
        }
    }

    /// The columns of whole graphemes a range touches, run by run: exactly
    /// the cells whose text `text` copies.
    fn columns(&self, range: Range<u16>) -> impl Iterator<Item = Rect> + '_ {
        let y = self.area.y;
        self.runs.iter().filter_map(move |(start, text)| {
            let (from, to) = local(*start, &range);
            let (from, to) = boundaries(text, from, to);
            let x = start + width(&text[..from]);
            let end = start + width(&text[..to]);
            (end > x).then_some(Rect::new(x, y, end - x, 1))
        })
    }

    fn unchanged(&self, buffer: &Buffer, range: Range<u16>) -> bool {
        self.columns(range).all(|cells| {
            cells.positions().all(|position| {
                buffer[position].symbol()
                    == self.cells[usize::from(position.x - self.area.x)].symbol()
            })
        })
    }

    /// Selected text, run by run. Runs are joined by one space: the fill
    /// between them is layout, not text.
    fn text(&self, range: Range<u16>) -> Option<String> {
        let parts: Vec<String> = self
            .runs
            .iter()
            .map(|(start, text)| {
                let (from, to) = local(*start, &range);
                slice_columns(text, from, to)
            })
            .filter(|part| !part.is_empty())
            .collect();
        let text = parts.join(" ");
        (!text.trim().is_empty()).then_some(text)
    }

    fn word_at(&self, x: u16) -> Option<Range<u16>> {
        self.runs.iter().find_map(|(start, text)| {
            let col = usize::from(x.checked_sub(*start)?);
            let (from, to) = word_at(&[RowCopy::text(text.as_str(), 0)], Point { row: 0, col })?;
            Some(start + from.col as u16..start + to.col as u16)
        })
    }
}

/// A screen range in a run's own columns.
fn local(start: u16, range: &Range<u16>) -> (usize, usize) {
    (
        usize::from(range.start.saturating_sub(start)),
        usize::from(range.end.saturating_sub(start)),
    )
}

fn width(text: &str) -> u16 {
    text.graphemes(true)
        .map(UnicodeWidthStr::width)
        .sum::<usize>() as u16
}
