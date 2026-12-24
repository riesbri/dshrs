//! The `/work` dashboard: transient presentation state, navigation, and drawing.
//!
//! Harness owns every execution fact. This module owns only what the reader is
//! looking at, the selection identity, scrolling, a stop confirmation window,
//! and a bounded observation of one job's output.

use super::conversation::{Conversation, Target};
use super::list::AgentList;
use super::model::{
    ActionStatus, JobItem, JobOutput, JobState, OutputChannel, OutputChunk, SubagentItem, WorkCall,
    WorkDetail, WorkEvent, WorkKey, WorkKind, WorkSnapshot, WorkSummary, WorkflowMember,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

mod render;
mod schedules;

pub(super) use render::flat;

const STOP_WINDOW: Duration = Duration::from_secs(3);
/// Minimum quiet time between the arming `k` and a confirming `k`.
///
/// Legacy terminals without enhanced keyboard reporting can report autorepeat
/// as `Press`, and their initial repeat delay is often longer than a quarter
/// second. A short gate would therefore let a held key confirm the stop. The
/// cost is a deliberately slow double-tap, which is appropriate for a
/// destructive action; a human can still confirm comfortably inside 3 s.
const K_TAP_GAP: Duration = Duration::from_millis(1_000);
const NOTICE_WINDOW: Duration = Duration::from_secs(3);
const SNAPSHOT_INTERVAL: Duration = Duration::from_millis(180);
const DETAIL_INTERVAL: Duration = Duration::from_millis(450);
const SPINNER_CADENCE: Duration = Duration::from_millis(120);
const CLOCK_CADENCE: Duration = Duration::from_secs(1);
const JOB_TAIL_BYTES: usize = 32 * 1024;
const JOB_PARTIAL_BYTES: usize = 8 * 1024;
const JOB_MAX_LINES: usize = 2_000;

/// Process-wide request identity. A dashboard can be closed and reopened while
/// a bridge reply is still in flight; starting every instance at 0 would let a
/// stale reply consume a new request with the same local number.
pub(super) fn next_request_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed) + 1
}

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

/// An unanswered request. It has no deadline here: the transport bounds every
/// Work call (`Transport::deadline`) and always settles it with a reply, a
/// timeout or a disconnect, so there is exactly one outcome to report.
#[derive(Clone, Copy, Debug)]
struct Pending {
    id: u64,
}

#[derive(Clone, Debug)]
struct PendingDetail {
    id: u64,
    key: WorkKey,
}

#[derive(Clone, Debug)]
struct ArmedStop {
    key: WorkKey,
    /// What the user reviewed, for an item that can change under its key.
    revision: Option<String>,
    expires: Instant,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Clock {
    base_ms: u64,
    at: Option<Instant>,
}

impl Clock {
    pub(super) fn set(&mut self, now_ms: u64, at: Instant) {
        self.base_ms = now_ms;
        self.at = Some(at);
    }

    fn now_ms(self) -> u64 {
        self.ms_at(Instant::now())
    }

