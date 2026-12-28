//! Strict, bounded parsing of the `/work` bridge protocol.
//!
//! Every value here is untrusted presentation input: labels and progress are
//! authored by harness tools, providers, or models. Parsing only establishes
//! shape and bounds; display sanitisation happens at the render boundary.

use super::conversation::ConversationUpdate;
use crate::transport::SessionInfo;
use serde_json::{Value, json};
use std::fmt;

mod schedule;

pub use schedule::{ScheduleAction, ScheduleItem, ScheduleState};

/// Upper bound on rows accepted from one snapshot section. Harness limits live
/// subagents itself; this is a hostile-payload guard, not a product limit.
pub const MAX_ITEMS: usize = 512;
/// Longest single label/detail string retained from the bridge.
pub const MAX_TEXT: usize = 4096;
/// Newest assistant text retained for a subagent detail row.
pub const MAX_OUTPUT_TAIL: usize = 512;
/// Largest job-output fragment accepted in one notification.
pub const MAX_OUTPUT_FRAGMENT: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum WorkKind {
    Workflow,
    Subagent,
    Job,
    /// A subagent without an open run here, by its durable session id.
    OtherSubagent,
    Schedule,
}

impl WorkKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "workflow" => Some(Self::Workflow),
            "subagent" => Some(Self::Subagent),
            "job" => Some(Self::Job),
            "other-subagent" => Some(Self::OtherSubagent),
            "schedule" => Some(Self::Schedule),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Workflow => "workflow",
            Self::Subagent => "subagent",
            Self::Job => "job",
            Self::OtherSubagent => "other-subagent",
            Self::Schedule => "schedule",
        }
    }
}

/// Stable selection identity. A continuable subagent may acquire a new epoch
/// under the same durable session id, so the epoch (`runId`) is the identity.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WorkKey {
    pub kind: WorkKind,
    pub id: String,
}

impl WorkKey {
    pub fn new(kind: WorkKind, id: impl Into<String>) -> Self {
        Self {
            kind,
            id: id.into(),
        }
    }

    pub fn subagent(run_id: impl Into<String>) -> Self {
        Self::new(WorkKind::Subagent, run_id)
    }

    pub fn workflow(run_id: impl Into<String>) -> Self {
        Self::new(WorkKind::Workflow, run_id)
    }

    pub fn other_subagent(id: impl Into<String>) -> Self {
        Self::new(WorkKind::OtherSubagent, id)
    }

    pub fn job(id: impl Into<String>) -> Self {
        Self::new(WorkKind::Job, id)
    }

    pub fn schedule(id: impl Into<String>) -> Self {
        Self::new(WorkKind::Schedule, id)
    }

    pub fn as_wire(&self) -> String {
        format!("{}:{}", self.kind.as_str(), self.id)
    }

    pub fn parse_wire(value: &str) -> Option<Self> {
        let (kind, id) = value.split_once(':')?;
        if id.is_empty() {
            return None;
        }
        Some(Self::new(WorkKind::parse(kind)?, id))
    }
}

impl fmt::Display for WorkKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}:{}", self.kind.as_str(), self.id)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkCounts {
    pub workflows: usize,
    pub subagents: usize,
    pub jobs: usize,
    /// This session's schedules that are not paused.
    pub schedules: usize,
}

impl WorkCounts {
    pub fn total(self) -> usize {
        self.workflows + self.subagents + self.jobs + self.schedules
    }

    /// Whether something is running now. A schedule only waits for its time;
    /// when it comes, Harness starts an ordinary turn.
    pub fn is_running(self) -> bool {
        self.workflows > 0 || self.subagents > 0 || self.jobs > 0
    }

    fn parse(value: &Value) -> Self {
        Self {
            workflows: count(&value["workflows"]),
            subagents: count(&value["subagents"]),
            jobs: count(&value["jobs"]),
            schedules: count(&value["schedules"]),
        }
    }

