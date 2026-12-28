//! Copy, cut and paste: what a held selection does with the next key, and
//! where the system clipboard's contents land.

use super::{App, Effect, Tone};
use crate::{
    attachments::Image,
    composer::{Composer, Replaced, chord},
    display::safe_text,
    modal::Modal,
};
use crossterm::event::{KeyEvent, KeyEventKind};
use std::{ops::Range, time::Instant};

/// Ctrl-V, while the system clipboard is read.
pub(super) struct Pasting {
    /// Another session's prompt has taken the place of the one it was for.
    left: bool,
    /// The Ctrl-P panel it was asked for in; the text goes nowhere else.
    panel: Option<u64>,
    /// The selection it replaces, unless the text or the caret changed since:
    /// see `Composer::position`.
    over: Option<(Range<usize>, (u64, usize))>,
    /// Enter was pressed meanwhile; Esc then gives the paste up.
    holds_enter: bool,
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
        self.clear_armed = None;
        if let Some(editor) = &mut self.paste_editor {
            editor.disarm();
        }
        self.cancel_selection();
        if selected.is_none() {
            self.notify("The selected text is gone · nothing copied", Tone::Warning);
        }
        Some(selected.map(|text| self.copy_text(text)))
    }

    /// The highlighted text, wherever it is; `Some(None)` when what is
    /// highlighted can no longer be read.
    fn selection_text(&self) -> Option<Option<String>> {
        if let Some(editor) = &self.paste_editor
            && matches!(self.modal, Some(Modal::PasteEditor))
            && let Some(text) = editor.selected_text()
        {
            return Some(Some(text));
        }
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

    pub(super) fn composer_focused(&self) -> bool {
        self.modal.is_none() && self.interactions.is_empty() && self.find.is_none()
    }

    /// A key that edits the selected `range` of the draft. `None` when the key
    /// only drops the selection and then keeps its own meaning.
    pub(super) fn selection_key(
        &mut self,
        range: Range<usize>,
        key: KeyEvent,
    ) -> Option<Option<Effect>> {
        let mut effect = None;
        match self.draft.selection_key(&mut self.kills, range, key)? {
            Replaced::Done => {}
            Replaced::Refused(reason) => self.notify(reason, Tone::Warning),
            Replaced::Cut(text) => effect = Some(self.cut_text(text)),
            Replaced::Paste(range) => return Some(self.paste_key(Some(range))),
        }
        self.popup = 0;
        Some(effect)
    }

    pub(super) fn cut_text(&mut self, text: String) -> Effect {
        let count = text.chars().count();
        self.notify(format!("Cut · copy sent · {count} characters"), Tone::Info);
        Effect::Copy(text)
    }

    /// The space a tap of the dictation key types.
    pub fn voice_space(&mut self) {
        self.on_page(Self::type_space);
    }

    fn type_space(&mut self) {
        self.reconcile_composer_selection();
        let range = self.editable_selection();
        self.cancel_selection();
        match range {
            Some(range) => self.draft.type_over(range, ' '),
            None => self.draft.insert(' '),
        }
    }

    /// Ctrl-V: asks for the system clipboard; `over` is the selection to replace.
    pub(super) fn paste_key(&mut self, over: Option<Range<usize>>) -> Option<Effect> {
        if self.pasting.as_ref().is_some_and(|p| !p.left) {
            return None;
        }
        let panel = self
            .focused_paste_editor()
            .map(|editor| (editor.serial, editor.position()));
        let position = panel.map_or(self.draft.position(), |(_, position)| position);
        self.pasting = Some(Pasting {
            panel: panel.map(|(serial, _)| serial),
            left: false,
            over: over.map(|range| (range, position)),
            holds_enter: false,
        });
        Some(Effect::PasteClipboard {
            images: panel.is_none() && !self.viewing() && self.image_slots_left() > 0,
        })
    }

    /// Whether an answer from the clipboard is still wanted.
    pub fn reading_clipboard(&self) -> bool {
        self.pasting.is_some()
    }

    /// Enter while the prompt still waits for a paste: sending now would leave
    /// it out, so nothing is sent.
    pub(super) fn hold_for_paste(&mut self) -> bool {
        let waiting = |p: &&mut Pasting| p.panel.is_none() && !p.left;
        let Some(pasting) = self.pasting.as_mut().filter(waiting) else {
            return false;
        };
        pasting.holds_enter = true;
        self.notify(
            "Still reading the clipboard · not sent · esc gives up the paste",
            Tone::Warning,
        );
        true
    }

    /// Esc after a held Enter; false when there was none.
    pub(super) fn give_up_paste(&mut self) -> bool {
        if self.pasting.as_ref().is_none_or(|p| !p.holds_enter) {
            return false;
        }
        self.pasting = None;
        self.notify("Paste given up · enter sends the prompt", Tone::Info);
        true
    }

    /// The clipboard had an image. It joins the message even if a dialog has
    /// opened since, but not another session's.
    pub fn clipboard_image(&mut self, load: impl FnOnce(&Self) -> Result<Image, String>) {
        if self.take_pasting().is_some() && self.image_slot_free() {
            let image = load(self);
            self.attached(image);
        }
        self.refresh_sessions_prefetch(Instant::now());
    }

    /// The clipboard had text. Text typed since stays: it goes in at the caret.
    /// With a dialog or question open it goes nowhere, least of all in there.
    pub fn clipboard_text(&mut self, text: &str) {
        self.on_page(|app| app.paste_clipboard(text));
        self.refresh_sessions_prefetch(Instant::now());
    }

    fn paste_clipboard(&mut self, text: &str) {
        let Some(pasting) = self.take_pasting() else {
            return;
        };
        if let Some(serial) = pasting.panel {
            let Some(editor) = self
                .focused_paste_editor()
                .filter(|editor| editor.serial == serial)
            else {
                self.notify("Not pasted: the pasted text was closed", Tone::Warning);
                return;
            };
            let over = pasting
                .over
                .filter(|(_, position)| *position == editor.position())
                .filter(|_| editor.selected().is_none())
                .map(|(range, _)| range);
            editor.paste(text, over);
            return;
        }
        if !self.composer_focused() {
            self.notify(
                "Not pasted: another panel opened · press Ctrl+V again",
                Tone::Warning,
            );
            return;
        }
        let over = pasting
            .over
            .filter(|(_, position)| *position == self.draft.position())
            .filter(|_| !self.composer_selection.active())
            .map(|(range, _)| range);
        self.cancel_selection();
        self.paste_draft(text, over);
    }

    pub fn clipboard_failed(&mut self, reason: &str) {
        if self.take_pasting().is_some() {
            self.notify(safe_text(reason), Tone::Warning);
        }
        self.refresh_sessions_prefetch(Instant::now());
    }

    /// The prompt now belongs to another conversation: a paste still being read was
    /// not meant for it.
    pub(super) fn leave_pasting(&mut self) {
        if let Some(pasting) = &mut self.pasting {
            pasting.left = true;
            pasting.holds_enter = false;
        }
    }

    /// Ends the wait for the clipboard; `None` if another conversation came up.
    fn take_pasting(&mut self) -> Option<Pasting> {
        let pasting = self.pasting.take()?;
        if !pasting.left {
            return Some(pasting);
        }
        self.notify("Not pasted: the conversation changed", Tone::Warning);
        None
    }

    /// Pastes into the draft, over the selected range if there is one.
    pub(super) fn paste_draft(&mut self, text: &str, over: Option<Range<usize>>) {
        let insert =
            |draft: &mut Composer| paste_into_command(draft, text) || draft.paste_text(text);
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

/// A paste into a shell command stays readable when the composer can show it
/// exactly: only text on screen can run. False when nothing was inserted.
fn paste_into_command(draft: &mut Composer, text: &str) -> bool {
    const LONGEST: usize = 4096;
    let text = text.trim_end_matches(['\n', '\r']).replace("\r\n", "\n");
    draft.is_shell_command()
        && draft.position().1 > 0
        && text.len() <= LONGEST
        && draft.paste_exact(&text)
}

#[cfg(test)]
mod tests;
