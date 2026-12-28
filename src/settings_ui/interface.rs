//! dshrs's own settings in the `/settings` browser. They are presentation
//! state in dshrs's `config.json`, so they need no Harness reply and stay
//! usable when Harness's settings cannot be read.
use super::{BrowserBlock, Row, SettingsUi, Step};
use crate::{mouse::Mode as MouseMode, theme, transcript::truncate};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

/// The values shown; `App` owns the live ones.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Interface {
    pub mouse: MouseMode,
    /// Rows per wheel report.
    pub scroll_rows: u8,
    pub whale: bool,
    /// Running subagents are listed under the prompt.
    pub agents: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Preference {
    Mouse,
    Scroll,
    Agents,
    Whale,
}

impl Preference {
    const ALL: [Self; 4] = [Self::Mouse, Self::Scroll, Self::Agents, Self::Whale];

    fn name(self) -> &'static str {
        match self {
            Self::Mouse => "Mouse",
            Self::Scroll => "Scroll speed",
            Self::Agents => "Subagent list",
            Self::Whale => "Welcome whale",
        }
    }

    pub(super) fn description(self) -> &'static str {
        match self {
            Self::Mouse => {
                "On: click, hover, drag to copy and scroll. Scroll only: just the wheel. Off: the terminal keeps the mouse for its own selection; its wheel may then act as ↑↓."
            }
            Self::Scroll => {
                "Transcript and composer rows per wheel report. Most terminals already send several reports per notch."
            }
            Self::Agents => {
                "List running subagents and workflows below the prompt. /work shows them either way."
            }
            Self::Whale => {
                "Show the whale animation once on an empty launch or /new, never on resume."
            }
        }
    }

    fn value(self, values: Interface) -> String {
        match self {
            Self::Mouse => match values.mouse {
                MouseMode::On => "On".into(),
                MouseMode::Scroll => "Scroll only".into(),
                MouseMode::Off => "Off".into(),
            },
            Self::Scroll if values.scroll_rows == 1 => "1 row".into(),
            Self::Scroll => format!("{} rows", values.scroll_rows),
            Self::Agents => if values.agents { "On" } else { "Off" }.into(),
            Self::Whale => if values.whale { "On" } else { "Off" }.into(),
        }
    }
}

impl SettingsUi {
    pub(super) fn visible_preferences(&self) -> Vec<Preference> {
        let tokens = self.query_tokens();
        Preference::ALL
            .into_iter()
            .filter(|preference| {
                let text = format!(
                    "{} interface {}",
                    preference.name(),
                    preference.description()
                )
                .to_lowercase();
                tokens.iter().all(|token| text.contains(token))
            })
            .collect()
    }

    /// Moves a preference to its next value.
    pub(super) fn cycle(&mut self, preference: Preference) -> Step {
        let values = &mut self.interface;
        match preference {
            Preference::Mouse => {
                values.mouse = match values.mouse {
                    MouseMode::On => MouseMode::Scroll,
                    MouseMode::Scroll => MouseMode::Off,
                    MouseMode::Off => MouseMode::On,
                }
            }
            Preference::Scroll => values.scroll_rows = values.scroll_rows % 3 + 1,
            Preference::Agents => values.agents = !values.agents,
            Preference::Whale => values.whale = !values.whale,
        }
        self.notice = None;
        Step::Prefer(*values)
    }

    /// The section's rows; `first` is the browser index of its first setting.
    pub(super) fn preference_blocks(&self, first: usize, room: usize) -> Vec<BrowserBlock> {
        let t = theme::get();
        let shown = self.visible_preferences();
        if shown.is_empty() {
            return Vec::new();
        }
        let mut blocks = vec![BrowserBlock::heading("Interface")];
        for (index, preference) in shown.into_iter().enumerate() {
            let selected = self.selected == Some(Row::Own(preference));
            let name = truncate(preference.name(), room.saturating_sub(2));
            let value = truncate(
                &format!("  ‹ {} ›", preference.value(self.interface)),
                room.saturating_sub(2 + name.width()),
            );
            let fill = room.saturating_sub(2 + name.width() + value.width());
            let line = if selected {
                Line::from(vec![
                    Span::styled("▌ ", t.selection_marker()),
                    Span::styled(name, t.selection_primary()),
                    Span::styled(value, t.selection_secondary()),
                    Span::styled(" ".repeat(fill), t.selection_fill()),
                ])
            } else {
                Line::from(vec![
                    Span::raw("  "),
                    Span::styled(name, t.text()),
                    Span::styled(value, t.subdued()),
                ])
            };
            blocks.push(BrowserBlock {
                selected,
                row: Some(first + index),
                lines: vec![line],
            });
        }
        blocks
    }
}