    /// The one status/header wording shared by the footer and the overview.
    pub fn label(self) -> Option<String> {
        if self.total() == 0 {
            return None;
        }
        let mut parts = Vec::new();
        if self.workflows > 0 {
            parts.push(format!(
                "{} {}",
                self.workflows,
                if self.workflows == 1 {
                    "workflow"
                } else {
                    "workflows"
                }
            ));
        }
        if self.subagents > 0 {
            parts.push(format!(
                "{} {}",
                self.subagents,
                if self.subagents == 1 {
                    "subagent"
                } else {
                    "subagents"
                }
            ));
        }
        if self.jobs > 0 {
            parts.push(format!(
                "{} {}",
                self.jobs,
                if self.jobs == 1 { "job" } else { "jobs" }
            ));
        }
        if self.schedules > 0 {
            parts.push(format!(
                "{} {}",
                self.schedules,
                if self.schedules == 1 {
                    "schedule"
                } else {
                    "schedules"
                }
            ));
        }
        Some(parts.join(" · "))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkCapabilities {
    pub jobs: bool,
    pub subagents: bool,
    pub workflows: bool,
    pub interrupt: bool,
    pub job_stop: bool,
    /// Subagents take messages from the user.
    pub message: bool,
    pub conversations: bool,
    /// What a subagent runs on and has used can be read.
    pub facts: bool,
    /// A subagent takes another model or reasoning effort from the user.
    pub select_model: bool,
    pub schedules: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkSummary {
    pub revision: u64,
    pub available: bool,
    pub capabilities: WorkCapabilities,
    pub counts: WorkCounts,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityWord {
    Waiting,
    Thinking,
    Responding,
    Reading,
    Searching,
    Fetching,
    Editing,
    Running,
    Working,
}

impl ActivityWord {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "waiting" => Some(Self::Waiting),
            "thinking" => Some(Self::Thinking),
            "responding" => Some(Self::Responding),
            "reading" => Some(Self::Reading),
            "searching" => Some(Self::Searching),
            "fetching" => Some(Self::Fetching),
            "editing" => Some(Self::Editing),
            "running" => Some(Self::Running),
            "working" => Some(Self::Working),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Waiting => "Waiting",
            Self::Thinking => "Thinking",
            Self::Responding => "Responding",
            Self::Reading => "Reading",
            Self::Searching => "Searching",
            Self::Fetching => "Fetching",
            Self::Editing => "Editing",
            Self::Running => "Running",
            Self::Working => "Working",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activity {
    pub word: ActivityWord,
    pub title: Option<String>,
}

impl Activity {
    fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            word: ActivityWord::parse(value["word"].as_str()?)?,
            title: nonempty(&value["title"]),
        })
    }

    /// `Reading src/auth.rs`.
    pub fn line(&self) -> String {
        let word = self.word.label();
        match self.title.as_deref().map(super::flat) {
            Some(title) if !title.is_empty() => format!("{word} {title}"),
            _ => word.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub provider: String,
    pub model: String,
    pub reasoning_effort: Option<String>,
}

impl Route {
    /// The model as named in the panel and above the prompt.
    pub fn described(&self) -> String {
        match &self.reasoning_effort {
            Some(effort) => format!("{} · {effort}", self.label()),
            None => self.label(),
        }
    }

    pub fn label(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    pub settled_ms: u64,
    pub active_since: Option<u64>,
    pub active_through: Option<u64>,
}

impl Timing {
    /// Harness's own active-turn clock. The open interval advances only while
    /// the child is genuinely running; otherwise it freezes at `through`.
    pub fn active_ms(self, busy: bool, now_ms: u64) -> u64 {
        let Some(since) = self.active_since else {
            return self.settled_ms;
        };
        let through = self.active_through.unwrap_or(since);
        let bound = if busy { through.max(now_ms) } else { through };
        self.settled_ms.saturating_add(bound.saturating_sub(since))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobState {
    Running,
    Stopping,
    Completed,
    Killed,
    Failed,
}

impl JobState {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "running" => Some(Self::Running),
            "stopping" => Some(Self::Stopping),
            "completed" => Some(Self::Completed),
            "killed" => Some(Self::Killed),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Completed => "completed",
            Self::Killed => "stopped",
            Self::Failed => "failed",
        }
    }

    pub fn settled(self) -> bool {
        !matches!(self, Self::Running | Self::Stopping)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ownership {
    ThisSession,
    Unowned,
}

impl Ownership {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "this-session" => Some(Self::ThisSession),
            "unowned" => Some(Self::Unowned),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ThisSession => "this session",
            Self::Unowned => "no session",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentItem {
    /// Durable child session id for a local run, or execution id for external.
    pub id: String,
    /// Lifecycle epoch identity; the stable selection key.
    pub run_id: String,
    /// Subagent backend (spawn, codex, ...), not the model route.
    pub backend: String,
    pub label: Option<String>,
    pub local: bool,
    pub started_at_ms: u64,
    pub activity: Option<Activity>,
    pub busy: bool,
    pub interruptible: bool,
    // Detail-only facts. Absent is capability absence, never a zero.
    pub route: Option<Route>,
    /// What it was told first.
    pub task: Option<String>,
    pub tokens: Option<u64>,
    pub timing: Option<Timing>,
    pub output_tail: Option<String>,
}

impl SubagentItem {
    pub fn key(&self) -> WorkKey {
        WorkKey::subagent(&self.run_id)
    }

    pub fn name(&self) -> &str {
        self.label
            .as_deref()
            .filter(|label| !label.is_empty())
            .unwrap_or(&self.backend)
    }
}

/// How a subagent's last run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Completed,
    Stopped,
    Failed,
}

impl Outcome {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "completed" => Some(Self::Completed),
            "stopped" => Some(Self::Stopped),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
        }
    }
}

/// A run that ended while this session was watched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    pub run_id: String,
    pub outcome: Outcome,
    pub started_at_ms: u64,
    pub ended_at_ms: u64,
    pub task: Option<String>,
    /// Its last reply.
    pub result: Option<String>,
}

/// A subagent whose conversation is stored, but which has no open run in this
/// session: it finished, or another subagent started it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OtherSubagent {
    pub id: String,
    pub label: Option<String>,
    /// Edges from the watched session; 1 is a direct child.
    pub depth: u64,
    pub running: bool,
    /// It works now, rather than waits for what it started.
    pub busy: bool,
    pub activity: Option<Activity>,
    /// When its run began, while it runs.
    pub started_at_ms: Option<u64>,
    /// Who started it: the watched session or another subagent.
    pub parent_id: Option<String>,
    /// The workflow it was an agent of.
    pub workflow_id: Option<String>,
    pub ended: Option<Ended>,
}

impl OtherSubagent {
    pub fn key(&self) -> WorkKey {
        WorkKey::other_subagent(&self.id)
    }

    pub fn name(&self) -> &str {
        self.label.as_deref().unwrap_or("subagent")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkflowState {
    Running,
    Completed,
    Cancelled,
    Error,
}

impl WorkflowState {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "running" => Some(Self::Running),
            "completed" => Some(Self::Completed),
            "cancelled" => Some(Self::Cancelled),
            "error" => Some(Self::Error),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Error => "failed",
        }
    }

    pub fn settled(self) -> bool {
        self != Self::Running
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberOutcome {
    Completed,
    Failed,
    Cancelled,
}

impl MemberOutcome {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowMember {
    pub seq: u64,
    pub label: String,
    /// Absent and `Some("")` are different groups: the record omits the field
    /// for an unphased call, while an empty title is a phase named that way.
    pub phase: Option<String>,
    pub child_id: String,
    pub outcome: Option<MemberOutcome>,
    /// Live child joined by published `childId`; only for an unsettled member.
    pub subagent: Option<SubagentItem>,
}

impl WorkflowMember {
    /// Run-scoped identity, matching the wire contract. Sequence numbers are
    /// only unique inside one run.
    pub fn key(&self, workflow_id: &str) -> String {
        format!("member:{workflow_id}:{}", self.seq)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowItem {
    pub id: String,
    pub label: String,
    pub started_at_ms: u64,
    pub state: WorkflowState,
    pub phase: Option<String>,
    pub log: Option<String>,
    pub members_started: usize,
    pub members_active: usize,
    pub members_executing: usize,
    pub agents_started: Option<usize>,
    pub ended_at_ms: Option<u64>,
    /// It runs in the background, so it can be cancelled on its own.
    pub stoppable: bool,
    pub description: Option<String>,
    /// In a snapshot the active ones and the newest finished ones.
    pub members: Vec<WorkflowMember>,
}

impl WorkflowItem {
    pub fn key(&self) -> WorkKey {
        WorkKey::workflow(&self.id)
    }

    pub fn started_label(&self) -> String {
        if let Some(started) = self.agents_started {
            format!(
                "{started} {}",
                if started == 1 { "agent" } else { "agents" }
            )
        } else {
            let started = self.members_started.max(self.members.len());
            format!(
                "{started} {}",
                if started == 1 { "agent" } else { "agents" }
            )
        }
    }

    pub fn progress_label(&self) -> String {
        if self.state.settled() {
            return self.started_label();
        }
        let active = self.members_active;
        let started = self
            .agents_started
            .unwrap_or(self.members_started.max(self.members.len()));
        format!("{active} active · {started} started")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobItem {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub state: JobState,
    pub started_at_ms: u64,
    pub progress: Option<String>,
    pub detail: Option<String>,
    pub ownership: Ownership,
    pub ended_at_ms: Option<u64>,
    pub exit_code: Option<i64>,
}

impl JobItem {
    pub fn key(&self) -> WorkKey {
        WorkKey::job(&self.id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkSnapshot {
    pub revision: u64,
    /// Bridge wall clock at which the snapshot was cut.
    pub now_ms: u64,
    pub available: bool,
    pub capabilities: WorkCapabilities,
    /// The bridge's authoritative counts; subagents already excludes children
    /// presented by an owned workflow.
    pub counts: WorkCounts,
    pub workflows: Vec<WorkflowItem>,
    /// Loose active epochs only; never workflow members.
    pub subagents: Vec<SubagentItem>,
    pub jobs: Vec<JobItem>,
    /// Every schedule Harness knows that has not ended; `counts` has only this
    /// session's.
    pub schedules: Vec<ScheduleItem>,
    /// Not counted, like everything finished: `counts` is active work only.
    pub others: Vec<OtherSubagent>,
    /// Newest first.
    pub ended_workflows: Vec<WorkflowItem>,
    /// Newest first.
    pub finished_jobs: Vec<JobItem>,
    /// Subagents running, and how many may run at once.
    pub slots: Option<(u64, u64)>,
}

impl WorkSnapshot {
    pub fn is_empty(&self) -> bool {
        self.workflows.is_empty()
            && self.subagents.is_empty()
            && self.jobs.is_empty()
            && self.schedules.is_empty()
            && self.others.is_empty()
            && self.ended_workflows.is_empty()
            && self.finished_jobs.is_empty()
    }

    pub fn summary(&self) -> WorkSummary {
        WorkSummary {
            revision: self.revision,
            available: self.available,
            capabilities: self.capabilities,
            counts: self.counts,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionStatus {
    Requested,
    Unsupported,
    Failed,
    /// It was sent, but nothing confirms that Harness did it or refused.
    Uncertain,
}

impl ActionStatus {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "requested" => Some(Self::Requested),
            "unsupported" => Some(Self::Unsupported),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputChannel {
    Stdout,
    Stderr,
    Log,
}

impl OutputChannel {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "stdout" => Some(Self::Stdout),
            "stderr" => Some(Self::Stderr),
            "log" => Some(Self::Log),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputChunk {
    pub at: u64,
    pub text: String,
    pub channel: Option<OutputChannel>,
    pub gap_before: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobOutput {
    pub from: u64,
    pub next: u64,
    pub total: u64,
    /// Bytes before `from` are not represented.
    pub gap: bool,
    pub chunks: Vec<OutputChunk>,
    pub settled: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum WorkEvent {
    Watch {
        session: String,
        revision: u64,
        available: bool,
        capabilities: WorkCapabilities,
        counts: WorkCounts,
    },
    Changed {
        session: String,
        revision: u64,
        available: bool,
        capabilities: WorkCapabilities,
        counts: WorkCounts,
        activity: bool,
    },
    Snapshot {
        request_id: u64,
        session: String,
        /// `None` means the bridge confirmed the caller's revision is current.
        result: Result<Option<WorkSnapshot>, String>,
    },
    Detail {
        request_id: u64,
        session: String,
        result: Result<Option<SubagentItem>, String>,
    },
    JobOutput {
        session: String,
        job_id: String,
        output: JobOutput,
    },
    /// Acknowledgement of a demand-driven output observation. `active:false`
    /// means the bridge cannot observe this job (settled, unavailable service,
    /// or a watch switched away) and the UI must stop waiting for a stream.
    JobOutputAck {
        session: String,
        job_id: String,
        active: bool,
    },
    Conversation {
        session: String,
        child_id: String,
        update: ConversationUpdate,
    },
    /// What one subagent runs on and has used.
    Facts {
        request_id: u64,
        session: String,
        child_id: String,
        result: Result<Box<SessionInfo>, String>,
    },
    Action {
        request_id: u64,
        session: String,
        status: ActionStatus,
        message: String,
        /// The message Harness took in, as its conversation will name it.
        message_id: Option<String>,
    },
    Failed(String),
}

impl WorkEvent {
    /// A control that failed after it was sent: Harness may have done it.
    pub fn uncertain(mut self) -> Self {
        if let Self::Action { status, .. } = &mut self {
            *status = ActionStatus::Uncertain;
        }
        self
    }

    /// The attached session this event belongs to, when it names one. Bridge
    /// errors are session-agnostic and only reach an open dashboard.
    pub fn session(&self) -> Option<&str> {
        match self {
            Self::Watch { session, .. }
            | Self::Changed { session, .. }
            | Self::Snapshot { session, .. }
            | Self::Detail { session, .. }
            | Self::JobOutput { session, .. }
            | Self::JobOutputAck { session, .. }
            | Self::Conversation { session, .. }
            | Self::Facts { session, .. }
            | Self::Action { session, .. } => Some(session),
            Self::Failed(_) => None,
        }
    }

    /// The cheap footer summary a Work event carries, if any. Snapshot data is
    /// authoritative for the open dashboard, but the footer must update even
    /// while Work is closed, so a completed snapshot also refreshes it here.
    pub fn summary(&self) -> Option<WorkSummary> {
        match self {
            Self::Watch {
                revision,
                available,
                capabilities,
                counts,
                ..
            }
            | Self::Changed {
                revision,
                available,
                capabilities,
                counts,
                ..
            } => Some(WorkSummary {
                revision: *revision,
                available: *available,
                capabilities: *capabilities,
                counts: *counts,
            }),
            Self::Snapshot {
                result: Ok(Some(snapshot)),
                ..
            } => Some(snapshot.summary()),
            _ => None,
        }
    }
}

/// One request the dashboard can make through the bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkCall {
    Watch {
        active: bool,
    },
    Snapshot {
        request_id: u64,
        since: Option<u64>,
        /// Also what each running subagent has used, which costs Harness more.
        costs: bool,
        /// Workflows whose finished agents are all wanted, not only the last.
        whole_workflows: Vec<String>,
    },
    /// All that is known of one running subagent.
    Detail {
        request_id: u64,
        run_id: String,
    },
    JobOutput {
        job_id: String,
        active: bool,
    },
    /// Follow one subagent's conversation, or stop.
    Conversation {
        child_id: String,
        active: bool,
    },
    Interrupt {
        request_id: u64,
        run_id: String,
    },
    StopJob {
        request_id: u64,
        job_id: String,
    },
    StopWorkflow {
        request_id: u64,
        run_id: String,
    },
    /// The user's message to a subagent, running or finished.
    Message {
        request_id: u64,
        child_id: String,
        text: String,
    },
    /// What a subagent, running or finished, runs on and has used.
    Facts {
        request_id: u64,
        child_id: String,
        /// Also what its model offers, which Harness may have to look up.
        include_model: bool,
    },
    /// The model and reasoning effort of a subagent's next steps.
    SelectModel {
        request_id: u64,
        child_id: String,
        provider: String,
        model: String,
        effort: Option<String>,
    },
    Schedule {
        request_id: u64,
        id: String,
        action: ScheduleAction,
        /// The revision the user was looking at; Harness refuses any other.
        updated_at: Option<String>,
    },
}

impl WorkCall {
    pub fn request_id(&self) -> Option<u64> {
        match self {
            Self::Watch { .. } | Self::JobOutput { .. } | Self::Conversation { .. } => None,
            Self::Snapshot { request_id, .. }
            | Self::Detail { request_id, .. }
            | Self::Interrupt { request_id, .. }
            | Self::StopJob { request_id, .. }
            | Self::StopWorkflow { request_id, .. }
            | Self::Message { request_id, .. }
            | Self::Facts { request_id, .. }
            | Self::SelectModel { request_id, .. }
            | Self::Schedule { request_id, .. } => Some(*request_id),
        }
    }
}

/// Build the bridge method and parameters for one dashboard request. The
/// session is always supplied by the SDK adapter, never by presentation code.
pub fn call_request(call: &WorkCall, session: &str) -> (&'static str, Value) {
    match call {
        WorkCall::Watch { active } => (
            "work/watch",
            json!({"sessionId": session, "active": active}),
        ),
        WorkCall::Snapshot {
            since,
            costs,
            whole_workflows,
            ..
        } => {
            let mut params = json!({"sessionId": session});
            if *costs {
                params["costs"] = json!(true);
            }
            if !whole_workflows.is_empty() {
                params["wholeWorkflows"] = json!(whole_workflows);
            }
            if let Some(since) = since {
                params["since"] = json!(since);
            }
            ("work/snapshot", params)
        }
        WorkCall::Detail { run_id, .. } => (
            "work/detail",
            json!({"sessionId": session, "kind": "subagent", "id": run_id}),
        ),
        WorkCall::JobOutput { job_id, active } => (
            "work/job-output",
            json!({"sessionId": session, "jobId": job_id, "active": active}),
        ),
        WorkCall::Conversation { child_id, active } => (
            "work/conversation",
            json!({"sessionId": session, "childId": child_id, "active": active}),
        ),
        WorkCall::Interrupt { run_id, .. } => (
            "work/interrupt",
            json!({"sessionId": session, "runId": run_id}),
        ),
        WorkCall::StopJob { job_id, .. } => (
            "work/stop-job",
            json!({"sessionId": session, "jobId": job_id}),
        ),
        WorkCall::StopWorkflow { run_id, .. } => (
            "work/stop-workflow",
            json!({"sessionId": session, "runId": run_id}),
        ),
        WorkCall::Message { child_id, text, .. } => (
            "work/message",
            json!({
                "sessionId": session,
                "childId": child_id,
                "text": text,
                // Read at its next step instead of in its next turn.
                "delivery": "steer",
            }),
        ),
        WorkCall::Facts {
            child_id,
            include_model,
            ..
        } => (
            "work/facts",
            json!({"sessionId": session, "childId": child_id, "includeModel": include_model}),
        ),
        WorkCall::SelectModel {
            child_id,
            provider,
            model,
            effort,
            ..
        } => {
            let mut params = json!({"sessionId": session, "childId": child_id,
                "provider": provider, "model": model});
            if let Some(effort) = effort {
                params["reasoningEffort"] = json!(effort);
            }
            ("work/select-model", params)
        }
        WorkCall::Schedule {
            id,
            action,
            updated_at,
            ..
        } => (
            "work/schedule",
            json!({"sessionId": session, "id": id, "action": action.as_str(), "expectedUpdatedAt": updated_at}),
        ),
    }
}

/// Parse a bridge reply for one outstanding call. The caller has already
/// matched the JSON-RPC id; this additionally enforces the session fence.
///
/// A request the dashboard waits on (snapshot, detail, control) always gets
/// its outcome: the dashboard has no timer of its own, so a reply for another
/// session settles it as a failure instead of being dropped.
pub fn complete(
    call: WorkCall,
    result: &Value,
    error: Option<&str>,
    session: &str,
) -> Option<WorkEvent> {
    let foreign =
        error.is_none() && call.request_id().is_some() && !session_matches(result, session);
    let error = if foreign {
        Some(match call {
            WorkCall::Interrupt { .. }
            | WorkCall::StopJob { .. }
            | WorkCall::StopWorkflow { .. }
            | WorkCall::Message { .. }
            | WorkCall::SelectModel { .. }
            | WorkCall::Schedule { .. } => {
                "Harness answered for another session; the control may already have been applied."
            }
            _ => "Harness answered for another session",
        })
    } else {
        error
    };
    match call {
        WorkCall::Watch { .. } => parse_watch(result, error, session),
        WorkCall::Snapshot { request_id, .. } => {
            if let Some(error) = error {
                return Some(WorkEvent::Snapshot {
                    request_id,
                    session: session.to_owned(),
                    result: Err(text(error)),
                });
            }
            if result["unchanged"].as_bool() == Some(true) {
                return Some(WorkEvent::Snapshot {
                    request_id,
                    session: session.to_owned(),
                    result: Ok(None),
                });
            }
            let Some(snapshot) = parse_snapshot(result) else {
                return Some(WorkEvent::Snapshot {
                    request_id,
                    session: session.to_owned(),
                    result: Err("Malformed work snapshot from Harness".into()),
                });
            };
            Some(WorkEvent::Snapshot {
                request_id,
                session: session.to_owned(),
                result: Ok(Some(snapshot)),
            })
        }
        WorkCall::Detail { request_id, .. } => {
            let result = match error {
                Some(error) => Err(text(error)),
                None if result["found"] != true => Ok(None),
                None => parse_subagent(&result["item"], true)
                    .map(Some)
                    .ok_or_else(|| "Malformed item in Harness reply".into()),
            };
            Some(WorkEvent::Detail {
                request_id,
                session: session.to_owned(),
                result,
            })
        }
        WorkCall::Facts {
            request_id,
            child_id,
            ..
        } => Some(WorkEvent::Facts {
            request_id,
            session: session.to_owned(),
            child_id,
            result: match error {
                Some(error) => Err(text(error)),
                None => Ok(Box::new(crate::sdk::session_info(result))),
            },
        }),
        WorkCall::JobOutput { job_id, .. } => {
            if let Some(error) = error {
                return Some(WorkEvent::Failed(format!(
                    "Could not observe job output: {}",
                    text(error)
                )));
            }
            if !session_matches(result, session) {
                return None;
            }
            // The stream itself arrives as `work/job-output` notifications;
            // `active` tells the UI whether any stream is actually coming.
            Some(WorkEvent::JobOutputAck {
                session: session.to_owned(),
                job_id,
                active: bool_field(&result["active"]),
            })
        }
        // The conversation itself arrives as notifications; only a failure to
        // open it is news.
        WorkCall::Conversation { child_id, active } => {
            let error = error.filter(|_| active)?;
            Some(WorkEvent::Conversation {
                session: session.to_owned(),
                child_id,
                update: ConversationUpdate::Failed(text(error)),
            })
        }
        WorkCall::Interrupt { request_id, .. }
        | WorkCall::StopJob { request_id, .. }
        | WorkCall::StopWorkflow { request_id, .. }
        | WorkCall::Message { request_id, .. }
        | WorkCall::SelectModel { request_id, .. }
        | WorkCall::Schedule { request_id, .. } => {
            let event = parse_action(request_id, result, error, session)?;
            Some(if foreign { event.uncertain() } else { event })
        }
    }
}

/// Parse a plugin-initiated notification. Foreign-session frames are ignored.
pub fn notification(method: &str, params: &Value, session: &str) -> Option<WorkEvent> {
    match method {
        "work/changed" => parse_changed(params, session),
        "work/job-output" => parse_job_output_notification(params, session),
        _ if session_matches(params, session) => Some(WorkEvent::Conversation {
            session: session.to_owned(),
            child_id: id_field(params, "childId")?,
            update: ConversationUpdate::parse(method, params)?,
        }),
        _ => None,
    }
}

fn parse_watch(result: &Value, error: Option<&str>, session: &str) -> Option<WorkEvent> {
    if let Some(error) = error {
        return Some(WorkEvent::Failed(format!(
            "Work bridge unavailable: {}",
            text(error)
        )));
    }
    if !session_matches(result, session) {
        return None;
    }
    Some(WorkEvent::Watch {
        session: session.to_owned(),
        revision: number(&result["revision"]).unwrap_or(0),
        available: bool_field(&result["available"]),
        capabilities: capabilities(&result["capabilities"]),
        counts: WorkCounts::parse(&result["counts"]),
    })
}

fn parse_changed(params: &Value, session: &str) -> Option<WorkEvent> {
    if !session_matches(params, session) {
        return None;
    }
    Some(WorkEvent::Changed {
        session: session.to_owned(),
        revision: number(&params["revision"]).unwrap_or(0),
        available: bool_field(&params["available"]),
        capabilities: capabilities(&params["capabilities"]),
        counts: WorkCounts::parse(&params["counts"]),
        activity: params["activity"].as_bool().unwrap_or(false),
    })
}

fn parse_snapshot(value: &Value) -> Option<WorkSnapshot> {
    let revision = number(&value["revision"])?;
    let now_ms = number(&value["now"])?;
    let capabilities = capabilities(&value["capabilities"]);
    let workflows: Vec<_> = array(&value["workflows"])
        .filter_map(parse_workflow)
        .take(MAX_ITEMS)
        .collect();
    let ended_workflows = array(&value["endedWorkflows"])
        .filter_map(parse_workflow)
        .take(MAX_ITEMS)
        .collect();
    let finished_jobs = array(&value["finishedJobs"])
        .filter_map(parse_job)
        .take(MAX_ITEMS)
        .collect();
    let slots = &value["slots"];
    let slots = number(&slots["running"]).zip(number(&slots["limit"]));
    let subagents: Vec<_> = array(&value["subagents"])
        .filter_map(|item| parse_subagent(item, false))
        .take(MAX_ITEMS)
        .collect();
    let jobs: Vec<_> = array(&value["jobs"])
        .filter_map(parse_job)
        .take(MAX_ITEMS)
        .collect();
    let schedules: Vec<_> = array(&value["schedules"])
        .filter_map(ScheduleItem::parse)
        .take(MAX_ITEMS)
        .collect();
    let others = array(&value["others"])
        .filter_map(|item| {
            Some(OtherSubagent {
                id: id_field(item, "id")?,
                label: nonempty(&item["label"]),
                depth: number(&item["depth"]).unwrap_or(1),
                running: bool_field(&item["running"]),
                busy: bool_field(&item["busy"]),
                activity: Activity::parse(&item["activity"]),
                started_at_ms: number(&item["startedAt"]),
                parent_id: id_field(item, "parentId"),
                workflow_id: id_field(item, "workflowId"),
                ended: parse_ended(item),
            })
        })
        .take(MAX_ITEMS)
        .collect();
    let counts = WorkCounts {
        workflows: number(&value["counts"]["workflows"])
            .map(|value| value.min(MAX_ITEMS as u64) as usize)
            .unwrap_or(workflows.len()),
        subagents: number(&value["counts"]["subagents"])
            .map(|value| value.min(MAX_ITEMS as u64) as usize)
            .unwrap_or(subagents.len()),
        jobs: number(&value["counts"]["jobs"])
            .map(|value| value.min(MAX_ITEMS as u64) as usize)
            .unwrap_or(jobs.len()),
        schedules: count(&value["counts"]["schedules"]),
    };
    Some(WorkSnapshot {
        revision,
        now_ms,
        available: bool_field(&value["available"]),
        capabilities,
        counts,
        workflows,
        subagents,
        jobs,
        schedules,
        others,
        ended_workflows,
        finished_jobs,
        slots,
    })
}

fn parse_ended(value: &Value) -> Option<Ended> {
    Some(Ended {
        run_id: id_field(value, "runId")?,
        outcome: Outcome::parse(value["outcome"].as_str()?)?,
        started_at_ms: number(&value["startedAt"])?,
        ended_at_ms: number(&value["endedAt"])?,
        task: nonempty(&value["task"]),
        result: nonempty(&value["result"]),
    })
}

fn parse_workflow(value: &Value) -> Option<WorkflowItem> {
    let id = id_field(value, "id")?;
    let state = WorkflowState::parse(value["state"].as_str().unwrap_or("running"))?;
    let members_started = number(&value["membersStarted"])
        .map(|value| value.min(MAX_ITEMS as u64) as usize)
        .unwrap_or(0);
    let members_active = number(&value["membersActive"])
        .map(|value| value.min(MAX_ITEMS as u64) as usize)
        .unwrap_or(0);
    Some(WorkflowItem {
        id,
        label: nonempty(&value["label"]).unwrap_or_else(|| "workflow".into()),
        started_at_ms: number(&value["startedAt"]).unwrap_or(0),
        state,
        phase: text_field(&value["phase"]),
        log: text_field(&value["log"]),
        members_started,
        members_active,
        members_executing: number(&value["membersExecuting"])
            .map(|value| value.min(MAX_ITEMS as u64) as usize)
            .unwrap_or(0),
        agents_started: number(&value["agentsStarted"])
            .map(|value| value.min(MAX_ITEMS as u64) as usize),
        ended_at_ms: number(&value["endedAt"]),
        stoppable: bool_field(&value["stoppable"]),
        description: nonempty(&value["description"]),
        members: array(&value["members"])
            .filter_map(parse_member)
            .take(MAX_ITEMS)
            .collect(),
    })
}

fn parse_member(value: &Value) -> Option<WorkflowMember> {
    Some(WorkflowMember {
        seq: number(&value["seq"])?,
        label: nonempty(&value["label"]).unwrap_or_else(|| "member".into()),
        phase: text_field(&value["phase"]),
        child_id: id_field(value, "childId")?,
        outcome: value["outcome"].as_str().and_then(MemberOutcome::parse),
        subagent: parse_subagent(&value["subagent"], true),
    })
}

fn parse_subagent(value: &Value, detail: bool) -> Option<SubagentItem> {
    let run_id = id_field(value, "runId")?;
    let id = id_field(value, "id")?;
    Some(SubagentItem {
        id,
        run_id,
        backend: nonempty(&value["backend"]).unwrap_or_else(|| "subagent".into()),
        label: nonempty(&value["label"]),
        local: bool_field(&value["local"]),
        started_at_ms: number(&value["startedAt"]).unwrap_or(0),
        activity: Activity::parse(&value["activity"]),
        busy: bool_field(&value["busy"]),
        interruptible: bool_field(&value["interruptible"]),
        route: if detail {
            parse_route(&value["route"])
        } else {
            None
        },
        task: if detail {
            nonempty(&value["task"])
        } else {
            None
        },
        tokens: number(&value["tokens"]),
        timing: parse_timing(&value["timing"]),
        output_tail: if detail {
            value["outputTail"]
                .as_str()
                .map(|text| tail_chars(text, MAX_OUTPUT_TAIL))
                .filter(|text| !text.trim().is_empty())
        } else {
            None
        },
    })
}

pub(super) fn parse_route(value: &Value) -> Option<Route> {
    Some(Route {
        provider: nonempty(&value["provider"])?,
        model: nonempty(&value["model"])?,
        reasoning_effort: nonempty(&value["reasoningEffort"]),
    })
}

fn parse_timing(value: &Value) -> Option<Timing> {
    let settled_ms = number(&value["settledMs"])?;
    let active = value["active"].as_object();
    Some(Timing {
        settled_ms,
        active_since: active.and_then(|active| number(&active["since"])),
        active_through: active.and_then(|active| number(&active["through"])),
    })
}

fn parse_job(value: &Value) -> Option<JobItem> {
    Some(JobItem {
        id: id_field(value, "id")?,
        kind: nonempty(&value["kind"]).unwrap_or_else(|| "job".into()),
        label: nonempty(&value["label"]).unwrap_or_else(|| "job".into()),
        state: JobState::parse(value["state"].as_str()?)?,
        started_at_ms: number(&value["startedAt"]).unwrap_or(0),
        progress: nonempty(&value["progress"]),
        detail: nonempty(&value["detail"]),
        ended_at_ms: number(&value["endedAt"]),
        exit_code: value["exitCode"].as_i64(),
        ownership: Ownership::parse(value["ownership"].as_str().unwrap_or("unowned"))?,
    })
}

fn parse_action(
    request_id: u64,
    result: &Value,
    error: Option<&str>,
    session: &str,
) -> Option<WorkEvent> {
    if let Some(error) = error {
        return Some(WorkEvent::Action {
            request_id,
            session: session.to_owned(),
            status: ActionStatus::Failed,
            message: text(error),
            message_id: None,
        });
    }
    let Some(status) = result["status"].as_str().and_then(ActionStatus::parse) else {
        return Some(WorkEvent::Action {
            request_id,
            session: session.to_owned(),
            status: ActionStatus::Uncertain,
            message:
                "Harness returned an invalid control outcome; it may already have been applied."
                    .into(),
            message_id: None,
        });
    };
    let message = nonempty(&result["message"]).unwrap_or_else(|| match status {
        ActionStatus::Requested => "Requested.".into(),
        ActionStatus::Unsupported => "That action is not available here.".into(),
        _ => "Harness refused the request.".into(),
    });
    Some(WorkEvent::Action {
        request_id,
        session: session.to_owned(),
        status,
        message,
        message_id: id_field(result, "messageId"),
    })
}

fn parse_job_output_notification(params: &Value, session: &str) -> Option<WorkEvent> {
    if !session_matches(params, session) {
        return None;
    }
    let job_id = id_field(params, "jobId")?;
    let chunks = array(&params["chunks"])
        .filter_map(|chunk| {
            Some(OutputChunk {
                at: number(&chunk["at"])?,
                text: chunk["text"]
                    .as_str()
                    .map(|text| fragment(text, MAX_OUTPUT_FRAGMENT))
                    .unwrap_or_default(),
                channel: chunk["channel"].as_str().and_then(OutputChannel::parse),
                gap_before: bool_field(&chunk["gapBefore"]),
            })
        })
        .take(64)
        .collect();
    Some(WorkEvent::JobOutput {
        session: session.to_owned(),
        job_id,
        output: JobOutput {
            from: number(&params["from"]).unwrap_or(0),
            next: number(&params["next"]).unwrap_or(0),
            total: number(&params["total"]).unwrap_or(0),
            gap: bool_field(&params["gap"]),
            chunks,
            settled: bool_field(&params["settled"]),
        },
    })
}

fn capabilities(value: &Value) -> WorkCapabilities {
    WorkCapabilities {
        jobs: bool_field(&value["jobs"]),
        subagents: bool_field(&value["subagents"]),
        workflows: bool_field(&value["workflows"]),
        interrupt: bool_field(&value["interrupt"]),
        job_stop: bool_field(&value["jobStop"]),
        message: bool_field(&value["message"]),
        conversations: bool_field(&value["conversations"]),
        facts: bool_field(&value["facts"]),
        select_model: bool_field(&value["selectModel"]),
        schedules: bool_field(&value["schedules"]),
    }
}

fn session_matches(value: &Value, session: &str) -> bool {
    value["sessionId"].as_str() == Some(session)
}

fn array(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64()
}

fn count(value: &Value) -> usize {
    number(value)
        .map(|value| value.min(MAX_ITEMS as u64) as usize)
        .unwrap_or(0)
}

fn bool_field(value: &Value) -> bool {
    value.as_bool().unwrap_or(false)
}

fn id_field(value: &Value, key: &str) -> Option<String> {
    let id = value[key].as_str()?;
    // Rejecting an overlong identity is safer than cutting it and letting two
    // distinct rows collapse onto the same selection key.
    if id.is_empty() || id.chars().count() > 512 {
        return None;
    }
    Some(id.to_owned())
}

fn text_field(value: &Value) -> Option<String> {
    value.as_str().map(|text| fragment(text, MAX_TEXT))
}

fn nonempty(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(|text| fragment(text, MAX_TEXT))
        .filter(|text| !text.is_empty())
}

/// Bound text by characters, never by bytes: splitting a UTF-8 sequence would
/// turn valid agent output into a replacement glyph at the boundary.
fn fragment(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    text.chars().take(limit).collect()
}

/// Keep the newest characters, which is the only honest end of a streaming tail.
fn tail_chars(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_owned();
    }
    text.chars().skip(count - limit).collect()
}

fn text(error: &str) -> String {
    fragment(error, MAX_TEXT)
}

#[cfg(test)]
mod tests;
