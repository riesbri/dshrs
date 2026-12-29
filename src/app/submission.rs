//! Submitting the draft: attachments, prompt history and admission outcomes.

use super::{
    App, Connection, Effect, HISTORY, Tone, plugin_commands::Submitted, sessions::SessionStash,
};
use crate::{
    attachments::{self, Image},
    commands::{self, Command},
    composer::{Composer, LIMIT, displayable},
    display::safe_text,
    prompt_history::{Browsing, Prompt, Shape},
    select::Point,
    steer::DraftRecoveryReport,
    transcript::Cell,
    transport::{Control, ModelChange, QueueClear, QueueRecall, Queued, RecallFailure},
};
use crossterm::event::{KeyEvent, KeyEventKind};
use std::time::Instant;

/// The longest prompt that later sessions can recall; the prompt store counts
/// its escapes too.
const SAVED_BYTES: usize = 1024 * 1024;

/// A prompt or native command whose admission deadline expired. Its original
/// text and attachment prefix are retained so a late authoritative reply can
/// be reconciled without consuming a newer draft or newer attachments.
pub(super) struct UncertainSubmission {
    pub(super) text: String,
    pub(super) images: usize,
    pub(super) image_ids: Vec<u64>,
    pub(super) shape: Shape,
    /// The admission was a shortcut command that owns no composer state.
    pub(super) shortcut: bool,
}

/// The text a draft submits, and whether it holds a paste, whose bytes are
/// sent exactly.
pub(super) fn prompt_text(draft: &Composer) -> (String, bool) {
    let text = draft.text();
    if draft.has_paste() {
        (text.to_owned(), true)
    } else {
        (text.trim_end().to_owned(), false)
    }
}

impl App {
    pub fn submission_attachments(&self) -> &[Image] {
        if self.shortcut_submission {
            &[]
        } else if let Some(held) = &self.shell.sending {
            &held.staged
        } else {
            &self.staged
        }
    }

    pub(super) fn stage(&mut self, image: Image) {
        self.next_staged_id = self.next_staged_id.wrapping_add(1);
        self.staged.push(image);
        self.staged_ids.push(self.next_staged_id);
    }

    pub(super) fn unstage_last(&mut self) -> Option<Image> {
        let image = self.staged.pop()?;
        self.staged_ids.pop();
        Some(image)
    }

    pub(super) fn clear_staged(&mut self) {
        self.staged.clear();
        self.staged_ids.clear();
    }

    pub(super) fn consume_staged(&mut self, count: usize) {
        let count = count.min(self.staged.len());
        if count > 0 {
            self.staged.drain(..count);
            let ids = count.min(self.staged_ids.len());
            self.staged_ids.drain(..ids);
        }
    }

    pub(super) fn image_slots_left(&self) -> usize {
        let images = self.staged.iter().filter(|item| !item.is_file()).count();
        attachments::MAX_IMAGES.saturating_sub(images)
    }

    /// Whether one more image fits the message; says so when it does not.
    pub(super) fn image_slot_free(&mut self) -> bool {
        if self.image_slots_left() == 0 {
            self.notify(
                format!(
                    "Harness accepts {} images per message",
                    attachments::MAX_IMAGES
                ),
                Tone::Warning,
            );
            return false;
        }
        true
    }

    /// Result of reading an image requested with `/image`.
    pub fn attached(&mut self, image: Result<Image, String>) {
        match image {
            Ok(image) => {
                self.notify(
                    format!(
                        "Attached {} ({})",
                        image.name,
                        attachments::size(image.bytes)
                    ),
                    Tone::Info,
                );
                self.stage(image);
            }
            Err(error) => self.notify(format!("Could not attach {error}"), Tone::Error),
        }
    }

    /// Ctrl-D deletes forward while there is a prompt to edit; on an empty
    /// one, or with a dialog open, it quits on the second press.
    pub(super) fn delete_or_quit(&mut self, key: KeyEvent, now: Instant) -> Option<Effect> {
        let composing = self.modal.is_none() && self.interactions.is_empty() && self.find.is_none();
        if composing && !self.draft.is_empty() {
            self.draft.delete();
            self.popup = 0;
            return None;
        }
        if key.kind != KeyEventKind::Press {
            return None;
        }
        if self.connection == Connection::Lost {
            return Some(Effect::Quit);
        }
        self.quit_key("ctrl+d", now)
    }

    /// Clears the draft and keeps it in prompt history, where Up finds it.
    pub(super) fn clear_draft(&mut self) {
        let browsed = self.browsing.as_ref().map(|browsing| browsing.entry);
        self.leave_history();
        self.history_edits.clear();
        let draft = Prompt::of(&self.draft);
        // An edit rather than a reset, so undo brings the draft back too.
        self.draft.replace("");
        // An unchanged entry is already there.
        if browsed
            .and_then(|entry| self.history_entry(entry))
            .is_some_and(|entry| entry.text() == draft.text())
        {
            return;
        }
        self.keep_in_history(draft);
    }

    pub(super) fn keep_in_history(&mut self, prompt: Prompt) {
        if !prompt.text().trim().is_empty() {
            self.remember_input(prompt);
        }
    }

