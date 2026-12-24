//! The Ctrl-P panel: edits one collapsed paste, byte for byte, while it stays
//! a block in the prompt.
//!
//! The panel holds its own draft with the block's text, so nothing in the
//! prompt changes until it is saved. `App` decides where the result goes.
use crate::{
    composer::{COMMAND, Composer, Edited, KillRing, LIMIT, Replaced, chord, displayable},
    composer_selection::ComposerSelection,
    display, select, theme,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::Paragraph,
};
use std::{ops::Range, time::Instant};
use unicode_width::UnicodeWidthChar;

/// Larger blocks are read-only here: every key lays the whole text out again.
/// `measure_editing_a_large_text` takes 6 to 11 ms per key at this size in a
/// release build on an Apple laptop, a microbenchmark only.
const EDITABLE_BYTES: usize = 512 * 1024;
const WIDTH: u16 = 100;
const HIDDEN: &str = "Read-only: it has characters the prompt cannot show";
const LARGE: &str = "Read-only: too large to edit here";
const FULL: &str = "Not inserted: too large to edit here · ctrl+g edit in your editor";
/// Columns a tab takes, as in the composer.
const TAB: usize = 4;

/// What the app does after a key.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Stay,
    /// Put the text back in the prompt and close.
    Save,
    /// Close and leave the prompt as it was.
    Discard,
    /// Edit the text in the external editor.
    Editor,
    Cut(String),
    /// Read the clipboard, to go over this range if there is one.
    Paste(Option<Range<usize>>),
}

pub struct PasteEditor {
    /// Tells this panel from one opened later, for answers that arrive late.
    pub serial: u64,
    /// The block's number, the session it is in and its text when opened.
    pub block: usize,
    pub session: String,
    pub original: String,
    body: Body,
    width: usize,
    page: usize,
    /// Shown until the next key, instead of the key hints.
    notice: Option<String>,
    discard_armed: bool,
}

enum Body {
    Draft {
        draft: Box<Composer>,
        selection: Box<ComposerSelection>,
        /// First row drawn, so the page moves only when the caret leaves it.
        top: usize,
    },
    Locked(Locked),
}

/// Text that is only shown: made safe row by row as it is drawn.
struct Locked {
    text: String,
    reason: &'static str,
    /// The external editor changed it since the panel opened.
    edited: bool,
    top: usize,
    /// Where each row starts, for the width it was wrapped at.
    rows: Vec<usize>,
    wrapped: usize,
}

impl Body {
    fn new(text: String, edited: bool) -> Self {
        let reason = if text.len() > EDITABLE_BYTES {
            LARGE
        } else if !displayable(&text) {
            HIDDEN
        } else {
            let mut draft = Composer::plain(&text, EDITABLE_BYTES);
            draft.place(0);
            return Self::Draft {
                draft: Box::new(draft),
                selection: Box::default(),
                top: 0,
            };
        };
        Self::Locked(Locked {
            text,
            reason,
            edited,
            top: 0,
            rows: Vec::new(),
            wrapped: 0,
        })
    }
}

impl PasteEditor {
    pub fn new(serial: u64, block: usize, session: String, text: &str) -> Self {
        Self {
            serial,
            block,
            session,
            original: text.to_owned(),
            body: Body::new(text.to_owned(), false),
            width: usize::from(WIDTH),
            page: 1,
            notice: None,
            discard_armed: false,
        }
    }

    pub fn text(&self) -> &str {
        match &self.body {
            Body::Draft { draft, .. } => draft.text(),
            Body::Locked(locked) => &locked.text,
        }
    }

    pub fn changed(&self) -> bool {
        self.text() != self.original
    }

    /// Says something in place of the key hints.
    pub fn notify(&mut self, text: impl Into<String>) {
        self.discard_armed = false;
        self.notice = Some(text.into());
    }

