//! Shell mode: a draft starting with `!` is a command for Harness's shell,
//! not a prompt (docs/adr/0026).

use super::{Accept, App, Connection, Effect, Tone, sessions::SessionStash};
use crate::{
    display::{is_unsafe, safe_text},
    prompt_history::{Prompt, Shape},
    shell::State,
    transcript::{Cell, Shell},
    transport::Control,
};
use std::{
    collections::VecDeque,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Default)]
pub struct ShellQueue {
    /// The command Harness is running.
    running: Option<u64>,
    /// The user asked Harness to stop it.
    stopping: bool,
    /// What waits for the turn or a command to end, oldest first.
    waiting: VecDeque<Waiting>,
    /// The waiting prompt being submitted. It owns its text and attachments:
    /// the composer may hold another draft by now.
    pub(super) sending: Option<SessionStash>,
    last_run: u64,
}

enum Waiting {
    /// As typed, with its `!`.
    Command(String),
    Prompt(Box<SessionStash>),
}

impl ShellQueue {
    pub fn waiting(&self) -> impl Iterator<Item = &str> {
        self.sending
            .iter()
            .map(prompt_label)
            .chain(self.waiting.iter().map(|entry| match entry {
                Waiting::Command(typed) => typed.as_str(),
                Waiting::Prompt(held) => prompt_label(held),
            }))
    }

    /// Identifies a command in the session log, so also across restarts.
    fn next_run(&mut self) -> u64 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_micros() as u64);
        self.last_run = now.max(self.last_run + 1);
        self.last_run
    }
}

fn prompt_label(held: &SessionStash) -> &str {
    match held.composer.text() {
        text if text.trim().is_empty() => "(attachments)",
        text => text,
    }
}

/// A command as history keeps it: it was all on screen.
fn command_prompt(typed: String) -> Prompt {
    Prompt::new(typed, Shape::default())
}

/// `path` as one word of a shell command; `None` when it cannot be shown.
pub(super) fn shell_path(path: &str, directory: bool) -> Option<String> {
    if path.contains(is_unsafe) {
        return None;
    }
    // A name starting with a dash would be read as an option.
    let mut word = String::from(if path.starts_with('-') { "./" } else { "" });
    for ch in path.chars() {
        if ch.is_ascii() && !ch.is_ascii_alphanumeric() && !"_-./+,@%:=".contains(ch) {
            word.push('\\');
        }
        word.push(ch);
    }
    if directory {
        word.push('/');
    }
    Some(word)
}

impl App {
    /// Whether the draft is a shell command.
    pub fn shell_draft(&self) -> bool {
        self.draft.is_shell_command()
    }

    pub fn shell_running(&self) -> bool {
        self.shell.running.is_some()
    }

    pub fn shell_stopping(&self) -> bool {
        self.shell_running() && self.shell.stopping
    }

    /// Whether a prompt submitted now waits here: it would otherwise start
    /// without the output of a command entered before it.
    pub fn holds_prompts(&self) -> bool {
        self.shell_running() || !self.shell.waiting.is_empty()
    }

    pub(super) fn hold_prompt(&mut self) {
        self.leave_history();
        self.history_edits.clear();
        let held = self.take_live_stash();
        self.shell.waiting.push_back(Waiting::Prompt(held.into()));
    }

    /// Puts a waiting prompt back before whatever the composer holds now.
    pub(super) fn restore_prompt(&mut self, held: SessionStash) {
        self.leave_history();
        let separator = if self.draft.is_empty() { "" } else { "\n" };
        if !self
            .draft
            .splice_recovered(0..0, &held.composer, "", separator)
        {
            self.keep_in_history(Prompt::of(&held.composer));
            self.notify(
                "A waiting prompt did not fit · kept in prompt history (Ctrl+R)",
                Tone::Warning,
            );
        }
        self.staged.splice(0..0, held.staged);
        self.staged_ids.splice(0..0, held.staged_ids);
    }

    /// Returns every waiting prompt to the composer, in order.
    pub(super) fn restore_prompts(&mut self) {
        let waiting = std::mem::take(&mut self.shell.waiting);
        for entry in waiting.into_iter().rev() {
            match entry {
                Waiting::Prompt(held) => self.restore_prompt(*held),
                command => self.shell.waiting.push_front(command),
            }
        }
        if let Some(held) = self.shell.sending.take() {
            self.restore_prompt(held);
        }
    }

    pub(super) fn submit_shell(&mut self) {
        let command = self.draft.text()[1..].trim();
        if command.is_empty() {
            return;
        }
        if !self.draft.collapsed_pastes().is_empty() {
            self.notify(
                "A shell command cannot contain a collapsed paste · draft kept",
                Tone::Warning,
            );
            return;
        }
        if self.connection != Connection::Ready {
            // Says why, as for a prompt.
            self.submission_ready();
            return;
        }
        if !self.bridge {
            self.notify(
                "Shell commands need the Harness bridge, which is not connected · draft kept",
                Tone::Warning,
            );
            return;
        }
        let typed = format!("!{command}");
        // Run over a history entry, it gives way to the draft behind that
        // entry, as a slash command does.
        self.draft.clear();
        if let Some(browsing) = self.browsing.take() {
            self.draft = browsing.saved;
        }
        self.popup = 0;
        self.shell.waiting.push_back(Waiting::Command(typed));
        self.advance_shell();
    }