    /// The history entry on screen is about to go, so there is no way back to
    /// the draft it replaced: history keeps that instead.
    pub(super) fn leave_history(&mut self) {
        if let Some(browsing) = self.browsing.take() {
            self.history_edits.clear();
            self.keep_in_history(Prompt::of(&browsing.saved));
        }
    }

    /// A command typed over a history entry is done with: the draft that the
    /// entry replaced comes back, or the prompt is left empty. History keeps
    /// the command, unless a click ran it or it quits.
    pub(super) fn drop_command(&mut self, command: Command) {
        let typed = std::mem::take(&mut self.draft);
        if let Some(browsing) = self.browsing.take() {
            self.draft = browsing.saved;
        }
        self.popup = 0;
        if typed.is_empty() || command == Command::Quit {
            return;
        }
        // The menu runs a command from the first letters of its name.
        let whole = commands::exact(typed.text()).is_some_and(|input| input.command == command);
        let text = if whole {
            typed.text().trim()
        } else {
            command.name()
        };
        self.remember_sent(Prompt::new(text.to_owned(), Shape::default()));
    }

    /// Esc on the slash menu. An edited history entry keeps the command.
    pub(super) fn close_command(&mut self) {
        if self.browsing.is_some() {
            self.return_to_draft();
        } else {
            // An edit, so undo brings the command back.
            self.draft.replace("");
        }
    }

    /// The prompt is about to be put away with its session, whose history goes:
    /// the draft goes with it, not a history entry shown in its place. An
    /// edited entry goes too, and then the draft is what Ctrl-S brings back: true.
    pub(super) fn settle_draft(&mut self) -> bool {
        let edited = !self.showing_history_entry();
        let Some(browsing) = self.browsing.take() else {
            return false;
        };
        if self.draft.is_empty() || !(edited || browsing.edited) {
            self.draft = browsing.saved;
        } else if !browsing.saved.is_empty() {
            self.stashed.push(browsing.saved);
            self.notify_stashed();
            return true;
        }
        false
    }

    pub(super) fn notify_stashed(&mut self) {
        self.notify(
            "Your draft is stashed · ctrl+s on an empty prompt restores it",
            Tone::Info,
        );
    }

    /// Takes back the last edit, or the recall that replaced the draft.
    pub(super) fn undo(&mut self) {
        if self.draft.undo() {
            self.popup = 0;
            if self.shows_entry_as_kept()
                && let Some(browsing) = &mut self.browsing
            {
                browsing.shown = self.draft.revision();
            }
        } else if self.browsing.is_some() {
            self.return_to_draft();
        } else {
            self.notify("Nothing to undo", Tone::Info);
        }
    }

    pub(super) fn redo(&mut self) {
        if self.draft.redo() {
            self.popup = 0;
        } else {
            self.notify("Nothing to redo", Tone::Info);
        }
    }

    /// Ctrl-S puts the draft aside; on an empty prompt it brings one back.
    pub(super) fn stash_draft(&mut self) {
        self.leave_history();
        self.popup = 0;
        if !self.draft.is_empty() {
            self.stashed.push(std::mem::take(&mut self.draft));
            self.notify(
                "Prompt stashed · ctrl+s on an empty prompt restores it",
                Tone::Info,
            );
        } else if let Some(draft) = self.stashed.pop() {
            self.draft = draft;
        } else {
            self.notify("No stashed prompt", Tone::Info);
        }
    }

    /// The external editor's result: the new draft, or why it is unchanged.
    pub fn edited(&mut self, result: Result<String, String>) {
        let now = Instant::now();
        if let Some(serial) = self.editing_paste.take() {
            self.paste_edited(serial, result);
        } else {
            self.on_page(|app| app.draft_edited(result));
        }
        self.refresh_sessions_prefetch(now);
    }

    fn draft_edited(&mut self, result: Result<String, String>) {
        self.popup = 0;
        match result {
            Ok(text) if text == self.draft.text() => {}
            Ok(text) => {
                if !self.draft.replace_edited(&text) {
                    self.notify(
                        "The edited prompt exceeds the composer limit · draft unchanged",
                        Tone::Warning,
                    );
                }
            }
            Err(reason) => self.notify(
                format!("{} · draft unchanged", safe_text(&reason)),
                Tone::Warning,
            ),
        }
    }

    /// Up with prompts waiting asks Harness for them back; false when there
    /// is nothing to ask for.
    pub(super) fn recall_queue(&mut self) -> bool {
        let steers = self.steers.withdrawable();
        let queued: Vec<_> = self.queued().map(str::to_owned).collect();
        if !self.bridge
            || self.connection != Connection::Ready
            || (queued.is_empty() && steers.is_empty())
        {
            return false;
        }
        // Harness has not answered an earlier Up yet: the key is still its.
        if self.recalling.is_none() {
            self.recalling = Some(queued);
            self.effects
                .push(Effect::Control(Control::RecallQueue { steers }));
        }
        true
    }

