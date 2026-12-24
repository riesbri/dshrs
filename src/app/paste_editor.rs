//! The Ctrl-P panel's place in the app: which block it edits, and where its
//! text goes when it closes. The panel itself is `crate::paste_editor`.

use super::{App, Effect, Tone};
use crate::{
    composer::Composer,
    display::safe_text,
    modal::Modal,
    paste_editor::{PasteEditor, Step},
    prompt_history::Prompt,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::time::Instant;

impl App {
    pub(super) fn open_paste_editor(&mut self, block: usize) {
        let Some(text) = self.draft.block(block) else {
            return;
        };
        self.paste_editors += 1;
        let session = self.info.session.clone();
        let editor = PasteEditor::new(self.paste_editors, block, session, text);
        self.paste_editor = Some(Box::new(editor));
        self.modal = Some(Modal::PasteEditor);
    }

    /// The panel, while it has the keyboard.
    pub(super) fn focused_paste_editor(&mut self) -> Option<&mut PasteEditor> {
        if !matches!(self.modal, Some(Modal::PasteEditor)) || !self.interactions.is_empty() {
            return None;
        }
        self.paste_editor.as_deref_mut()
    }

    pub(super) fn paste_editor_key(&mut self, key: KeyEvent, now: Instant) -> Option<Effect> {
        self.quit_armed = None;
        self.clear_armed = None;
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            // Held, it must neither confirm the discard nor reach the prompt.
            self.copy_held = true;
        }
        let editor = self.paste_editor.as_deref_mut()?;
        match editor.key(key, &mut self.kills) {
            Step::Stay => None,
            Step::Save => {
                self.save_paste_editor();
                // The rest of this press must not interrupt or clear.
                self.viewport.claim_escape(now);
                None
            }
            Step::Discard => {
                self.close_paste_editor();
                None
            }
            Step::Editor => Some(Effect::Editor),
            Step::Cut(text) => Some(self.cut_text(text)),
            Step::Paste(over) => self.paste_key(over),
        }
    }

    fn close_paste_editor(&mut self) -> Option<Box<PasteEditor>> {
        if matches!(self.modal, Some(Modal::PasteEditor)) {
            self.modal = None;
        }
        self.kills.interrupt();
        self.paste_editor.take()
    }

    fn save_paste_editor(&mut self) {
        let Some(editor) = self.paste_editor.as_deref_mut() else {
            return;
        };
        if self.switch_stash.is_some() {
            // The prompt on screen is already the other session's.
            editor.notify("Another session is opening · try again");
            return;
        }
        if !editor.changed() {
            self.close_paste_editor();
            return;
        }
        // The prompt can change behind the panel, for example when Harness
        // accepts it: only the very block that was opened is replaced.
        if self.draft.block(editor.block) != Some(&editor.original) {
            if let Some(editor) = self.close_paste_editor() {
                self.keep_edited_paste(&editor);
            }
            return;
        }
        if self.draft.replace_block(editor.block, editor.text()) {
            self.close_paste_editor();
            self.popup = 0;
        } else {
            editor.notify("Not saved: the prompt would exceed its limit · shorten the text");
        }
    }

    /// The block is gone, so its edited text goes to prompt history.
    fn keep_edited_paste(&mut self, editor: &PasteEditor) {
        if !editor.changed() || editor.text().is_empty() {
            return;
        }
        let mut block = Composer::default();
        block.paste_text(editor.text());
        self.remember_input(Prompt::of(&block));
        self.notify(
            "The prompt changed · your edited paste is kept in history (Ctrl+R)",
            Tone::Warning,
        );
    }

    /// Whatever took the panel's place, an approval for example, only parks
    /// it: the panel returns with its edits. When its session is replaced, the
    /// edits go to history rather than into another session's prompt.
    pub(super) fn restore_paste_editor(&mut self) {
        let Some(editor) = self.paste_editor.as_deref_mut() else {
            return;
        };
        if editor.session.is_empty() {
            // The first session starts under the prompt that is already there.
            editor.session.clone_from(&self.info.session);
        } else if editor.session != self.info.session {
            if let Some(editor) = self.close_paste_editor() {
                self.keep_edited_paste(&editor);
            }
            return;
        }
        if self.modal.is_none() && self.interactions.is_empty() {
            editor.disarm();
            self.modal = Some(Modal::PasteEditor);
        }
    }

    /// What Ctrl-G edits: the block open in the panel, or the whole prompt.
    pub fn editor_text(&mut self) -> String {
        if let Some(editor) = self.focused_paste_editor() {
            let (serial, text) = (editor.serial, editor.text().to_owned());
            self.editing_paste = Some(serial);
            return text;
        }
        self.editing_paste = None;
        self.draft.text().to_owned()
    }

    /// Takes the external editor's result for the panel. Updates are applied
    /// while the editor runs, so the panel can be parked or gone by now.
    pub(super) fn paste_edited(&mut self, serial: u64, result: Result<String, String>) {
        match (
            self.paste_editor
                .as_deref_mut()
                .filter(|e| e.serial == serial),
            result,
        ) {
            (Some(editor), Ok(text)) => editor.edited(text),
            (Some(editor), Err(reason)) => {
                editor.notify(format!("{} · unchanged", safe_text(&reason)));
            }
            (None, Ok(text)) if !text.is_empty() => {
                let mut block = Composer::default();
                block.paste_text(&text);
                self.remember_input(Prompt::of(&block));
                self.notify(
                    "The prompt changed · your edited paste is kept in history (Ctrl+R)",
                    Tone::Warning,
                );
            }
            (None, _) => {}
        }
    }
}

#[cfg(test)]
mod tests;