    /// Something other than a second Ctrl-C came after the discard warning.
    pub fn disarm(&mut self) {
        if std::mem::take(&mut self.discard_armed) {
            self.notice = None;
        }
    }

    pub fn key(&mut self, key: KeyEvent, kills: &mut KillRing) -> Step {
        let quiet = self.notice.take().is_none();
        let armed = std::mem::take(&mut self.discard_armed);
        let plain = key.modifiers.is_empty();
        let control = key.modifiers == KeyModifiers::CONTROL;
        let before = self.revision();
        if let Some(range) = self.selected() {
            let mut key = key;
            if key.code == KeyCode::Enter {
                key.modifiers |= KeyModifiers::SHIFT;
            }
            if let Body::Draft { draft, .. } = &mut self.body
                && let Some(replaced) = draft.selection_key(kills, range, key)
            {
                self.cancel_selection();
                return match replaced {
                    Replaced::Done => {
                        if types(key) && self.revision() == before {
                            self.notify(FULL);
                        }
                        Step::Stay
                    }
                    Replaced::Refused(reason) => {
                        self.notify(reason);
                        Step::Stay
                    }
                    Replaced::Cut(text) => Step::Cut(text),
                    Replaced::Paste(range) => Step::Paste(Some(range)),
                };
            }
        }
        // As in the prompt, Esc first drops a selection.
        if self.selecting() {
            self.cancel_selection();
            if key.code == KeyCode::Esc {
                return Step::Stay;
            }
        }
        match key.code {
            KeyCode::Esc => return Step::Save,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                if armed || !self.changed() {
                    return Step::Discard;
                }
                self.notify("Press ctrl+c again to discard your changes · esc save");
                self.discard_armed = true;
                return Step::Stay;
            }
            KeyCode::Char('g') if control => return Step::Editor,
            _ => {}
        }
        let page = self.page.max(1);
        let (draft, selection) = match &mut self.body {
            Body::Draft {
                draft, selection, ..
            } => (draft, selection),
            Body::Locked(locked) => {
                match key.code {
                    KeyCode::Up => locked.top = locked.top.saturating_sub(1),
                    KeyCode::Down => locked.top += 1,
                    KeyCode::PageUp => locked.top = locked.top.saturating_sub(page),
                    KeyCode::PageDown => locked.top += page,
                    KeyCode::Home => locked.top = 0,
                    KeyCode::End => locked.top = usize::MAX,
                    // Typing goes nowhere: say why, once.
                    KeyCode::Char(_) | KeyCode::Enter | KeyCode::Backspace if quiet => {
                        self.notify("Read-only · ctrl+g edit in your editor · esc close");
                    }
                    _ => {}
                }
                locked_clamp(&mut self.body, page);
                return Step::Stay;
            }
        };
        selection.follow_caret();
        kills.before(key);
        match key.code {
            KeyCode::PageUp => Self::page(draft, self.width, page, false),
            KeyCode::PageDown => Self::page(draft, self.width, page, true),
            KeyCode::Home if control => draft.place(0),
            KeyCode::End if control => draft.place(draft.text().len()),
            KeyCode::Char('d') if control => draft.delete(),
            KeyCode::Tab if plain => {
                if !draft.paste_exact("\t") {
                    self.notify(FULL);
                }
            }
            _ if chord(key, 'v') && !key.modifiers.intersects(COMMAND) => {
                return Step::Paste(None);
            }
            _ => match draft.edit_key(kills, key, self.width) {
                Edited::Done if types(key) && draft.revision() == before => self.notify(FULL),
                Edited::Done | Edited::Ignored => {}
                Edited::Refused(reason) => self.notify(reason),
                // No history here: the ends of the text are the ends.
                Edited::Above => draft.place(0),
                Edited::Below => draft.place(draft.text().len()),
                Edited::Undo => {
                    if !draft.undo() {
                        self.notify("Nothing to undo");
                    }
                }
                Edited::Redo => {
                    if !draft.redo() {
                        self.notify("Nothing to redo");
                    }
                }
            },
        }
        Step::Stay
    }

    fn page(draft: &mut Composer, width: usize, rows: usize, down: bool) {
        let layout = draft.layout(width);
        let (row, col) = layout.cursor;
        let row = if down {
            (row + rows).min(layout.rows.len() - 1)
        } else {
            row.saturating_sub(rows)
        };
        if let Some(at) = layout.source_at(select::Point { row, col }) {
            draft.place(at);
        }
    }

    /// Pastes exact text at the caret, or over `range`. Text the panel could
    /// not show would lock it halfway through an edit, so that is refused.
    pub fn paste(&mut self, text: &str, range: Option<Range<usize>>) {
        self.disarm();
        self.cancel_selection();
        let replaced = range.as_ref().map_or(0, Range::len);
        let size = self.text().len() - replaced + text.len();
        let refused = match &mut self.body {
            Body::Locked(_) => Some("Read-only · ctrl+g edit in your editor · esc close"),
            _ if text.is_empty() => None,
            _ if size > EDITABLE_BYTES => {
                Some("Not pasted: too large to edit here · ctrl+g edit in your editor")
            }
            _ if !displayable(text) => {
                Some("Not pasted: it has characters that cannot be shown here · ctrl+g edit")
            }
            Body::Draft { draft, .. } => {
                let done = match range {
                    Some(range) => draft.replace_range(range, |draft| draft.paste_exact(text)),
                    None => draft.paste_exact(text),
                };
                (!done).then_some("Not pasted: the prompt is at its limit")
            }
        };
        if let Some(reason) = refused {
            self.notify(reason);
        }
    }

    /// The external editor's result: one undoable edit where that is possible.
    pub fn edited(&mut self, text: String) {
        self.disarm();
        self.cancel_selection();
        if text == self.text() {
            return;
        }
        if text.len() > LIMIT {
            self.notify("The edited text exceeds the composer limit · unchanged");
            return;
        }
        let fits = text.len() <= EDITABLE_BYTES && displayable(&text);
        match &mut self.body {
            Body::Draft { draft, .. } if fits => {
                draft.replace_edited(&text);
            }
            // Undo must not lead into text that can only be shown.
            body => *body = Body::new(text, true),
        }
    }

    pub fn revision(&self) -> u64 {
        match &self.body {
            Body::Draft { draft, .. } => draft.revision(),
            Body::Locked(_) => 0,
        }
    }

    fn selecting(&self) -> bool {
        matches!(&self.body, Body::Draft { selection, .. } if selection.active())
    }

    /// The selected bytes, once the drag is over.
    pub fn selected(&self) -> Option<Range<usize>> {
        match &self.body {
            Body::Draft { selection, .. } if selection.active() && !selection.dragging() => {
                selection.range().map(|range| range.source)
            }
            _ => None,
        }
    }

    /// The highlighted text, also during a drag.
    pub fn selected_text(&self) -> Option<String> {
        let Body::Draft {
            draft, selection, ..
        } = &self.body
        else {
            return None;
        };
        let range = selection.active().then(|| selection.range()).flatten()?;
        draft.text().get(range.source).map(str::to_owned)
    }

    pub fn cancel_selection(&mut self) {
        if let Body::Draft { selection, .. } = &mut self.body {
            selection.cancel();
        }
    }

    pub fn reset_clicks(&mut self) {
        if let Body::Draft { selection, .. } = &mut self.body {
            selection.reset_clicks();
        }
    }

    /// The text's own selection, unless the text is only shown: that is then
    /// selected as drawn, like any dialog's.
    pub fn selection(&mut self) -> Option<&mut ComposerSelection> {
        match &mut self.body {
            Body::Draft {
                draft, selection, ..
            } => {
                selection.reconcile(draft);
                Some(selection)
            }
            Body::Locked(_) => None,
        }
    }

    /// When a drag held at the edge scrolls next.
    pub fn deadline(&self) -> Option<Instant> {
        match &self.body {
            Body::Draft { selection, .. } => selection.deadline(),
            Body::Locked(_) => None,
        }
    }

    /// Ends a drag: the text to copy, or a click that moved the caret.
    pub fn mouse_up(&mut self, x: u16, y: u16, now: Instant) -> Option<String> {
        self.disarm();
        let Body::Draft {
            draft, selection, ..
        } = &mut self.body
        else {
            return None;
        };
        match selection.up(x, y, now) {
            Some(range) => draft.text().get(range.source).map(str::to_owned),
            None => {
                if let Some(at) = selection.place(x, y) {
                    draft.place(at);
                }
                None
            }
        }
    }

    pub fn wheel(&mut self, down: bool, rows: usize) {
        self.disarm();
        let page = self.page;
        match &mut self.body {
            Body::Draft { selection, .. } => {
                selection.wheel(down, rows);
            }
            Body::Locked(locked) => {
                locked.top = if down {
                    locked.top + rows
                } else {
                    locked.top.saturating_sub(rows)
                };
                locked_clamp(&mut self.body, page);
            }
        }
    }

    pub fn render(&mut self, frame: &mut Frame) {
        crate::dialog::backdrop(frame);
        let t = theme::get();
        let area = frame.area();
        let width = area.width.saturating_sub(2).clamp(1, WIDTH);
        let popup = crate::dialog::place(area, width, area.height.saturating_sub(2).max(4));
        let hint = match (&self.notice, &self.body) {
            (Some(notice), _) => notice.as_str(),
            (None, Body::Draft { .. }) => "esc save · ctrl+c discard · ctrl+g editor",
            (None, Body::Locked(_)) => "↑↓ scroll · esc close · ctrl+g editor",
        };
        let edited = match &self.body {
            Body::Draft { .. } => self.changed(),
            // Too long to compare on every frame.
            Body::Locked(locked) => locked.edited,
        };
        let title = format!(" Pasted text {} ", self.block);
        let inner = crate::dialog::frame(frame, popup, &title, edited.then_some("edited"), hint);
        let width = usize::from(inner.width);
        if width == 0 || inner.height == 0 {
            return;
        }
        self.width = width;
        match &mut self.body {
            Body::Draft {
                draft,
                selection,
                top,
            } => {
                self.page = usize::from(inner.height);
                *top = draw_draft(frame, inner, draft, selection, *top);
            }
            Body::Locked(locked) => {
                // The text goes first when there is room for one row only.
                let banner = u16::from(inner.height > 1);
                if banner == 1 {
                    let reason = crate::transcript::truncate(locked.reason, width);
                    frame.render_widget(
                        Paragraph::new(Line::styled(reason, t.fg(t.warn))),
                        Rect { height: 1, ..inner },
                    );
                }
                let body = Rect {
                    y: inner.y + banner,
                    height: inner.height - banner,
                    ..inner
                };
                self.page = usize::from(body.height);
                locked.wrap(width);
                locked.top = locked.top.min(locked.rows.len().saturating_sub(self.page));
                let lines: Vec<_> = (locked.top..locked.rows.len())
                    .take(self.page)
                    .map(|row| Line::styled(locked.row(row), t.text()))
                    .collect();
                frame.render_widget(Paragraph::new(lines), body);
            }
        }
    }
}