    pub(super) fn queue_recalled(&mut self, result: Result<QueueRecall, RecallFailure>) {
        let asked = self.recalling.take().unwrap_or_default();
        let recall = match result {
            Ok(recall) => recall,
            Err(failure) => {
                let mut text = format!("Queue not recalled: {}", safe_text(&failure.reason));
                if failure.uncertain && !asked.is_empty() {
                    for prompt in asked {
                        let prompt = self.known_prompt(prompt);
                        self.remember_input(prompt);
                    }
                    text.push_str(" · the prompts are kept in history (Ctrl+R)");
                }
                self.notify(text, Tone::Warning);
                return;
            }
        };
        self.leave_history();
        let count = recall.texts.len();
        if count > 0 {
            // Prompts from this session come back as they looked. Others are
            // text to edit, or a block if the composer would change a byte.
            let mut recalled = Composer::default();
            let mut fits = true;
            for (index, text) in recall.texts.iter().enumerate() {
                if index > 0 {
                    recalled.insert('\n');
                }
                let exact = text.chars().all(|ch| ch == '\n' || !ch.is_control());
                let before = recalled.text().len();
                let prompt = self.known_prompt(text.clone());
                if prompt.is_known() {
                    recalled.splice_recovered(before..before, &prompt.compose(), "", "");
                } else if exact {
                    recalled.paste(text);
                } else {
                    recalled.paste_collapsed(text);
                }
                fits &= recalled.text().len() == before + text.len();
            }
            let separator = if self.draft.is_empty() { "" } else { "\n" };
            if !fits || !self.draft.splice_recovered(0..0, &recalled, "", separator) {
                for prompt in recall.texts {
                    let prompt = self.known_prompt(prompt);
                    self.remember_input(prompt);
                }
                self.notify(
                    "Queued prompts did not fit · kept in prompt history (Ctrl+R)",
                    Tone::Warning,
                );
                return;
            }
        }
        let total = count + recall.steers;
        let mut text = match total {
            0 => "No queued prompt can be edited".to_owned(),
            1 => "Editing 1 queued prompt".to_owned(),
            _ => format!("Editing {total} queued prompts"),
        };
        if recall.kept > 0 {
            text.push_str(&format!(" · {} with attachments stay queued", recall.kept));
        }
        if let Some(error) = &recall.error {
            text.push_str(&format!(" · then stopped: {}", safe_text(error)));
        }
        let tone = if recall.error.is_some() {
            Tone::Warning
        } else {
            Tone::Info
        };
        self.notify(text, tone);
    }

    pub(super) fn remember_input(&mut self, prompt: Prompt) {
        if prompt.text().len() > LIMIT {
            return;
        }
        if let Some(last) = self.history.last_mut()
            && last.text() == prompt.text()
        {
            if prompt.is_known() {
                *last = prompt;
            }
            return;
        }
        self.history.push(prompt);
        let mut bytes: usize = self.history.iter().map(|entry| entry.text().len()).sum();
        while self.history.len() > HISTORY || bytes > LIMIT {
            bytes -= self.history.remove(0).text().len();
            self.history_base += 1;
        }
        // The edits of a dropped entry are out of reach too.
        let oldest = self.history_base;
        self.history_edits.retain(|(entry, _)| *entry >= oldest);
    }

    /// Earlier sessions' prompts, once at startup.
    pub fn set_past_prompts(&mut self, past: Vec<Prompt>) {
        self.history.clone_from(&past);
        self.past = past;
    }

    pub fn take_unsaved_prompts(&mut self) -> Vec<Prompt> {
        std::mem::take(&mut self.unsaved_prompts)
    }

    /// The prompt was sent, or the command run: later sessions can recall it too.
    pub(super) fn remember_sent(&mut self, prompt: Prompt) {
        let repeated = self
            .past
            .last()
            .is_some_and(|last| last.text() == prompt.text());
        if !repeated && !prompt.text().is_empty() && prompt.text().len() <= SAVED_BYTES {
            self.past.push(prompt.clone());
            if self.past.len() > HISTORY {
                self.past.remove(0);
            }
            self.unsaved_prompts.push(prompt.clone());
        }
        self.remember_input(prompt);
    }

    /// A resumed session's own prompt. It moves behind the earlier ones, with
    /// the look this directory's history remembers.
    pub(super) fn remember_replayed(&mut self, text: String) {
        let prompt = self.known_prompt(text);
        self.move_to_end(prompt);
    }

    /// A shell command a resumed session recorded. It was on screen when it
    /// ran, so it comes back as text to edit: a block would be sent as a prompt.
    pub(super) fn remember_replayed_shell(&mut self, command: &str) {
        let text = format!("!{command}");
        if displayable(&text) {
            self.move_to_end(Prompt::new(text, Shape::default()));
        }
    }

    fn move_to_end(&mut self, prompt: Prompt) {
        // Entries are known by number while one is shown or edited.
        if self.browsing.is_none() && self.history_edits.is_empty() {
            self.history.retain(|entry| entry.text() != prompt.text());
        }
        self.remember_input(prompt);
    }

    /// `text` as this session last showed it, if history still has it.
    fn known_prompt(&self, text: String) -> Prompt {
        self.history
            .iter()
            .rev()
            .find(|entry| entry.is_known() && entry.text() == text)
            .cloned()
            .unwrap_or_else(|| Prompt::unknown(text))
    }

