//! Copy, cut and paste: what a held selection does with the next key, and
//! where the system clipboard's contents land.

use super::{App, Connection, Effect, Tone};
use crate::{attachments::Image, composer::Composer, display::safe_text};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::ops::Range;

/// Ctrl-V, while the system clipboard is read.
pub(super) struct Pasting {
    session: String,
    resuming: bool,
    /// The selection it replaces, valid while the draft has this revision.
    over: Option<(Range<usize>, u64)>,
}

/// Ctrl or Cmd with `letter`; Cmd arrives only where the terminal passes it on.
fn chord(key: KeyEvent, letter: char) -> bool {
    key.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER)
        && !key.modifiers.contains(KeyModifiers::ALT)
        && matches!(key.code, KeyCode::Char(ch) if ch.eq_ignore_ascii_case(&letter))
}

impl App {
    /// Ctrl-C with text selected copies it and does nothing else. `None` when
    /// the key keeps its own meaning.
    pub(super) fn copy_key(&mut self, key: KeyEvent) -> Option<Option<Effect>> {
        let repeat = key.kind == KeyEventKind::Repeat;
        let copied = std::mem::take(&mut self.copy_held);
        if key.kind == KeyEventKind::Release || !chord(key, 'c') {
            return None;
        }
        // Holding the key must not go on to clear or interrupt.
        if repeat && copied {
            self.copy_held = true;
            return Some(None);
        }
        let selected = self.selection_text()?;
        self.copy_held = true;
        self.quit_armed = None;
        self.cancel_selection();
        if selected.is_none() {
            self.notify("The selected text is gone · nothing copied", Tone::Warning);
        }
        Some(selected.map(|text| self.copy_text(text)))
    }

    /// The highlighted text, wherever it is; `Some(None)` when what is
    /// highlighted can no longer be read.
    fn selection_text(&self) -> Option<Option<String>> {
        if let Some(text) = self.mouse.text.text() {
            return Some(Some(text));
        }
        if let Some(text) = self.chrome_selection.text() {
            return Some(Some(text));
        }
        if let Some(range) = self.composer_range() {
            return Some(self.draft.text().get(range).map(str::to_owned));
        }
        let (start, end) = self.selection.range().filter(|(start, end)| start != end)?;
        Some(self.selected_text(start, end))
    }

    /// The selected part of the draft, whole blocks included.
    fn composer_range(&self) -> Option<Range<usize>> {
        self.composer_selection
            .active()
            .then(|| self.composer_selection.range())
            .flatten()
            .map(|range| range.source)
    }

    /// The selected part of the draft, when the composer has the keyboard. A
    /// drag still under way is not a choice yet: a key only ends it.
    pub(super) fn editable_selection(&self) -> Option<Range<usize>> {
        (self.composer_focused() && !self.composer_selection.dragging())
            .then(|| self.composer_range())
            .flatten()
    }

    fn composer_focused(&self) -> bool {
        self.modal.is_none() && self.interactions.is_empty() && self.find.is_none()
    }

    /// A key that edits the selected `range` of the draft. `None` when the key
    /// only drops the selection and then keeps its own meaning.
    pub(super) fn selection_key(
        &mut self,
        range: Range<usize>,
        key: KeyEvent,
    ) -> Option<Option<Effect>> {
        let modifiers = key.modifiers;
        let control = modifiers.contains(KeyModifiers::CONTROL);
        let plain =
            !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
        let mut effect = None;
        match key.code {
            _ if chord(key, 'x') => {
                let text = self.draft.text().get(range.clone())?.to_owned();
                let count = text.chars().count();
                self.notify(format!("Cut · copy sent · {count} characters"), Tone::Info);
                effect = Some(Effect::Copy(text));
                self.draft.replace_range(range, |_| true);
            }
            KeyCode::Backspace | KeyCode::Delete => {
                self.draft.replace_range(range, |_| true);
            }
            KeyCode::Char('d') if control => {
                self.draft.replace_range(range, |_| true);
            }
            KeyCode::Enter
                if modifiers.intersects(
                    KeyModifiers::SHIFT | KeyModifiers::ALT | KeyModifiers::CONTROL,
                ) =>
            {
                self.type_over(range, '\n');
            }
            KeyCode::Char('j') if control => self.type_over(range, '\n'),
            KeyCode::Char('y') if control && !self.killed.text.is_empty() => {
                let killed = self.killed.clone();
                if !self.draft.replace_range(range, |draft| draft.yank(&killed)) {
                    self.notify("Not pasted: the prompt is at its limit", Tone::Warning);
                }
            }
            KeyCode::Char(ch) if plain => self.type_over(range, ch),
            KeyCode::Char('v') if control => return Some(self.paste_key(Some(range))),
            _ => return None,
        }
        self.popup = 0;
        Some(effect)
    }