    /// Runs or sends what waits next once nothing else is running. Harness
    /// gives a running turn whatever joins its session, which would cost
    /// another model step.
    pub(super) fn advance_shell(&mut self) {
        if self.connection != Connection::Ready
            || self.replaying
            || self.cwd_pending
            || self.switch_stash.is_some()
            || self.busy()
            || self.compacting.is_some()
            || self.shell_running()
        {
            return;
        }
        let typed = match self.shell.waiting.pop_front() {
            None => return,
            Some(Waiting::Prompt(held)) => {
                if self.prompt_sendable() {
                    self.submit_held(*held);
                } else {
                    self.shell.waiting.push_front(Waiting::Prompt(held));
                }
                return;
            }
            Some(Waiting::Command(typed)) => typed,
        };
        let run = self.shell.next_run();
        let command = typed[1..].to_owned();
        // Later sessions recall only what ran, as for prompts.
        self.remember_sent(command_prompt(typed));
        self.shell.running = Some(run);
        self.shell.stopping = false;
        self.sync_activity_clock();
        self.push(Cell::Shell(Shell {
            run,
            command: safe_text(&command),
            state: State::Running(String::new()),
        }));
        self.viewport.follow_tail();
        self.effects
            .push(Effect::Control(Control::RunShell { run, command }));
    }

    pub(super) fn shell_changed(&mut self, run: u64, state: State) {
        if !state.running() && self.shell.running == Some(run) {
            self.shell.running = None;
            self.sync_activity_clock();
            self.prompted |= matches!(&state, State::Done(done) if !done.unrecorded);
        }
        self.transcript.update_shell(run, state);
    }

    pub(super) fn stop_shell(&mut self) -> Option<Effect> {
        let run = self.shell.running?;
        self.shell.stopping = true;
        self.notify("Stopping the command", Tone::Warning);
        Some(Effect::Control(Control::StopShell { run }))
    }

    /// Up brings back what was entered last of what waits here.
    pub(super) fn recall_shell(&mut self) -> bool {
        if !self.draft.is_empty() {
            return false;
        }
        match self.shell.waiting.pop_back() {
            None => return false,
            Some(Waiting::Command(typed)) => self.draft.set(&typed),
            Some(Waiting::Prompt(held)) => self.restore_prompt(*held),
        }
        true
    }

    /// Withdraws everything that waits here. History keeps it.
    pub(super) fn clear_waiting_shell(&mut self) {
        for entry in std::mem::take(&mut self.shell.waiting) {
            self.keep_in_history(match entry {
                Waiting::Command(typed) => command_prompt(typed),
                Waiting::Prompt(held) => Prompt::of(&held.composer),
            });
        }
    }

    /// The session is gone or replaced: nothing is left to run or show there.
    /// Prompts return to the composer; commands that never ran are handed back.
    pub(super) fn leave_shell(&mut self) -> Vec<String> {
        if let Some(run) = self.shell.running.take() {
            self.transcript.update_shell(
                run,
                State::Failed("Harness disconnected before the command ended".into()),
            );
            self.effects
                .push(Effect::Control(Control::StopShell { run }));
        }
        self.restore_prompts();
        std::mem::take(&mut self.shell.waiting)
            .into_iter()
            .filter_map(|entry| match entry {
                Waiting::Command(typed) => Some(typed),
                Waiting::Prompt(_) => None,
            })
            .collect()
    }

    /// Says in the transcript which commands never ran. History keeps them.
    pub(super) fn report_unrun(&mut self, commands: Vec<String>) {
        for typed in commands {
            self.push(Cell::Notice(format!("Did not run: {}", safe_text(&typed))));
            self.keep_in_history(command_prompt(typed));
        }
    }

    /// Tab completes a command from the newest one in history it begins, or
    /// else the path before the caret.
    pub(super) fn complete_shell(&mut self) {
        let typed = self.draft.text();
        let word = self.draft.shell_word();
        let at_end = word
            .as_ref()
            .is_none_or(|word| word.range.end == typed.len());
        let found = self
            .history
            .iter()
            .rev()
            .filter(|entry| entry.text().len() > typed.len() && entry.text().starts_with(typed))
            // Only text that is on screen can run.
            .find(|entry| entry.compose().collapsed_pastes().is_empty())
            .map(|entry| entry.text().to_owned());
        if let Some(entry) = found.filter(|_| at_end && typed.len() > 1) {
            self.draft.replace(&entry);
        } else if let Some(word) = word {
            // The first word names a program, unless it is a path.
            let first = typed[1..word.range.start].trim().is_empty();
            if !first || word.query.contains('/') {
                self.files.shell = Some(word.range.start);
                self.files.completing = true;
            }
        }
    }

    /// Harness answered the lookup Tab asked for: the only path that
    /// continues the word is inserted without opening the menu.
    pub(super) fn complete_only_path(&mut self) {
        if !std::mem::take(&mut self.files.completing) || !self.shell_draft() {
            return;
        }
        let Some(word) = self.file_mention() else {
            return;
        };
        let mut found = self.suggestions();
        if self.files.answered.as_deref() == Some(word.query.as_str())
            && found.len() == 1
            && found[0].label.starts_with(&word.query)
            && matches!(found[0].accept, Accept::File(_))
        {
            self.accept_suggestion(found.remove(0), false);
        }
    }
}