    fn history_entry(&self, entry: usize) -> Option<&Prompt> {
        self.history.get(entry.checked_sub(self.history_base)?)
    }

    /// Whether the composer shows a history entry the user has not edited, or
    /// whose edits undo has taken back.
    /// Completion then leaves the arrows to history.
    pub(super) fn showing_history_entry(&self) -> bool {
        self.browsing
            .as_ref()
            .is_some_and(|browsing| browsing.shown == self.draft.revision())
    }

    /// Whether undo has brought the history entry back to how history keeps it.
    fn shows_entry_as_kept(&self) -> bool {
        self.browsing
            .as_ref()
            .and_then(|browsing| self.history_entry(browsing.entry))
            .filter(|entry| entry.text() == self.draft.text())
            .is_some_and(|entry| {
                entry.compose().collapsed_pastes() == self.draft.collapsed_pastes()
            })
    }

    /// Steps through prompt history; `direction` is -1 for older.
    pub(super) fn recall(&mut self, direction: isize) {
        let end = self.history_base + self.history.len();
        let (from, older) = match (&self.browsing, direction) {
            (None, -1) => (end, true),
            (None, _) => return,
            (Some(browsing), direction) => (browsing.entry, direction == -1),
        };
        if older {
            if from > self.history_base {
                self.show_history(from - 1, true);
            }
        } else if from + 1 < end {
            // The entry on screen may itself have been dropped since.
            self.show_history((from + 1).max(self.history_base), false);
        } else {
            self.return_to_draft();
        }
    }

    /// Shows a history entry in place of the draft, or of the entry before.
    /// The caret enters at the end that `older` comes from, so the next press
    /// of the same arrow walks through it.
    pub(super) fn show_history(&mut self, entry: usize, older: bool) {
        // The edits on screen first: it can be this very entry.
        let shown = std::mem::take(&mut self.draft);
        let saved = match self.browsing.take() {
            Some(browsing) => self.keep_edit(browsing, shown),
            None => shown,
        };
        let edit = self
            .history_edits
            .iter()
            .position(|(edited, _)| *edited == entry);
        let next = match edit {
            Some(index) => self.history_edits.remove(index).1,
            None => match self.history_entry(entry) {
                Some(prompt) => prompt.compose(),
                None => {
                    self.draft = saved;
                    return;
                }
            },
        };
        self.draft = next;
        self.enter_draft(older);
        self.popup = 0;
        self.browsing = Some(Browsing {
            entry,
            saved,
            shown: self.draft.revision(),
            edited: edit.is_some(),
        });
    }

    /// Puts back the draft that history replaced.
    fn return_to_draft(&mut self) {
        if let Some(browsing) = self.browsing.take() {
            let shown = std::mem::take(&mut self.draft);
            self.draft = self.keep_edit(browsing, shown);
            self.popup = 0;
        }
    }

    /// Keeps an entry's edits for when it is shown again, and hands back the
    /// draft. History itself keeps the prompt as it was.
    fn keep_edit(&mut self, browsing: Browsing, shown: Composer) -> Composer {
        let edited = browsing.edited || browsing.shown != shown.revision();
        if edited && browsing.entry >= self.history_base {
            self.history_edits
                .retain(|(entry, _)| *entry != browsing.entry);
            self.history_edits.push((browsing.entry, shown));
        }
        browsing.saved
    }

    fn enter_draft(&mut self, at_end: bool) {
        self.draft.place(self.draft.text().len());
        let layout = self.draft.layout(self.composer_width);
        if at_end || layout.rows.len() < 2 {
            return;
        }
        let end = Point {
            row: 0,
            col: usize::MAX,
        };
        self.draft.place(layout.source_at(end).unwrap_or(0));
        // The end of a row split inside a word is drawn on the next one.
        if self.draft.layout(self.composer_width).cursor.0 > 0 {
            self.draft.left();
        }
    }