    pub(super) fn ms_at(self, now: Instant) -> u64 {
        let elapsed = self
            .at
            .map_or(0, |at| now.saturating_duration_since(at).as_millis() as u64);
        self.base_ms.saturating_add(elapsed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Stage {
    Overview,
    Workflow(String),
    Subagent(String),
    /// A subagent's conversation, by its durable session id.
    Conversation(String),
    Job(String),
    Schedule(String),
}

fn scrolls_detail(stage: &Stage) -> bool {
    matches!(
        stage,
        Stage::Subagent(_) | Stage::Conversation(_) | Stage::Job(_) | Stage::Schedule(_)
    )
}

impl Stage {
    fn subject(&self) -> Option<WorkKey> {
        match self {
            // A conversation is followed, not read again like a detail.
            Self::Overview | Self::Conversation(_) => None,
            Self::Workflow(id) => Some(WorkKey::workflow(id)),
            Self::Subagent(run_id) => Some(WorkKey::subagent(run_id)),
            Self::Job(id) => Some(WorkKey::job(id)),
            Self::Schedule(id) => Some(WorkKey::schedule(id)),
        }
    }
}

#[derive(Clone, Debug)]
struct StageFrame {
    stage: Stage,
    scroll: usize,
    /// Overview item key or workflow member key (`member:<workflowId>:<seq>`).
    selected: Option<String>,
}

impl StageFrame {
    fn new(stage: Stage) -> Self {
        Self {
            stage,
            scroll: 0,
            selected: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Loading,
    Ready,
    Empty,
    Unavailable,
    NoBridge,
    Disconnected,
    Error(String),
}

#[derive(Clone, Debug)]
struct OutputLine {
    text: String,
    channel: Option<OutputChannel>,
    gap_before: bool,
}

#[derive(Clone, Debug, Default)]
struct JobTail {
    job_id: String,
    lines: VecDeque<OutputLine>,
    partial: String,
    partial_channel: Option<OutputChannel>,
    next: u64,
    gap: bool,
    settled: bool,
    bytes: usize,
}

impl JobTail {
    fn reset(&mut self, job_id: &str) {
        self.job_id = job_id.to_owned();
        self.lines.clear();
        self.partial.clear();
        self.partial_channel = None;
        self.next = 0;
        self.gap = false;
        self.settled = false;
        self.bytes = 0;
    }

    fn push(&mut self, output: JobOutput) {
        if output.next < self.next {
            // A late observation from a replaced cursor cannot rewind the tail.
            return;
        }
        if output.from != self.next && (self.next != 0 || output.from != 0) {
            // The bridge cursor moved discontinuously. Keep the newer bytes but
            // never pretend the skipped region was displayed.
            self.lines.clear();
            self.partial.clear();
            self.partial_channel = None;
            self.bytes = 0;
            self.gap = true;
        }
        self.gap |= output.gap;
        self.next = output.next;
        self.settled |= output.settled;
        for chunk in output.chunks {
            self.absorb(chunk);
        }
    }

    fn absorb(&mut self, chunk: OutputChunk) {
        let text = chunk.text;
        if chunk.gap_before && !self.partial.is_empty() {
            self.finish_line(chunk.channel, true);
            self.gap = true;
        }
        if chunk.gap_before {
            self.gap = true;
        }
        if self.partial_channel.is_none() {
            self.partial_channel = chunk.channel;
        }
        let mut rest = text.as_str();
        while let Some(index) = rest.find('\n') {
            let more = index + 1 < rest.len();
            self.partial
                .push_str(rest[..index].trim_end_matches(['\r', '\n']));
            // A newline ending the chunk is a terminator; a newline with more
            // data after it may delimit a real blank line and is preserved.
            let keep_empty = !self.partial.is_empty() || more;
            self.finish_line(self.partial_channel, keep_empty);
            rest = &rest[index + 1..];
        }
        self.partial.push_str(rest);
        if self.partial.len() > JOB_PARTIAL_BYTES {
            let keep = tail_bytes(&self.partial, JOB_PARTIAL_BYTES);
            self.partial = keep;
            self.gap = true;
        }
        self.trim();
    }

    fn finish_line(&mut self, channel: Option<OutputChannel>, keep_empty: bool) {
        let text = std::mem::take(&mut self.partial);
        self.partial_channel = None;
        if text.is_empty() && !keep_empty {
            return;
        }
        self.bytes += text.len();
        let gap_before = self.gap;
        self.gap = false;
        self.lines.push_back(OutputLine {
            text,
            channel,
            gap_before,
        });
        self.trim();
    }

    fn trim(&mut self) {
        while self.lines.len() > JOB_MAX_LINES
            || (self.bytes > JOB_TAIL_BYTES && self.lines.len() > 1)
        {
            if let Some(line) = self.lines.pop_front() {
                self.bytes = self.bytes.saturating_sub(line.text.len());
                if let Some(next) = self.lines.front_mut() {
                    next.gap_before = true;
                } else {
                    self.gap = true;
                }
            } else {
                break;
            }
        }
    }

    fn lines(&self) -> impl Iterator<Item = &OutputLine> {
        self.lines.iter()
    }
}

#[derive(Debug)]
pub enum Action {
    Stay,
    Close,
    Call(WorkCall),
}

pub struct WorkUi {
    session: String,
    summary: WorkSummary,
    snapshot: Option<WorkSnapshot>,
    detail: Option<WorkDetail>,
    state: State,
    clock: Clock,
    opened_at: Instant,
    stages: Vec<StageFrame>,
    /// The stage over the overview was opened from outside the dashboard, so
    /// Esc there closes Work.
    direct: bool,
    pending_snapshot: Option<Pending>,
    pending_detail: Option<PendingDetail>,
    pending_action: Option<Pending>,
    dirty_at: Option<Instant>,
    last_snapshot_at: Option<Instant>,
    last_detail_at: Option<Instant>,
    detail_dirty: bool,
    snapshot_failed: bool,
    snapshot_retry_at: Option<Instant>,
    overview_order: Vec<String>,
    output: Option<JobTail>,
    conversation: Option<Conversation>,
    /// The members of the workflow the conversation was opened from.
    members: Vec<Target>,
    armed_stop: Option<ArmedStop>,
    /// Time of the most recent `k` key event in a job detail, whatever its kind.
    last_k_at: Option<Instant>,
    /// A roster refresh moved the selection to a different identity. The next
    /// destructive control must be refused until the reader re-selects the row.
    selection_reanchored: bool,
    /// Keep the newest Job output or conversation visible until the reader scrolls away.
    follow_output: bool,
    notice: Option<Notice>,
    queued: Vec<WorkCall>,
    compact: bool,
    view_height: usize,
    view_width: usize,
    row_index: HashMap<String, usize>,
    total_rows: usize,
}

impl WorkUi {
    pub fn new(session: String, summary: WorkSummary, now: Instant) -> Self {
        Self {
            session,
            summary,
            snapshot: None,
            detail: None,
            state: State::Loading,
            clock: Clock::default(),
            opened_at: now,
            stages: vec![StageFrame::new(Stage::Overview)],
            direct: false,
            pending_snapshot: None,
            pending_detail: None,
            pending_action: None,
            dirty_at: None,
            last_snapshot_at: None,
            last_detail_at: None,
            detail_dirty: false,
            snapshot_failed: false,
            snapshot_retry_at: None,
            overview_order: Vec::new(),
            output: None,
            conversation: None,
            members: Vec::new(),
            armed_stop: None,
            last_k_at: None,
            selection_reanchored: false,
            follow_output: false,
            notice: None,
            queued: Vec::new(),
            compact: false,
            view_height: 1,
            view_width: 1,
            row_index: HashMap::new(),
            total_rows: 0,
        }
    }

    pub fn no_bridge(session: String) -> Self {
        let mut ui = Self::new(session, WorkSummary::default(), Instant::now());
        ui.state = State::NoBridge;
        ui
    }

    /// Queue the first snapshot request. The caller sends `Watch{active:true}`
    /// first.
    pub fn open_calls(&mut self, now: Instant) {
        if let Some(call) = self.request_snapshot(now, None) {
            self.queued.push(call);
        }
    }

    pub fn close_calls(&mut self) {
        self.close_conversation();
        let job_id = self.output.as_ref().map(|tail| tail.job_id.clone());
        self.output = None;
        if let Some(job_id) = job_id {
            self.queued.push(WorkCall::JobOutput {
                job_id,
                active: false,
            });
        }
        self.armed_stop = None;
        self.last_k_at = None;
        self.pending_snapshot = None;
        self.pending_detail = None;
        self.pending_action = None;
    }

    pub fn disconnect(&mut self) {
        self.state = State::Disconnected;
        self.summary.available = false;
        self.pending_snapshot = None;
        self.snapshot_retry_at = None;
        self.pending_detail = None;
        self.pending_action = None;
        self.armed_stop = None;
        self.output = None;
    }

    pub fn take_calls(&mut self) -> Vec<WorkCall> {
        std::mem::take(&mut self.queued)
    }

    /// Redraw for time-dependent content in the most recently rendered Work
    /// view. Changes to the view itself request their own frame.
    pub fn frame_cadence(&self) -> Option<Duration> {
        if self.compact {
            return None;
        }
        let clock = match &self.top().stage {
            Stage::Overview if self.state == State::Loading => return Some(SPINNER_CADENCE),
            Stage::Overview => {
                self.can_read()
                    && self.snapshot.as_ref().is_some_and(|snapshot| {
                        !snapshot.workflows.is_empty()
                            || !snapshot.subagents.is_empty()
                            || !snapshot.jobs.is_empty()
                            || !snapshot.schedules.is_empty()
                    })
            }
            Stage::Workflow(id) => {
                matches!(&self.detail, Some(WorkDetail::Workflow(item)) if item.id == *id)
            }
            Stage::Subagent(id) => matches!(&self.detail, Some(WorkDetail::Subagent(item))
                if item.run_id == *id && item.timing.is_none_or(|timing| item.busy && timing.active_since.is_some())),
            Stage::Conversation(_) => self.can_read() && self.conversation_run().is_some(),
            Stage::Job(id) => self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.jobs.iter().any(|job| job.id == *id)),
            Stage::Schedule(_) => self.can_read(),
        };
        clock.then_some(CLOCK_CADENCE)
    }

    fn can_read(&self) -> bool {
        !matches!(self.state, State::NoBridge | State::Disconnected)
    }

    fn snapshot_refresh_at(&self, now: Instant) -> Option<Instant> {
        (self.can_read()
            && !self.snapshot_failed
            && self.pending_snapshot.is_none()
            && (self.snapshot.is_none() || self.dirty_at.is_some()))
        .then(|| {
            self.last_snapshot_at
                .map_or(now, |last| last + SNAPSHOT_INTERVAL)
        })
    }

    fn detail_refresh_at(&self, now: Instant) -> Option<Instant> {
        if !self.can_read()
            || !matches!(self.top().stage, Stage::Workflow(_) | Stage::Subagent(_))
            || self.pending_detail.is_some()
        {
            return None;
        }
        if self.detail.is_none() {
            Some(now)
        } else if self.detail_dirty {
            Some(
                self.last_detail_at
                    .map_or(now, |last| last + DETAIL_INTERVAL),
            )
        } else {
            None
        }
    }

    fn snapshot_retry_at(&self) -> Option<Instant> {
        self.snapshot_retry_at.filter(|_| self.can_read())
    }

    fn expiry_deadlines(&self) -> [Option<Instant>; 2] {
        [
            self.notice.as_ref().map(|notice| notice.expires),
            self.armed_stop.as_ref().map(|armed| armed.expires),
        ]
    }

    /// Earliest time that `tick` can perform maintenance. Overdue work is due now.
    pub fn deadline(&self, now: Instant) -> Option<Instant> {
        self.expiry_deadlines()
            .into_iter()
            .chain([
                self.snapshot_retry_at(),
                self.snapshot_refresh_at(now),
                self.detail_refresh_at(now),
            ])
            .flatten()
            .min()
            .map(|at| at.max(now))
    }

    fn request_snapshot(&mut self, now: Instant, since: Option<u64>) -> Option<WorkCall> {
        if !self.can_read() {
            return None;
        }
        let request_id = next_request_id();
        self.pending_snapshot = Some(Pending { id: request_id });
        self.dirty_at = None;
        self.last_snapshot_at = Some(now);
        Some(WorkCall::Snapshot { request_id, since })
    }

    fn request_detail(&mut self, now: Instant) -> Option<WorkCall> {
        let (Stage::Workflow(_) | Stage::Subagent(_) | Stage::Job(_)) = self.top().stage else {
            return None;
        };
        let key = self.top().stage.subject()?;
        if self
            .pending_detail
            .as_ref()
            .is_some_and(|pending| pending.key == key)
        {
            return None;
        }
        let request_id = next_request_id();
        self.pending_detail = Some(PendingDetail {
            id: request_id,
            key: key.clone(),
        });
        self.last_detail_at = Some(now);
        self.detail_dirty = false;
        Some(WorkCall::Detail {
            request_id,
            kind: key.kind,
            id: key.id,
        })
    }

    fn request_action(&mut self, now: Instant, call: WorkCall) -> Option<WorkCall> {
        if self.pending_action.is_some() {
            self.notify(
                "Waiting for Harness to answer the last control…",
                NoticeTone::Warning,
                now,
            );
            return None;
        }
        if let Some(id) = call.request_id() {
            self.pending_action = Some(Pending { id });
            Some(call)
        } else {
            Some(call)
        }
    }

    /// Drive coalesced refresh, read retry, and transient expiry. Requests
    /// have no deadline here; the transport reports each one's outcome.
    pub fn tick(&mut self, now: Instant) {
        let [notice, stop] = self.expiry_deadlines();
        let due = |at: Option<Instant>| at.is_some_and(|at| now >= at);
        if due(notice) {
            self.notice = None;
        }
        if due(stop) {
            self.armed_stop = None;
        }
        if due(self.snapshot_retry_at()) {
            self.snapshot_retry_at = None;
            self.snapshot_failed = false;
            self.dirty_at = Some(now);
        }
        if due(self.snapshot_refresh_at(now))
            && let Some(call) =
                self.request_snapshot(now, self.snapshot.as_ref().map(|s| s.revision))
        {
            self.queued.push(call);
        }
        if due(self.detail_refresh_at(now))
            && let Some(call) = self.request_detail(now)
        {
            self.queued.push(call);
        }
    }

    fn notify(&mut self, text: impl Into<String>, tone: NoticeTone, now: Instant) {
        self.notice = Some(Notice {
            text: text.into(),
            tone,
            expires: now + NOTICE_WINDOW,
        });
    }

    fn top(&self) -> &StageFrame {
        self.stages.last().expect("work always has a stage")
    }

    fn top_mut(&mut self) -> &mut StageFrame {
        self.stages.last_mut().expect("work always has a stage")
    }

    fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    fn missing_services(&self) -> String {
        let capabilities = self.summary.capabilities;
        let mut missing = Vec::new();
        if !capabilities.jobs {
            missing.push("jobs");
        }
        if !capabilities.subagents {
            missing.push("subagents");
        }
        if !capabilities.workflows {
            missing.push("workflows");
        }
        if !capabilities.schedules {
            missing.push("schedules");
        }
        missing.join(", ")
    }

    fn state_from_snapshot(&self) -> State {
        let Some(snapshot) = &self.snapshot else {
            return State::Loading;
        };
        if !snapshot.available && snapshot.workflows.is_empty() {
            return State::Unavailable;
        }
        if snapshot.is_empty() {
            return State::Empty;
        }
        State::Ready
    }

    pub fn apply(&mut self, event: WorkEvent, now: Instant) -> bool {
        if event
            .session()
            .is_some_and(|session| session != self.session.as_str())
        {
            return false;
        }
        match event {
            WorkEvent::Watch {
                revision,
                available,
                capabilities,
                counts,
                ..
            } => {
                if revision < self.summary.revision {
                    return false;
                }
                self.snapshot_failed = false;
                self.summary = WorkSummary {
                    revision,
                    available,
                    capabilities,
                    counts,
                };
                if self.snapshot.is_none()
                    || revision > self.snapshot.as_ref().map_or(0, |s| s.revision)
                {
                    self.dirty_at = Some(now);
                }
                true
            }
            WorkEvent::Changed {
                revision,
                available,
                capabilities,
                counts,
                activity,
                ..
            } => {
                let summary_advanced = revision > self.summary.revision;
                let roster_advanced = self
                    .snapshot
                    .as_ref()
                    .is_none_or(|snapshot| revision > snapshot.revision);
                if !summary_advanced && !roster_advanced {
                    return false;
                }
                self.snapshot_failed = false;
                let counts_changed = summary_advanced && counts != self.summary.counts;
                if summary_advanced {
                    self.summary = WorkSummary {
                        revision,
                        available,
                        capabilities,
                        counts,
                    };
                }
                // A job progress line, workflow phase/log, or discovery label
                // can change without changing counts; the revision is the
                // authoritative roster watermark for every such change. A
                // revision between the displayed snapshot and the summary is
                // still a roster advance even though its counts were folded.
                if activity || counts_changed || roster_advanced {
                    self.dirty_at = Some(now);
                }
                true
            }
            WorkEvent::Snapshot {
                request_id, result, ..
            } => {
                if self.pending_snapshot.as_ref().map(|pending| pending.id) != Some(request_id) {
                    return false;
                }
                self.pending_snapshot = None;
                match result {
                    Err(message) => {
                        self.snapshot_failed = true;
                        self.snapshot_retry_at = Some(now + Duration::from_secs(2));
                        self.notify(
                            format!("Could not read Harness work: {message}"),
                            NoticeTone::Error,
                            now,
                        );
                        self.snapshot_failed = true;
                        if self.snapshot.is_none() {
                            self.state = State::Error(message);
                        }
                    }
                    Ok(None) => {
                        self.snapshot_failed = false;
                        self.snapshot_retry_at = None;
                    }
                    Ok(Some(snapshot)) => {
                        self.snapshot_failed = false;
                        self.snapshot_retry_at = None;
                        if self
                            .snapshot
                            .as_ref()
                            .is_some_and(|current| snapshot.revision < current.revision)
                        {
                            // An out-of-order reply cannot rewind the roster.
                            // The request itself cleared `dirty_at`, so restore
                            // it and let the next tick ask again.
                            self.dirty_at = Some(now);
                            return false;
                        }
                        // A streaming child can advance the summary revision
                        // after this cut was taken but before it arrived. The
                        // rows are still a useful slightly-older cut; applying
                        // them and scheduling another read avoids a starvation
                        // loop where every reply is "too old" to display.
                        let summary_is_newer = self.summary.revision > snapshot.revision;
                        self.clock.set(snapshot.now_ms, now);
                        if !summary_is_newer {
                            self.summary = snapshot.summary();
                        }
                        self.snapshot = Some(snapshot);
                        self.reconcile();
                        self.state = self.state_from_snapshot();
                        self.detail_dirty =
                            matches!(self.top().stage, Stage::Workflow(_) | Stage::Subagent(_));
                        if summary_is_newer {
                            self.dirty_at = Some(now);
                        }
                    }
                }
                true
            }
            WorkEvent::Detail {
                request_id,
                kind,
                id,
                result,
                ..
            } => {
                let key = WorkKey::new(kind, id);
                if self
                    .pending_detail
                    .as_ref()
                    .is_none_or(|pending| pending.id != request_id || pending.key != key)
                {
                    return false;
                }
                self.pending_detail = None;
                match result {
                    Err(message) => {
                        self.notify(
                            format!("Could not inspect: {message}"),
                            NoticeTone::Error,
                            now,
                        );
                        // A failed refresh (a timeout, say) keeps the detail
                        // already shown; only a stage with nothing to show pops.
                        if self.top().stage.subject().as_ref() == Some(&key)
                            && self
                                .detail
                                .as_ref()
                                .is_none_or(|detail| detail.key() != key)
                        {
                            self.pop(now);
                        }
                    }
                    Ok(None) => {
                        if self.top().stage.subject().as_ref() == Some(&key) {
                            self.pop(now);
                            self.notify("That work is no longer active.", NoticeTone::Info, now);
                        }
                    }
                    Ok(Some(detail)) => {
                        if detail.key() != key {
                            return false;
                        }
                        if matches!(&self.top().stage, Stage::Workflow(current) if *current == key.id)
                            && let Some(first) = match &detail {
                                WorkDetail::Workflow(workflow) => {
                                    workflow.members.first().map(|member| member.key(&workflow.id))
                                }
                                _ => None,
                            }
                            && self.top().selected.as_ref().is_none_or(|selected| {
                                !matches!(&detail, WorkDetail::Workflow(workflow)
                                    if workflow.members.iter().any(|member| member.key(&workflow.id) == *selected))
                            })
                        {
                            self.top_mut().selected = Some(first);
                        }
                        self.detail = Some(detail);
                        self.detail_dirty = false;
                    }
                }
                true
            }
            WorkEvent::JobOutputAck {
                job_id,
                active: false,
                ..
            } => {
                if self
                    .output
                    .as_ref()
                    .is_some_and(|tail| tail.job_id == job_id)
                {
                    self.output = None;
                    self.notify(
                        "Live output is unavailable for this job.",
                        NoticeTone::Info,
                        now,
                    );
                    self.dirty_at = Some(now);
                    true
                } else {
                    false
                }
            }
            WorkEvent::JobOutputAck { active: true, .. } => false,
            WorkEvent::JobOutput { job_id, output, .. } => {
                let Some(tail) = self.output.as_mut() else {
                    return false;
                };
                if tail.job_id != job_id {
                    return false;
                }
                tail.push(output);
                true
            }
            WorkEvent::Conversation {
                child_id, update, ..
            } => {
                let Some(conversation) = self
                    .conversation
                    .as_mut()
                    .filter(|conversation| conversation.target.child_id == child_id)
                else {
                    return false;
                };
                conversation.apply(update);
                true
            }
            WorkEvent::Action {
                request_id,
                status,
                message,
                ..
            } => {
                if self.pending_action.as_ref().map(|pending| pending.id) != Some(request_id) {
                    return false;
                }
                self.pending_action = None;
                let tone = match status {
                    ActionStatus::Requested => NoticeTone::Info,
                    ActionStatus::Unsupported => NoticeTone::Warning,
                    ActionStatus::Failed => NoticeTone::Error,
                };
                self.notify(message, tone, now);
                self.dirty_at = Some(now);
                true
            }
            WorkEvent::Failed(message) => {
                self.notify(message, NoticeTone::Error, now);
                true
            }
        }
    }

    /// Drop stages whose authoritative record disappeared and re-anchor the
    /// visible selection without retargeting any pending action.
    fn reconcile(&mut self) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        match self.top().stage.clone() {
            Stage::Workflow(id) if !snapshot.workflows.iter().any(|item| item.id == id) => {
                self.pop(Instant::now());
            }
            Stage::Job(id) if !snapshot.jobs.iter().any(|item| item.id == id) => {
                if self.output.as_ref().is_some_and(|tail| tail.job_id == id) {
                    self.queued.push(WorkCall::JobOutput {
                        job_id: id,
                        active: false,
                    });
                }
                self.output = None;
                self.armed_stop = None;
                self.pop(Instant::now());
            }
            Stage::Schedule(id) if !snapshot.schedules.iter().any(|item| item.id == id) => {
                self.armed_stop = None;
                self.pop(Instant::now());
            }
            Stage::Overview => {
                let keys = overview_keys(snapshot);
                let selected = self.top().selected.clone();
                if selected
                    .as_ref()
                    .is_some_and(|selected| keys.contains(selected))
                {
                    self.overview_order = keys;
                    return;
                }
                let index = selected
                    .as_ref()
                    .and_then(|selected| self.overview_order.iter().position(|key| key == selected))
                    .unwrap_or(0);
                let replacement = keys
                    .get(index.min(keys.len().saturating_sub(1)))
                    .cloned()
                    .or_else(|| keys.first().cloned());
                if selected.is_some() && replacement != selected {
                    // The row at this position is now a different identity. Keep
                    // the selection usable, but require an explicit re-selection
                    // before any destructive key can act on it.
                    self.selection_reanchored = true;
                }
                self.top_mut().selected = replacement;
                self.overview_order = keys;
            }
            _ => {}
        }
    }

    fn push(&mut self, stage: Stage, now: Instant) {
        let detail_reads = matches!(&stage, Stage::Workflow(_) | Stage::Subagent(_));
        self.stages.push(StageFrame::new(stage));
        self.last_k_at = None;
        self.selection_reanchored = false;
        self.detail = None;
        self.detail_dirty = detail_reads;
        self.pending_detail = None;
        self.armed_stop = None;
        if self.top().stage == Stage::Overview {
            return;
        }
        // A Job or schedule row already carries every fact the detail stage
        // shows; only a Job's output needs a separate, demand-driven observation.
        if !matches!(self.top().stage, Stage::Job(_) | Stage::Schedule(_))
            && let Some(call) = self.request_detail(now)
        {
            self.queued.push(call);
        }
        if let Stage::Job(id) = self.top().stage.clone() {
            let mut tail = JobTail::default();
            tail.reset(&id);
            self.output = Some(tail);
            self.follow_output = true;
            self.queued.push(WorkCall::JobOutput {
                job_id: id,
                active: true,
            });
        }
    }

    fn pop(&mut self, now: Instant) {
        if self.stages.len() <= 1 {
            return;
        }
        if let Stage::Job(id) = self.top().stage.clone() {
            if self.output.as_ref().is_some_and(|tail| tail.job_id == id) {
                self.output = None;
                self.queued.push(WorkCall::JobOutput {
                    job_id: id,
                    active: false,
                });
            }
            self.armed_stop = None;
        }
        if matches!(self.top().stage, Stage::Conversation(_)) {
            self.close_conversation();
        }
        self.stages.pop();
        self.direct &= self.stages.len() > 1;
        self.last_k_at = None;
        self.detail = None;
        self.pending_detail = None;
        self.detail_dirty = self.is_detail();
        let _ = now;
    }

    /// Opens a subagent's conversation as a new stage.
    fn open_conversation(&mut self, target: Target, now: Instant) {
        self.push(Stage::Conversation(target.child_id.clone()), now);
        self.follow_conversation(target);
    }

    /// Opens Work on one subagent's conversation; `direct` as it was before.
    pub fn show_conversation(&mut self, target: Target, direct: bool, now: Instant) {
        self.open_conversation(target, now);
        self.direct = direct;
    }

    /// Whether Esc leaves Work from the stage over the overview.
    pub fn direct(&self) -> bool {
        self.direct
    }

    /// Opens row `key` of the list under the prompt as Enter does here, from
    /// the roster the list already has.
    pub fn open_listed(&mut self, list: &AgentList, key: &str, now: Instant) {
        let Some((snapshot, clock)) = list.roster() else {
            return;
        };
        self.snapshot = Some(snapshot.clone());
        self.clock = clock;
        self.state = self.state_from_snapshot();
        self.overview_order = overview_keys(snapshot);
        self.top_mut().selected = Some(key.to_owned());
        self.inspect(now);
        self.direct = self.stages.len() > 1;
    }

    /// The subagent whose conversation is open, also under its facts.
    pub fn conversation_target(&self) -> Option<Target> {
        Some(self.conversation.as_ref()?.target.clone())
    }

    fn follow_conversation(&mut self, target: Target) {
        self.queued.push(WorkCall::Conversation {
            child_id: target.child_id.clone(),
            active: true,
        });
        self.follow_output = true;
        self.conversation = Some(Conversation::new(target));
    }

    fn close_conversation(&mut self) {
        self.members.clear();
        if let Some(conversation) = self.conversation.take() {
            self.queued.push(WorkCall::Conversation {
                child_id: conversation.target.child_id,
                active: false,
            });
        }
    }

    /// The open run of the subagent whose conversation is shown.
    fn conversation_run(&self) -> Option<&SubagentItem> {
        let id = &self.conversation.as_ref()?.target.child_id;
        self.snapshot
            .as_ref()?
            .subagents
            .iter()
            .find(|item| item.id == *id)
    }

    /// Every conversation `n` and `p` move between, in the order listed.
    fn conversation_targets(&self) -> Vec<Target> {
        if !self.members.is_empty() {
            return self.members.clone();
        }
        let Some(snapshot) = &self.snapshot else {
            return Vec::new();
        };
        let mut targets: Vec<Target> = Vec::new();
        for target in snapshot
            .subagents
            .iter()
            .filter(|item| item.local)
            .map(subagent_target)
            .chain(snapshot.others.iter().map(|other| Target {
                child_id: other.id.clone(),
                name: other.name().to_owned(),
                run_id: None,
            }))
        {
            if targets
                .iter()
                .all(|known| known.child_id != target.child_id)
            {
                targets.push(target);
            }
        }
        targets
    }

    fn conversation_position(&self) -> Option<(usize, usize)> {
        let id = &self.conversation.as_ref()?.target.child_id;
        let targets = self.conversation_targets();
        let index = targets.iter().position(|target| target.child_id == *id)?;
        Some((index, targets.len()))
    }

    fn switch_conversation(&mut self, forward: bool) {
        let targets = self.conversation_targets();
        if targets.is_empty() || !self.can_read() {
            return;
        }
        let next = match self.conversation_position() {
            Some((_, 1)) => return,
            Some((index, count)) if forward => (index + 1) % count,
            Some((index, count)) => (index + count - 1) % count,
            None => 0,
        };
        let target = targets[next].clone();
        *self.top_mut() = StageFrame::new(Stage::Conversation(target.child_id.clone()));
        // The bridge follows one conversation: opening this ends the other.
        self.follow_conversation(target);
    }

    fn overview_selected(&self) -> Option<String> {
        if self.top().stage == Stage::Overview {
            self.top().selected.clone()
        } else {
            None
        }
    }

    fn selected_subagent(&self) -> Option<SubagentItem> {
        match &self.top().stage {
            Stage::Overview => {
                let key = WorkKey::parse_wire(self.overview_selected()?.as_str())?;
                if key.kind != WorkKind::Subagent {
                    return None;
                }
                self.snapshot
                    .as_ref()?
                    .subagents
                    .iter()
                    .find(|item| item.run_id == key.id)
                    .cloned()
            }
            Stage::Subagent(run_id) => match &self.detail {
                Some(WorkDetail::Subagent(item)) if item.run_id == *run_id => {
                    Some((**item).clone())
                }
                _ => self
                    .snapshot
                    .as_ref()?
                    .subagents
                    .iter()
                    .find(|item| item.run_id == *run_id)
                    .cloned(),
            },
            Stage::Conversation(_) => self.conversation_run().cloned(),
            Stage::Workflow(_) | Stage::Job(_) | Stage::Schedule(_) => None,
        }
    }

    fn selected_job(&self) -> Option<JobItem> {
        match &self.top().stage {
            Stage::Job(id) => self
                .snapshot
                .as_ref()?
                .jobs
                .iter()
                .find(|item| item.id == *id)
                .cloned(),
            Stage::Overview => {
                let key = WorkKey::parse_wire(self.overview_selected()?.as_str())?;
                if key.kind != WorkKind::Job {
                    return None;
                }
                self.snapshot
                    .as_ref()?
                    .jobs
                    .iter()
                    .find(|item| item.id == key.id)
                    .cloned()
            }
            _ => None,
        }
    }

    fn selected_member(&self) -> Option<WorkflowMember> {
        let Stage::Workflow(id) = &self.top().stage else {
            return None;
        };
        let selected = self.top().selected.as_deref()?;
        let WorkDetail::Workflow(workflow) = self.detail.as_ref()? else {
            return None;
        };
        if workflow.id != *id {
            return None;
        }
        workflow
            .members
            .iter()
            .find(|member| member.key(id) == selected)
            .cloned()
    }

    pub fn key(&mut self, key: KeyEvent, now: Instant) -> Action {
        if self.compact {
            if key.code == KeyCode::Esc
                || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
            {
                return Action::Close;
            }
            return Action::Stay;
        }
        if key.kind == KeyEventKind::Release {
            return Action::Stay;
        }
        let press = key.kind == KeyEventKind::Press;
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        // Remember every `k` in a job or schedule detail, including autorepeat reported as
        // `Press`. The wait is measured from the latest event, so a held key
        // keeps the gate closed instead of refreshing a countdown.
        let last_k = if self.confirms_k() && key.code == KeyCode::Char('k') {
            self.last_k_at.replace(now)
        } else {
            None
        };
        if key.code == KeyCode::Esc || (control && key.code == KeyCode::Char('c')) {
            if self.stages.len() <= 1 || (self.direct && self.stages.len() == 2) {
                return Action::Close;
            }
            self.pop(now);
            return Action::Stay;
        }
        // What a conversation already shows stays readable without the bridge.
        let conversation = matches!(self.top().stage, Stage::Conversation(_));
        if matches!(self.state, State::NoBridge | State::Disconnected) && !conversation {
            return Action::Stay;
        }
        if conversation && press {
            match key.code {
                KeyCode::Char('o') if control => {
                    if let Some(conversation) = &mut self.conversation {
                        conversation.toggle_detail();
                    }
                    return Action::Stay;
                }
                KeyCode::Char('t') if !control => {
                    if let Some(conversation) = &mut self.conversation {
                        conversation.toggle_thinking();
                    }
                    return Action::Stay;
                }
                KeyCode::Char('n' | 'p') if !control => {
                    self.switch_conversation(key.code == KeyCode::Char('n'));
                    return Action::Stay;
                }
                KeyCode::Char('i') if !control => {
                    if let Some(run_id) = self.conversation_facts() {
                        self.push(Stage::Subagent(run_id), now);
                    }
                    return Action::Stay;
                }
                KeyCode::Char('k') if !self.can_read() => return Action::Stay,
                _ => {}
            }
        }
        match key.code {
            KeyCode::Up => {
                if self.follows() {
                    self.follow_output = false;
                }
                self.move_selection(-1);
                Action::Stay
            }
            KeyCode::Down => {
                self.move_selection(1);
                if self.follows() {
                    self.follow_output = self.at_detail_bottom();
                }
                Action::Stay
            }
            KeyCode::PageUp => {
                if scrolls_detail(&self.top().stage) {
                    if self.follows() {
                        self.follow_output = false;
                    }
                    self.scroll(-10);
                } else {
                    self.move_selection(-10);
                }
                Action::Stay
            }
            KeyCode::PageDown => {
                if scrolls_detail(&self.top().stage) {
                    self.scroll(10);
                    if self.follows() {
                        self.follow_output = self.at_detail_bottom();
                    }
                } else {
                    self.move_selection(10);
                }
                Action::Stay
            }
            KeyCode::Home => {
                if scrolls_detail(&self.top().stage) {
                    if self.follows() {
                        self.follow_output = false;
                    }
                    self.top_mut().scroll = 0;
                } else {
                    self.move_to_boundary(false);
                }
                Action::Stay
            }
            KeyCode::End => {
                if scrolls_detail(&self.top().stage) {
                    if self.follows() {
                        self.follow_output = true;
                    }
                    self.top_mut().scroll = self.total_rows.saturating_sub(self.view_height.max(1));
                } else {
                    self.move_to_boundary(true);
                }
                Action::Stay
            }
            KeyCode::Enter if press => self.inspect(now),
            KeyCode::Char('k') if press && !control => self.control(now, last_k),
            KeyCode::Char('p') if press && !control => self.schedule_pause(now),
            _ => Action::Stay,
        }
    }

    /// One wheel report moves one row or one item: the terminal already
    /// scales reports to the gesture (see `Viewport::wheel`).
    pub fn wheel(&mut self, down: bool) -> bool {
        if self.compact {
            return false;
        }
        if scrolls_detail(&self.top().stage) {
            if self.follows() {
                self.follow_output = false;
            }
            let before = self.top().scroll;
            self.scroll(if down { 1 } else { -1 });
            if down && self.follows() {
                self.follow_output = self.at_detail_bottom();
            }
            return self.top().scroll != before;
        }
        self.move_selection(if down { 1 } else { -1 });
        true
    }

    fn is_detail(&self) -> bool {
        !matches!(self.top().stage, Stage::Overview)
    }

    /// Whether `k` ends something for good here, so it takes two presses.
    fn confirms_k(&self) -> bool {
        matches!(self.top().stage, Stage::Job(_) | Stage::Schedule(_))
    }

    /// Whether the stage can keep its newest rows in view as they arrive.
    fn follows(&self) -> bool {
        matches!(self.top().stage, Stage::Job(_) | Stage::Conversation(_))
    }

    /// The run whose facts `i` shows: the open one, or a workflow member's.
    fn conversation_facts(&self) -> Option<String> {
        if !self.can_read() {
            return None;
        }
        self.conversation_run()
            .map(|item| item.run_id.clone())
            .or_else(|| {
                self.members
                    .iter()
                    .find(|member| Stage::Conversation(member.child_id.clone()) == self.top().stage)
                    .and_then(|member| member.run_id.clone())
            })
    }

    fn at_detail_bottom(&self) -> bool {
        let max = self.total_rows.saturating_sub(self.view_height.max(1));
        self.top().scroll >= max
    }

    fn nav_keys(&self) -> Vec<String> {
        match &self.top().stage {
            Stage::Overview => self
                .snapshot
                .as_ref()
                .map(overview_keys)
                .unwrap_or_default(),
            Stage::Workflow(_) => self
                .detail
                .as_ref()
                .and_then(|detail| match detail {
                    WorkDetail::Workflow(workflow) => Some(
                        workflow
                            .members
                            .iter()
                            .map(|member| member.key(&workflow.id))
                            .collect(),
                    ),
                    _ => None,
                })
                .unwrap_or_default(),
            Stage::Subagent(_) | Stage::Conversation(_) | Stage::Job(_) | Stage::Schedule(_) => {
                Vec::new()
            }
        }
    }

    fn move_selection(&mut self, delta: isize) {
        if scrolls_detail(&self.top().stage) {
            self.scroll(delta);
            return;
        }
        let keys = self.nav_keys();
        if keys.is_empty() {
            return;
        }
        self.selection_reanchored = false;
        let step = delta.unsigned_abs();
        let current = self
            .top()
            .selected
            .as_ref()
            .and_then(|selected| keys.iter().position(|key| key == selected));
        let next = if delta.is_negative() {
            current.map_or(keys.len() - 1, |index| index.saturating_sub(step))
        } else {
            current.map_or(0, |index| (index + step).min(keys.len() - 1))
        };
        self.top_mut().selected = Some(keys[next].clone());
        self.ensure_selected_visible();
    }

    /// Selects clicked row `index`; true when Enter can inspect it.
    pub fn select_row(&mut self, index: usize) -> bool {
        let Some(key) = self.nav_keys().get(index).cloned() else {
            return false;
        };
        self.top_mut().selected = Some(key);
        self.selection_reanchored = false;
        true
    }

    fn move_to_boundary(&mut self, end: bool) {
        let keys = self.nav_keys();
        if let Some(key) = if end { keys.last() } else { keys.first() } {
            self.top_mut().selected = Some(key.clone());
            self.selection_reanchored = false;
            self.ensure_selected_visible();
        }
    }

    fn ensure_selected_visible(&mut self) {
        let Some(selected) = self.top().selected.as_ref() else {
            return;
        };
        let Some(row) = self.row_index.get(selected).copied() else {
            return;
        };
        let height = self.view_height.max(1);
        let frame = self.top_mut();
        if row < frame.scroll {
            frame.scroll = row;
        } else if row >= frame.scroll + height {
            frame.scroll = row + 1 - height;
        }
    }

    fn scroll(&mut self, delta: isize) {
        let max = self.total_rows.saturating_sub(self.view_height.max(1));
        let frame = self.top_mut();
        frame.scroll = if delta.is_negative() {
            frame.scroll.saturating_sub(delta.unsigned_abs())
        } else {
            frame.scroll.saturating_add(delta as usize).min(max)
        };
    }

    fn inspect(&mut self, now: Instant) -> Action {
        self.selection_reanchored = false;
        match self.top().stage.clone() {
            Stage::Overview => {
                let Some(selected) = self.overview_selected() else {
                    return Action::Stay;
                };
                let Some(key) = WorkKey::parse_wire(&selected) else {
                    return Action::Stay;
                };
                let Some(snapshot) = &self.snapshot else {
                    return Action::Stay;
                };
                if key.kind == WorkKind::OtherSubagent {
                    if let Some(other) = snapshot.others.iter().find(|other| other.id == key.id) {
                        let target = Target {
                            child_id: other.id.clone(),
                            name: other.name().to_owned(),
                            run_id: None,
                        };
                        self.open_conversation(target, now);
                    }
                    return Action::Stay;
                }
                if let Some(item) = snapshot
                    .subagents
                    .iter()
                    .find(|item| key.kind == WorkKind::Subagent && item.run_id == key.id)
                    .filter(|item| item.local && self.summary.capabilities.conversations)
                {
                    let target = subagent_target(item);
                    self.open_conversation(target, now);
                    return Action::Stay;
                }
                if key.kind == WorkKind::Schedule {
                    self.push(Stage::Schedule(key.id), now);
                    return Action::Stay;
                }
                if snapshot.find(&key).is_none() {
                    self.notify("That work is no longer active.", NoticeTone::Info, now);
                    return Action::Stay;
                }
                match key.kind {
                    WorkKind::Workflow => self.push(Stage::Workflow(key.id), now),
                    WorkKind::Subagent => self.push(Stage::Subagent(key.id), now),
                    WorkKind::Job => self.push(Stage::Job(key.id), now),
                    WorkKind::OtherSubagent | WorkKind::Schedule => {}
                }
                Action::Stay
            }
            Stage::Workflow(_) => {
                let Some(member) = self.selected_member() else {
                    return Action::Stay;
                };
                let external = member.subagent.as_ref().is_some_and(|child| !child.local);
                if self.summary.capabilities.conversations && !external {
                    let members = self.member_targets();
                    self.open_conversation(member_target(&member), now);
                    self.members = members;
                } else if let Some(child) = member.subagent {
                    self.push(Stage::Subagent(child.run_id), now);
                }
                Action::Stay
            }
            Stage::Subagent(_) | Stage::Conversation(_) | Stage::Job(_) | Stage::Schedule(_) => {
                Action::Stay
            }
        }
    }

    fn member_targets(&self) -> Vec<Target> {
        match &self.detail {
            Some(WorkDetail::Workflow(workflow)) => {
                workflow.members.iter().map(member_target).collect()
            }
            _ => Vec::new(),
        }
    }

    fn control(&mut self, now: Instant, last_k: Option<Instant>) -> Action {
        if self.pending_action.is_some() {
            self.notify(
                "Waiting for Harness to answer the last control…",
                NoticeTone::Warning,
                now,
            );
            return Action::Stay;
        }
        if self.selection_reanchored {
            // A snapshot replaced the selected identity in place. Never let a
            // destructive key aimed at the previous row land on its successor.
            self.notify(
                "The selection changed; review the row before acting.",
                NoticeTone::Warning,
                now,
            );
            return Action::Stay;
        }
        if let Stage::Job(_) = self.top().stage {
            return self.job_stop(now, last_k);
        }
        if let Stage::Schedule(_) = self.top().stage {
            return self.schedule_delete(now, last_k);
        }
        if matches!(self.top().stage, Stage::Workflow(_)) {
            self.notify(
                "Workflow runs cannot be stopped from Work.",
                NoticeTone::Warning,
                now,
            );
            return Action::Stay;
        }
        let Some(item) = self.selected_subagent() else {
            return Action::Stay;
        };
        if !item.interruptible {
            self.notify(
                "This subagent cannot be stopped here.",
                NoticeTone::Warning,
                now,
            );
            return Action::Stay;
        }
        // Revalidate against the authoritative read at the moment of the press;
        // a vanished key must not inherit an interrupt aimed at its predecessor.
        let Some(current) = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| {
                snapshot
                    .subagents
                    .iter()
                    .find(|current| current.run_id == item.run_id)
            })
            .cloned()
            .or_else(|| match &self.detail {
                Some(WorkDetail::Subagent(current)) if current.run_id == item.run_id => {
                    Some((**current).clone())
                }
                _ => None,
            })
        else {
            self.notify("That subagent is no longer active.", NoticeTone::Info, now);
            return Action::Stay;
        };
        let request_id = next_request_id();
        let call = WorkCall::Interrupt {
            request_id,
            run_id: current.run_id,
        };
        match self.request_action(now, call) {
            Some(call) => Action::Call(call),
            None => Action::Stay,
        }
    }

    fn job_stop(&mut self, now: Instant, last_k: Option<Instant>) -> Action {
        let Some(job) = self.selected_job() else {
            return Action::Stay;
        };
        if job.state != JobState::Running {
            self.armed_stop = None;
            self.notify("That job is already stopping.", NoticeTone::Warning, now);
            return Action::Stay;
        }
        if !self.confirmed(job.key(), None, "Press k again to stop", now, last_k) {
            return Action::Stay;
        }
        let call = WorkCall::StopJob {
            request_id: next_request_id(),
            job_id: job.id,
        };
        match self.request_action(now, call) {
            Some(call) => Action::Call(call),
            None => Action::Stay,
        }
    }

    /// Whether this `k` confirms an earlier one on the same item at the same
    /// revision; otherwise it arms the confirmation and says `ask`.
    fn confirmed(
        &mut self,
        key: WorkKey,
        revision: Option<String>,
        ask: &str,
        now: Instant,
        last_k: Option<Instant>,
    ) -> bool {
        // A fresh deliberate press must follow a quiet gap. A repeat that
        // arrives inside the gap only refreshes `last_k_at`; it neither
        // confirms nor extends the arm window.
        let deliberate = last_k.is_none_or(|last| now.saturating_duration_since(last) >= K_TAP_GAP);
        if !deliberate {
            self.notify(
                "Release k, then press it again to confirm",
                NoticeTone::Warning,
                now,
            );
            return false;
        }
        let armed = self
            .armed_stop
            .take()
            .filter(|armed| now < armed.expires && armed.key == key);
        let changed = match armed {
            Some(armed) if armed.revision == revision => return true,
            armed => armed.is_some(),
        };
        self.armed_stop = Some(ArmedStop {
            key,
            revision,
            expires: now + STOP_WINDOW,
        });
        if changed {
            let ask = format!("It changed meanwhile: review it. {ask}");
            self.notify(ask, NoticeTone::Warning, now);
        } else {
            self.notify(ask, NoticeTone::Info, now);
        }
        false
    }
}

fn overview_keys(snapshot: &WorkSnapshot) -> Vec<String> {
    snapshot
        .workflows
        .iter()
        .map(|item| item.key().as_wire())
        .chain(snapshot.subagents.iter().map(|item| item.key().as_wire()))
        .chain(snapshot.jobs.iter().map(|item| item.key().as_wire()))
        .chain(snapshot.schedules.iter().map(|item| item.key().as_wire()))
        .chain(snapshot.others.iter().map(|item| item.key().as_wire()))
        .collect()
}

fn subagent_target(item: &SubagentItem) -> Target {
    Target {
        child_id: item.id.clone(),
        name: item.name().to_owned(),
        run_id: Some(item.run_id.clone()),
    }
}

fn member_target(member: &WorkflowMember) -> Target {
    Target {
        child_id: member.child_id.clone(),
        name: member.label.clone(),
        run_id: member.subagent.as_ref().map(|child| child.run_id.clone()),
    }
}

fn tail_bytes(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut start = text.len() - limit;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

#[cfg(test)]
mod tests;
