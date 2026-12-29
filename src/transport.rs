use crate::attachments::Image;
use crate::custom_wire::{CustomCall, CustomError, CustomReply};
use crate::settings::{SettingsCall, SettingsError, SettingsReply};
use crate::work::model::{WorkCall, WorkEvent};
use std::io;
use std::time::Duration;

/// A streaming catalog read: partial rows first, then the ready payload.
#[derive(Debug, PartialEq)]
pub enum Catalog<T> {
    Partial(T),
    Ready(T),
    Failed(String),
}

/// Whether a model transition is safe to submit through.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModelChange {
    #[default]
    Stable,
    Pending,
    /// The expected route could not be confirmed for this session.
    Unconfirmed,
}

/// How a subagent ended, from the `stopReason` Harness records on its
/// settlement. Harness writers always include it; historical notices and
/// backend-specific reasons have none that dshrs can name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubagentOutcome {
    /// `completed`.
    Completed,
    /// `error`.
    Failed,
    /// `aborted`, `max-tokens` or `refusal`: ended without finishing.
    Stopped,
    Unknown,
}

impl SubagentOutcome {
    pub fn from_stop_reason(reason: Option<&str>) -> Self {
        match reason {
            Some("completed") => Self::Completed,
            Some("error") => Self::Failed,
            Some("aborted" | "max-tokens" | "refusal") => Self::Stopped,
            _ => Self::Unknown,
        }
    }
}

/// One applied hunk, as Harness reports it on a `tool/result`: the text
/// before and after, each with the same context lines. `old` is `None` for a
/// pure insertion (a created file).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDiff {
    pub path: String,
    pub old: Option<String>,
    pub new: String,
}

/// The hunks a tool result applied, bounded by the translator. `omitted`
/// counts hunks left out because they were over a size bound.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppliedDiffs {
    pub hunks: Vec<FileDiff>,
    pub omitted: usize,
}

/// One committed thought and, when Harness recorded it, how long the model
/// spent on it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Thought {
    pub text: String,
    pub elapsed: Option<Duration>,
}

impl From<String> for Thought {
    fn from(text: String) -> Self {
        Self {
            text,
            elapsed: None,
        }
    }
}

