//! The transcript find bar: opening, stepping, placing matches and its keys.

use super::{App, Effect};
use crate::{
    find::{Find, FindOrigin},
    viewport::Geometry,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::time::Instant;

impl App {
    /// Refresh find matches if the query or retained transcript changed.
    pub fn sync_find(&mut self) {
        if let Some(find) = &mut self.find {
            find.refresh(&self.transcript);
        }
    }

    /// Open local find over the retained transcript. The draft, cursor and
    /// attachments are untouched; the reading position is remembered for Esc.
    pub fn open_find(&mut self, query: &str) {
        if self.find.is_some() {
            let sanitized = crate::display::find_query(query);
            if let Some(find) = &mut self.find
                && find.query.text() != sanitized
            {
                find.query.set(&sanitized);
            }
            self.sync_find();
            return;
        }
        self.cancel_selection();
        let tail = self.viewport.following_tail();
        let top = self.viewport.displayed_top();
        let view = self.selection.view();
        let (anchor, live_anchor) = if tail {
            (None, None)
        } else if let Some(view) = view.filter(|view| top >= view.committed) {
            (None, Some(top - view.committed))
        } else {
            (self.transcript.anchor(top), None)
        };
        self.anchor = None;
        self.find = Some(Find::new(
            query,
            FindOrigin {
                tail,
                anchor,
                live_anchor,
            },
            self.transcript.revision(),
        ));
        self.sync_find();
    }

    /// Close find and restore the reading position that was active when it
    /// opened: following the tail stays following; a fixed reading anchor is
    /// relocated (or replaced by the next surviving cell after eviction). The
    /// derived `View` folds runs back to the user's own presentation.
    pub fn close_find(&mut self) {
        let Some(find) = self.find.take() else {
            return;
        };
        self.viewport.release_find_pin();
        if find.origin.tail {
            self.anchor = None;
            self.viewport.follow_tail();
        } else if let Some((id, offset)) = find.origin.anchor {
            match self.transcript.surviving_anchor(id, offset) {
                Some(anchor) => self.anchor = Some(anchor),
                None => {
                    self.anchor = None;
                    self.viewport.follow_tail();
                }
            }
        } else if let Some(offset) = find.origin.live_anchor {
            self.anchor = None;
            self.live_anchor = Some(offset);
        } else {
            self.anchor = None;
            self.viewport.follow_tail();
        }
    }

    /// Keep the active find match visible after navigation and across
    /// relayouts (resize, eviction, arrivals) while the reader has not
    /// scrolled away or started a selection.
    pub fn place_find(&mut self, geometry: Geometry) {
        self.sync_find();
        let Some(find) = &mut self.find else {
            self.viewport.release_find_pin();
            return;
        };
        let current = find.current_match();
        if find.scroll_pending {
            find.scroll_pending = false;
            if let Some(m) = current {
                if let Some(row) = self.transcript.find_row(&m) {
                    self.anchor = None;
                    self.viewport.pin_find(row, geometry);
                    find.pinned_match = Some(m);
                    find.pinned_row = Some(row);
                    return;
                }
                // The match exists but is temporarily not drawn (for example,
                // an expanded diff consumed the call's row budget). Keep find
                // ownership so a later relayout can reveal it; explicit
                // navigation or selection releases it.
                self.viewport.claim_find();
                find.pinned_match = Some(m);
                find.pinned_row = None;
                return;
            }
            find.pinned_match = None;
            find.pinned_row = None;
            self.viewport.release_find_pin();
            return;
        }
        let Some(m) = current else {
            find.pinned_match = None;
            find.pinned_row = None;
            self.viewport.release_find_pin();
            return;
        };
        let new_row = self.transcript.find_row(&m);
        if self.viewport.find_owned()
            && let Some(row) = new_row
        {
            let top = self
                .viewport
                .fixed_row()
                .unwrap_or_else(|| self.viewport.displayed_top());
            let visible =
                top <= geometry.bottom() && row >= top && row < top.saturating_add(geometry.page);
            if !self.viewport.find_pinned() || !visible || self.viewport.layout_changed(geometry) {
                self.viewport.pin_find(row, geometry);
            }
        }
        find.pinned_match = Some(m);
        find.pinned_row = new_row;
    }

    fn step_find(&mut self, forward: bool) {
        self.sync_find();
        let transcript = &self.transcript;
        if let Some(find) = &mut self.find {
            find.step(forward, transcript);
        }
    }

    pub(super) fn handle_find_key(&mut self, key: KeyEvent, now: Instant) -> Option<Effect> {
        self.sync_find();
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        if key.code == KeyCode::Esc || (control && key.code == KeyCode::Char('c')) {
            self.close_find();
            if key.code == KeyCode::Esc {
                self.viewport.claim_escape(now);
            }
            return None;
        }
        if self.scroll_key(key, now) {
            return None;
        }
        if key.code == KeyCode::Enter && !alt && !control {
            self.step_find(!shift);
            return None;
        }
        if control && key.code == KeyCode::Char('n') {
            self.step_find(true);
            return None;
        }
        if control && key.code == KeyCode::Char('p') {
            self.step_find(false);
            return None;
        }
        let find = self.find.as_mut()?;
        match key.code {
            KeyCode::Left if control || alt => find.query.word_left(),
            KeyCode::Right if control || alt => find.query.word_right(),
            KeyCode::Char('b') if alt => find.query.word_left(),
            KeyCode::Char('f') if alt => find.query.word_right(),
            KeyCode::Left => find.query.left(),
            KeyCode::Right => find.query.right(),
            KeyCode::Home => find.query.home(),
            KeyCode::End => find.query.end(),
            KeyCode::Char('a') if control => find.query.home(),
            KeyCode::Char('e') if control => find.query.end(),
            KeyCode::Char('w') if control => drop(find.query.delete_word()),
            KeyCode::Backspace if alt || control => drop(find.query.delete_word_left()),
            KeyCode::Char('u') if control => drop(find.query.kill_line_start()),
            KeyCode::Char('k') if control => drop(find.query.kill_line_end()),
            KeyCode::Delete => find.query.delete(),
            KeyCode::Backspace => find.query.backspace(),
            KeyCode::Char(ch) if !control && !alt => find.query.insert(ch),
            _ => {}
        }
        self.sync_find();
        None
    }
}