/// Whether the key puts a character in the text.
fn types(key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Enter => true,
        KeyCode::Char('j') if key.modifiers == KeyModifiers::CONTROL => true,
        KeyCode::Char(_) => key.modifiers.difference(KeyModifiers::SHIFT).is_empty(),
        _ => false,
    }
}

fn draw_draft(
    frame: &mut Frame,
    area: Rect,
    draft: &Composer,
    selection: &mut ComposerSelection,
    top: usize,
) -> usize {
    let t = theme::get();
    let layout = draft.layout(usize::from(area.width));
    let page = usize::from(area.height);
    let total = layout.rows.len();
    // Scroll only as far as the caret needs, from where the page was.
    let caret = layout.cursor.0;
    let top = top.clamp((caret + 1).saturating_sub(page), caret);
    let view = selection.present(
        layout,
        draft.revision(),
        select::View {
            x: area.x,
            y: area.y,
            width: usize::from(area.width),
            page,
            top: top.min(total.saturating_sub(page)),
            total,
            committed: total,
        },
    );
    let selected = selection.range();
    let layout = selection.layout();
    let mut lines = Vec::new();
    for (index, row) in layout.rows.iter().enumerate().skip(view.top).take(page) {
        let marked = selected
            .as_ref()
            .and_then(|range| layout.selected_row(index, range));
        lines.push(match marked {
            Some(bytes) => Line::from(vec![
                Span::styled(&row[..bytes.start], t.text()),
                Span::styled(&row[bytes.clone()], t.text().patch(t.selected())),
                Span::styled(&row[bytes.end..], t.text()),
            ]),
            None => Line::styled(row.as_str(), t.text()),
        });
    }
    frame.render_widget(Paragraph::new(lines), area);
    let (row, column) = layout.cursor;
    if (view.top..view.top + page).contains(&row) {
        // It may sit in the cell after a full row, which is padding.
        let x = (usize::from(area.x) + column) as u16;
        let last = frame.area().right().saturating_sub(1);
        frame.set_cursor_position((x.min(last), area.y + (row - view.top) as u16));
    }
    view.top
}

