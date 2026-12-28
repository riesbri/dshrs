//! What the subagent on screen runs on and has used, and how the user changes
//! it: the title, the footer and the dialogs are about it while it is open.
//!
//! Harness reports it as one snapshot, read when the subagent is opened and
//! after each of its steps. The main agent's own state stays where it is and
//! goes on meanwhile. Every read, choice and dialog here names its subagent,
//! because an answer can come after the user has left it.

use super::{
    App, Effect, Tone, effort_items, next_effort,
    routing::REASONING_FLASH,
    session_info::{cache_usage_unavailable, cache_view, context_view},
};
use crate::{
    commands::Command,
    display::{safe_text, safe_text_owned},
    inspection::{Inspection, Kind as InspectionKind},
    modal::{ContextView, Modal, PickerKind},
    picker::Picker,
    transport::{SessionInfo, SessionUsage},
    work::{
        model::{ActionStatus, WorkCall},
        store::next_request_id,
    },
};
use std::time::Instant;

/// Harness has no preset for a subagent's access: it starts with the sandbox
/// of the agent that started it, and cannot ask for more.
const CUSTOM_ACCESS: &str = "custom";
const STARTING_ACCESS: &str = "access set at start";

/// What a read was asked for, besides the title and the footer.
#[derive(Clone, Copy, PartialEq)]
enum Purpose {
    Meters,
    /// Shift+Tab: choose the effort after the current one.
    Cycle,
    /// List the efforts of its model.
    Efforts,
    Context,
    Cache,
    Inspection(InspectionKind),
}

/// What is known of the subagent on screen; nothing until Harness answers.
#[derive(Default)]
pub(super) struct Facts {
    info: Option<Box<SessionInfo>>,
    /// The read `info` came with: an older answer may arrive later.
    newest: u64,
    // As shown.
    model: String,
    effort: Option<String>,
    permission: String,
    cwd: String,
    reads: Vec<(u64, Purpose)>,
    /// It went on while its meters were being read.
    again: bool,
    flash: Option<Instant>,
}

/// One change of a subagent's model or effort, from the key until a read shows
/// it, whether or not its conversation is still open. Until then a message to
/// that subagent could run on the one before.
pub(super) struct AgentChange {
    child_id: String,
    name: String,
    /// The newest read of this subagent that was answered meanwhile. The view
    /// it was for may be gone when the change is confirmed.
    newest: u64,
    stage: Stage,
}

enum Stage {
    /// Shift+Tab reads which effort is next. A choice made meanwhile replaces it.
    Reading,
    /// Harness has not answered this request yet.
    Selecting(u64, Choice),
    /// Harness took it, and this read is to show it.
    Confirming(u64, Choice),
}

struct Choice {
    route: String,
    /// `None` is the default: Harness uses it when no effort is named.
    effort: Option<String>,
    effort_only: bool,
}

impl Choice {
    fn what(&self) -> &'static str {
        if self.effort_only {
            "reasoning"
        } else {
            "model"
        }
    }

    /// `None` when that cannot be told: the model's default is not known.
    fn in_force(&self, info: &SessionInfo) -> Option<bool> {
        let effort = info.effort.as_deref();
        let default = info.default_effort.as_deref();
        if info.route.as_deref() != Some(&self.route) {
            return Some(false);
        }
        match &self.effort {
            Some(chosen) => Some(effort == Some(chosen)),
            None if effort.is_none() || effort == default => Some(true),
            None if !info.model_resolved => None,
            // Not every model names its default. Then the effort of a new
            // model is taken for it, but not one that was there before.
            None => Some(default.is_none() && !self.effort_only),
        }
    }
}

/// What the title and the footer say about the agent on screen.
pub struct Shown<'a> {
    pub model: &'a str,
    pub effort: Option<&'a str>,
    pub permission: &'a str,
    pub cwd: &'a str,
    /// Tokens in and out.
    pub usage: (u64, u64),
    /// A new effort was just confirmed.
    pub flashing: bool,
}

