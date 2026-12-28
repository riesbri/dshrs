//! The `/work` dashboard: everything Harness runs beside the main agent.
//!
//! Harness owns every fact, and `WorkStore` holds the ones both this and the
//! list under the prompt show. This module owns what the reader looks at: the
//! selection, scrolling, a stop to confirm, and what only the selected item's
//! panel needs. A subagent's conversation opens in place of the main one, so
//! there is one screen for conversations.

use super::confirm::{Confirm, Press};
use super::conversation::Target;
use super::flat;
use super::job_output::{JobTail, OutputLine};
use super::model::{
    ActionStatus, JobState, ScheduleAction, ScheduleItem, SubagentItem, WorkCall, WorkEvent,
    WorkKey, WorkKind,
};
use super::store::{WorkStore, next_request_id};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use roster::{Entry, Subject, entries};
use std::collections::HashSet;
use std::time::{Duration, Instant};

mod panel;
mod render;
mod roster;

const NOTICE_WINDOW: Duration = Duration::from_secs(4);
const DETAIL_INTERVAL: Duration = Duration::from_millis(450);
const DETAIL_RETRY: Duration = Duration::from_secs(2);
const SPINNER_CADENCE: Duration = Duration::from_millis(120);
const CLOCK_CADENCE: Duration = Duration::from_secs(1);
/// Rows PgUp and PgDn move the panel.
const PAGE: isize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoticeTone {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug)]
struct Notice {
    text: String,
    tone: NoticeTone,
    expires: Instant,
}

/// What there is to show instead of a roster.
#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    Loading,
    Ready,
    Empty,
    Unavailable,
    NoBridge,
    Disconnected,
    Error(String),
}

#[derive(Debug)]
pub enum Action {
    Stay,
    Close,
    Call(WorkCall),
    /// Show this subagent's conversation in place of the main one.
    Open(Target),
}

/// How much of the terminal there is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    /// The roster and, beside it, the selected item.
    Wide,
    /// One of the two at a time.
    Narrow,
    /// No room for either.
    Tiny,
}

pub struct WorkUi {
    bridge: bool,
    connected: bool,
    opened_at: Instant,
    layout: Layout,
    /// The most lines it had to show since it opened.
    tallest: usize,
    selected: Option<String>,
    /// Keys as last listed, to keep the place of a row that went.
    order: Vec<String>,
    /// The selection moved because its row went: a stop must not follow it.
    reanchored: bool,
    list_top: usize,
    list_height: usize,
    /// Workflows whose finished agents are listed too.
    expanded: HashSet<String>,
    /// In a narrow terminal, whether the panel is what shows.
    panel_open: bool,
    panel_top: usize,
    panel_rows: usize,
    panel_height: usize,
    panel_area: Rect,
    /// Keep a job's newest output in view until the reader scrolls away.
    follow: bool,
    detail: Option<SubagentItem>,
    detail_pending: Option<(u64, String)>,
    detail_due: Option<Instant>,
    detail_at: Option<Instant>,
    output: Option<JobTail>,
    confirm: Confirm,
    action_pending: Option<u64>,
    notice: Option<Notice>,
    queued: Vec<WorkCall>,
}

impl WorkUi {
    pub fn new(bridge: bool, now: Instant) -> Self {
        Self {
            bridge,
            connected: true,
            opened_at: now,
            layout: Layout::Wide,
            tallest: 0,
            selected: None,
            order: Vec::new(),
            reanchored: false,
            list_top: 0,
            list_height: 1,
            expanded: HashSet::new(),
            panel_open: false,
            panel_top: 0,
            panel_rows: 0,
            panel_height: 1,
            panel_area: Rect::default(),
            follow: true,
            detail: None,
            detail_pending: None,
            detail_due: None,
            detail_at: None,
            output: None,
            confirm: Confirm::default(),
            action_pending: None,
            notice: None,
            queued: Vec::new(),
        }
    }

    pub fn take_calls(&mut self) -> Vec<WorkCall> {
        std::mem::take(&mut self.queued)
    }

    /// The workflows listed with all their agents.
    pub fn expanded_workflows(&self) -> &HashSet<String> {
        &self.expanded
    }

    pub fn close(&mut self) {
        self.leave_selected();
    }