fn locked_clamp(body: &mut Body, page: usize) {
    if let Body::Locked(locked) = body {
        locked.top = locked.top.min(locked.rows.len().saturating_sub(page));
    }
}

impl Locked {
    fn wrap(&mut self, width: usize) {
        if self.wrapped == width {
            return;
        }
        // Keep the same text at the top when the width changes.
        let first = self.rows.get(self.top).copied();
        self.wrapped = width;
        self.rows = vec![0];
        let mut used = 0;
        for (at, ch) in self.text.char_indices() {
            if ch == '\n' {
                self.rows.push(at + 1);
                used = 0;
                continue;
            }
            let cells = self.drawn(at, ch).1;
            if used > 0 && used + cells > width {
                self.rows.push(at);
                used = 0;
            }
            used += cells;
        }
        if let Some(first) = first {
            self.top = self.rows.partition_point(|&row| row <= first) - 1;
        }
    }

    /// What stands for `ch` on screen, if anything, and the cells it takes.
    fn drawn(&self, at: usize, ch: char) -> (Option<char>, usize) {
        match ch {
            '\t' => (Some(' '), TAB),
            '\r' if self.text[at + 1..].starts_with('\n') => (None, 0),
            ch if display::is_unsafe(ch) => (Some(char::REPLACEMENT_CHARACTER), 1),
            ch => match ch.width().unwrap_or(0) {
                // Marks that shape the character before them stay; others
                // would hide, and showing them is the point.
                0 if ch == '\u{200d}' || displayable(&format!("e{ch}")) => (Some(ch), 0),
                0 => (Some(char::REPLACEMENT_CHARACTER), 1),
                cells => (Some(ch), cells),
            },
        }
    }

    fn row(&self, index: usize) -> String {
        let start = self.rows[index];
        let end = self
            .rows
            .get(index + 1)
            .map_or(self.text.len(), |&next| next);
        let mut row = String::new();
        for (offset, ch) in self.text[start..end].char_indices() {
            if ch == '\n' {
                break;
            }
            let (drawn, cells) = self.drawn(start + offset, ch);
            row.extend(std::iter::repeat_n(drawn, if ch == '\t' { cells } else { 1 }).flatten());
        }
        row
    }
}

#[cfg(test)]
mod tests;