impl Facts {
    pub(super) fn usage(&self) -> Option<SessionUsage> {
        self.info.as_ref()?.usage
    }

    /// Tokens in its context, and how many fit. A zero without a measured
    /// prompt is a failed attempt, not an empty context.
    pub(super) fn occupancy(&self) -> Option<(u64, u64)> {
        let info = self.info.as_ref()?;
        let used = info.projected?;
        let empty = used == 0 && info.measured.is_none_or(|measured| measured == 0);
        Some((used, info.context_window.filter(|_| !empty)?))
    }

    /// Its model as Harness spells it.
    pub(super) fn route(&self) -> Option<&str> {
        self.info.as_ref()?.route.as_deref()
    }

    /// False for an answer that a newer one overtook: it is no longer true.
    fn take(&mut self, request_id: u64, info: Box<SessionInfo>) -> bool {
        if request_id < self.newest {
            return false;
        }
        self.newest = request_id;
        self.model = info.route.as_deref().map(safe_text).unwrap_or_default();
        self.effort = info.effort.as_deref().map(safe_text);
        self.permission = match info.permission.as_deref() {
            Some(CUSTOM_ACCESS) => STARTING_ACCESS.to_owned(),
            permission => permission.map(safe_text).unwrap_or_default(),
        };
        self.cwd = (info.cwd.as_deref())
            .map(|cwd| crate::transcript::display_path(std::path::Path::new(cwd)))
            .unwrap_or_default();
        self.info = Some(info);
        true
    }
}

