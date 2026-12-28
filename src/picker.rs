use crate::{app::Tone, composer::Composer, theme, transcript::truncate};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
};
use unicode_width::UnicodeWidthStr;

/// One choice in a [`Picker`].
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub label: String,
    pub badge: Option<(String, Tone)>,
    pub detail: String,
    /// Extra text matched by the filter but never drawn in the row, such as
    /// a session's full path or ID when the row shows only a short summary.
    pub search: String,
    /// What choosing this item means to the owner of the picker.
    pub value: String,
}

/// Separates a stacked row's badge from its detail on the metadata line.
const BADGE_SEPARATOR: &str = " · ";

/// The rendered badge text and its tone style.
fn badge_appearance(badge: &(Cow<'_, str>, Tone), t: &theme::Theme) -> (String, Style) {
    let (mark, color) = match badge.1 {
        Tone::Info => ("✓", t.good),
        Tone::Warning => ("▲", t.warn),
        Tone::Error => ("✕", t.bad),
    };
    let text = if badge.0.is_empty() {
        mark.to_owned()
    } else {
        format!("{mark} {}", badge.0)
    };
    (text, t.fg(color))
}

/// What the picker is focused on.
#[derive(Clone, Debug)]
enum Focus {
    /// Index into the visible rows.
    Row(usize),
    /// Index into `items` for the previously focused value that still exists
    /// but no longer passes the filter (for example its label changed on
    /// refresh).
    Hidden(usize),
    /// The previously focused value disappeared (for example an evicted run)
    /// and must not slide onto whichever row now occupies the old index.
    Lost,
}

/// A filterable, keyboard-driven list in a centered dialog.
pub struct Picker {
    pub title: String,
    pub hint: String,
    pub items: Vec<Item>,
    /// Shown instead of items while they load or when there are none.
    pub empty: String,
    /// Shown when items exist but the filter hides all of them. Empty
    /// keeps the generic "No matches"; owners of truncated lists set a
    /// message that distinguishes "not shown" from "does not exist".
    pub no_matches: String,
    pub query: Composer,
    filter_hint: String,
    selected: Focus,
    /// Two rows per item: the label on its own full-width line, then the
    /// detail beneath it. Used where state, summary and context must stay
    /// legible at narrow widths.
    stacked: bool,
    /// Keep a badge column even while no row has a badge, so selecting the
    /// first row or clearing the last one does not shift the details.
    reserve_badge: bool,
    /// Widest the dialog may grow; defaults to 96 columns.
    max_width: u16,
    /// Always use the full `max_width`, so the dialog keeps its size while
    /// its rows load, refresh or are filtered.
    steady: bool,
    /// A quick choice: opens right above the composer, over an undimmed
    /// transcript, instead of floating in the middle of the screen.
    docked: bool,
    /// First row shown while the wheel, not the selection, owns the list.
    top: Cell<Option<u32>>,
    /// First row last drawn, and the last one that still fills the list.
    drawn: Cell<(u32, u32)>,
    /// Indices into `items` drawn on the last frame, for lazy metadata reads.
    rendered: RefCell<Vec<usize>>,
}

pub enum Choice {
    Stay,
    Close,
    Chose(String),
}

/// Sanitized presentation copy of one item; the picker's stored [`Item`]
/// remains raw for filtering and selection identity.
struct ShownItem<'a> {
    label: Cow<'a, str>,
    detail: Cow<'a, str>,
    badge: Option<(Cow<'a, str>, Tone)>,
}

impl Picker {
    pub fn new(title: &str, hint: &str, empty: &str) -> Self {
        Self {
            title: title.into(),
            hint: hint.into(),
            items: Vec::new(),
            empty: empty.into(),
            no_matches: String::new(),
            query: Composer::default(),
            filter_hint: "Search…".into(),
            selected: Focus::Row(0),
            stacked: false,
            reserve_badge: false,
            max_width: 96,
            steady: false,
            docked: false,
            top: Cell::new(None),
            drawn: Cell::new((0, 0)),
            rendered: RefCell::new(Vec::new()),
        }
    }

    /// Keep the dialog as wide as `max_width` allows, whatever its rows need.
    pub fn steady(mut self) -> Self {
        self.steady = true;
        self
    }

    /// Open above the composer (see [`Self::render_in`]).
    pub fn docked(mut self) -> Self {
        self.docked = true;
        self
    }

    /// Let the dialog grow up to `width` columns when the terminal allows it.
    pub fn max_width(mut self, width: u16) -> Self {
        self.max_width = width;
        self
    }

    pub fn with_items(mut self, items: Vec<Item>) -> Self {
        self.set_items(items);
        self
    }

    pub fn filter_hint(mut self, hint: &str) -> Self {
        self.filter_hint = hint.into();
        self
    }

    /// Reserve the badge column even when no row currently has a badge.
    pub fn reserve_badge(mut self) -> Self {
        self.reserve_badge = true;
        self
    }

    /// Render each item as a full-width label followed by its detail line.
    pub fn stacked(mut self) -> Self {
        self.stacked = true;
        self
    }

    pub fn set_stacked(&mut self, stacked: bool) {
        self.stacked = stacked;
        self.rendered.borrow_mut().clear();
    }

    /// New page, not a refresh of the list the filter/selection belonged to.
    pub fn set_page_items(&mut self, items: Vec<Item>) {
        self.query.clear();
        self.selected = Focus::Row(0);
        self.top.set(None);
        self.items = items;
        self.rendered.borrow_mut().clear();
    }

    /// Replaces the items, keeping the filter and the selected value if present.
    pub fn set_items(&mut self, items: Vec<Item>) {
        let previous = self.current().map(|item| item.value.clone());
        self.items = items;
        self.rendered.borrow_mut().clear();
        self.selected = Focus::Row(
            previous
                .and_then(|value| self.visible().position(|item| item.value == value))
                .unwrap_or(0),
        );
    }

    /// Replaces a live list while keeping the focused value. If the focused
    /// value is gone, the picker has no selection until the user explicitly
    /// moves or types, so Enter cannot act on a different row at the old
    /// index. A focused value whose own label or detail changed may fall out
    /// of the unchanged filter; it stays the target so Enter still acts on it.
    pub fn refresh_items(&mut self, items: Vec<Item>) {
        let previous = self.current().map(|item| item.value.clone());
        self.items = items;
        self.rendered.borrow_mut().clear();
        if let Some(value) = previous {
            self.selected = if let Some(index) = self.visible().position(|item| item.value == value)
            {
                Focus::Row(index)
            } else if let Some(index) = self.items.iter().position(|item| item.value == value) {
                Focus::Hidden(index)
            } else {
                Focus::Lost
            };
        } else if !matches!(self.selected, Focus::Lost) {
            // The query hid every row; the index-based selection stays valid.
            self.selected = Focus::Row(0);
        }
    }

    /// True when the focused value disappeared from the latest refresh.
    pub fn selection_lost(&self) -> bool {
        matches!(self.selected, Focus::Lost)
    }

    /// Require a fresh selection: Enter is inert until the user explicitly
    /// moves or types, even if rows are still shown.
    pub fn invalidate_selection(&mut self) {
        self.selected = Focus::Lost;
    }

    /// The one filter rule shared by display, selection and bulk actions.
    fn matches(item: &Item, query: &str) -> bool {
        query.is_empty()
            || item.label.to_lowercase().contains(query)
            || item.detail.to_lowercase().contains(query)
            || item.search.to_lowercase().contains(query)
    }

    fn visible(&self) -> impl Iterator<Item = &Item> {
        let query = self.query.text().to_lowercase();
        self.items
            .iter()
            .filter(move |item| Self::matches(item, &query))
    }

    /// Indices into `items` of the rows matching the current filter.
    pub fn matching_indices(&self) -> impl Iterator<Item = usize> + '_ {
        let query = self.query.text().to_lowercase();
        self.items
            .iter()
            .enumerate()
            .filter_map(move |(index, item)| Self::matches(item, &query).then_some(index))
    }

    /// Highlights the item with `value`, if shown.
    pub fn select_value(&mut self, value: &str) {
        let found = self.visible().position(|item| item.value == value);
        if let Some(index) = found {
            self.selected = Focus::Row(index);
        }
    }

    pub fn current(&self) -> Option<&Item> {
        match &self.selected {
            Focus::Row(index) => self.visible().nth(*index),
            Focus::Hidden(index) => self.items.get(*index),
            Focus::Lost => None,
        }
    }

    /// The focused item only when it is currently visible under the filter.
    /// `Hidden` keeps a target whose own label fell out of the filter; owners
    /// that must not act on a hidden row use this instead of [`Self::current`].
    pub fn visible_current(&self) -> Option<&Item> {
        match &self.selected {
            Focus::Row(index) => self.visible().nth(*index),
            Focus::Hidden(_) | Focus::Lost => None,
        }
    }

    /// Values of the rows drawn on the last frame, in display order. Owners
    /// use this to fetch details lazily for only what is on screen.
    pub fn rendered_values(&self) -> Vec<String> {
        self.rendered
            .borrow()
            .iter()
            .filter_map(|&index| self.items.get(index))
            .map(|item| item.value.clone())
            .collect()
    }

    fn selected_row(&self) -> Option<usize> {
        match self.selected {
            Focus::Row(index) => Some(index),
            Focus::Hidden(_) | Focus::Lost => None,
        }
    }

    /// Highlights visible row `index` without moving the list under the
    /// pointer that chose it.
    pub fn select_row(&mut self, index: usize) {
        self.selected = Focus::Row(index);
        self.top.set(Some(self.drawn.get().0));
    }

    /// Scrolls the list one row and leaves the selection where it is.
    pub fn wheel(&mut self, down: bool) {
        let (top, last) = self.drawn.get();
        let top = if down { top + 1 } else { top.saturating_sub(1) }.min(last);
        self.drawn.set((top, last));
        self.top.set(Some(top));
    }

    pub fn key(&mut self, key: KeyEvent) -> Choice {
        let count = self.visible().count();
        // Moving or filtering brings the selection back into view.
        if key.code != KeyCode::Enter {
            self.top.set(None);
        }
        match key.code {
            KeyCode::Esc => return Choice::Close,
            KeyCode::Enter => {
                return self
                    .current()
                    .map_or(Choice::Stay, |item| Choice::Chose(item.value.clone()));
            }
            KeyCode::Up | KeyCode::BackTab if count > 0 => {
                self.selected = Focus::Row(match self.selected_row() {
                    Some(index) => index.saturating_sub(1),
                    None => count.saturating_sub(1),
                });
            }
            KeyCode::Down | KeyCode::Tab if count > 0 => {
                self.selected = Focus::Row(match self.selected_row() {
                    Some(index) => (index + 1).min(count.saturating_sub(1)),
                    None => 0,
                });
            }
            KeyCode::PageUp if count > 0 => {
                self.selected = Focus::Row(
                    self.selected_row()
                        .unwrap_or(0)
                        .saturating_sub(8)
                        .min(count.saturating_sub(1)),
                );
            }
            KeyCode::PageDown if count > 0 => {
                self.selected = Focus::Row(
                    self.selected_row()
                        .unwrap_or(0)
                        .saturating_add(8)
                        .min(count.saturating_sub(1)),
                );
            }
            KeyCode::Backspace => {
                self.query.backspace();
                self.selected = Focus::Row(0);
            }
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.query.insert(ch);
                self.selected = Focus::Row(0);
            }
            _ => {}
        }
        Choice::Stay
    }

    pub fn paste(&mut self, text: &str) {
        self.query.paste(&text.replace('\n', " "));
        self.selected = Focus::Row(0);
        self.top.set(None);
    }

    /// Rows of list shown at most; longer lists scroll.
    const ROWS: usize = 14;

    /// Short fixed lists hide the search row until the first typed key.
    fn searchable(&self) -> bool {
        self.items.is_empty() || self.items.len() > 7 || !self.query.text().is_empty()
    }

    /// Shortest dock worth using: a frame and three rows.
    pub const MIN_DOCK: u16 = 5;
    /// Most rows the selected item's description may take in a docked list.
    const NOTE_ROWS: usize = 3;

    /// Draws the dialog with the whole screen to itself.
    pub fn render(&self, frame: &mut Frame) {
        self.render_in(frame, frame.area());
    }

    /// Draws the dialog. A docked picker sits at the bottom of `dock`, the
    /// transcript's area; one too short for it falls back to the centre.
    pub fn render_in(&self, frame: &mut Frame, dock: Rect) {
        let t = theme::get();
        let mut drawn = std::mem::take(&mut *self.rendered.borrow_mut());
        drawn.clear();
        let docked = self.docked && dock.height >= Self::MIN_DOCK;
        if !self.docked {
            crate::dialog::backdrop(frame);
        }
        let area = frame.area();
        let searchable = self.searchable();
        // Sanitize at the presentation boundary only: item values and search
        // fields stay raw for identity, filtering and protocol round-trips.
        let title = crate::display::review_flat(&self.title);
        let sanitized_hint =
            |searchable: bool| crate::display::review_flat(&self.border_hint(searchable));
        let hint = sanitized_hint(searchable);
        let filter_hint = crate::display::review_flat(&self.filter_hint);
        let empty = crate::display::safe_text(&self.empty);
        let no_matches = crate::display::safe_text(&self.no_matches);
        let shown: Vec<ShownItem> = self
            .items
            .iter()
            .map(|item| ShownItem {
                label: crate::display::review_flat_cow(&item.label),
                detail: crate::display::review_flat_cow(&item.detail),
                badge: item
                    .badge
                    .as_ref()
                    .map(|(text, tone)| (crate::display::review_flat_cow(text), *tone)),
            })
            .collect();
        let visible: Vec<usize> = self.matching_indices().collect();
        let labels = shown
            .iter()
            .map(|item| item.label.width())
            .max()
            .unwrap_or(0);
        let badges = shown
            .iter()
            .filter_map(|item| item.badge.as_ref())
            .map(|(badge, _)| badge.width() + 4)
            .max()
            .unwrap_or(0)
            .max(if self.reserve_badge { 4 } else { 0 });
        let details = shown
            .iter()
            .map(|item| item.detail.width())
            .max()
            .unwrap_or(0);
        let stacked_details = shown
            .iter()
            .map(|item| {
                let detail = item.detail.width();
                match item.badge.as_ref() {
                    Some(badge) if detail > 0 => {
                        badge_appearance(badge, t).0.width() + BADGE_SEPARATOR.width() + detail
                    }
                    Some(badge) => badge_appearance(badge, t).0.width(),
                    None => detail,
                }
            })
            .max()
            .unwrap_or(0);
        let main = if self.stacked {
            labels.max(stacked_details) + 6
        } else {
            labels + badges + details + 6
        };
        let content = main
            .max(title.width() + 8)
            .max(hint.width() + 4)
            .max(empty.lines().map(UnicodeWidthStr::width).max().unwrap_or(0) + 4);
        let width = if docked {
            dock.width
        } else if self.steady {
            crate::dialog::fit_width(area, usize::from(self.max_width), self.max_width)
        } else {
            crate::dialog::fit_width(area, content, self.max_width)
        };
        let room = usize::from(width.saturating_sub(4));
        // Where the details do not all fit beside their labels, the list
        // shows labels alone and the selected detail in full beneath them.
        // Sized for the longest one, so moving never resizes the popup.
        let note = |detail: &str| {
            crate::wrap::wrap(
                &[Span::styled(detail.to_owned(), t.subdued())],
                room,
                &[Span::raw("  ")],
                &[Span::raw("  ")],
            )
        };
        let note_rows = if docked && !self.stacked && labels + badges + details + 4 > room {
            shown
                .iter()
                .map(|item| note(&item.detail).len())
                .max()
                .unwrap_or(0)
                .min(Self::NOTE_ROWS)
                // The rule that sets it apart from the list.
                + 1
        } else {
            0
        };
        let message: Vec<Line> = if visible.is_empty() {
            let message: &str = if self.items.is_empty() {
                empty.as_str()
            } else if no_matches.is_empty() {
                "No matches"
            } else {
                no_matches.as_str()
            };
            message
                .lines()
                .flat_map(|line| {
                    crate::wrap::wrap(
                        &[Span::styled(line.to_owned(), t.subdued())],
                        room,
                        &[Span::raw("  ")],
                        &[Span::raw("  ")],
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        // Size by the whole list so filtering does not resize the dialog.
        let per_item = if self.stacked { 2 } else { 1 };
        let list = (self.items.len() * per_item)
            .max(message.len())
            .clamp(1, Self::ROWS);
        let wanted = (list + note_rows) as u16 + if searchable { 2 } else { 0 } + 2;
        let rect = if docked {
            crate::dialog::dock(dock, wanted.max(3))
        } else {
            crate::dialog::place(area, width, wanted.max(3))
        };
        // The frame owns two border rows. The search row takes two more, so
        // only count rows that can actually be drawn: counters and scrolling
        // must use the same capacity as the loop below.
        let inner_height = rect.height.saturating_sub(2);
        let show_search = searchable && inner_height > 2;
        let capacity = usize::from(inner_height.saturating_sub(if show_search { 2 } else { 0 }));
        // On a short terminal the list comes first; the note takes what is left.
        // Its rule alone would say nothing.
        let notes = Some(note_rows.min(capacity.saturating_sub(list.min(3))))
            .filter(|rows| *rows > 1)
            .unwrap_or(0);
        let capacity = capacity - notes;
        // A tall picker can hide the search row for a short list; a very
        // short one hides it for lack of height. Both cases get the hint.
        let hint = sanitized_hint(searchable && show_search);
        let counter =
            (visible.len() > capacity || !self.query.text().is_empty()).then(|| {
                match self.selected_row() {
                    Some(selected) => {
                        format!("{}/{}", (selected + 1).min(visible.len()), visible.len())
                    }
                    None => format!("–/{}", visible.len()),
                }
            });
        let inner = crate::dialog::frame(frame, rect, &title, counter.as_deref(), &hint);
        let room = usize::from(inner.width);
        let mut rows = Vec::new();
        if show_search {
            let (query, caret) = self.query.search_window(room.saturating_sub(2));
            rows.push(Line::from(vec![
                Span::styled("⌕ ", t.accent()),
                if query.is_empty() {
                    Span::styled(filter_hint.as_str(), t.muted())
                } else {
                    Span::styled(query, t.text())
                },
            ]));
            if inner.width > 2 && inner.height > 0 {
                frame.set_cursor_position((inner.x + 2 + caret as u16, inner.y));
            }
            rows.push(Line::styled("─".repeat(room), t.chrome()));
        }
        let list_y = inner.y + rows.len() as u16;
        // Rows are identified by value: a refresh can reorder them.
        let clickable = |index: usize, offset: usize, height: usize| {
            crate::mouse::row(
                Rect::new(inner.x, list_y + offset as u16, inner.width, height as u16),
                index,
                &self.items[visible[index]].value,
            );
        };
        let scrolled = |follow: usize, shown: usize| {
            let last = visible.len().saturating_sub(shown.max(1));
            let start = self
                .top
                .get()
                .map_or(follow, |top| (top as usize).min(last));
            self.drawn.set((start as u32, last as u32));
            start
        };
        let message: Vec<_> = message.into_iter().take(capacity).collect();
        let budget = capacity.saturating_sub(message.len());
        rows.extend(message);
        let selected = self.selected_row();
        let visible_items: Vec<&ShownItem> = visible.iter().map(|&index| &shown[index]).collect();
        if self.stacked {
            let start = if budget >= 2 {
                selected.unwrap_or(0).saturating_sub(budget / 2 - 1)
            } else {
                selected.unwrap_or(0)
            };
            let start = scrolled(start, budget / 2);
            let mut remaining = budget;
            for (index, item) in visible_items.iter().enumerate().skip(start) {
                if remaining == 0 {
                    break;
                }
                drawn.push(visible[index]);
                clickable(index, budget - remaining, remaining.min(2));
                let chosen = selected == Some(index);
                let marker = if chosen {
                    Span::styled("▌ ", t.selection_marker())
                } else {
                    Span::raw("  ")
                };
                let label = truncate(&item.label, room.saturating_sub(2));
                let used = 2 + label.width();
                let mut spans = vec![
                    marker,
                    Span::styled(
                        label,
                        if chosen {
                            t.selection_primary()
                        } else {
                            t.text()
                        },
                    ),
                ];
                if chosen {
                    spans.push(Span::styled(
                        " ".repeat(room.saturating_sub(used)),
                        t.selection_fill(),
                    ));
                }
                rows.push(Line::from(spans));
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
                let secondary = if chosen {
                    t.selection_secondary()
                } else {
                    t.muted()
                };
                let mut used = 2;
                let mut spans = vec![if chosen {
                    Span::styled("  ", t.selection_fill())
                } else {
                    Span::raw("  ")
                }];
                let mut show_detail = true;
                if let Some(badge) = &item.badge {
                    let (text, style) = badge_appearance(badge, t);
                    let shown = truncate(&text, room.saturating_sub(used));
                    let complete = shown.width() == text.width();
                    used += shown.width();
                    spans.push(Span::styled(
                        shown,
                        if chosen { t.selection_on(style) } else { style },
                    ));
                    if complete && !item.detail.is_empty() && used + BADGE_SEPARATOR.width() <= room
                    {
                        spans.push(Span::styled(BADGE_SEPARATOR, secondary));
                        used += BADGE_SEPARATOR.width();
                    } else if !item.detail.is_empty() {
                        show_detail = false;
                    }
                }
                if show_detail {
                    let detail = truncate(&item.detail, room.saturating_sub(used));
                    used += detail.width();
                    if !detail.is_empty() {
                        spans.push(Span::styled(detail, secondary));
                    }
                }
                if chosen {
                    spans.push(Span::styled(
                        " ".repeat(room.saturating_sub(used)),
                        t.selection_fill(),
                    ));
                }
                rows.push(Line::from(spans));
                remaining -= 1;
            }
        } else {
            let labels = visible_items
                .iter()
                .map(|item| item.label.width())
                .max()
                .unwrap_or(0)
                .min(room / 2);
            // One badge column, so details line up whether or not a row has one.
            // A badge needs a mark, a space and text; below two cells it is
            // dropped rather than subtracted past zero.
            let badges = visible_items
                .iter()
                .filter_map(|item| item.badge.as_ref())
                .map(|(badge, _)| badge.width() + 4)
                .max()
                .unwrap_or(0)
                .max(if self.reserve_badge { 4 } else { 0 })
                // Without details beside it, a badge has room to spare.
                .min(if note_rows > 0 { room / 2 } else { room / 4 });
            let start = selected
                .unwrap_or(0)
                .saturating_sub(budget.saturating_sub(1));
            let start = scrolled(start, budget);
            let count = visible_items.len().saturating_sub(start).min(budget);
            drawn.extend(visible.iter().skip(start).take(count).copied());
            for (index, item) in visible_items.iter().enumerate().skip(start).take(count) {
                clickable(index, index - start, 1);
                let chosen = selected == Some(index);
                let label = truncate(&item.label, labels);
                let mut spans = vec![
                    if chosen {
                        Span::styled("▌ ", t.selection_marker())
                    } else {
                        Span::raw("  ")
                    },
                    Span::styled(
                        format!(
                            "{label}{}",
                            " ".repeat(labels.saturating_sub(label.width()) + 2)
                        ),
                        if chosen {
                            t.selection_primary()
                        } else {
                            t.text()
                        },
                    ),
                ];
                let mut used = labels + 4;
                if badges >= 2 {
                    let (badge, style) = match &item.badge {
                        Some(badge) => {
                            // An empty badge text is marker-only (a selection
                            // tick), so it needs one cell rather than mark+space.
                            let (text, style) = badge_appearance(badge, t);
                            let pad = if badge.0.is_empty() { 1 } else { 2 };
                            (truncate(&text, badges.saturating_sub(pad)), style)
                        }
                        None => (String::new(), t.text()),
                    };
                    let badge = format!(
                        "{badge}{}",
                        " ".repeat(badges.saturating_sub(badge.width()))
                    );
                    used += badge.width();
                    spans.push(Span::styled(
                        badge,
                        if chosen { t.selection_on(style) } else { style },
                    ));
                }
                let detail = if note_rows > 0 {
                    String::new()
                } else {
                    truncate(&item.detail, room.saturating_sub(used))
                };
                used += detail.width();
                spans.push(Span::styled(
                    detail,
                    if chosen {
                        t.selection_secondary()
                    } else {
                        t.muted()
                    },
                ));
                if chosen {
                    // Extend the selection across the dialog.
                    spans.push(Span::styled(
                        " ".repeat(room.saturating_sub(used)),
                        t.selection_fill(),
                    ));
                }
                rows.push(Line::from(spans));
            }
        }
        *self.rendered.borrow_mut() = drawn;
        if notes > 0
            && let Some(item) = selected.and_then(|index| visible_items.get(index))
        {
            // Bottom-aligned, so filtering the list does not move it.
            rows.resize(
                usize::from(inner.height).saturating_sub(notes),
                Line::default(),
            );
            rows.push(Line::styled("─".repeat(room), t.chrome()));
            rows.extend(note(&item.detail).into_iter().take(notes - 1));
        }
        frame.render_widget(Paragraph::new(rows), inner);
    }

    /// The bottom-border hint. Short fixed lists hide the search row until
    /// the first keystroke, so say that filtering is available instead.
    fn border_hint(&self, searchable: bool) -> String {
        if self.items.is_empty() {
            // The empty message already says what the hint would repeat, such
            // as the error of a failed read. Keys always stay.
            let shown: Vec<_> = self
                .hint
                .split(" · ")
                .filter(|part| {
                    part.split(' ').next().is_some_and(crate::dialog::is_key)
                        || !self.empty.contains(part.trim())
                })
                .collect();
            return shown.join(" · ");
        }
        if searchable || self.items.len() < 2 || self.hint.to_ascii_lowercase().contains("filter") {
            return self.hint.clone();
        }
        if self.hint.trim().is_empty() {
            "type to filter".into()
        } else {
            format!("{} · type to filter", self.hint)
        }
    }
}

#[cfg(test)]
mod tests;