impl From<&str> for Thought {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

/// Semantic session updates; the frontend never sees wire frames.
#[derive(Debug, PartialEq)]
pub enum Update {
    /// The runtime finished initializing and accepts prompts.
    Ready,
    /// The runtime is unusable (initialization failed or the process exited).
    Disconnected(String),
    /// Harness acknowledged the submitted prompt.
    Accepted,
    /// Harness refused the submission; the draft is kept.
    Rejected(String),
    /// Transport could not establish delivery. Do not silently retry or clear the draft.
    SubmissionUncertain(String),
    /// Harness has not acknowledged a prompt or native command. The request is
    /// still latched, so a later authoritative reply may resolve it.
    AdmissionUncertain(String),
    /// A native Harness command (such as `/compact`) completed.
    CommandDone {
        text: String,
        error: bool,
    },
    /// Harness's prompt inbox changed: `removed` entries at `start` were
    /// consumed by a turn and `inserted` were queued in their place. When
    /// `canceled`, the removed entries were withdrawn, never sent to a turn.
    Inbox {
        start: usize,
        removed: usize,
        inserted: Vec<Queued>,
        canceled: bool,
    },
    /// A user message Harness inserted into the next-step inbox (a steer).
    /// `key` is the transport's transient identity for this inbox entry; `id`
    /// is Harness's durable message id when the event carried one; `before`
    /// names the next already-presented user entry that follows it in Harness
    /// next-step order (prepends and middle inserts included), or `None` at the
    /// end. Admission receipt is a separate `Accepted` update and may arrive
    /// before or after this event.
    SteerInserted {
        key: u64,
        id: Option<String>,
        text: String,
        before: Option<u64>,
    },
    /// A pending next-step entry was withdrawn or replaced (a durable
    /// `agent/inbox/spliced` with `outcome: "canceled"`). It never ran.
    SteerCanceled {
        key: u64,
    },
    /// Harness claimed a pending next-step entry for a step. This is not
    /// consumption: the claim splice is identity-free and a pre-step hook may
    /// still rewrite or reject the batch. Presentation keeps the row, labelled
    /// claimed, without committing submitted text to the transcript.
    SteerClaimed {
        key: u64,
    },
    /// Harness's durable authoritative `user/message` confirmed a claimed (or
    /// missed-claim pending) steer. `text` is the message content Harness
    /// actually entered into the conversation, including any hook rewrite;
    /// presentation moves exactly this content into transcript chronology once.
    SteerConfirmed {
        key: u64,
        text: String,
    },
    /// A claimed steer ended without a matching authoritative `user/message`
    /// (pre-step rejection, or the batch was rewritten away/ended unconfirmed).
    /// Presentation removes the row without a transcript copy and restores any
    /// recoverable local draft.
    SteerUnconfirmed {
        key: u64,
        reason: String,
    },
    /// The positional next-step inbox exceeded its bound or sent malformed
    /// splice coordinates. Pending presentation is cleared and next-step
    /// tracking is reset until a session reset or history replay rebuilds it.
    SteerSyncLost(String),
    TurnStarted,
    /// A turn ended; `problem` explains anything other than normal completion.
    TurnEnded {
        problem: Option<String>,
    },
    /// Committed assistant text.
    Reply(String),
    /// Committed model reasoning.
    Reasoning(Thought),
    ToolCall {
        id: String,
        name: String,
        arguments: String,
    },
    ToolResult {
        id: String,
        output: String,
        error: bool,
        /// The change a successful file-mutating call applied, when Harness
        /// reported valid hunks in the result's `meta`. Presentation only.
        diffs: Option<AppliedDiffs>,
    },
    /// How long the call that just finished ran by Harness's own record,
    /// without the time it waited for an approval.
    ToolTook {
        id: String,
        elapsed: Duration,
    },
    Usage {
        input: u64,
        output: u64,
        /// Prompt-side tokens the provider reported for this call: uncached
        /// input plus cache reads and writes. `None` when the usage object
        /// named none of those fields; `Some(0)` when it named only zeros.
        prompt_tokens: Option<u64>,
        /// The `provider/model` route carried by the producing assistant
        /// message, when Harness reports it.
        route: Option<String>,
    },
    Running(bool),
    Title(String),
    Model(String),
    /// The route and effort Harness reported without a user switch: a reopened
    /// session's restored route read once it was ready, or the retained /model
    /// choice reapplied to a fresh session. A correction of the display, not a
    /// live switch.
    RouteCorrected {
        route: String,
        effort: Option<String>,
    },
    ModelChange(ModelChange),
    PermissionInvalidated,
    Permissions {
        request_id: u64,
        result: Result<PermissionList, String>,
    },
    /// The requested preset mutation settled successfully; effective status follows.
    PermissionApplied,
    /// Harness refused the preset mutation without an effective change.
    PermissionRejected(String),
    /// Delivery of the preset mutation could not be confirmed.
    PermissionUncertain(String),
    PlanMode(bool),
    Todos(Vec<Todo>),
    /// Something worth a line in the transcript that has no richer form.
    Notice(String),
    /// Harness started a subagent, reported once per child, with whitespace
    /// folded. `title` is its label or, without one, its name.
    SubagentStarted {
        child: String,
        title: String,
        model: Option<String>,
    },
    /// The model an announced subagent runs on, when it was not known yet.
    SubagentModel {
        child: String,
        model: String,
    },
    /// A subagent settled: Harness's own summary and recorded outcome.
    SubagentSettled {
        summary: String,
        outcome: SubagentOutcome,
    },
    /// The user's shell command `run` changed.
    Shell {
        run: u64,
        state: crate::shell::State,
    },
    /// A finished shell command from the session log, not shown here yet.
    ShellRecorded {
        run: u64,
        command: String,
        state: crate::shell::State,
    },
    /// Harness asks permission before a guarded operation.
    Approval(Approval),
    /// A live approval no longer accepts input.
    ApprovalSettled {
        ticket: u64,
    },
    /// Harness (a tool such as plan review) asks the user to choose.
    Questions(Questions),
    /// Harness withdrew an unanswered question.
    QuestionsWithdrawn {
        request: String,
    },
    /// A resume is in flight; no prompts may be sent until it settles.
    Resuming,
    /// Another active writer owns the requested session. Retry only on user action.
    ResumeConflict {
        session: String,
        message: String,
        startup: bool,
    },
    /// No session was attached during startup; a retry or explicit /new is required.
    StartupResumeFailed(String),
    /// An in-app resume was refused before its request was queued; the previous
    /// attachment and staged switch stay, and a search hit must be picked again.
    ResumeRejected(String),
    /// An in-app resume failed after reaching the transport and left the
    /// previous attachment active.
    ResumeFailed(String),
    /// A `/new` transition was refused before attaching; the previous session
    /// and staged switch stay.
    NewSessionRejected(String),
    /// The frontend now follows `session`; `resumed` when it was reopened.
    SessionChanged {
        session: String,
        resumed: bool,
    },
    /// Harness changed the session's working directory.
    Cwd(String),
    /// A directory change was refused; the cached cwd must stay unchanged.
    CwdFailed(String),
    /// A control request failed; the message is for the transcript.
    Failed(String),
    /// A plugin's command may still run: stopping it failed.
    CommandNotStopped(String),
    /// A plugin's command was stopped before it was sent.
    CommandWithdrawn,
    /// The turn may not have been interrupted; the user may ask again.
    InterruptFailed(String),
    /// Provisional live model output; replaced by committed messages.
    Stream(Stream),
    /// A live `/work` projection, detail read, output push, or action result.
    Work(WorkEvent),
    /// A file Harness stored for the next prompt (`/attach`).
    Attached(crate::attachments::Image),
    /// Projections and model metadata of the current session.
    SessionInfo {
        request_id: u64,
        result: Result<Box<SessionInfo>, String>,
    },
    /// A complete persisted-session listing, newest first, or its failure,
    /// for `/sessions`.
    Sessions(Result<SessionCatalog, String>),
    /// Exact titles for rows the sessions picker asked to hydrate lazily.
    SessionTitles {
        request_id: u64,
        result: Result<Vec<SessionTitle>, String>,
    },
    /// Skills the user may invoke with `/name`.
    Skills(Vec<(String, String)>),
    /// The reasoning effort recorded with the latest model selection.
    Effort(Option<String>),
    /// A profile-scoped directory read for `/providers`.
    Providers {
        request_id: u64,
        result: Result<Vec<ProviderRow>, ProviderReadError>,
    },
    /// A custom-provider editor reply for the request with this id.
    Custom {
        request_id: u64,
        result: Result<CustomReply, CustomError>,
    },
    /// A reviewed Harness settings read or write reply for this request.
    Settings {
        request_id: u64,
        result: Result<SettingsReply, SettingsError>,
    },
    /// Models of every active route, for `/model`.
    Models(Catalog<Vec<ProviderModels>>),
    /// A provider action finished; the message is for the transcript.
    ActionDone(String),
    /// A sign-in flow reports progress (a page to open, a code to enter).
    AuthNotice {
        attempt: u64,
        message: String,
        url: Option<String>,
        code: Option<String>,
    },
    /// A sign-in flow needs an answer.
    AuthPrompt(AuthPrompt),
    AuthPromptWithdrawn {
        attempt: u64,
        prompt: u64,
    },
    /// A profile-scoped sign-in attempt ended.
    SignInDone {
        attempt: u64,
        result: Result<SignInOutcome, String>,
    },
    /// Sending an answer or requesting cancellation failed.
    SignInControlFailed {
        attempt: u64,
        cancel: bool,
        message: String,
    },
    /// Whether the interrupt/history bridge plugin is connected.
    Bridge(bool),
    /// dshrs runs without the bridge plugin, or it has not connected in time.
    NoBridge,
    /// Replay of earlier session events begins; updates until `HistoryEnd`
    /// describe the past, not live activity.
    HistoryStart,
    HistoryEnd {
        complete: bool,
        oldest_seq: Option<u64>,
    },
    OlderHistory {
        request_id: u64,
        read: HistoryRead,
        result: Result<HistoryPage, String>,
    },
    SessionSearch {
        request_id: u64,
        query: String,
        cursor: Option<String>,
        result: Result<SearchPage, String>,
    },
    Turns {
        request_id: u64,
        before_turn: Option<u64>,
        result: Result<TurnPage, String>,
    },
    TurnChanges {
        request_id: u64,
        seq: u64,
        result: Result<Option<TurnChanges>, String>,
    },
    TurnDiff {
        request_id: u64,
        seq: u64,
        index: usize,
        result: Result<Option<TurnDiff>, String>,
    },
    /// Recorded human input available to the composer on resume.
    HistoricalInput(String),
    /// A user action displayed in the transcript, such as a slash command or steer.
    Echo(String),
    /// Harness reports the session idle after a submission.
    Settled {
        error: Option<String>,
    },
    /// A context compaction attempt's lifecycle fact for the attached session.
    Compaction(Compaction),
    /// The outcome of one `/queue clear` request.
    QueueCleared(QueueClear),
    /// The outcome of taking queued prompts back into the composer.
    QueueRecalled(Result<QueueRecall, RecallFailure>),
    /// Candidates for the `@` file mention being typed.
    FileMatches {
        request_id: u64,
        result: Result<Vec<FileMatch>, String>,
    },
    /// Skills for the slash menu; a failure leaves the menu without them.
    SkillMatches(Result<Vec<(String, String)>, String>),
    /// Every slash command Harness plugins offer now, as `(name, description)`.
    PluginCommands(Vec<(String, String)>),
}

/// A path Harness offers for an `@` mention, relative to the session directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileMatch {
    pub path: String,
    pub directory: bool,
}

