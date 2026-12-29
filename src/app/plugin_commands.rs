//! Slash commands that Harness plugins register. Harness runs them, and the
//! model is not asked (docs/adr/0036).

use super::{App, Effect, Tone};
use crate::{commands, display::safe_text, transport::Control};

#[derive(Default)]
pub(super) struct PluginCommands {
    /// Name without the slash, and what the menu says about it.
    pub(super) rows: Vec<(String, String)>,
}

/// What the submission that waits for Harness's answer is. Recorded when it is
/// sent, because the list of commands can change meanwhile.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Submitted {
    /// A prompt, or a shortcut's command: the composer was not touched.
    #[default]
    Prompt,
    /// A native command. It left the composer at once.
    Native,
    /// A plugin's command. It left the composer at once.
    Plugin { stopping: bool },
}

impl App {
    /// dshrs's own commands keep their names.
    pub(super) fn plugin_commands_listed(&mut self, listed: Vec<(String, String)>) {
        self.plugin_commands.rows = listed
            .into_iter()
            .filter(|(name, _)| commands::exact(&format!("/{name}")).is_none())
            .map(|(name, detail)| {
                let detail = detail.lines().next().unwrap_or_default();
                (safe_text(&name), safe_text(detail))
            })
            .collect();
    }

    /// The line Harness should run if `text` is a plugin's command.
    pub(super) fn plugin_command(&self, text: &str) -> Option<String> {
        let typed = text.trim_start().strip_prefix('/')?;
        let end = typed.find(char::is_whitespace).unwrap_or(typed.len());
        let (typed_name, argument) = typed.split_at(end);
        let (name, _) = self
            .plugin_commands
            .rows
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(typed_name))?;
        // Harness knows only an ASCII space here; Option+Space types another.
        let mut rest = argument.chars();
        let space = rest.next().map_or("", |_| " ");
        Some(format!("/{name}{space}{}", rest.as_str()))
    }

    /// Whether Harness has not yet answered a plugin's command.
    pub fn plugin_command_running(&self) -> bool {
        self.admitting && matches!(self.submission, Submitted::Plugin { .. })
    }

    pub fn plugin_command_stopping(&self) -> bool {
        self.admitting && self.submission == Submitted::Plugin { stopping: true }
    }

    pub(super) fn stop_plugin_command(&mut self) -> Option<Effect> {
        self.submission = Submitted::Plugin { stopping: true };
        self.notify("Stopping the command", Tone::Warning);
        Some(Effect::Control(Control::StopCommand))
    }

    /// It was stopped before Harness had it.
    pub(super) fn plugin_command_withdrawn(&mut self) {
        self.admitting = false;
        let kept = self.restore_lifted_command();
        self.set_running(self.running);
        self.notify(
            if kept {
                "Stopped before it started · command kept in prompt history (Ctrl+R)"
            } else {
                "Stopped before it started"
            },
            Tone::Info,
        );
    }

    /// It still runs, so the next Esc asks again.
    pub(super) fn plugin_command_not_stopped(&mut self, reason: &str) {
        if self.plugin_command_stopping() {
            self.submission = Submitted::Plugin { stopping: false };
        }
        self.operation_failed(reason);
    }
}
