//! Asks once before a mistyped `/name` goes to the model (docs/adr/0037).

use super::{App, Tone};
use crate::commands;

impl App {
    /// Whether Enter must wait: the draft starts with a `/name` that nobody
    /// knows, and the user has not yet seen that. Enter again, without an edit,
    /// sends it.
    pub(super) fn holds_unknown_command(&mut self) -> bool {
        let Some(name) = self.unknown_command() else {
            return false;
        };
        let hint = match self.nearest_name(&name) {
            Some(near) => {
                format!("No command /{name} · did you mean /{near}? · Enter again sends it")
            }
            None => format!("No command or skill /{name} · Enter again sends it"),
        };
        let shown = Some((self.draft.revision(), self.draft.text().to_owned()));
        if self.asked_unknown == shown {
            self.asked_unknown = None;
            self.toast = None;
            return false;
        }
        self.asked_unknown = shown;
        self.notify(hint, Tone::Warning);
        true
    }

    /// The name the draft starts with, if it is shaped like a command's and
    /// Harness's lists are here and do not have it.
    fn unknown_command(&self) -> Option<String> {
        if !self.bridge || !self.skills.known || self.skills.reading {
            return None;
        }
        let text = self.draft.text();
        let typed = text.trim_start();
        let start = text.len() - typed.len();
        let name = typed.strip_prefix('/')?.split(char::is_whitespace).next()?;
        let shaped = name.starts_with(|ch: char| ch.is_ascii_alphabetic())
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'));
        // Text inside a collapsed paste was not typed as a command.
        let pasted = self
            .draft
            .collapsed_pastes()
            .iter()
            .any(|paste| paste.start <= start + name.len());
        let known = commands::exact(text).is_some()
            || self.plugin_command(text).is_some()
            || self.skills.rows.iter().any(|(skill, _)| skill == name);
        (shaped && !pasted && !known).then(|| name.to_owned())
    }

    /// The offered name the user most likely meant: a slip away, or else the
    /// first one that `typed` begins.
    fn nearest_name(&self, typed: &str) -> Option<String> {
        let typed = typed.to_ascii_lowercase();
        let viewing = self.viewing();
        let own = commands::suggestions("/")
            .into_iter()
            .filter(|(command, ..)| !viewing || command.works_beside_agents())
            .map(|(_, name, _)| &name[1..]);
        let plugins = self.plugin_commands.rows.iter().filter(|_| !viewing);
        let listed = plugins.chain(&self.skills.rows).map(|(name, _)| &**name);
        let names: Vec<_> = own.chain(listed).collect();
        let slips = match typed.len() {
            0..=2 => 0,
            3..=5 => 1,
            _ => 2,
        };
        names
            .iter()
            .map(|name| (slips_between(&typed, name), name))
            .filter(|(distance, _)| *distance <= slips)
            .min_by_key(|(distance, _)| *distance)
            .map(|(_, name)| name)
            .or_else(|| {
                names
                    .iter()
                    .find(|name| typed.len() > 1 && name.starts_with(&typed))
            })
            .map(|name| (*name).to_owned())
    }
}

/// Letters missing, extra, wrong or swapped with their neighbour.
fn slips_between(a: &str, b: &str) -> usize {
    let (a, b): (Vec<_>, Vec<_>) = (a.chars().collect(), b.chars().collect());
    let mut before = Vec::new();
    let mut last: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut row = vec![i];
        for j in 1..=b.len() {
            let wrong = usize::from(a[i - 1] != b[j - 1]);
            let mut least = (last[j - 1] + wrong).min(last[j] + 1).min(row[j - 1] + 1);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                least = least.min(before[j - 2] + 1);
            }
            row.push(least);
        }
        before = std::mem::replace(&mut last, row);
    }
    last[b.len()]
}