    fn type_over(&mut self, range: Range<usize>, ch: char) {
        self.draft.replace_range(range, |draft| {
            draft.insert(ch);
            true
        });
    }

    /// The space a tap of the dictation key types.
    pub fn voice_space(&mut self) {
        self.reconcile_composer_selection();
        let range = self.editable_selection();
        self.cancel_selection();
        match range {
            Some(range) => self.type_over(range, ' '),
            None => self.draft.insert(' '),
        }
    }

    /// Ctrl-V: asks for the system clipboard; `over` is the selection to replace.
    pub(super) fn paste_key(&mut self, over: Option<Range<usize>>) -> Option<Effect> {
        if self.pasting.is_some() {
            return None;
        }
        self.pasting = Some(Pasting {
            session: self.info.session.clone(),
            resuming: self.connection == Connection::Resuming,
            over: over.map(|range| (range, self.draft.revision())),
        });
        Some(Effect::PasteClipboard {
            images: self.image_slots_left() > 0,
        })
    }

    /// The clipboard had an image. It joins the message even if a dialog has
    /// opened since, but not another session's.
    pub fn clipboard_image(&mut self, load: impl FnOnce(&Self) -> Result<Image, String>) {
        if self.take_pasting().is_some() && self.image_slot_free() {
            let image = load(self);
            self.attached(image);
        }
    }

    /// The clipboard had text. Text typed since stays: it goes in at the caret.
    /// With a dialog or question open it goes nowhere, least of all in there.
    pub fn clipboard_text(&mut self, text: &str) {
        let Some(pasting) = self.take_pasting() else {
            return;
        };
        if !self.composer_focused() {
            self.notify(
                "Not pasted: another panel opened · press Ctrl+V again",
                Tone::Warning,
            );
            return;
        }
        self.cancel_selection();
        let over = pasting
            .over
            .filter(|(_, revision)| *revision == self.draft.revision())
            .map(|(range, _)| range);
        self.paste_draft(text, over);
    }

    pub fn clipboard_failed(&mut self, reason: &str) {
        if self.take_pasting().is_some() {
            self.notify(safe_text(reason), Tone::Warning);
        }
    }

    /// Ends the wait for the clipboard; `None` if the session changed under it.
    fn take_pasting(&mut self) -> Option<Pasting> {
        let pasting = self.pasting.take()?;
        // The first session starts under the draft that is already there.
        // While a switch is under way the draft is already the other session's.
        let switching = self.connection == Connection::Resuming && !pasting.resuming;
        if pasting.session.is_empty() || (pasting.session == self.info.session && !switching) {
            return Some(pasting);
        }
        self.notify("Not pasted: the session changed", Tone::Warning);
        None
    }

    /// Pastes into the draft, over the selected range if there is one.
    pub(super) fn paste_draft(&mut self, text: &str, over: Option<Range<usize>>) {
        let insert = |draft: &mut Composer| {
            if text.len() < 256 && !text.contains(['\n', '\r']) {
                draft.paste_exact(text) || draft.paste_collapsed(text)
            } else {
                draft.paste_collapsed(text)
            }
        };
        let inserted = match over {
            // Some terminals report an empty paste for a clipboard image.
            Some(_) if text.is_empty() => true,
            Some(range) => self.draft.replace_range(range, insert),
            None => insert(&mut self.draft),
        };
        if !inserted {
            self.notify(
                "Paste exceeds the composer limit · draft unchanged",
                Tone::Warning,
            );
        }
        self.popup = 0;
        self.track_completion();
    }
}

#[cfg(test)]
mod tests;