    pub(super) fn submit(&mut self) -> Option<Effect> {
        if self.viewing() {
            return self.message_agent();
        }
        if self.hold_for_paste() {
            return None;
        }
        if self.cwd_pending {
            self.notify("Wait for /cd to finish · draft kept", Tone::Warning);
            return None;
        }
        if self.shell_draft() {
            self.submit_shell();
            return None;
        }
        let (text, has_paste) = prompt_text(&self.draft);
        // What runs instead of a prompt, if this is a command for Harness.
        let mut command = None;
        if let Some(input) = commands::exact(self.draft.text()) {
            use commands::NativeForm;

            // Only text the user can actually read may become a command.
            // Concealed paste blocks and control characters are never command
            // input, so a paste cannot hide or smuggle one.
            if !self.draft.is_visible_single_line() {
                self.notify(super::agent_view::HIDDEN_COMMAND, Tone::Warning);
                return None;
            }
            match input.native_form() {
                NativeForm::Frontend => {
                    return self.run_with(input.command, input.argument.to_owned());
                }
                NativeForm::PermissionPicker => return self.open_permissions(None),
                NativeForm::Usage(usage) => {
                    self.notify(format!("Usage: {usage}"), Tone::Warning);
                    return None;
                }
                NativeForm::Unsupported => {
                    self.notify(
                        "This Harness command is not supported through session/query",
                        Tone::Warning,
                    );
                    return None;
                }
                NativeForm::InvalidSeparator => {
                    self.notify(
                        "Use ordinary spaces around the Harness command",
                        Tone::Warning,
                    );
                    return None;
                }
                NativeForm::Supported => {
                    if input.command == Command::Permission {
                        return self.open_permissions(Some(input.argument.to_owned()));
                    }
                    command = Some(Effect::Submit(input.native_text().into_owned()));
                }
            }
        } else if let Some(line) = self.plugin_command(self.draft.text()) {
            if !self.draft.is_visible_single_line() || !displayable(&line) {
                self.notify(super::agent_view::HIDDEN_COMMAND, Tone::Warning);
                return None;
            }
            command = Some(Effect::Control(Control::RunCommand { line }));
        }
        if command.is_some() && !self.staged.is_empty() {
            self.notify(
                "Remove staged images before running a Harness command",
                Tone::Warning,
            );
            return None;
        }
        if (text.is_empty() || (!has_paste && text.trim().is_empty())) && self.staged.is_empty() {
            return None;
        }
        if self.uncertain_submission_pending() {
            self.notify(
                "An earlier submission is still unconfirmed · wait or use /new to detach",
                Tone::Warning,
            );
            return None;
        }
        if command.is_some() && self.shell_running() {
            self.notify(
                "A shell command is running · esc stops it · draft kept",
                Tone::Warning,
            );
            return None;
        }
        if !self.submission_ready() {
            return None;
        }
        // Harness steers with text only, so attachments go to the next turn.
        let steer = command.is_none() && self.steering();
        if steer && self.steers.is_desynchronized() {
            self.notify(
                "Steering is out of sync · /enter queue sends it as the next turn · draft kept",
                Tone::Warning,
            );
            return None;
        }
        if command.is_none() && self.holds_unknown_command() {
            return None;
        }
        if command.is_none() && !steer && self.holds_prompts() {
            self.hold_prompt();
            return None;
        }
        self.begin_submission(text.clone());
        if command.is_some() {
            // Harness answers a command only when it has finished, which
            // for /compact can take a while; do not leave it, and the command
            // popup, sitting in the composer meanwhile.
            self.draft.clear();
            self.submission = match command {
                Some(Effect::Control(_)) => Submitted::Plugin { stopping: false },
                _ => Submitted::Native,
            };
        }
        if steer {
            // Hide the draft without showing a second copy while the pending
            // row displays it. Retain it internally until the steer is
            // terminal so rejection/uncertain delivery restores exact metadata.
            let hidden = std::mem::take(&mut self.draft);
            self.steers.begin_local(&text, hidden);
            Some(Effect::Control(Control::Steer { text }))
        } else {
            Some(command.unwrap_or(Effect::Submit(text)))
        }
    }

    /// Whether Enter would steer the running turn. One that is stopping takes
    /// nothing more: Harness would start another turn with it.
    pub fn steering(&self) -> bool {
        self.steer && self.running && !self.stopping && self.bridge && self.staged.is_empty()
    }

    pub(super) fn submission_ready(&mut self) -> bool {
        if self.cwd_pending {
            self.notify("Wait for /cd to finish · draft kept", Tone::Warning);
            return false;
        }
        match self.connection {
            Connection::Connecting => {
                self.notify("Still connecting to Harness · draft kept", Tone::Warning);
                return false;
            }
            Connection::Resuming => {
                self.notify(
                    "Waiting for Harness to reopen the session · draft kept",
                    Tone::Warning,
                );
                return false;
            }
            Connection::Unattached => {
                self.notify(
                    "Use /new to start a fresh session, or /resume to retry.",
                    Tone::Warning,
                );
                return false;
            }
            Connection::Lost => {
                self.notify("Harness is not running · ctrl+d quits", Tone::Error);
                return false;
            }
            Connection::Ready => {}
        }
        if let Some(route) = &self.model_fence {
            let text = if self.fence_write.is_some() {
                format!("Waiting for Harness to confirm the change to {route} · draft kept")
            } else {
                format!("{route} was removed · choose a model with /model · draft kept")
            };
            self.notify(text, Tone::Warning);
            return false;
        }
        match self.model_change {
            ModelChange::Pending => {
                let text = if self.effort_change {
                    "Changing reasoning · draft kept"
                } else {
                    "Switching model · draft kept"
                };
                self.notify(text, Tone::Warning);
                return false;
            }
            ModelChange::Unconfirmed => {
                self.notify(
                    "Model not confirmed · reselect with /model · draft kept",
                    Tone::Warning,
                );
                return false;
            }
            ModelChange::Stable => {}
        }
        if self.uncertain_submission_pending() {
            self.notify(
                "An earlier submission is still unconfirmed · wait or use /new to detach",
                Tone::Warning,
            );
            return false;
        }
        if self.admitting {
            self.notify(
                "Waiting for Harness to accept the last prompt",
                Tone::Warning,
            );
            return false;
        }
        true
    }