    pub fn disconnect(&mut self) {
        self.connected = false;
        self.output = None;
        self.detail = None;
        self.detail_pending = None;
        self.detail_due = None;
        self.action_pending = None;
        self.confirm.cancel();
    }

    fn state(&self, work: &WorkStore) -> State {
        if !self.bridge {
            return State::NoBridge;
        }
        if !self.connected {
            return State::Disconnected;
        }
        match (work.snapshot(), work.error()) {
            (None, Some(reason)) => State::Error(reason.to_owned()),
            (None, None) => State::Loading,
            (Some(snapshot), _) if !snapshot.is_empty() => State::Ready,
            (Some(snapshot), _) if !snapshot.available => State::Unavailable,
            _ => State::Empty,
        }
    }

    /// Redraw for the times on screen. Other changes ask for their own frame.
    pub fn frame_cadence(&self, work: &WorkStore) -> Option<Duration> {
        if self.layout == Layout::Tiny {
            return None;
        }
        match self.state(work) {
            State::Loading => Some(SPINNER_CADENCE),
            State::Ready => work
                .snapshot()
                .is_some_and(|snapshot| {
                    // What ended says how long ago.
                    (snapshot.others.iter()).any(|other| other.running || other.ended.is_some())
                        || !snapshot.ended_workflows.is_empty()
                        || !snapshot.finished_jobs.is_empty()
                        || !snapshot.workflows.is_empty()
                        || !snapshot.subagents.is_empty()
                        || !snapshot.jobs.is_empty()
                        || !snapshot.schedules.is_empty()
                })
                .then_some(CLOCK_CADENCE),
            _ => None,
        }
    }

    pub fn deadline(&self, now: Instant) -> Option<Instant> {
        [
            self.notice.as_ref().map(|notice| notice.expires),
            self.confirm.deadline(),
            self.detail_due.filter(|_| self.detail_pending.is_none()),
        ]
        .into_iter()
        .flatten()
        .min()
        .map(|at| at.max(now))
    }

    pub fn tick(&mut self, work: &WorkStore, now: Instant) {
        self.notice.take_if(|notice| now >= notice.expires);
        self.confirm.tick(now);
        if self.detail_pending.is_none() && self.detail_due.is_some_and(|at| now >= at) {
            self.detail_due = None;
            self.read_detail(work, now);
        }
    }

    fn notify(&mut self, text: impl Into<String>, tone: NoticeTone, now: Instant) {
        self.notice = Some(Notice {
            text: text.into(),
            tone,
            expires: now + NOTICE_WINDOW,
        });
    }

    /// Takes in an event the store has already applied.
    pub fn apply(&mut self, event: WorkEvent, work: &WorkStore, now: Instant) {
        match event {
            WorkEvent::Snapshot { result, .. } => {
                if let Err(reason) = result {
                    self.notify(
                        format!("Could not read Harness work: {reason}"),
                        NoticeTone::Error,
                        now,
                    );
                }
                self.follow_selection(work, now);
                if self.detail.is_some() {
                    let at = self.detail_at.map_or(now, |at| at + DETAIL_INTERVAL);
                    self.detail_due.get_or_insert(at);
                }
            }
            WorkEvent::Detail {
                request_id, result, ..
            } => self.detail_answered(request_id, result, now),
            WorkEvent::JobOutputAck {
                job_id,
                active: false,
                ..
            } => {
                self.output.take_if(|tail| tail.job_id == job_id);
            }
            WorkEvent::JobOutput { job_id, output, .. } => {
                if let Some(tail) = self.output.as_mut().filter(|tail| tail.job_id == job_id) {
                    tail.push(output);
                }
            }
            WorkEvent::Action {
                request_id,
                status,
                message,
                ..
            } if self.action_pending == Some(request_id) => {
                self.action_pending = None;
                let tone = match status {
                    ActionStatus::Requested => NoticeTone::Info,
                    ActionStatus::Unsupported | ActionStatus::Uncertain => NoticeTone::Warning,
                    ActionStatus::Failed => NoticeTone::Error,
                };
                self.notify(message, tone, now);
            }
            WorkEvent::Failed(message) => self.notify(message, NoticeTone::Error, now),
            _ => {}
        }
    }