impl App {
    /// The parameters of the agent whose conversation is on screen.
    pub fn shown(&self) -> Shown<'_> {
        let Some(view) = self.agent_view() else {
            return Shown {
                model: &self.info.model,
                effort: self.effort.as_deref(),
                permission: &self.permission,
                cwd: &self.info.cwd,
                usage: self.usage,
                flashing: self.reasoning_flash.is_some(),
            };
        };
        let facts = view.facts();
        Shown {
            model: &facts.model,
            effort: facts.effort.as_deref(),
            permission: &facts.permission,
            cwd: &facts.cwd,
            usage: facts
                .usage()
                .map_or((0, 0), |usage| (usage.input(), usage.output)),
            flashing: facts.flash.is_some(),
        }
    }

    pub(super) fn agent_flash(&self) -> Option<Instant> {
        self.view.as_ref()?.facts.flash
    }

    pub(super) fn end_agent_flash(&mut self, now: Instant) -> bool {
        let ended = |at: &mut Instant| now >= *at + REASONING_FLASH;
        let view = self.view.as_mut();
        view.is_some_and(|view| view.facts.flash.take_if(ended).is_some())
    }

    /// Reads what the title and the footer show; one read at a time.
    pub(super) fn read_agent_meters(&mut self) {
        let Some(view) = &mut self.view else { return };
        let meters = |(_, purpose): &(u64, Purpose)| *purpose == Purpose::Meters;
        if view.facts.reads.iter().any(meters) {
            view.facts.again = true;
        } else if self.work.summary.capabilities.facts {
            self.read_agent(Purpose::Meters);
        }
    }

    fn read_agent(&mut self, purpose: Purpose) -> Option<u64> {
        let view = self.view.as_mut()?;
        if !self.work.summary.capabilities.facts {
            let text = "This Harness does not say what a subagent runs on";
            self.notify(text, Tone::Warning);
            return None;
        }
        let request_id = next_request_id();
        view.facts.reads.push((request_id, purpose));
        let child_id = view.target().child_id.clone();
        self.queue_work_calls([WorkCall::Facts {
            request_id,
            child_id,
            include_model: !matches!(
                purpose,
                Purpose::Meters
                    | Purpose::Cache
                    | Purpose::Inspection(InspectionKind::Usage | InspectionKind::Todos)
            ),
        }]);
        Some(request_id)
    }

    pub(super) fn agent_facts_read(
        &mut self,
        request_id: u64,
        child_id: &str,
        result: Result<Box<SessionInfo>, String>,
        now: Instant,
    ) {
        // Also when the conversation that asked was left: what it says can
        // still overtake the read that is to confirm a change.
        if result.is_ok()
            && let Some(change) = &mut self.agent_change
            && change.child_id == child_id
        {
            change.newest = change.newest.max(request_id);
        }
        let confirming = |change: &mut AgentChange| matches!(change.stage, Stage::Confirming(id, _) if id == request_id);
        if let Some(change) = self.agent_change.take_if(confirming) {
            return self.agent_change_read(change, request_id, result, now);
        }
        // The rest of any other answer is for the conversation that asked;
        // with that one left, nothing waits for it.
        let Some(view) = &mut self.view else { return };
        let asked = |(id, _): &(u64, Purpose)| *id == request_id;
        let Some(index) = view.facts.reads.iter().position(asked) else {
            return;
        };
        let (_, purpose) = view.facts.reads.remove(index);
        let current = match &result {
            Ok(info) => view.facts.take(request_id, info.clone()),
            Err(_) => true,
        };
        if !current && matches!(purpose, Purpose::Cycle | Purpose::Efforts) {
            // Nothing is chosen by what is no longer true.
            self.read_agent(purpose);
            return;
        }
        self.close_outdated_efforts();
        let Some(view) = &mut self.view else { return };
        let child_id = view.target().child_id.clone();
        match purpose {
            Purpose::Meters => {
                if std::mem::take(&mut view.facts.again) {
                    self.read_agent_meters();
                }
            }
            Purpose::Inspection(kind) => {
                self.finish_inspection(request_id, kind, &child_id, result);
            }
            Purpose::Context | Purpose::Cache => {
                let read = match &result {
                    Ok(info) if purpose == Purpose::Context => context_view(info),
                    Ok(info) => (info.usage)
                        .map_or_else(cache_usage_unavailable, |usage| cache_view(&usage)),
                    Err(error) => unavailable(purpose, error),
                };
                let open = self.modal.as_mut();
                if let Some(view) = open.and_then(|modal| modal.agent_dashboard(request_id)) {
                    *view = read;
                }
            }
            Purpose::Cycle => {
                let reading = |change: &mut AgentChange| matches!(change.stage, Stage::Reading);
                // Gone when the user chose something else meanwhile.
                if self.agent_change.take_if(reading).is_none() {
                    return;
                }
                match result {
                    Ok(info) => self.next_agent_effort(&child_id, &info),
                    Err(error) => self.agent_read_failed(&error),
                }
            }
            Purpose::Efforts => match result {
                Ok(info) => self.list_agent_efforts(child_id, &info),
                Err(error) => self.agent_read_failed(&error),
            },
        }
    }

    fn agent_read_failed(&mut self, error: &str) {
        let text = format!("Could not read the subagent's model: {}", safe_text(error));
        self.notify(text, Tone::Warning);
    }

    /// Shift+Tab. Presses while one is being applied are dropped: the
    /// confirmed effort is the only feedback.
    pub(super) fn cycle_agent_reasoning(&mut self) {
        let Some(view) = &self.view else { return };
        let target = view.target();
        if let Some(change) = &self.agent_change {
            if change.child_id != target.child_id {
                self.notify_agent_busy();
            }
            return;
        }
        let change = AgentChange {
            child_id: target.child_id.clone(),
            name: safe_text(&target.name),
            newest: 0,
            stage: Stage::Reading,
        };
        if self.read_agent(Purpose::Cycle).is_some() {
            self.agent_change = Some(change);
        }
    }

    fn notify_agent_busy(&mut self) {
        self.notify("Wait for the current model selection", Tone::Warning);
    }

    fn next_agent_effort(&mut self, child_id: &str, info: &SessionInfo) {
        let Some((route, efforts)) = self.agent_efforts(info) else {
            return;
        };
        let current = info.effort.as_deref();
        match next_effort(current, &efforts) {
            Some(next) if current == Some(next.as_str()) => self.notify(
                format!("Only one reasoning level is available: {next}"),
                Tone::Info,
            ),
            next => self.select_agent_model(child_id, &route, next),
        }
    }

    fn list_agent_efforts(&mut self, child_id: String, info: &SessionInfo) {
        // Something else took the screen while it was being read.
        if self.modal.is_some() || !self.viewing() {
            return;
        }
        let Some((route, _)) = self.agent_efforts(info) else {
            return;
        };
        let current = info.effort.as_deref().unwrap_or("default");
        let mut picker = Picker::new(
            "Reasoning effort",
            "enter apply to the next steps · esc close",
            "",
        )
        .with_items(effort_items(info, current))
        .docked();
        picker.select_value(current);
        self.open_picker(PickerKind::AgentEfforts { child_id, route }, picker);
    }

    /// Its route and the efforts that model offers; says so when it has none.
    fn agent_efforts(&mut self, info: &SessionInfo) -> Option<(String, Vec<String>)> {
        let route = info.route.clone();
        let text = match &route {
            None => "This subagent has no model yet".to_owned(),
            Some(_) if !info.model_resolved => {
                "Could not read this model's reasoning levels. Try again.".to_owned()
            }
            Some(route) if info.efforts.is_empty() => {
                format!("{route} advertises no reasoning levels")
            }
            Some(_) => {
                let efforts = info.efforts.iter().map(|(id, ..)| id.clone());
                return Some((route?, efforts.collect()));
            }
        };
        self.notify(text, Tone::Warning);
        None
    }

    /// `/model` and `/reasoning` with a subagent on screen.
    pub(super) fn route_agent(&mut self, command: Command, argument: &str) -> Option<Effect> {
        let child_id = self.agent_view()?.target().child_id.clone();
        let mut words = argument.split_whitespace();
        let first = words.next().unwrap_or_default();
        let effort = |word: Option<&str>| word.filter(|id| *id != "default").map(str::to_owned);
        match command {
            Command::Reasoning if first.is_empty() => {
                self.drop_command(command);
                self.read_agent(Purpose::Efforts);
            }
            Command::Reasoning => {
                let Some(route) = self.agent_view()?.facts().route().map(str::to_owned) else {
                    self.notify(
                        "Still reading the subagent's model · draft kept",
                        Tone::Warning,
                    );
                    return None;
                };
                self.drop_command(command);
                self.select_agent_model(&child_id, &route, effort(Some(first)));
            }
            _ if first.contains('/') => {
                self.drop_command(command);
                self.select_agent_model(&child_id, first, effort(words.next()));
            }
            _ => {
                self.drop_command(command);
                return self.open_models(first);
            }
        }
        None
    }

    /// What of the subagent on screen is being changed. A message sent now
    /// could still be read with the one before.
    pub(super) fn agent_changing(&self) -> Option<&'static str> {
        let view = self.view.as_ref()?;
        let change = self.agent_change.as_ref()?;
        (change.child_id == view.target().child_id).then(|| match &change.stage {
            Stage::Reading => "reasoning",
            Stage::Selecting(_, choice) | Stage::Confirming(_, choice) => choice.what(),
        })
    }

    pub(super) fn select_agent_model(
        &mut self,
        child_id: &str,
        route: &str,
        effort: Option<String>,
    ) {
        let Some(view) = self
            .view
            .as_ref()
            .filter(|view| view.target().child_id == child_id)
        else {
            return;
        };
        let capabilities = self.work.summary.capabilities;
        // Without the facts a choice could not be confirmed.
        if !(capabilities.select_model && capabilities.facts) {
            self.notify(
                "This Harness cannot change a subagent's model",
                Tone::Warning,
            );
            return;
        }
        let chosen = |change: &AgentChange| !matches!(change.stage, Stage::Reading);
        if self.agent_change.as_ref().is_some_and(chosen) {
            self.notify_agent_busy();
            return;
        }
        let Some((provider, model)) = route.split_once('/') else {
            return;
        };
        let request_id = next_request_id();
        let choice = Choice {
            route: route.to_owned(),
            effort: effort.clone(),
            effort_only: view.facts.route() == Some(route),
        };
        self.agent_change = Some(AgentChange {
            child_id: child_id.to_owned(),
            name: safe_text(&view.target().name),
            newest: 0,
            stage: Stage::Selecting(request_id, choice),
        });
        if let Some(view) = &mut self.view {
            // They would list or raise the effort of the model before.
            let overtaken = |purpose| matches!(purpose, Purpose::Cycle | Purpose::Efforts);
            view.facts.reads.retain(|(_, purpose)| !overtaken(*purpose));
        }
        self.queue_work_calls([WorkCall::SelectModel {
            request_id,
            child_id: child_id.to_owned(),
            provider: provider.to_owned(),
            model: model.to_owned(),
            effort,
        }]);
    }

    /// Harness's answer to a choice; false when it answers something else.
    pub(super) fn agent_selection_answered(
        &mut self,
        request_id: u64,
        status: ActionStatus,
        reason: &str,
    ) -> bool {
        let answered = |change: &mut AgentChange| matches!(&change.stage, Stage::Selecting(id, _) if *id == request_id);
        let Some(change) = self.agent_change.take_if(answered) else {
            return false;
        };
        if status == ActionStatus::Requested {
            self.confirm_agent_change(change);
            return true;
        }
        let Stage::Selecting(_, choice) = &change.stage else {
            return true;
        };
        let outcome = match status {
            ActionStatus::Uncertain => "not confirmed",
            _ => "not changed",
        };
        let what = choice.what();
        self.notify(
            format!("{}: {what} {outcome} · {}", change.name, safe_text(reason)),
            Tone::Warning,
        );
        // Whatever happened, show what is in force.
        if self.agent_open(&change.child_id) {
            self.read_agent_meters();
        }
        true
    }

    fn agent_open(&self, child_id: &str) -> bool {
        let view = self.view.as_ref();
        view.is_some_and(|view| view.target().child_id == child_id)
    }

    /// Reads what is in force. The read is the change's own, so it goes on
    /// when the conversation is left, and holds messages when it is reopened.
    fn confirm_agent_change(&mut self, mut change: AgentChange) {
        let (Stage::Selecting(_, choice) | Stage::Confirming(_, choice)) = change.stage else {
            return;
        };
        let request_id = next_request_id();
        change.stage = Stage::Confirming(request_id, choice);
        self.queue_work_calls([WorkCall::Facts {
            request_id,
            child_id: change.child_id.clone(),
            include_model: true,
        }]);
        self.agent_change = Some(change);
    }

    fn agent_change_read(
        &mut self,
        change: AgentChange,
        request_id: u64,
        result: Result<Box<SessionInfo>, String>,
        now: Instant,
    ) {
        if result.is_ok() && request_id < change.newest {
            // A newer read overtook it: this is no longer true.
            return self.confirm_agent_change(change);
        }
        let Stage::Confirming(_, choice) = &change.stage else {
            return;
        };
        let name = &change.name;
        let open = self.agent_open(&change.child_id);
        let what = choice.what();
        let info = match result {
            Ok(info) => info,
            Err(error) => {
                let text = format!("{name}: {what} not confirmed · {}", safe_text(&error));
                self.notify(text, Tone::Warning);
                if open {
                    self.read_agent_meters();
                }
                return;
            }
        };
        if open && let Some(view) = &mut self.view {
            view.facts.take(request_id, info.clone());
            self.close_outdated_efforts();
        }
        let route = info.route.as_deref().unwrap_or("no model");
        let effort = info.effort.as_deref().unwrap_or("provider default");
        let failed = match choice.in_force(&info) {
            Some(true) => None,
            Some(false) => Some(format!("not changed · it runs on {route} · {effort}")),
            None => Some(format!(
                "not confirmed · it runs on {route} · {effort}, and its default could not be read"
            )),
        };
        if let Some(failed) = failed {
            self.notify(format!("{name}: {what} {failed}"), Tone::Warning);
            return;
        }
        // With another conversation on screen, say whose it is.
        let whose = if open {
            String::new()
        } else {
            format!("{name}: ")
        };
        if choice.effort_only {
            if open && let Some(view) = &mut self.view {
                view.facts.flash = Some(now);
            }
            self.notify(format!("{whose}Reasoning: {effort}"), Tone::Info);
            return;
        }
        // The context it takes over is that of the last request, whatever was
        // chosen in between. Harness compacts for it at the next turn, which
        // can fail.
        let windows = info.model_window.zip(info.request_window);
        if windows.is_some_and(|(new, last)| new < last) {
            let text = format!(
                "{whose}Model: {route} · smaller context: Harness may have to compact first"
            );
            self.notify(text, Tone::Warning);
        } else {
            self.notify(format!("{whose}Model: {route}"), Tone::Info);
        }
    }

    /// An open picker of efforts is for one model, and would choose that again.
    fn close_outdated_efforts(&mut self) {
        let Some(PickerKind::AgentEfforts { route, .. }) = self.picker_kind() else {
            return;
        };
        let current = self.view.as_ref().and_then(|view| view.facts.route());
        if let Some(current) = current.filter(|current| current != route) {
            let text = format!("Model: {current} · /reasoning to reopen");
            self.modal = None;
            self.notify(text, Tone::Info);
        }
    }

    pub(super) fn inspect_agent(&mut self, kind: InspectionKind) {
        if let Some(request_id) = self.read_agent(Purpose::Inspection(kind)) {
            self.modal = Some(Modal::Inspection(
                Inspection::loading(kind, request_id).of_agent(),
            ));
        }
    }

    pub(super) fn open_agent_context(&mut self) {
        let known = self
            .agent_view()
            .and_then(|view| view.facts.info.as_deref());
        let view = known.map(context_view);
        if let Some(request_id) = self.read_agent(Purpose::Context) {
            self.modal = Some(Modal::Context {
                agent_request_id: Some(request_id),
                view: view.unwrap_or_else(|| reading("Context")),
                scroll: 0,
                page: 1,
            });
        }
    }

    pub(super) fn open_agent_cache(&mut self) {
        let known = self.agent_view().and_then(|view| view.facts.usage());
        if let Some(request_id) = self.read_agent(Purpose::Cache) {
            self.modal = Some(Modal::Cache {
                agent_request_id: Some(request_id),
                view: known.map_or_else(|| reading("Cache"), |usage| cache_view(&usage)),
                scroll: 0,
                page: 1,
            });
        }
    }

    /// The conversation is left: its dialog goes, and so does a Shift+Tab that
    /// has asked for nothing yet. A choice goes on until it is confirmed.
    pub(super) fn leave_agent_facts(&mut self) {
        self.modal.take_if(|modal| modal.about_agent());
        self.agent_change
            .take_if(|change| matches!(change.stage, Stage::Reading));
    }
}

fn reading(what: &str) -> ContextView {
    ContextView::row(what, "Reading from Harness…")
}

fn unavailable(purpose: Purpose, error: &str) -> ContextView {
    let what = match purpose {
        Purpose::Context => "Context",
        _ => "Cache",
    };
    ContextView::row(
        what,
        format!("unavailable · {}", safe_text_owned(error.to_owned())),
    )
}