/// Prompts Harness removed from its inbox for editing, in queue order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueueRecall {
    pub texts: Vec<String>,
    /// Steers withdrawn as well; their own cancellation restores their drafts.
    pub steers: usize,
    /// User prompts left queued because they carry more than text.
    pub kept: usize,
    /// Harness stopped part-way; `texts` still holds everything it removed.
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecallFailure {
    pub reason: String,
    /// The request may have reached Harness, so prompts may be gone.
    pub uncertain: bool,
}

/// How a request to cancel the queued prompts ended. Only `Done` and
/// `Partial` are Harness's confirmation; the queue rows follow its splices.
#[derive(Clone, Debug, PartialEq)]
pub enum QueueClear {
    /// Harness removed `cleared` prompts; `missing` had left the queue first.
    Done { cleared: usize, missing: usize },
    /// Harness removed `cleared` prompts, then failed. With `cleanup`, the
    /// last counted removal stands but its upload cleanup failed.
    Partial {
        cleared: usize,
        error: String,
        cleanup: bool,
    },
    /// Harness refused the request; nothing was removed.
    Rejected(String),
    /// The request never reached Harness.
    Unsent(String),
    /// The request may have reached Harness, but no answer came.
    Unknown(String),
}

/// One fact about a Harness compaction attempt (`compaction/start` …
/// `compaction/end`), already matched to the attached session and attempt id.
#[derive(Clone, Debug, PartialEq)]
pub enum Compaction {
    /// A live attempt opened. `turn` is the owning turn of an automatic
    /// checkpoint; `None` is a standalone manual transaction between turns.
    Started { id: String, turn: Option<u64> },
    /// The attempt closed (or is known to be over). Ends never arrive for an
    /// attempt this transport did not open, and arrive at most once.
    Ended {
        id: String,
        outcome: CompactionOutcome,
    },
}

