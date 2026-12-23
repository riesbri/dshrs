//! Mouse ownership and a local scroll window for the normal composer.
use crate::{
    composer::{Composer, Layout, SelectedRange},
    select::{Direction, Point, Selection, View, nearby_click},
};
use std::time::Instant;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

type Press = ((u16, u16), Instant);

#[derive(Default)]
pub struct ComposerSelection {
    // This geometry is independent of the transcript, which can keep
    // streaming and scrolling normally while the draft is selected.
    drag: Selection,
    layout: Option<Layout>,
    revision: u64,
    copied: Option<SelectedRange>,
    press: Option<Press>,
    last_word: Option<(Press, SelectedRange)>,
    /// First row shown while the wheel, a drag or a click, not the caret,
    /// owns the window of a long draft.
    scroll_top: Option<usize>,
    /// The caret is about to move to a clicked cell, which must neither
    /// scroll the text nor forget the click (it may start a double-click).
    placed: bool,
}

impl ComposerSelection {
    pub fn active(&self) -> bool {
        self.drag.dragging() || self.copied.is_some()
    }

    pub fn dragging(&self) -> bool {
        self.drag.dragging()
    }

    pub fn cancel(&mut self) {
        // Keep the last frame for the next press, unless it was invalidated.
        self.drag.cancel();
        self.reset_clicks();
        self.copied = None;
        self.scroll_top = None;
    }

    /// Shows the caret's rows again.
    pub fn follow_caret(&mut self) {
        self.scroll_top = None;
    }

    /// Whether the pointer is over the draft's text.
    pub fn contains(&self, x: u16, y: u16) -> bool {
        self.drag.point_at(x, y).is_some()
    }

    /// Scrolls a draft too long for its box. False when it all fits.
    pub fn wheel(&mut self, down: bool, rows: usize) -> bool {
        let Some(view) = self.drag.view().filter(|view| view.total > view.page) else {
            return false;
        };
        self.drag.cancel();
        self.reset_clicks();
        let top = if down {
            view.top + rows
        } else {
            view.top.saturating_sub(rows)
        }
        .min(view.total - view.page);
        self.scroll_top = Some(top);
        // Reports can outrun frames; the next one continues from here.
        self.drag.set_view(View { top, ..view });
        true
    }

    /// The draft position under a plain click, which the caret moves to.
    pub fn place(&mut self, x: u16, y: u16) -> Option<usize> {
        let point = self.point_at(x, y)?;
        let view = self.drag.view()?;
        let at = self.layout().source_at(point)?;
        self.placed = true;
        self.scroll_top = (view.total > view.page).then_some(view.top);
        Some(at)
    }

    pub fn invalidate(&mut self) {
        *self = Self::default();
    }

    pub fn reset_clicks(&mut self) {
        self.press = None;
        self.last_word = None;
    }

    pub fn reconcile(&mut self, draft: &Composer) {
        if self.revision != draft.revision() {
            self.invalidate();
        }
    }

    /// Use only the text cells and row slice actually drawn. A local scroll
    /// changes `top`; a change in geometry invalidates even a pending click.
    pub fn present(&mut self, layout: Layout, revision: u64, mut view: View) -> View {
        let placed = std::mem::take(&mut self.placed);
        if self.revision != revision
            || self
                .layout
                .as_ref()
                .is_some_and(|old| old.cursor != layout.cursor && !placed)
            || self.drag.view().is_some_and(|old| {
                View {
                    top: view.top,
                    ..old
                } != view
            })
        {
            self.cancel();
        }
        if let Some(top) = self.scroll_top {
            view.top = top.min(view.total.saturating_sub(view.page));
        }
        self.revision = revision;
        self.layout = Some(layout);
        self.drag.set_view(view);
        view
    }

    #[cfg(test)]
    pub fn view(&self) -> Option<View> {
        self.drag.view()
    }

    pub fn layout(&self) -> &Layout {
        self.layout
            .as_ref()
            .expect("composer layout just presented")
    }

    pub fn range(&self) -> Option<SelectedRange> {
        if let Some((start, end)) = self.drag.range() {
            self.layout().selection_range(start, end)
        } else {
            self.copied.clone()
        }
    }

    pub fn down(&mut self, x: u16, y: u16, now: Instant) -> bool {
        let Some(point) = self.point_at(x, y) else {
            self.cancel();
            return false;
        };
        if self.dragging() {
            self.reset_clicks();
        }
        self.press = Some(((x, y), now));
        self.copied = None;
        self.drag.begin(point);
        true
    }

    fn point_at(&self, x: u16, y: u16) -> Option<Point> {
        if let Some(point) = self.drag.point_at(x, y) {
            return Some(point);
        }
        // An exactly full row has an exclusive endpoint in the right margin,
        // useful for starting a reverse drag without including another row.
        let view = self.drag.view()?;
        let row = usize::from(y.checked_sub(view.y)?);
        if view.width == 0 || x != view.x + view.width as u16 || row >= view.page {
            return None;
        }
        let row = view.top + row;
        let width: usize = self
            .layout()
            .rows
            .get(row)?
            .graphemes(true)
            .map(UnicodeWidthStr::width)
            .sum();
        (width == view.width).then_some(Point { row, col: width })
    }

    pub fn extend(&mut self, x: u16, y: u16, now: Instant) {
        self.reset_clicks();
        let Some((point, mut edge)) = self.drag.point_clamped(x, y) else {
            self.cancel();
            return;
        };
        if let Some(view) = self.drag.view() {
            // A one-row window has two edges at the same cell. Use the rows
            // outside it to tell the two directions apart.
            if view.page == 1 {
                edge = match y.cmp(&view.y) {
                    std::cmp::Ordering::Less => Some(Direction::Up),
                    std::cmp::Ordering::Greater => Some(Direction::Down),
                    std::cmp::Ordering::Equal => None,
                };
            }
            edge = edge.filter(|direction| Self::can_scroll(view, *direction));
        }
        self.drag
            .extend(point, edge.map(|direction| (direction, y)), now);
    }

    pub fn up(&mut self, x: u16, y: u16, now: Instant) -> Option<SelectedRange> {
        if !self.dragging() {
            return None;
        }
        let range = if let Some(press) = self.press.take().filter(|p| p.0 == (x, y)) {
            let word = self
                .drag
                .point_at(x, y)
                .and_then(|point| self.layout().word_at(point));
            if let Some(word) = word {
                if self.last_word.as_ref().is_some_and(|(previous, range)| {
                    nearby_click(press, *previous) && word == *range
                }) {
                    self.last_word = None;
                    Some(word)
                } else {
                    self.last_word = Some((press, word));
                    None
                }
            } else {
                self.last_word = None;
                None
            }
        } else {
            self.reset_clicks();
            self.drag.point_clamped(x, y).and_then(|(point, _)| {
                self.drag.extend(point, None, now);
                self.range()
            })
        };
        self.drag.clear();
        self.copied.clone_from(&range);
        range
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.drag.deadline()
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        let Some(direction) = self.drag.auto_due(now) else {
            return false;
        };
        let Some(view) = self.drag.view().filter(|v| Self::can_scroll(*v, direction)) else {
            self.drag.stop_auto();
            return false;
        };
        self.scroll_top = Some(match direction {
            Direction::Up => view.top - 1,
            Direction::Down => view.top + 1,
        });
        self.drag.keep_edge(direction);
        self.drag.continue_auto(now);
        true
    }

    fn can_scroll(view: View, direction: Direction) -> bool {
        match direction {
            Direction::Up => view.top > 0,
            Direction::Down => view.top + view.page < view.total,
        }
    }
}