    fn begin_submission(&mut self, text: String) {
        self.leave_history();
        self.history_edits.clear();
        let shape = Shape::of(&self.draft);
        self.admit(text, shape, self.staged.len(), self.staged_ids.clone());
    }

    fn admit(&mut self, text: String, shape: Shape, images: usize, image_ids: Vec<u64>) {
        self.admitting = true;
        self.submission = Submitted::Prompt;
        self.shortcut_submission = false;
        self.submitted_images = images;
        self.submitted_image_ids = image_ids;
        self.set_running(self.running);
        self.submitted = text;
        self.submitted_shape = shape;
    }

    /// Whether nothing but the turn or a command keeps a prompt waiting.
    pub(super) fn prompt_sendable(&self) -> bool {
        self.model_fence.is_none()
            && self.model_change == ModelChange::Stable
            && !self.uncertain_submission_pending()
    }

    /// Submits a prompt that waited, without touching the composer.
    pub(super) fn submit_held(&mut self, held: SessionStash) {
        let (text, _) = prompt_text(&held.composer);
        let shape = Shape::of(&held.composer);
        let (images, image_ids) = (held.staged.len(), held.staged_ids.clone());
        self.admit(text.clone(), shape, images, image_ids);
        self.shell.sending = Some(held);
        self.effects.push(Effect::Submit(text));
    }

    /// Begin a shortcut-triggered native command without touching the composer.
    /// The command still uses the ordinary admission bookkeeping, but it owns
    /// no draft, pasted block, history navigation or staged attachment.
    pub(super) fn begin_shortcut_submission(&mut self, text: String) {
        self.admitting = true;
        self.submission = Submitted::Prompt;
        self.shortcut_submission = true;
        self.submitted_images = 0;
        self.submitted_image_ids.clear();
        self.submitted = text;
        self.submitted_shape = Shape::default();
        self.set_running(self.running);
    }

    /// Keep recovered drafts that could not be combined with a newer composer
    /// recoverable through prompt history. Returns whether any fallback was
    /// stored. The current composer is never modified here.
    pub(super) fn stash_steer_recovery(&mut self, report: DraftRecoveryReport) -> bool {
        if report.changed {
            self.leave_history();
        }
        let mut stored = false;
        for fallback in report.fallbacks {
            if fallback.text().is_empty() {
                continue;
            }
            self.remember_input(fallback);
            stored = true;
        }
        stored
    }

    pub(super) fn notify_steer_fallback(&mut self) {
        self.notify(
            "Recovered steer kept in prompt history (Ctrl+R)",
            Tone::Info,
        );
    }

    pub(super) fn steer_updates_ignored(&self) -> bool {
        self.connection == Connection::Lost || self.steers.is_desynchronized()
    }

    /// Returns what left the composer before Harness accepted it: a prompt
    /// that waited, or a command. If the user has started another draft since,
    /// the command goes to the prompt history; `true` says so.
    pub(super) fn restore_lifted_command(&mut self) -> bool {
        if let Some(held) = self.shell.sending.take() {
            self.restore_prompt(held);
        }
        if std::mem::take(&mut self.submission) == Submitted::Prompt {
            return false;
        }
        // Either way the history entry on screen, if any, is one no longer.
        self.leave_history();
        if self.draft.text().is_empty() {
            self.draft.set(&self.submitted);
            return false;
        }
        let command = Prompt::new(self.submitted.clone(), self.submitted_shape.clone());
        self.remember_input(command);
        true
    }

    fn uncertain_submission_pending(&self) -> bool {
        self.uncertain_submission.is_some() || self.late_command.is_some()
    }

    pub(super) fn hold_uncertain_admission(&mut self, reason: &str) {
        // Before the latch takes `submitted`: a late receipt then clears the
        // restored command again, exactly like any kept draft.
        let kept = self.restore_lifted_command();
        // Never overwrite an earlier latch: it owns the only matching text
        // and attachment prefix for a possible late acknowledgement.
        let shortcut = self.shortcut_submission;
        if self.uncertain_submission.is_none() {
            self.uncertain_submission = Some(UncertainSubmission {
                text: std::mem::take(&mut self.submitted),
                images: self.submitted_images,
                image_ids: std::mem::take(&mut self.submitted_image_ids),
                shape: std::mem::take(&mut self.submitted_shape),
                shortcut,
            });
        }
        self.admitting = false;
        self.shortcut_submission = false;
        self.submitted_images = 0;
        self.set_running(self.running);
        let reason = safe_text(reason);
        if shortcut {
            self.push(Cell::Error(format!(
                "Plan mode unconfirmed: {reason} · check the footer or use /plan"
            )));
            self.notify(
                "Plan mode unconfirmed · draft kept · retry or use /plan",
                Tone::Warning,
            );
        } else {
            self.push(Cell::Error(format!(
                "Delivery unconfirmed: {reason} · check before retrying"
            )));
            self.notify(
                if kept {
                    "Delivery unconfirmed · command kept in prompt history (Ctrl+R) · check before retrying"
                } else {
                    "Delivery unconfirmed · draft kept · check before retrying"
                },
                Tone::Warning,
            );
        }
        self.viewport.follow_tail();
    }

