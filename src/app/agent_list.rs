//! When Harness's work is read, the keys the list of subagents under the
//! prompt takes, and what opening or stopping one of its rows does.

use super::{App, Effect, Tone};
use crate::{
    display::safe_text,
    modal::Modal,
    transport::Control,
    work::{
        confirm::Press,
        list::{Open, Stop},
        model::{ActionStatus, WorkCall, WorkEvent},
        store::next_request_id,
    },
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::time::Instant;

impl App {
    pub(super) fn show_agent_list(&mut self, enabled: bool) {
        self.agent_list.enabled = enabled;
        self.prefer("subagent_list", enabled);
        self.sync_work(Instant::now());
    }

    /// Harness stops only the main agent's turn: its subagents go on, and
    /// each one's result starts a new turn. The user must not take the
    /// interrupted turn for the end of it.
    pub(super) fn note_running_subagents(&mut self) {
        let running = match self.work.summary.counts.subagents {
            0 => return,
            1 => "1 subagent still running and will".to_owned(),
            count => format!("{count} subagents still running and will"),
        };
        self.notify(
            format!("Main agent stopped · {running} report back"),
            Tone::Warning,
        );
    }

    /// Lists what is known now, and watches it while something needs it. Call
    /// this whenever either may have changed.
    pub(super) fn sync_work(&mut self, now: Instant) {
        let viewed = self.view.as_ref().map(|view| view.target());
        self.agent_list.sync(&self.work, viewed, now);
        self.sync_watch(now);
    }

    /// Asks Harness for live work only while something needs it. Enough where
    /// the list is as it was.
    fn sync_watch(&mut self, now: Instant) {
        let dashboard = matches!(self.modal, Some(Modal::Work(_)));
        // Harness answers about subagents only while it is watched, and a
        // change is confirmed also after its conversation is left.
        let needed = dashboard
            || self.view.is_some()
            || self.agent_change.is_some()
            || self.agent_list.wants(self.work.summary.counts);
        let active = self.bridge && needed;
        if active != self.work_watched {
            self.work_watched = active;
            self.queue_work_calls([WorkCall::Watch { active }]);
            if active {
                self.work.refresh(now);
            } else {
                self.work.forget();
                self.agent_list.clear();
            }
        }
    }

    /// The attachment is gone, and its watch with it.
    pub(super) fn reset_work(&mut self) {
        self.shelve_agent_view();
        self.agent_change = None;
        self.work = Default::default();
        self.work_watched = false;
        self.agent_list.clear();
        self.stop_requested = None;
        self.stop_confirm.cancel();
    }

    pub(super) fn work_changed(&mut self, event: WorkEvent, now: Instant) {
        if event
            .session()
            .is_some_and(|session| session != self.info.session)
        {
            return;
        }
        self.work.apply(&event, now);
        match event {
            WorkEvent::Conversation {
                child_id, update, ..
            } => return self.conversation_changed(&child_id, update, now),
            WorkEvent::Facts {
                request_id,
                child_id,
                result,
                ..
            } => {
                // It changes no row, but may have been what the watch was for.
                self.agent_facts_read(request_id, &child_id, result, now);
                return self.sync_watch(now);
            }
            WorkEvent::Action {
                request_id,
                status,
                ref message,
                ref message_id,
                ..
            } => {
                let asked = self.stop_requested.take_if(|(id, _)| *id == request_id);
                if let Some((_, key)) = asked {
                    if status != ActionStatus::Requested {
                        self.agent_list.not_stopped(&key);
                        self.sync_work(now);
                    }
                    return self.stop_answered(status, message);
                }
                if self.agent_selection_answered(request_id, status, message) {
                    return self.sync_watch(now);
                }
                if self.agent_message_answered(request_id, status, message, message_id.as_deref()) {
                    return;
                }
            }
            _ => {}
        }
        self.sync_work(now);
        if let Some(Modal::Work(ui)) = &mut self.modal {
            ui.apply(event, &self.work, now);
            let calls = ui.take_calls();
            self.queue_work_calls(calls);
        }
    }

    /// When the roster is read next, or a row that only lingers goes.
    pub(super) fn work_deadline(&self) -> Option<Instant> {
        if !self.work_watched {
            return None;
        }
        [self.work.deadline(), self.agent_list.deadline()]
            .into_iter()
            .flatten()
            .min()
    }

    pub(super) fn work_tick(&mut self, now: Instant) -> bool {
        if self.work_deadline().is_none_or(|at| now < at) {
            return false;
        }
        let call = self.work.tick(now);
        self.queue_work_calls(call);
        let expired = self.agent_list.deadline().is_some_and(|at| now >= at);
        if expired {
            self.sync_work(now);
        }
        expired
    }

    /// A key while the list has the keyboard; `None` when it is for the
    /// prompt, which then has it back.
    pub(super) fn agent_list_key(&mut self, key: KeyEvent, now: Instant) -> Option<Option<Effect>> {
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
            }
            KeyCode::Up => {
                // A held key stops at the first row instead of running on
                // into the prompt history.
                if !self.agent_list.step(false) && press {
                    self.agent_list.unfocus();
                }
            }
            KeyCode::Enter => {
                if press && let Some(key) = self.agent_list.selected().map(str::to_owned) {
                    self.open_agent(&key, now);
                }
            }
            KeyCode::Esc => {
                // Holding it must not go on to interrupt the turn.
                self.viewport.claim_escape(now);
                self.agent_list.unfocus();
                // With a subagent on screen it leads back to the main agent,
                // as it does from that subagent's prompt.
                self.close_agent_view(now);
            }
            KeyCode::Char('x') => {
                return Some(press.then(|| self.stop_listed(now)).flatten());
            }
            _ => {
                self.agent_list.unfocus();
                return None;
            }
        }
        Some(None)
    }

    /// Opens a listed conversation, or shows a workflow's agents.
    pub(super) fn open_agent(&mut self, key: &str, now: Instant) {
        match self.agent_list.open(key) {
            Some(Open::Main) => {
                self.agent_list.unfocus();
                self.close_agent_view(now);
            }
            Some(Open::Agent(target)) => self.open_agent_view(target, now),
            Some(Open::External) => self.notify(
                "It runs outside Harness, without a conversation · /work has its details",
                Tone::Info,
            ),
            Some(Open::Workflow(id)) => {
                self.agent_list.toggle(&id);
                self.sync_work(now);
            }
            None => {}
        }
    }

    /// `x` on a listed subagent or workflow: the second one stops it.
    fn stop_listed(&mut self, now: Instant) -> Option<Effect> {
        let (key, name, stop) = self.agent_list.selected_stop()?;
        let (key, name, stop) = match stop {
            Ok(stop) => (key.to_owned(), name.to_owned(), stop.clone()),
            Err(reason) => {
                self.notify(*reason, Tone::Info);
                return None;
            }
        };
        let request_id = next_request_id();
        let call = match stop {
            Stop::Dismiss => {
                self.dismiss_listed(&key, now);
                return None;
            }
            Stop::Subagent(run_id) => WorkCall::Interrupt { request_id, run_id },
            Stop::Workflow(run_id) => WorkCall::StopWorkflow { request_id, run_id },
        };
        if self.stop_requested.is_some() {
            self.notify("Still waiting for Harness to answer", Tone::Info);
            return None;
        }
        match self.stop_confirm.press(&key, None, now) {
            Press::Confirmed => {}
            Press::Armed { .. } => {
                self.notify(format!("Press x again to stop {name}"), Tone::Warning);
                return None;
            }
            Press::TooSoon => {
                self.notify("Release x, then press it again to stop", Tone::Warning);
                return None;
            }
        }
        if let WorkCall::Interrupt { run_id, .. } = &call {
            self.note_stepped_in(run_id);
        }
        self.agent_list.stopping(&key);
        self.stop_requested = Some((request_id, key));
        self.sync_work(now);
        Some(Effect::Control(Control::Work(call)))
    }

    /// Removes the row of one that ended. If it is on screen, the main agent
    /// takes its place.
    fn dismiss_listed(&mut self, key: &str, now: Instant) {
        self.agent_list.dismiss(key);
        let open = self.agent_list.open(key);
        if let (Some(Open::Agent(target)), Some(view)) = (open, &self.view)
            && view.target().child_id == target.child_id
        {
            self.close_agent_view(now);
        }
        self.sync_work(now);
    }

    fn stop_answered(&mut self, status: ActionStatus, message: &str) {
        match status {
            ActionStatus::Requested => self.notify(
                "Stop requested · Harness tells the agent that started it",
                Tone::Info,
            ),
            ActionStatus::Unsupported | ActionStatus::Uncertain => {
                self.notify(safe_text(message), Tone::Warning)
            }
            ActionStatus::Failed => self.notify(safe_text(message), Tone::Error),
        }
    }
}