/// How an attempt ended, as far as Harness has authoritatively said.
#[derive(Clone, Debug, PartialEq)]
pub enum CompactionOutcome {
    /// A summary was recorded and the attempt closed without an error.
    Succeeded,
    /// Harness recorded the attempt as unsuccessful; concise detail.
    Failed(String),
    /// Closed without an error but without a recorded summary. Never success.
    Unconfirmed,
    /// The `/compact` command result that started the attempt reports it.
    Reported,
    /// The attempt can no longer be open (its turn ended or a newer attempt
    /// started) but Harness never closed it. Nothing is claimed.
    Abandoned,
}

/// An entry in Harness's next-turn inbox.
#[derive(Clone, Debug, PartialEq)]
pub struct Queued {
    pub text: String,
    /// Typed by the user, as opposed to context Harness injects.
    pub user: bool,
}

/// A plain string is a prompt the user typed.
impl From<&str> for Queued {
    fn from(text: &str) -> Self {
        Self {
            text: text.into(),
            user: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Todo {
    pub text: String,
    pub status: TodoStatus,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TodoStatus {
    Pending,
    Active,
    Done,
}

/// A typed credential on its way to Harness. It is never printed, and its
/// bytes are overwritten when dropped.
#[derive(Clone, PartialEq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret([redacted])")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        let mut bytes = std::mem::take(&mut self.0).into_bytes();
        bytes.fill(0);
        std::hint::black_box(&bytes);
    }
}

#[derive(Debug, PartialEq)]
pub enum ProviderReadError {
    BridgeUnavailable,
    BridgeDisconnected,
    RuntimeDisconnected,
    TimedOut,
    Request(String),
    InvalidResponse,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderRow {
    pub provider: String,
    pub display_name: String,
    /// `active` (registered), `configured` (profile without a route) or `dormant`.
    pub state: String,
    /// The route lives in its own settings path and can be added or removed.
    pub addressable: bool,
    /// The profile has a field naming a credential reference.
    pub takes_key: bool,
    pub key_ref: Option<String>,
    pub key_configured: Option<bool>,
    /// Other providers that read the same key, or the one this would be given.
    pub key_shared_with: Vec<String>,
    pub env_auth: Vec<String>,
    pub sign_in: Option<SignIn>,
    pub base_url: Option<String>,
    /// Hand-declared by the person, outside the adapter's catalog.
    pub custom: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SignIn {
    pub key: String,
    pub label: String,
    /// Method ids and labels.
    pub methods: Vec<(String, String)>,
    pub signed_in: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderModels {
    pub provider: String,
    /// Model ids and display names.
    pub models: Vec<(String, String)>,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SignInOutcome {
    Authorized,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AuthPrompt {
    pub attempt: u64,
    pub prompt: u64,
    /// `text`, `secret` or `select`.
    pub kind: String,
    pub message: String,
    pub placeholder: Option<String>,
    /// Option ids and labels for `select`.
    pub options: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionInfo {
    pub title: Option<String>,
    pub route: Option<String>,
    pub effort: Option<String>,
    pub cwd: Option<String>,
    pub permission: Option<String>,
    /// Capacity from the newest recorded request context, if known.
    pub context_window: Option<u64>,
    /// What the model of the last request holds, also when another is selected
    /// now; only known of subagents.
    pub request_window: Option<u64>,
    /// Capacity advertised by the currently selected model; a separate observation.
    pub model_window: Option<u64>,
    /// Effort ids, names and descriptions the current route accepts.
    pub efforts: Vec<(String, String, String)>,
    /// Whether the model metadata itself was resolved; absent metadata means
    /// the lookup failed, not that the model lacks reasoning.
    pub model_resolved: bool,
    pub default_effort: Option<String>,
    /// Current whole todo list; absent when the projection is unavailable.
    pub todos: Option<Vec<Todo>>,
    /// Durable disjoint buckets; absent when the profile does not expose usage.
    pub usage: Option<SessionUsage>,
    /// Harness estimate for the next request, not cumulative session input.
    pub projected: Option<u64>,
    /// Last provider-reported prompt sample, not a current occupancy estimate.
    pub measured: Option<u64>,
    pub system_tokens: Option<u64>,
    pub tools_tokens: Option<u64>,
    pub message_tokens: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionUsage {
    pub uncached_input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
}

impl SessionUsage {
    pub fn input(self) -> u64 {
        self.uncached_input
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionEntry {
    pub id: String,
    pub title: Option<String>,
    /// Bridge-derived last-opened timestamp in Unix milliseconds, used for
    /// row age and ordering. The bridge computes `openedAt` as the latest of
    /// session creation, its own process `session/created` time and this
    /// frontend's attachment time; it is not durable last-activity time.
    /// Content-search hits show snippets rather than an age, so they fill this
    /// field with `createdAt` only to match the shared row shape.
    pub opened_ms: u64,
    pub cwd: Option<String>,
    pub live: bool,
    pub delegated: bool,
    pub title_unavailable: bool,
    /// Whether this row's title state is settled: a title or hint was present,
    /// or an exact lookup has completed. `false` means the picker may request
    /// the exact title lazily, even while it shows a cached one; it is local
    /// presentation state, not wire input.
    pub title_loaded: bool,
    pub resume_id: Option<String>,
}

/// Presentation caps for one `/sessions` listing. The bridge requests these
/// defaults; the frontend also enforces them across cached/partial merges so
/// a refresh can never grow the displayed window past Harness's answer.
pub const SESSION_ROOT_LIMIT: usize = 200;
pub const DELEGATED_SESSION_LIMIT: usize = 200;

/// One `/sessions` listing: the displayed rows (last-active-descending, at
/// most 200 roots plus 200 delegated rows for displayed roots) and the
/// true totals behind the caps, so the picker can say what it truncated.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionCatalog {
    pub entries: Vec<SessionEntry>,
    pub root_total: usize,
    pub delegated_total: usize,
}

/// One exact title lookup answer for a requested session row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionTitle {
    pub id: String,
    pub title: Option<String>,
    pub unavailable: bool,
}

impl SessionCatalog {
    pub fn shown_roots(&self) -> usize {
        self.entries.iter().filter(|entry| !entry.delegated).count()
    }

    pub fn shown_delegated(&self) -> usize {
        self.entries.iter().filter(|entry| entry.delegated).count()
    }

    pub fn roots_truncated(&self) -> bool {
        self.root_total > self.shown_roots()
    }

    pub fn delegated_truncated(&self) -> bool {
        self.delegated_total > self.shown_delegated()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryRead {
    pub before_seq: u64,
    pub limit: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HistoryPage {
    pub cursor: Option<u64>,
    pub has_more: bool,
    /// Exclusive end of the observed log, not the end of this page.
    pub log_end: u64,
    pub rows: Vec<String>,
    /// Raw log seq behind each rendered row, parallel to `rows`. Lets the
    /// pager tell whether a searched event is actually displayed (rows
    /// are filtered by event type, page bounds follow the raw log).
    pub seqs: Vec<u64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    pub session: SessionEntry,
    pub seq: u64,
    pub snippet: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnPage {
    pub turns: Vec<TurnEntry>,
    pub has_more: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TurnEntry {
    pub turn: u64,
    pub seq: u64,
    pub prompt: Option<String>,
    pub response: Option<String>,
    pub changes_seq: Option<u64>,
    pub changes: Option<ChangeCounts>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChangeCounts {
    pub total: u64,
    pub added: u64,
    pub deleted: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TurnChanges {
    pub counts: ChangeCounts,
    pub files: Vec<ChangedFile>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChangedFile {
    pub display: String,
    pub added: Option<u64>,
    pub deleted: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TurnDiff {
    pub lines: Vec<String>,
}

/// Live Harness metadata, not a frontend preset registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionPreset {
    pub value: String,
    pub name: String,
    pub description: Option<String>,
    pub sandbox: String,
    pub approval: String,
}

#[derive(Debug, PartialEq)]
pub struct PermissionList {
    pub revision: String,
    pub current: String,
    pub options: Vec<PermissionPreset>,
}

/// The exact Harness bundle checked by a direct preflight or shown in the picker.
#[derive(Clone, Debug, PartialEq)]
pub struct PermissionSelection {
    pub revision: String,
    pub value: String,
    pub sandbox: String,
    pub approval: String,
}

/// Operations served by the bridge.
#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Providers {
        request_id: u64,
    },
    SetKey {
        provider: String,
        key: Secret,
        shared_with: Vec<String>,
    },
    ClearKey {
        provider: String,
        shared_with: Vec<String>,
    },
    Activate {
        provider: String,
    },
    Deactivate {
        provider: String,
    },
    Forget {
        key: String,
    },
    SignIn {
        attempt: u64,
        key: String,
        method: Option<String>,
    },
    Answer {
        attempt: u64,
        prompt: u64,
        value: String,
    },
    CancelSignIn {
        attempt: u64,
    },
    Models,
    SelectModel {
        route: String,
        effort: Option<String>,
    },
    SessionInfo {
        request_id: u64,
        include_model: bool,
    },
    /// Exact titles for unloaded rows the sessions picker is showing.
    SessionTitles {
        request_id: u64,
        ids: Vec<String>,
    },
    Permissions {
        request_id: u64,
    },
    PermissionStatus {
        request_id: u64,
    },
    ApplyPermission(PermissionSelection),
    Sessions,
    OlderHistory {
        request_id: u64,
        read: HistoryRead,
    },
    SessionSearch {
        request_id: u64,
        query: String,
        cursor: Option<String>,
    },
    Turns {
        request_id: u64,
        before_turn: Option<u64>,
    },
    TurnChanges {
        request_id: u64,
        seq: u64,
    },
    TurnDiff {
        request_id: u64,
        seq: u64,
        index: usize,
    },
    Skills,
    /// Stores a file through Harness for the next prompt.
    AttachFile {
        path: String,
    },
    /// Retires pending file staging requests without changing Harness storage.
    DetachFiles,
    /// Joins the running turn with text (`agent.steer`).
    Steer {
        text: String,
    },
    /// Runs a command the user typed; `Update::Shell` reports it.
    RunShell {
        run: u64,
        command: String,
    },
    StopShell {
        run: u64,
    },
    /// Runs a plugin's slash command without asking the model. It is answered
    /// like a submission: `Accepted` and `CommandDone`, or `Rejected`.
    RunCommand {
        line: String,
    },
    StopCommand,
    /// Withdraws the user prompts queued for later turns (`/queue clear`).
    ClearQueue,
    /// Takes queued text prompts, and the named pending steers, back for editing.
    RecallQueue {
        steers: Vec<String>,
    },
    /// Lists files for the `@` mention being typed.
    CompleteFiles {
        request_id: u64,
        query: String,
    },
    /// Lists skills for the slash menu, without opening `/skills`.
    CompleteSkills,
    /// Stops the open standalone compaction `id` (a manual `/compact`)
    /// through the bridge; a no-op once it has ended. Never stops a turn.
    CancelCompaction {
        id: String,
    },
    /// A `/work` read or human control through the bridge.
    Work(WorkCall),
    /// Block (or unblock) prompt admission because a custom-provider write
    /// may remove the selected model. Sent before that write.
    FenceModel {
        armed: bool,
    },
    /// A custom-provider editor operation; replies carry the same id.
    Custom {
        request_id: u64,
        call: CustomCall,
    },
    /// A reviewed Harness settings read or write; replies carry the same id.
    Settings {
        request_id: u64,
        call: SettingsCall,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stream {
    Start,
    Text(String),
    Reasoning(String),
    /// Tool-call arguments are streaming for the call at `index` of the
    /// attempt: its name once known and the argument bytes so far. Sizes
    /// only; the arguments themselves arrive with the committed call.
    Tool {
        index: u64,
        name: Option<String>,
        bytes: u64,
    },
    /// The preview ends: retired by a durable event at or after its start,
    /// abandoned, or reset. Says nothing about which commit, if any, it
    /// became.
    Clear,
    /// The bridge confirmed that the current (or just retired) attempt was
    /// committed as the `assistant/message` at this sequence. The only
    /// attribution of a preview to a commit: retiring a preview by sequence
    /// does not prove ownership, since a superseding message also retires it.
    Owned(u64),
    /// The updates that follow at once come from the `assistant/message` at
    /// this sequence.
    Commit(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Approval {
    pub ticket: u64,
    pub tool: String,
    pub call: Option<String>,
    pub reason: Option<String>,
    /// Set when a descendant session (such as a subagent) asks.
    pub child_session: Option<String>,
    /// The descendant call's arguments, carried by the SDK because child
    /// calls are not in the root transcript. `None` for root approvals and
    /// when the child's arguments are unavailable or were evicted.
    pub arguments: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Questions {
    pub ticket: u64,
    pub request: String,
    pub items: Vec<Question>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub id: String,
    pub header: Option<String>,
    pub question: String,
    pub detail: Option<String>,
    /// Labels with optional descriptions.
    pub options: Vec<(String, Option<String>)>,
    pub multi: bool,
    /// Harness's `intent.kind == "plan-review"` marker. This is a semantic
    /// signal, never inferred from the question text.
    pub plan_review: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    AllowOnce,
    Reject,
    Cancel,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub id: String,
    pub selected: Vec<String>,
    pub custom: Option<String>,
}

/// The user's response to an `Approval` or `Questions` ticket.
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Approval(Outcome),
    Answers(Vec<Answer>),
    Dismissed,
}

// Keep the update inline: boxing would allocate on each visible frame.
#[allow(clippy::large_enum_variant)]
pub enum Inbound {
    Update(Update),
    Empty,
    Exhausted,
}

/// One Harness session owned by the frontend.
pub trait Transport {
    /// Sends a prompt; `images` follow the text as SDK image blocks.
    fn submit(&mut self, text: &str, images: &[Image]) -> io::Result<()>;
    /// Switches to a fresh session and returns its id, or `None` when it
    /// refuses (a transition is in progress) and has reported why.
    fn new_session(&mut self) -> io::Result<Option<String>>;
    /// Reopens a persisted session; reports `SessionChanged` or `Failed`.
    fn resume(&mut self, session: &str) -> io::Result<()>;
    /// Changes the session's working directory; reports `Cwd` or `CwdFailed`.
    fn set_cwd(&mut self, path: &str) -> io::Result<()>;
    /// Runs a provider or model operation through the bridge.
    fn control(&mut self, control: Control) -> io::Result<()>;
    /// Stops the running turn without shutting Harness down.
    fn interrupt(&mut self) -> io::Result<()>;
    /// Answers a pending `Approval` or `Questions` ticket.
    fn respond(&mut self, ticket: u64, reply: Reply) -> io::Result<()>;
    /// Returns the next update without blocking. Charge each raw frame to the
    /// caller's remaining budget, which is shared by every poll in this turn.
    /// `Exhausted` means there may be work left; it is not an idle observation.
    fn poll(&mut self, remaining: &mut usize) -> io::Result<Inbound>;
    /// When `poll` next has time-based work (a replay timeout, say), so the
    /// event loop can sleep until then instead of polling on a period.
    fn deadline(&self) -> Option<std::time::Instant> {
        None
    }
}