    pub(super) fn accept_late_submission(&mut self) {
        let Some(pending) = self.uncertain_submission.take() else {
            return;
        };
        self.admitting = false;
        self.shortcut_submission = false;
        self.submitted_images = 0;
        self.session_live = true;
        self.prompted |= !pending.shortcut;
        if !pending.shortcut {
            // Consume only the exact image identities the original submission
            // carried. Appended images remain; a replaced prefix is untouched.
            if pending.images == pending.image_ids.len()
                && self.staged_ids.len() >= pending.image_ids.len()
                && self.staged_ids[..pending.image_ids.len()] == pending.image_ids
            {
                self.consume_staged(pending.images);
            }
            let pasted = pending.shape.pasted;
            self.remember_sent(Prompt::new(pending.text.clone(), pending.shape));
            self.consume_sent(&pending.text, pasted);
        }
        if commands::exact(&pending.text).is_some_and(|input| input.command.native()) {
            self.late_command = Some(pending.text);
        }
        self.submitted.clear();
        self.set_running(self.running);
    }

    pub(super) fn reject_late_submission(&mut self, reason: &str) -> bool {
        let text = if let Some(pending) = self.uncertain_submission.take() {
            pending.text
        } else if let Some(text) = self.late_command.take() {
            text
        } else {
            return false;
        };
        self.admitting = false;
        self.submitted_images = 0;
        self.submitted_image_ids.clear();
        self.submitted.clear();
        self.set_running(self.running);
        let kind = if commands::exact(&text).is_some_and(|input| input.command.native()) {
            "command"
        } else {
            "prompt"
        };
        self.notify(
            format!(
                "Harness refused the {kind}: {} · draft kept",
                safe_text(reason)
            ),
            Tone::Error,
        );
        true
    }

    /// Harness took `text`: it is no draft any more, also while a history
    /// entry is shown in its place.
    fn consume_sent(&mut self, text: &str, pasted: bool) {
        let sent =
            |draft: &Composer| draft.text() == text || (!pasted && draft.text().trim_end() == text);
        let draft = match &mut self.browsing {
            Some(browsing) => &mut browsing.saved,
            None => &mut self.draft,
        };
        if sent(draft) {
            draft.clear();
        }
    }

    pub(super) fn submission_accepted(&mut self) {
        let steer = self.steers.receipt_accepted();
        crate::phase::mark("accepted_applied", "-");
        self.admitting = false;
        // Whatever left the composer when it was sent is no draft now.
        let lifted = std::mem::take(&mut self.submission) != Submitted::Prompt;
        self.session_live = true;
        self.prompted |= !self.shortcut_submission;
        let held = self.shell.sending.take().is_some();
        if !self.shortcut_submission {
            if !held {
                self.consume_staged(self.submitted_images);
            }
            let shape = std::mem::take(&mut self.submitted_shape);
            let pasted = shape.pasted;
            self.remember_sent(Prompt::new(self.submitted.clone(), shape));
            // The draft of a steer, a command or a prompt that waited left the
            // composer before; never clear a newer one that matches its text.
            if !steer && !held && !lifted {
                let submitted = std::mem::take(&mut self.submitted);
                self.consume_sent(&submitted, pasted);
                self.submitted = submitted;
            }
        }
        self.shortcut_submission = false;
        self.submitted_images = 0;
        self.submitted_image_ids.clear();
        self.set_running(self.running);
    }

    pub(super) fn submission_rejected(&mut self, reason: &str) {
        let failure = self.steers.admission_failed(&mut self.draft);
        let steer = failure.was_steer;
        let fallback = self.stash_steer_recovery(failure.recovery);
        self.shortcut_submission = false;
        if self.reject_late_submission(reason) {
            if fallback {
                self.notify_steer_fallback();
            }
            return;
        }
        self.admitting = false;
        self.submitted_images = 0;
        self.set_running(self.running);
        let plugin = matches!(self.submission, Submitted::Plugin { .. });
        let kept = self.restore_lifted_command();
        let kind = if steer {
            "steer"
        } else if commands::exact(&self.submitted).is_some_and(|input| input.command.native())
            || plugin
        {
            "command"
        } else {
            "prompt"
        };
        let fallback = if fallback {
            " · steer kept in prompt history (Ctrl+R)"
        } else if kept {
            " · command kept in prompt history (Ctrl+R)"
        } else {
            ""
        };
        self.notify(
            format!(
                "Harness refused the {kind}: {} · draft kept{fallback}",
                safe_text(reason)
            ),
            Tone::Error,
        );
    }

    pub(super) fn submission_uncertain(&mut self, reason: &str) {
        let failure = self.steers.admission_failed(&mut self.draft);
        let steer = failure.was_steer;
        let fallback = self.stash_steer_recovery(failure.recovery);
        let kept = self.restore_lifted_command();
        self.admitting = false;
        self.shortcut_submission = false;
        self.submitted_images = 0;
        self.set_running(self.running);
        let reason = safe_text(reason);
        self.push(Cell::Error(format!(
            "Delivery unconfirmed: {reason} · check before retrying"
        )));
        let fallback = if fallback {
            " · recovered steer kept in prompt history (Ctrl+R)"
        } else if kept {
            " · command kept in prompt history (Ctrl+R)"
        } else {
            ""
        };
        self.notify(
            format!("Delivery unconfirmed · draft kept · check before retrying{fallback}"),
            Tone::Warning,
        );
        // A steer receipt timeout is a transport warning, not a
        // request to reposition a reader who scrolled into history.
        if !steer {
            self.viewport.follow_tail();
        }
    }

