//! `/work`'s menu and the running subagents under the prompt: when they are
//! read, the keys they take, and what opening one does.

use super::{App, Tone};
use crate::{
    modal::{Modal, PickerKind},
    picker::{Item, Picker},
    work::model::WorkCall,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::time::Instant;

impl App {
    pub(super) fn open_work_picker(&mut self) {
        let badge = if self.agent_list.enabled { "On" } else { "Off" };
        let items = vec![
            Item {
                search: String::new(),
                label: "Toggle subagents".into(),
                badge: Some((badge.into(), Tone::Info)),
                detail: "List running subagents below the prompt".into(),
                value: "toggle".into(),
            },
            Item {
                search: String::new(),
                label: "Dashboard".into(),
                badge: None,
                detail: "Subagents, workflows, jobs and schedules".into(),
                value: "dashboard".into(),
            },
        ];
        self.open_picker(
            PickerKind::Work,
            Picker::new("Work", "enter choose · esc close", "")
                .with_items(items)
                .docked(),
        );
    }

    pub(super) fn toggle_agent_list(&mut self) {
        let enabled = !self.agent_list.enabled;
        self.agent_list.enabled = enabled;
        self.prefer("subagent_list", enabled);
        self.notify(
            if enabled {
                "Subagent list on"
            } else {
                "Subagent list off"
            },
            Tone::Info,
        );
        self.sync_work_watch(Instant::now());
    }

    /// Harness stops only the main agent's turn: its subagents go on, and
    /// each one's result starts a new turn. The user must not take the
    /// interrupted turn for the end of it.
    pub(super) fn note_running_subagents(&mut self) {
        let running = match self.work_summary.counts.subagents {
            0 => return,
            1 => "1 subagent still running and will".to_owned(),
            count => format!("{count} subagents still running and will"),
        };
        self.notify(
            format!("Main agent stopped · {running} report back"),
            Tone::Warning,
        );
    }

    /// Harness follows what each subagent is doing only while the dashboard
    /// or the list shows it. Call this whenever either may have changed.
    pub(super) fn sync_work_watch(&mut self, now: Instant) {
        let listed = self.bridge && self.agent_list.wants(self.work_summary.counts);
        let active = listed || self.bridge && matches!(self.modal, Some(Modal::Work(_)));
        if active != self.work_watched {
            self.work_watched = active;
            self.queue_work_calls([WorkCall::Watch { active }]);
        }
        if listed != self.agents_listed {
            self.agents_listed = listed;
            self.agent_list.clear();
            if listed {
                self.agent_list.refresh(now);
            }
        }
    }

    /// The attachment is gone, and its watch with it.
    pub(super) fn reset_work(&mut self) {
        self.work_summary = Default::default();
        self.work_watched = false;
        self.agents_listed = false;
        self.agent_list.clear();
    }

    /// When the list next reads. The dashboard's reads serve both.
    pub(super) fn agent_list_deadline(&self) -> Option<Instant> {
        if !self.agents_listed || matches!(self.modal, Some(Modal::Work(_))) {
            return None;
        }
        self.agent_list.deadline()
    }

    pub(super) fn agent_list_tick(&mut self, now: Instant) {
        if self.agent_list_deadline().is_some_and(|at| now >= at)
            && let Some(call) = self.agent_list.tick(now)
        {
            self.queue_work_calls([call]);
        }
    }

    /// A key while the list has the keyboard; false when it is for the
    /// prompt, which then has it back.
    pub(super) fn agent_list_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        let press = key.kind == KeyEventKind::Press;
        let code = match key.code {
            code if key.modifiers.is_empty() => code,
            // As in the prompt and its menus.
            KeyCode::Char('n') if key.modifiers == KeyModifiers::CONTROL => KeyCode::Down,
            KeyCode::Char('p') if key.modifiers == KeyModifiers::CONTROL => KeyCode::Up,
            _ => KeyCode::Null,
        };
        match code {
            KeyCode::Down => {
                self.agent_list.step(true);
                return true;
            }
            KeyCode::Up => {
                // A held key stops at the first row instead of running on
                // into the prompt history.
                if !self.agent_list.step(false) && press {
                    self.agent_list.unfocus();
                }
                return true;
            }
            KeyCode::Enter => {
                if press && let Some(key) = self.agent_list.selected().map(str::to_owned) {
                    self.open_agent(&key, now);
                }
                return true;
            }
            KeyCode::Esc => {
                // Holding it must not go on to interrupt the turn.
                self.viewport.claim_escape(now);
                self.agent_list.unfocus();
                return true;
            }
            _ => {}
        }
        self.agent_list.unfocus();
        false
    }

    /// Opens a listed subagent's conversation, or a workflow's members. Esc
    /// there returns to the prompt.
    pub(super) fn open_agent(&mut self, key: &str, now: Instant) {
        self.open_work(now);
        if let Some(Modal::Work(ui)) = &mut self.modal {
            ui.open_listed(&self.agent_list, key, now);
            let calls = ui.take_calls();
            self.queue_work_calls(calls);
        }
    }
}