    fn detail_answered(
        &mut self,
        request_id: u64,
        result: Result<Option<SubagentItem>, String>,
        now: Instant,
    ) {
        let Some((_, run_id)) = self.detail_pending.take_if(|(id, _)| *id == request_id) else {
            return;
        };
        match result {
            Ok(Some(item)) if item.run_id == run_id => self.detail = Some(item),
            // It ended: the next snapshot says how.
            Ok(_) => {}
            // What is shown stays; the roster's own facts are there anyway.
            Err(_) => self.detail_due = Some(now + DETAIL_RETRY),
        }
    }

    fn entries<'a>(&self, work: &'a WorkStore) -> Vec<Entry<'a>> {
        work.snapshot()
            .map(|snapshot| entries(snapshot, &self.expanded))
            .unwrap_or_default()
    }

    fn entry<'a>(&self, work: &'a WorkStore) -> Option<Entry<'a>> {
        let selected = self.selected.as_ref()?;
        let mut rows = self.entries(work).into_iter();
        rows.find(|entry| entry.key() == *selected)
    }

    /// Keeps the same item selected, or its place when it went. A subagent
    /// that finished is followed to where it is listed now.
    pub fn follow_selection(&mut self, work: &WorkStore, now: Instant) {
        let rows = self.entries(work);
        let keys: Vec<String> = rows.iter().map(Entry::key).collect();
        let selected = self.selected.clone().unwrap_or_default();
        if !keys.contains(&selected) {
            let run = WorkKey::parse_wire(&selected)
                .filter(|key| key.kind == WorkKind::Subagent)
                .map(|key| key.id);
            let ended = run.as_deref().and_then(|run| {
                rows.iter().find(|entry| match entry.subject {
                    Subject::Other(other) => other
                        .ended
                        .as_ref()
                        .is_some_and(|ended| ended.run_id == run),
                    _ => false,
                })
            });
            let place = self.order.iter().position(|key| *key == selected);
            let next = match ended {
                Some(entry) => Some(entry.key()),
                None => keys
                    .get(place.unwrap_or(0).min(keys.len().saturating_sub(1)))
                    .cloned(),
            };
            self.reanchored = place.is_some() && ended.is_none();
            self.change_selected(next, work, now);
        }
        self.order = keys;
    }

    fn change_selected(&mut self, key: Option<String>, work: &WorkStore, now: Instant) {
        if self.selected == key {
            return;
        }
        self.leave_selected();
        self.selected = key;
        self.panel_top = 0;
        self.follow = true;
        self.read_detail(work, now);
        if let Some(Entry {
            subject: Subject::Job(job),
            ..
        }) = self.entry(work)
        {
            self.output = Some(JobTail::of(&job.id));
            self.queued.push(WorkCall::JobOutput {
                job_id: job.id.clone(),
                active: true,
            });
        }
    }

    fn leave_selected(&mut self) {
        self.confirm.cancel();
        self.detail = None;
        self.detail_pending = None;
        self.detail_due = None;
        if let Some(tail) = self.output.take() {
            self.queued.push(WorkCall::JobOutput {
                job_id: tail.job_id,
                active: false,
            });
        }
    }

    /// Asks for what only the panel of a running subagent shows.
    fn read_detail(&mut self, work: &WorkStore, now: Instant) {
        let Some(run_id) = self
            .entry(work)
            .and_then(|entry| running(&entry))
            .map(|item| item.run_id.clone())
        else {
            return;
        };
        let request_id = next_request_id();
        self.detail_at = Some(now);
        self.queued.push(WorkCall::Detail {
            request_id,
            run_id: run_id.clone(),
        });
        self.detail_pending = Some((request_id, run_id));
    }

    /// The panel has the whole screen.
    fn reading(&self) -> bool {
        self.layout == Layout::Narrow && self.panel_open
    }

    /// Selects clicked row `index`; true when it was selected already, so
    /// that a second click opens it.
    pub fn select_row(&mut self, index: usize, work: &WorkStore, now: Instant) -> bool {
        let Some(key) = self.order.get(index).cloned() else {
            return false;
        };
        self.reanchored = false;
        let again = self.selected.as_ref() == Some(&key);
        self.change_selected(Some(key), work, now);
        again
    }

    fn step(&mut self, delta: isize, work: &WorkStore, now: Instant) {
        let current = self
            .selected
            .as_ref()
            .and_then(|selected| self.order.iter().position(|key| key == selected))
            .unwrap_or(0);
        let last = self.order.len().saturating_sub(1);
        self.reanchored = false;
        let next = self
            .order
            .get(current.saturating_add_signed(delta).min(last));
        self.change_selected(next.cloned(), work, now);
    }

    fn scroll_panel(&mut self, delta: isize) {
        let last = self.panel_rows.saturating_sub(self.panel_height);
        self.panel_top = self.panel_top.saturating_add_signed(delta).min(last);
        self.follow = self.panel_top == last;
    }

    /// One wheel report moves one row: the terminal already scales reports to
    /// the gesture. Over the panel it scrolls that.
    pub fn wheel(&mut self, at: (u16, u16), down: bool, work: &WorkStore, now: Instant) -> bool {
        let delta = if down { 1 } else { -1 };
        if self.reading() || self.panel_area.contains(at.into()) {
            self.scroll_panel(delta);
        } else if self.layout != Layout::Tiny {
            self.step(delta, work, now);
        }
        self.layout != Layout::Tiny
    }

    /// The terminal reported that `x` was let go.
    pub fn key_released(&mut self) {
        self.confirm.released();
    }

    pub fn key(&mut self, key: KeyEvent, work: &WorkStore, now: Instant) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::Stay;
        }
        let press = key.kind == KeyEventKind::Press;
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::Esc || (control && key.code == KeyCode::Char('c')) {
            if self.reading() {
                self.panel_open = false;
                return Action::Stay;
            }
            return Action::Close;
        }
        if self.layout == Layout::Tiny || self.state(work) != State::Ready {
            return Action::Stay;
        }
        let code = match key.code {
            KeyCode::Char('n') if control => KeyCode::Down,
            KeyCode::Char('p') if control => KeyCode::Up,
            KeyCode::Char(_) if control => return Action::Stay,
            code => code,
        };
        let reading = self.reading();
        match code {
            KeyCode::Up if reading => self.scroll_panel(-1),
            KeyCode::Down if reading => self.scroll_panel(1),
            KeyCode::Up => self.step(-1, work, now),
            KeyCode::Down => self.step(1, work, now),
            KeyCode::PageUp => self.scroll_panel(-PAGE),
            KeyCode::PageDown => self.scroll_panel(PAGE),
            KeyCode::Home if reading => self.scroll_panel(isize::MIN),
            KeyCode::End if reading => self.scroll_panel(isize::MAX),
            KeyCode::Home => self.step(isize::MIN, work, now),
            KeyCode::End => self.step(isize::MAX, work, now),
            KeyCode::Left if reading && press => self.panel_open = false,
            KeyCode::Right | KeyCode::Char('i') if press => {
                self.panel_open = self.layout == Layout::Narrow;
            }
            KeyCode::Enter | KeyCode::Char('m') if press => {
                return self.open(code == KeyCode::Enter, work, now);
            }
            KeyCode::Char('x') if press => return self.stop(work, now),
            KeyCode::Char('p') if press => {
                if let Some(item) = self.schedule(work) {
                    let action = item.toggle();
                    return self.change_schedule(item, action, now);
                }
            }
            _ => {}
        }
        Action::Stay
    }

    fn schedule<'a>(&self, work: &'a WorkStore) -> Option<&'a ScheduleItem> {
        match self.entry(work)?.subject {
            Subject::Schedule(item) => Some(item),
            _ => None,
        }
    }

    /// Enter opens the selected item; `m` only a conversation to write in.
    fn open(&mut self, enter: bool, work: &WorkStore, now: Instant) -> Action {
        let Some(entry) = self.entry(work) else {
            return Action::Stay;
        };
        if let Some(target) = conversation(&entry) {
            if work.summary.capabilities.conversations {
                return Action::Open(target);
            }
            self.notify(
                "This Harness has no subagent conversations.",
                NoticeTone::Warning,
                now,
            );
            return Action::Stay;
        }
        match entry.subject {
            Subject::Workflow(flow) if enter => {
                if !self.expanded.remove(&flow.id) {
                    self.expanded.insert(flow.id.clone());
                }
                self.follow_selection(work, now);
            }
            Subject::Subagent(_) | Subject::Member(..) => self.notify(
                "It runs outside Harness, without a conversation.",
                NoticeTone::Info,
                now,
            ),
            _ if enter => self.panel_open = self.layout == Layout::Narrow,
            _ => {}
        }
        Action::Stay
    }

    /// `x`: the second one stops the selected item, or deletes a schedule.
    fn stop(&mut self, work: &WorkStore, now: Instant) -> Action {
        let Some(entry) = self.entry(work) else {
            return Action::Stay;
        };
        if self.action_pending.is_some() {
            self.notify(
                "Waiting for Harness to answer the last control…",
                NoticeTone::Warning,
                now,
            );
            return Action::Stay;
        }
        if std::mem::take(&mut self.reanchored) {
            // Never let a key aimed at the previous row land on this one.
            self.notify(
                "The selection changed; review the row before acting.",
                NoticeTone::Warning,
                now,
            );
            return Action::Stay;
        }
        let request_id = next_request_id();
        let call = match entry.subject {
            Subject::Schedule(item) => {
                if item.here
                    && !self.confirmed(&entry.key(), item.updated_at.as_deref(), "delete", now)
                {
                    return Action::Stay;
                }
                return self.change_schedule(item, ScheduleAction::Delete, now);
            }
            Subject::Workflow(flow) if flow.stoppable => Ok(WorkCall::StopWorkflow {
                request_id,
                run_id: flow.id.clone(),
            }),
            Subject::Workflow(flow) if flow.ended_at_ms.is_none() => {
                Err("The main agent waits for this workflow: stop the main agent instead.")
            }
            Subject::Job(job) if job.state == JobState::Running => Ok(WorkCall::StopJob {
                request_id,
                job_id: job.id.clone(),
            }),
            Subject::Job(job) if job.state == JobState::Stopping => {
                Err("That job is already stopping.")
            }
            Subject::Other(other) if other.running => {
                Err("Another subagent started this one: stop that one, or message it.")
            }
            _ => match running(&entry) {
                Some(item) if item.interruptible => Ok(WorkCall::Interrupt {
                    request_id,
                    run_id: item.run_id.clone(),
                }),
                Some(_) => Err("This subagent cannot be stopped here."),
                None => Err("It has already ended."),
            },
        };
        match call {
            Err(reason) => self.notify(reason, NoticeTone::Warning, now),
            Ok(call) => {
                if self.confirmed(&entry.key(), None, "stop", now) {
                    self.action_pending = Some(request_id);
                    return Action::Call(call);
                }
            }
        }
        Action::Stay
    }

    fn confirmed(&mut self, key: &str, revision: Option<&str>, verb: &str, now: Instant) -> bool {
        let ask = format!("Press x again to {verb}");
        match self.confirm.press(key, revision, now) {
            Press::Confirmed => return true,
            Press::Armed { changed: false } => self.notify(ask, NoticeTone::Info, now),
            Press::Armed { changed: true } => self.notify(
                format!("It changed meanwhile: review it. {ask}"),
                NoticeTone::Warning,
                now,
            ),
            Press::TooSoon => self.notify(
                "Release x, then press it again to confirm",
                NoticeTone::Warning,
                now,
            ),
        }
        false
    }

    fn change_schedule(
        &mut self,
        item: &ScheduleItem,
        action: ScheduleAction,
        now: Instant,
    ) -> Action {
        if !item.here {
            self.notify(
                "Open the session of this schedule to change it.",
                NoticeTone::Warning,
                now,
            );
            return Action::Stay;
        }
        if self.action_pending.is_some() {
            return Action::Stay;
        }
        let request_id = next_request_id();
        self.action_pending = Some(request_id);
        Action::Call(WorkCall::Schedule {
            request_id,
            id: item.id.clone(),
            action,
            updated_at: item.updated_at.clone(),
        })
    }
}

/// The open run behind a row.
fn running<'a>(entry: &Entry<'a>) -> Option<&'a SubagentItem> {
    match entry.subject {
        Subject::Subagent(item) => Some(item),
        Subject::Member(_, member) => member.subagent.as_ref(),
        _ => None,
    }
}

/// The conversation behind a row, if Harness has one.
fn conversation(entry: &Entry) -> Option<Target> {
    match entry.subject {
        Subject::Subagent(item) => item.local.then(|| Target::run(item)),
        Subject::Other(other) => Some(Target::other(other)),
        Subject::Member(_, member) => {
            let outside = member.subagent.as_ref().is_some_and(|item| !item.local);
            (!outside).then(|| Target::member(member))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