    pub(super) fn command_done(&mut self, text: &str, error: bool) {
        // The transport emits Accepted before CommandDone; recover the
        // original command if that receipt was the one that cleared an
        // earlier admission uncertainty.
        if self.late_command.is_none()
            && self.uncertain_submission.as_ref().is_some_and(|pending| {
                commands::exact(&pending.text).is_some_and(|input| input.command.native())
            })
        {
            self.accept_late_submission();
        }
        self.shortcut_submission = false;
        let late = self.late_command.take();
        let command = late.clone().unwrap_or_else(|| self.submitted.clone());
        self.push(Cell::Notice(format!(
            "Harness command · {}",
            safe_text(&command)
        )));
        if late.is_some() {
            self.submitted.clear();
        }
        let text = if text.trim().is_empty() {
            "Done.".to_owned()
        } else {
            safe_text(text)
        };
        self.push(if error {
            Cell::Error(text)
        } else {
            Cell::Notice(text)
        });
        self.viewport.follow_tail();
    }

    pub(super) fn inbox_changed(
        &mut self,
        start: usize,
        removed: usize,
        inserted: Vec<Queued>,
        canceled: bool,
    ) {
        let start = start.min(self.queue.len());
        let end = (start + removed).min(self.queue.len());
        let consumed: Vec<_> = self.queue.splice(start..end, inserted).collect();
        // Replay echoes durable human messages, even if their queue insertion
        // fell outside the bounded history tail. Canceled entries never ran.
        if !self.replaying && !canceled {
            for entry in consumed.into_iter().filter(|entry| entry.user) {
                self.push(Cell::User(safe_text(&entry.text)));
                self.viewport.follow_tail();
            }
        }
    }

    pub(super) fn steer_unconfirmed(&mut self, key: u64, reason: &str) {
        let outcome = self.steers.unconfirmed(key, &mut self.draft);
        let fallback = self.stash_steer_recovery(outcome.recovery);
        if !self.replaying {
            let reason = safe_text(reason);
            let suffix = if outcome.local {
                " · draft restored"
            } else {
                ""
            };
            let extra = if fallback {
                " · steer kept in prompt history (Ctrl+R)"
            } else {
                ""
            };
            self.notify(format!("{reason}{suffix}{extra}"), Tone::Warning);
        } else if fallback {
            self.notify_steer_fallback();
        }
    }

    pub(super) fn steer_sync_lost(&mut self, reason: &str) {
        let recovery = self.steers.lose_sync(&mut self.draft, self.replaying);
        let fallback = self.stash_steer_recovery(recovery);
        if !self.replaying {
            let extra = if fallback {
                " · steer kept in prompt history (Ctrl+R)"
            } else {
                ""
            };
            self.notify(format!("{}{extra}", safe_text(reason)), Tone::Warning);
        } else if fallback {
            self.notify_steer_fallback();
        }
    }

    pub(super) fn queue_cleared(&mut self, outcome: QueueClear) {
        let prompts = |count: usize| match count {
            1 => "1 queued prompt".to_owned(),
            _ => format!("{count} queued prompts"),
        };
        let (text, tone) = match outcome {
            QueueClear::Done { cleared: 0, .. } => ("No queued prompts".into(), Tone::Info),
            QueueClear::Done { cleared, missing } => {
                let mut text = format!("Cleared {}", prompts(cleared));
                if missing > 0 {
                    text.push_str(&format!(" · {missing} had already left the queue"));
                }
                (text, Tone::Info)
            }
            QueueClear::Partial {
                cleared: 0,
                error,
                cleanup: false,
            } => (
                format!("Queue not cleared: {}", safe_text(&error)),
                Tone::Error,
            ),
            QueueClear::Partial {
                cleared,
                error,
                cleanup: false,
            } => (
                format!(
                    "Cleared {}, then stopped: {} · the rest stay queued",
                    prompts(cleared),
                    safe_text(&error)
                ),
                Tone::Error,
            ),
            QueueClear::Partial {
                cleared,
                error,
                cleanup: true,
            } => (
                format!(
                    "Cleared {}, but upload cleanup failed: {} · the rest stay queued",
                    prompts(cleared),
                    safe_text(&error)
                ),
                Tone::Error,
            ),
            QueueClear::Rejected(reason) => (
                format!("Queue not cleared: {}", safe_text(&reason)),
                Tone::Error,
            ),
            QueueClear::Unsent(reason) => (
                format!("Queue not cleared: {}", safe_text(&reason)),
                Tone::Warning,
            ),
            QueueClear::Unknown(reason) => (
                format!(
                    "Queue clear unconfirmed: {} · check the queue before retrying",
                    safe_text(&reason)
                ),
                Tone::Warning,
            ),
        };
        self.notify(text, tone);
    }
}

#[cfg(test)]
mod tests;
