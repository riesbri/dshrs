mod activity;
mod agent_facts;
mod agent_list;
mod agent_view;
mod clipboard;
mod command;
mod dictation;
mod find_bar;
mod keys;
mod live;
mod paste_editor;
mod permissions;
mod plugin_commands;
mod pointer;
mod providers;
mod routing;
mod session_info;
mod sessions;
mod shell;
mod submission;
mod tool_inspector;
mod unknown_command;
mod updates;

use activity::Finished;
pub use activity::Verb;
use agent_facts::AgentChange;
pub use agent_view::AgentView;
use agent_view::Desks;
pub use keys::takes_key;
use live::{Committing, LiveLayout};
use permissions::PermissionChange;
use pointer::WordClick;
use providers::{ADD_CUSTOM_PROVIDER, AuthAttempt, ProviderRead, derived_reference};
use routing::{REASONING_FLASH, ReasoningCycle, RouteSource, effort_items, next_effort};
use session_info::{ContextSample, InfoFor, REFRESHING_CONTEXT};
use sessions::{SessionStash, SessionsFeed, SessionsPrefetch};
use submission::UncertainSubmission;
use tool_inspector::ToolInspectorKey;
use updates::display_todos;

use crate::{
    attachments::{self, Image},
    chrome_selection::ChromeSelection,
    commands::{self, Command},
    composer::{Composer, KillRing, Mention},
    composer_selection::ComposerSelection,
    display::{is_unsafe, safe_text, safe_text_owned},
    find::Find,
    interaction::Interaction,
    live::{Live, LiveKind},
    modal::{Modal, PickerKind},
    mouse::Mouse,
    paste_editor::PasteEditor,
    picker::{Item, Picker},
    prompt_history::{Browsing, Prompt, Shape},
    review_ui::{Action as ReviewAction, Review},
    select::Selection,
    steer::SteerPresentation,
    tokens::TokenDisplay,
    transcript::{Arrivals, Cell, Display, Info, RenderedContent, Thinking, Transcript, View},
    transport::{
        Control, FileMatch, ModelChange, ProviderModels, ProviderRow, Queued, Reply,
        SessionCatalog, SessionUsage, Todo,
    },
    viewport::Viewport,
    voice,
    whale::Whale,
    work::{confirm::Confirm, list::AgentList, model::WorkCall, store::WorkStore, ui::WorkUi},
};
use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

pub use crate::steer::PendingSteerState;

const MODEL_PICKER_HINT: &str = "Enter switch model · Esc close";
const HISTORY: usize = 100;
/// Newest cells a conversation keeps on screen.
const TRANSCRIPT_CELLS: usize = 512;
const TOAST: Duration = Duration::from_secs(3);
/// Shown instead of a launch path until a reopened session reports its cwd.
const CWD_UNCONFIRMED: &str = "cwd unconfirmed";

/// What the event loop must do on behalf of the frontend.
#[derive(Debug, PartialEq)]
pub enum Effect {
    Submit(String),
    Respond(u64, Reply),
    NewSession,
    Resume(String),
    Cd(String),
    /// Read the named image and pass it to `App::attached`.
    Attach(String),
    Interrupt,
    /// A provider or model operation through the bridge.
    Control(Control),
    UpdateCatalog {
        rollback: bool,
    },
    /// Put text on the clipboard (see `clipboard::Clipboard`).
    Copy(String),
    /// Open a web address in the browser.
    OpenLink(String),
    /// Edit the draft in `$VISUAL` or `$EDITOR`, then pass it to `App::edited`.
    Editor,
    /// Read the system clipboard: its image if `images`, else its text. The
    /// answer goes to one of the `App::clipboard_*` methods.
    PasteClipboard {
        images: bool,
    },
    /// Hand the terminal back to the shell until it resumes dshrs.
    Suspend,
    Quit,
}

/// What accepting a completion does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Accept {
    Command(Command),
    /// A skill or a plugin's command, submitted by its name.
    Named,
    /// The mention's completed spelling.
    File(String),
}

/// One completion offered above the composer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub accept: Accept,
    pub label: String,
    pub detail: String,
}

/// Skills for the slash menu, read once per session and directory.
#[derive(Default)]
struct SkillMenu {
    rows: Vec<(String, String)>,
    reading: bool,
    /// Whether the last read could see a live session. One before the first
    /// prompt knows only the directory, so the menu is read again after it.
    read_live: Option<bool>,
    /// Whether `rows` is Harness's answer for this session and directory.
    known: bool,
}

/// Harness's answers for the `@` mention being typed. One lookup runs at a
/// time; a newer query waits for it and then replaces it.
#[derive(Default)]
struct FileLookup {
    /// The query `files` answers.
    answered: Option<String>,
    files: Vec<FileMatch>,
    pending: Option<(u64, String)>,
    last_id: u64,
    /// Where a mention whose menu Esc closed starts.
    dismissed: Option<usize>,
    /// Where the word of a shell command that Tab is completing starts.
    shell: Option<usize>,
    /// Tab waits for the next answer.
    completing: bool,
    /// A failure is reported once, not on every key.
    warned: bool,
}

impl FileLookup {
    /// The prompt it was for is gone. Ids go on, so an answer still to come
    /// matches no later lookup.
    fn cancel(&mut self) {
        *self = Self {
            last_id: self.last_id,
            ..Self::default()
        };
    }
}

/// What the command line asked for, carried out once a session is ready.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Launch {
    /// Sent as the first prompt unless the user edits it before then.
    pub prompt: Option<String>,
    pub resume: LaunchResume,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LaunchResume {
    #[default]
    No,
    /// `--resume` without an ID.
    Pick,
    /// `--continue`: the latest session for `cwd`. `last` is the session this
    /// frontend last used there and when, in Unix milliseconds.
    Latest {
        cwd: String,
        last: Option<(String, u64)>,
    },
}

struct Launching {
    /// Composer revision of the untouched launch prompt.
    prompt: Option<u64>,
    resume: LaunchResume,
    /// `--continue` is waiting for Harness's session list.
    listing: bool,
    /// There is no bridge to wait for.
    unbridged: bool,
}

/// The spelling Harness's `@file` grammar gives a chosen path. A quoted
/// directory keeps its quote open so completion can descend. `None` for a
/// path the grammar cannot carry.
fn mention_text(file: &FileMatch, quoted: bool) -> Option<String> {
    let path = if file.directory {
        format!("{}/", file.path)
    } else {
        file.path.clone()
    };
    if path.contains(|ch: char| ch == '"' || is_unsafe(ch)) {
        return None;
    }
    Some(if !quoted && !path.contains(char::is_whitespace) {
        format!("@{path}")
    } else if file.directory {
        format!("@\"{path}")
    } else {
        format!("@\"{path}\"")
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Connection {
    Connecting,
    Resuming,
    Unattached,
    Ready,
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    Info,
    Warning,
    Error,
}

/// Transient presentation state; Harness remains the owner of the session.
pub struct App {
    pub info: Info,
    launch_cwd: String,
    launch_model: String,
    pub transcript: Transcript,
    pub whale: Whale,
    pub whale_enabled: bool,
    /// What part of the transcript is asked for and drawn.
    pub viewport: Viewport,
    /// Resolve a tool jump after the transcript has reflowed.
    pub tool_jump: Option<String>,
    /// Resolve a keyboard run jump to the run's summary row after relayout.
    pub run_jump: Option<u64>,
    /// A cell (and row offset within it) to keep at the top of the page
    /// across the next relayout: a display switch or an inline toggle while
    /// reading history must not lose the reader's place.
    pub anchor: Option<crate::transcript::Anchor>,
    /// Transcript arrivals the user has seen: updated whenever the view
    /// follows the live tail. The difference is the "new below" count.
    pub seen: Arrivals,
    /// The last click that toggled a transcript target; the second press of
    /// a double-click on it must not undo the first.
    last_toggle: Option<((u16, u16), Instant)>,
    /// Mouse drag selection over the transcript.
    pub selection: Selection,
    pub composer_selection: ComposerSelection,
    /// Mouse selection over the composer title and the footer.
    pub chrome_selection: ChromeSelection,
    /// Clickable areas, hover and dialog text selection.
    pub mouse: Mouse,
    /// A press is eligible to be a click until a drag or other input.
    click_press: Option<((u16, u16), Instant)>,
    /// Whether an active find pin owned the viewport before the current press.
    click_find_pinned: bool,
    last_word_click: Option<WordClick>,
    pub draft: Composer,
    /// The composer's text width as last drawn, for Up/Down by visual row.
    pub composer_width: usize,
    pub history: Vec<Prompt>,
    /// Entries dropped from the front of `history`: the number of its first.
    history_base: usize,
    browsing: Option<Browsing>,
    /// Prompts sent from this directory, earlier sessions' included: what a
    /// session's history starts with.
    past: Vec<Prompt>,
    /// Sent prompts to add to the prompt store.
    unsaved_prompts: Vec<Prompt>,
    /// Edited history entries by number, until a prompt is sent or cleared.
    history_edits: Vec<(usize, Composer)>,
    submitted_shape: Shape,
    pub modal: Option<Modal>,
    /// Local find over the retained transcript; presentation only.
    pub find: Option<Find>,
    /// Source key for the open tool inspector's cached rows; `None` when no
    /// tool inspector is open.
    tool_inspector: Option<ToolInspectorKey>,
    pending_session_view: Option<Modal>,
    /// Search-hit navigation awaiting its session's Ready: the target
    /// session ID and the matched event's raw seq. Survives
    /// failed/conflicted resumes (retry from the restored search view
    /// still navigates); cleared by a switch to any other session, by
    /// disconnect, and once it fires.
    pending_search_navigation: Option<(String, u64)>,
    /// Per-session composer stashes, oldest first. In memory
    /// only: quitting the frontend loses drafts, as before.
    draft_stash: Vec<(String, SessionStash)>,
    /// A switch dispatched but not yet committed: `(from, to)` session
    /// IDs, with `to` empty for `/new`. The live composer already holds
    /// the target's restored state; failure/conflict-cancel/disconnect
    /// roll it back, attach commits it.
    switch_stash: Option<(String, String)>,
    /// Whether startup detected a Herdr pane. Presentation only, read once
    /// from the existing Herdr integration and never probed while rendering.
    pub(crate) herdr_pane: bool,
    pub popup: usize,
    pub connection: Connection,
    pub model_change: ModelChange,
    /// A submission is waiting for Harness to acknowledge it.
    pub admitting: bool,
    /// A /cd is awaiting the committed path from Harness.
    pub cwd_pending: bool,
    /// Harness reports the session running.
    pub running: bool,
    /// The live compaction attempt Harness is running, by id. Manual and
    /// automatic attempts alike; replayed history never opens one.
    pub compacting: Option<String>,
    pub started: Option<Instant>,
    /// Harness's next-turn inbox, oldest first; user entries are shown.
    pub queue: Vec<Queued>,
    shell: shell::ShellQueue,
    /// Transient steering presentation: pending rows, hidden drafts, retired
    /// identity scope, synchronization status and selection row reservation.
    /// Kept out of the committed transcript until Harness confirms consumption.
    pub steers: SteerPresentation,
    turn_output: bool,
    submitted: String,
    /// The outstanding admission came from a shortcut command that owns no
    /// composer state, so acceptance must not consume a draft or history.
    shortcut_submission: bool,
    pub usage: (u64, u64),
    /// What the footer draws for cumulative output while it catches up with
    /// `usage.1`. Presentation only; usage accounting never reads it.
    token_display: TokenDisplay,
    pub title: String,
    pub permission: String,
    permission_request: u64,
    permission_change: Option<PermissionChange>,
    /// The exact slash-command draft that opened this permission control.
    /// Successful completion consumes only this text, never later edits.
    permission_origin: Option<String>,
    permission_refresh: bool,
    permission_announce: bool,
    /// The latest permission mutation failed; repeat that concisely when its
    /// authoritative status lands, in case an intervening notice replaced the
    /// immediate failure toast.
    permission_failure: bool,
    pub plan_mode: bool,
    /// How tool activity is presented (`/view`, Ctrl-O). Reasoning has its
    /// own setting below; neither changes the other.
    pub display: Display,
    /// The mode Ctrl-O returns to when it leaves Detailed.
    display_restore: Display,
    /// `/diffs`: applied edits show their diff under the call. Process-local.
    pub diffs: bool,
    /// Time each working verb was shown during the current turn.
    turn_verbs: Vec<(Verb, Duration)>,
    verb_since: Option<(Verb, Instant)>,
    /// The last turn's summary for the row above the composer, until the
    /// next turn starts or you start typing.
    pub finished: Option<Finished>,
    pub thinking: Thinking,
    /// While a turn runs, Enter steers it instead of queueing a follow-up.
    pub steer: bool,
    pub voice_mode: voice::Mode,
    voice_gate: voice::KeyGate,
    pub voice_state: voice::State,
    pub voice_level: f32,
    pub voice_partial: String,
    pub voice_error: Option<String>,
    #[cfg(feature = "voice")]
    pub voice_generation: u64,
    #[cfg(feature = "voice")]
    voice_finalized: String,
    /// Reasoning effort of the current model selection, when set.
    pub effort: Option<String>,
    /// A Shift+Tab selection whose Harness confirmation is still outstanding.
    reasoning_cycle: Option<ReasoningCycle>,
    /// The outstanding model selection only changes the effort. It settles in
    /// milliseconds, so it is not shown: only the confirmed level is.
    pub effort_change: bool,
    /// Short-lived composer tint after that confirmation.
    pub reasoning_flash: Option<Instant>,
    /// The model default advertised for the open reasoning picker's rows.
    efforts_default: Option<String>,
    /// Latest current-session context projection, if it has arrived.
    context: Option<ContextSample>,
    /// Whether the footer occupancy meter is enabled for this run.
    context_meter: bool,
    /// Monotonic request generation; only the newest context read may apply.
    context_seq: u64,
    /// A state change arrived while a context read was already in flight.
    context_refresh_after: bool,
    /// Latest confirmed cumulative token usage for the footer cache rate.
    cache: Option<SessionUsage>,
    /// Whether the footer cache rate is enabled for this run.
    cache_meter: bool,
    /// Monotonic generation shared by context and dedicated cache reads; only
    /// the newest read marked with it may update the cache sample.
    cache_seq: u64,
    /// A cache refresh arrived while a cache read was already in flight.
    cache_refresh_after: bool,
    /// The latest occupancy sample is verified for the selected route. A model
    /// change clears it until a request on that route records its own pair.
    context_verified: bool,
    /// A live turn started after the route changed; only its normal completion
    /// with assistant activity establishes that the new route's request
    /// record is current.
    context_turn_started: bool,
    /// The turn above produced assistant activity (a reply, reasoning, tool
    /// call, or any usage update) — proof it actually spent a model call.
    /// The pinned agent loop can end an empty first decision `completed`
    /// with no request at all, so completion alone never verifies.
    context_turn_saw_activity: bool,
    /// The Harness session is known to exist, so a projection read is safe.
    session_live: bool,
    /// Latest observed `todo/write` in this turn, only used by `/todos` without a bridge.
    observed_todos: Option<Vec<Todo>>,
    /// Outstanding inspection purposes; retired on session change.
    info_for: HashMap<u64, InfoFor>,
    info_request: u64,
    /// Images staged for the next prompt.
    pub staged: Vec<Image>,
    pub(crate) image_budget: attachments::ImageBudget,
    /// Per-image identities aligned with `staged`; a late acknowledgement
    /// may consume only the exact prefix it originally carried.
    staged_ids: Vec<u64>,
    next_staged_id: u64,
    /// How many staged images the outstanding submission carries.
    submitted_images: usize,
    /// The image identities captured when the current submission began.
    submitted_image_ids: Vec<u64>,
    /// Admission expired and Harness has not answered yet. Submissions are
    /// blocked until a late reply, a session switch or a disconnect.
    uncertain_submission: Option<UncertainSubmission>,
    /// A late native-command receipt is known; its result still names the
    /// original command even if the draft has changed since.
    late_command: Option<String>,
    /// A command leaves the composer when it is sent, so the command popup
    /// closes at once; Harness only replies once the command finishes. Put
    /// back if Harness refuses it or its delivery is unconfirmed.
    submission: plugin_commands::Submitted,
    plugin_commands: plugin_commands::PluginCommands,
    /// The draft, by revision and text, whose unknown `/name` the user was last
    /// asked about.
    asked_unknown: Option<(u64, String)>,
    /// Provisional output of the model call in progress; `None` between calls.
    pub live: Option<Live>,
    /// The one live render cache belongs to the presentation, so it survives
    /// a stream being replaced or committed while its rows are selected.
    pub live_rows: RenderedContent,
    /// Rows at the end of `live_rows` that are the preparing row (and its
    /// spacer), laid out afresh each time after the incremental rows.
    live_tail: usize,
    /// Running calls whose time is stopped while they wait for an approval.
    held_calls: Vec<String>,
    live_layout: Option<LiveLayout>,
    /// The user expanded the streaming thought by its `✻`.
    live_thought_expanded: bool,
    /// The bridge confirmed which commit the live stream becomes
    /// (`Stream::Owned`).
    live_owner: Option<u64>,
    /// Confirmed commits (by sequence) whose stream was expanded and ended
    /// before the commit arrived, e.g. a newer stream started first. Kept
    /// until that commit arrives or the SDK passes it (SDK events arrive in
    /// sequence order), at most `PENDING_EXPANSIONS`. Attribution is only
    /// ever by confirmed sequence, never by text, and an unconfirmed ending
    /// stays collapsed.
    expanded_commits: std::collections::VecDeque<u64>,
    /// An expanded stream was retired before its owner was confirmed; a
    /// late `Owned` may still claim the commit it names.
    retired_expanded: bool,
    /// The latest reasoning commits (`Stream::Commit`) and the thoughts each
    /// pushed, so a late confirmation finds its commit by sequence even after
    /// the SDK has moved on. At most `RECENT_COMMITS`.
    recent_commits: std::collections::VecDeque<(u64, Vec<u64>)>,
    /// The commit whose thoughts are being pushed now, and whether they
    /// open expanded. Ended by anything that is not part of that commit.
    committing: Option<Committing>,
    /// Incremented by every stream start.
    live_epoch: u64,
    /// The stream `live_rows` (and their click targets) were laid out for.
    live_rows_epoch: u64,
    /// Rows into the provisional content to keep at the top after the
    /// next layout (a streaming thought expanded where it was clicked).
    pub live_anchor: Option<usize>,
    live_source: u64,
    /// The bridge plugin is connected, so interrupt and history work.
    pub bridge: bool,
    /// Updates describe replayed history rather than live activity.
    replaying: bool,
    older_anchor: Option<u64>,
    /// Never reused by another review dialog, including one for the same session.
    review_request: u64,
    /// The last successful directory snapshot, usable for browsing even while stale.
    providers: Vec<ProviderRow>,
    provider_read: ProviderRead,
    provider_request: u64,
    /// A custom-provider write whose editor closed before Harness answered.
    custom_detached: Option<u64>,
    /// Settings writes whose modal closed before Harness answered.
    settings_detached: Vec<u64>,
    /// The selected route a custom-provider change removed (or may have):
    /// prompts wait for an explicit /model choice. Mirrors the SDK's fence.
    model_fence: Option<String>,
    /// The write that armed `model_fence` before it was sent.
    fence_write: Option<u64>,
    models: Vec<ProviderModels>,
    sessions: SessionCatalog,
    /// Whether the current catalog reflects a completed successful listing,
    /// not a partial merge or unavailable projection. The displayed rows
    /// themselves live in `sessions`.
    sessions_complete: bool,
    /// A fresh catalog request is in flight. A provisional highlight whose
    /// preferred previous root is absent from cached rows waits for this
    /// answer before Enter may open a different session.
    sessions_refreshing: bool,
    /// How the latest session listing read stands, for picker copy.
    sessions_feed: SessionsFeed,
    /// One-shot background `/sessions` prefetch, armed after the first frame
    /// and a quiet idle window.
    sessions_prefetch: SessionsPrefetch,
    /// Whether the first frame has been submitted. A background prefetch
    /// waits for it so boot and the first draw stay untouched.
    first_frame: bool,
    /// Next request id for lazily hydrated session titles.
    sessions_title_request: u64,
    /// The one in-flight exact-title batch and the row ids it covers.
    sessions_titles_pending: Option<(u64, Vec<String>)>,
    /// Previous really-attached session ID, for the next picker's initial
    /// highlight. In memory only; failed/conflicted switches never set it.
    previous_session: Option<String>,
    /// Whether `info.session` has been attached at least once.
    session_attached: bool,
    signing_in: Option<AuthAttempt>,
    /// Never reuse an attempt id, even across session changes.
    auth_sequence: u64,
    /// What Harness last said about subagents and other work.
    pub work: WorkStore,
    /// The running subagents under the prompt.
    pub agent_list: AgentList,
    /// The subagent whose conversation takes the main one's place.
    view: Option<Box<AgentView>>,
    /// Drafts and unread messages of the subagents not on screen.
    desks: Desks,
    /// A subagent's model or effort being changed, until a read shows it.
    agent_change: Option<AgentChange>,
    /// A stop asked for in the list, until Harness answers.
    stop_requested: Option<(u64, String)>,
    stop_confirm: Confirm,
    /// Harness was asked for live Work of this attachment.
    work_watched: bool,
    /// Follow-up effects raised while applying updates.
    effects: Vec<Effect>,
    /// Harness requests waiting for the user, oldest first.
    pub interactions: VecDeque<Interaction>,
    pub toast: Option<(String, Tone, Instant)>,
    quit_armed: Option<Instant>,
    /// The running turn was asked to stop and has not ended yet.
    pub stopping: bool,
    /// A first Esc on a draft; the second clears it.
    clear_armed: Option<Instant>,
    /// A prompt or a shell command's output reached Harness in this session.
    prompted: bool,
    /// The Ctrl-P panel, kept while something else is open over it.
    pub paste_editor: Option<Box<PasteEditor>>,
    /// How many have been opened, for their serials.
    paste_editors: u64,
    /// The panel whose text is in the external editor.
    editing_paste: Option<u64>,
    /// The previous key was Ctrl-P or Ctrl-N used as Up or Down.
    stepping: bool,
    /// A Ctrl-V whose clipboard is still being read.
    pasting: Option<clipboard::Pasting>,
    /// The Ctrl-C now held down copied a selection.
    copy_held: bool,
    /// Text removed by word and line kills, for Ctrl-Y and Alt-Y.
    kills: KillRing,
    /// Drafts put aside with Ctrl-S, newest last.
    stashed: Vec<Composer>,
    skills: SkillMenu,
    files: FileLookup,
    /// Queued prompts asked back from Harness, until it answers.
    recalling: Option<Vec<String>>,
    launch: Option<Launching>,
    /// Preferences the user changed that are not saved yet.
    unsaved: serde_json::Map<String, serde_json::Value>,
    #[cfg(test)]
    tool_inspector_builds: usize,
}

impl App {
    pub fn new(info: Info) -> Self {
        let mut transcript = Transcript::new(TRANSCRIPT_CELLS);
        transcript.push(Cell::Header(info.clone()));
        Self {
            launch_cwd: info.cwd.clone(),
            launch_model: info.model.clone(),
            info,
            transcript,
            whale: Whale::Hidden,
            whale_enabled: true,
            viewport: Viewport::default(),
            tool_jump: None,
            run_jump: None,
            anchor: None,
            seen: Arrivals::default(),
            last_toggle: None,
            selection: Selection::default(),
            composer_selection: ComposerSelection::default(),
            chrome_selection: ChromeSelection::default(),
            mouse: Mouse::default(),
            click_press: None,
            click_find_pinned: false,
            last_word_click: None,
            draft: Composer::default(),
            composer_width: 80,
            history: Vec::new(),
            history_base: 0,
            browsing: None,
            history_edits: Vec::new(),
            past: Vec::new(),
            unsaved_prompts: Vec::new(),
            submitted_shape: Shape::default(),
            modal: None,
            find: None,
            tool_inspector: None,
            pending_session_view: None,
            pending_search_navigation: None,
            draft_stash: Vec::new(),
            switch_stash: None,
            herdr_pane: false,
            popup: 0,
            connection: Connection::Connecting,
            model_change: ModelChange::Stable,
            admitting: false,
            cwd_pending: false,
            running: false,
            compacting: None,
            started: Some(Instant::now()),
            queue: Vec::new(),
            shell: Default::default(),
            steers: SteerPresentation::default(),
            turn_output: false,
            submitted: String::new(),
            shortcut_submission: false,
            usage: (0, 0),
            token_display: TokenDisplay::default(),
            title: String::new(),
            permission: String::new(),
            permission_request: 0,
            permission_change: None,
            permission_origin: None,
            permission_refresh: false,
            permission_announce: false,
            permission_failure: false,
            plan_mode: false,
            display: Display::default(),
            display_restore: Display::default(),
            diffs: true,
            turn_verbs: Vec::new(),
            verb_since: None,
            finished: None,
            thinking: Thinking::default(),
            steer: true,
            voice_mode: voice::Mode::Disabled,
            voice_gate: voice::KeyGate::default(),
            voice_state: voice::State::Disabled,
            voice_level: 0.0,
            voice_partial: String::new(),
            voice_error: None,
            #[cfg(feature = "voice")]
            voice_generation: 0,
            #[cfg(feature = "voice")]
            voice_finalized: String::new(),
            effort: None,
            reasoning_cycle: None,
            reasoning_flash: None,
            effort_change: false,
            efforts_default: None,
            context: None,
            context_meter: true,
            context_seq: 0,
            context_refresh_after: false,
            cache: None,
            cache_meter: true,
            cache_seq: 0,
            cache_refresh_after: false,
            context_verified: true,
            context_turn_started: false,
            context_turn_saw_activity: false,
            session_live: false,
            observed_todos: None,
            info_for: HashMap::new(),
            info_request: 0,
            staged: Vec::new(),
            image_budget: attachments::ImageBudget::default(),
            staged_ids: Vec::new(),
            next_staged_id: 0,
            submitted_images: 0,
            submitted_image_ids: Vec::new(),
            uncertain_submission: None,
            late_command: None,
            submission: Default::default(),
            plugin_commands: Default::default(),
            asked_unknown: None,
            live: None,
            live_rows: RenderedContent::default(),
            live_tail: 0,
            held_calls: Vec::new(),
            live_layout: None,
            live_thought_expanded: false,
            live_owner: None,
            expanded_commits: std::collections::VecDeque::new(),
            retired_expanded: false,
            recent_commits: std::collections::VecDeque::new(),
            committing: None,
            live_epoch: 0,
            live_rows_epoch: 0,
            live_anchor: None,
            live_source: 0,
            providers: Vec::new(),
            provider_read: ProviderRead::default(),
            provider_request: 0,
            custom_detached: None,
            settings_detached: Vec::new(),
            model_fence: None,
            fence_write: None,
            models: Vec::new(),
            sessions: SessionCatalog::default(),
            sessions_complete: false,
            sessions_refreshing: false,
            sessions_feed: SessionsFeed::default(),
            sessions_prefetch: SessionsPrefetch::default(),
            first_frame: false,
            sessions_title_request: 0,
            sessions_titles_pending: None,
            previous_session: None,
            session_attached: false,
            signing_in: None,
            auth_sequence: 0,
            work: WorkStore::default(),
            agent_list: AgentList::default(),
            view: None,
            desks: Desks::default(),
            agent_change: None,
            stop_requested: None,
            stop_confirm: Confirm::default(),
            work_watched: false,
            effects: Vec::new(),
            bridge: false,
            replaying: false,
            older_anchor: None,
            review_request: 0,
            interactions: VecDeque::new(),
            toast: None,
            quit_armed: None,
            stopping: false,
            clear_armed: None,
            prompted: false,
            paste_editor: None,
            paste_editors: 0,
            editing_paste: None,
            stepping: false,
            pasting: None,
            copy_held: false,
            kills: KillRing::default(),
            stashed: Vec::new(),
            skills: SkillMenu::default(),
            files: FileLookup::default(),
            recalling: None,
            launch: None,
            unsaved: serde_json::Map::new(),
            #[cfg(test)]
            tool_inspector_builds: 0,
        }
    }

    /// Whether a prompt or command reached Harness, so the session is worth resuming.
    pub fn prompted(&self) -> bool {
        self.prompted
    }

    /// Applies saved preferences. Values this version does not know are left
    /// at their defaults; `theme` is separate because the environment can
    /// override it.
    pub fn apply_preferences(&mut self, saved: &serde_json::Value) {
        let text = |key: &str| saved[key].as_str();
        if let Some(display) = text("view").and_then(Display::parse) {
            self.display = display;
            if display != Display::Detailed {
                self.display_restore = display;
            }
        }
        match text("thinking") {
            Some("full") => self.thinking = Thinking::Full,
            Some("hidden") => self.thinking = Thinking::Hidden,
            Some("collapsed") => self.thinking = Thinking::Collapsed,
            _ => {}
        }
        if let Some(diffs) = saved["diffs"].as_bool() {
            self.diffs = diffs;
        }
        if let Some(enabled) = saved["subagent_list"].as_bool() {
            self.agent_list.enabled = enabled;
        }
        if let Some(enabled) = saved["whale"].as_bool() {
            self.whale_enabled = enabled;
        }
        match text("enter") {
            Some("steer") => self.steer = true,
            Some("queue") => self.steer = false,
            _ => {}
        }
        if let Some(mode) = text("mouse").and_then(crate::mouse::Mode::parse) {
            self.mouse.mode = mode;
        }
        if let Some(rows @ 1..=3) = saved["scroll_rows"].as_u64() {
            self.viewport.wheel_rows = rows as u8;
        }
    }

    /// Preferences to save: only the ones the user changed, so two running
    /// frontends do not undo each other's choices.
    pub fn take_unsaved_preferences(
        &mut self,
    ) -> Option<serde_json::Map<String, serde_json::Value>> {
        (!self.unsaved.is_empty()).then(|| std::mem::take(&mut self.unsaved))
    }

    fn prefer(&mut self, key: &str, value: impl Into<serde_json::Value>) {
        self.unsaved.insert(key.into(), value.into());
    }

    /// Queues the command line's prompt and session choice.
    pub fn set_launch(&mut self, launch: Launch) {
        let prompt = launch.prompt.and_then(|prompt| {
            if self.draft.replace(&prompt) {
                Some(self.draft.revision())
            } else {
                self.notify("The prompt exceeds the composer limit", Tone::Warning);
                None
            }
        });
        if prompt.is_some() || launch.resume != LaunchResume::No {
            self.launch = Some(Launching {
                prompt,
                resume: launch.resume,
                listing: false,
                unbridged: false,
            });
        }
    }

    /// Takes the next launch step once the session can take it.
    fn advance_launch(&mut self) {
        let Some(launch) = &mut self.launch else {
            return;
        };
        match self.connection {
            Connection::Lost | Connection::Unattached => {
                self.launch = None;
                return;
            }
            Connection::Connecting | Connection::Resuming => return,
            Connection::Ready => {}
        }
        if self.replaying || self.admitting || self.modal.is_some() || !self.interactions.is_empty()
        {
            return;
        }
        if launch.resume != LaunchResume::No {
            if !self.bridge || launch.listing {
                return;
            }
            if launch.resume == LaunchResume::Pick {
                self.launch = None;
                if let Some(effect) = self.open_sessions_picker() {
                    self.effects.push(effect);
                }
            } else {
                launch.listing = true;
                self.effects.push(Effect::Control(Control::Sessions));
            }
            return;
        }
        if self.model_change != ModelChange::Stable {
            return;
        }
        // Which names are commands is known once the bridge is there.
        if self.draft.text().trim_start().starts_with('/') && !self.bridge && !launch.unbridged {
            return;
        }
        let prompt = launch.prompt;
        self.launch = None;
        if prompt != Some(self.draft.revision()) {
            return;
        }
        // Whoever wrote the command line may not have written this text: a
        // script can pass on an issue's title. Only a key press runs a command.
        if self.shell_draft() {
            self.notify("Enter runs this as a shell command", Tone::Warning);
        } else if commands::exact(self.draft.text()).is_some()
            || self.plugin_command(self.draft.text()).is_some()
        {
            self.notify("Enter runs this command", Tone::Warning);
        } else {
            // Nobody may be there to press Enter again.
            self.asked_unknown = Some((self.draft.revision(), self.draft.text().to_owned()));
            if let Some(effect) = self.submit() {
                self.effects.push(effect);
            }
        }
    }

    /// Resumes the `--continue` session once Harness has listed them.
    fn continue_latest(&mut self) {
        let Some(Launching {
            resume,
            listing: true,
            ..
        }) = &mut self.launch
        else {
            return;
        };
        let LaunchResume::Latest { cwd, last } = std::mem::take(resume) else {
            return;
        };
        let newest = self
            .sessions
            .entries
            .iter()
            .filter(|entry| {
                !entry.delegated
                    && entry.id != self.info.session
                    && entry.cwd.as_deref() == Some(cwd.as_str())
            })
            .max_by_key(|entry| entry.opened_ms);
        // Harness lists when a session was created, not when it was last used.
        let used = last.filter(|(id, at)| {
            newest.is_none_or(|entry| entry.opened_ms <= *at)
                && self.sessions.entries.iter().any(|entry| entry.id == *id)
        });
        let Some(target) = used
            .map(|(id, _)| id)
            .or_else(|| newest.map(|entry| entry.id.clone()))
        else {
            self.notify(
                "No earlier session in this directory · started a new one",
                Tone::Info,
            );
            return;
        };
        if self.busy() || self.connection != Connection::Ready {
            return;
        }
        // What was typed meanwhile belongs to the session being opened.
        let live = self.take_live_stash();
        let pasting = self.pasting.take();
        self.begin_switch_to(Some(&target));
        self.restore_stash(live);
        self.pasting = pasting;
        self.connection = Connection::Resuming;
        self.effects.push(Effect::Resume(target));
    }

    /// Effects raised by updates, such as refreshing the provider list.
    pub fn take_effects(&mut self) -> Vec<Effect> {
        // Coalesce policy events from the same batch. A mutation needs its
        // own post-outcome read; never advertise an in-flight bundle.
        if self.permission_refresh
            && self.permission_change != Some(PermissionChange::Applying)
            && !self.replaying
            && self.bridge
            && self.connection == Connection::Ready
        {
            self.permission_refresh = false;
            self.info_request += 1;
            self.info_for.insert(self.info_request, InfoFor::Permission);
            self.effects
                .push(Effect::Control(Control::PermissionStatus {
                    request_id: self.info_request,
                }));
        }
        if self.permission_change != Some(PermissionChange::Applying) {
            self.effects
                .retain(|effect| !matches!(effect, Effect::Control(Control::ApplyPermission(_))));
        }
        std::mem::take(&mut self.effects)
    }

    fn picker_kind(&self) -> Option<&PickerKind> {
        match &self.modal {
            Some(Modal::Picker { kind, .. }) => Some(kind),
            _ => None,
        }
    }

    fn open_picker(&mut self, kind: PickerKind, picker: Picker) {
        self.cancel_selection();
        self.tool_inspector = None;
        self.modal = Some(Modal::Picker {
            picker: Box::new(picker),
            kind,
        });
    }

    fn open_mode_picker(
        &mut self,
        kind: PickerKind,
        title: &str,
        hint: &str,
        modes: impl IntoIterator<Item = (&'static str, &'static str)>,
        current: &str,
    ) {
        let items = modes
            .into_iter()
            .map(|(id, detail)| Item {
                search: String::new(),
                label: id.to_owned(),
                badge: (id == current).then(|| ("current".into(), Tone::Info)),
                detail: detail.to_owned(),
                value: id.to_owned(),
            })
            .collect();
        let mut picker = Picker::new(title, hint, "").with_items(items).docked();
        picker.select_value(current);
        self.open_picker(kind, picker);
    }

    /// Dismiss a modal without accepting its selection.
    fn dismiss_modal(&mut self) -> Option<Modal> {
        self.tool_inspector = None;
        let mut modal = self.modal.take();
        // Backing out of a writer-conflict dialog abandons the switch
        // it belonged to: roll the composer swap back. A
        // committed switch clears `switch_stash` before this can run.
        if matches!(modal, Some(Modal::Conflict { .. })) {
            self.rollback_switch();
        }
        if let Some(Modal::ProviderEditor(editor)) = &mut modal {
            let (cancels, pending) = editor.abandon();
            self.queue_custom(cancels);
            if pending.is_some() {
                self.custom_detached = pending;
            }
        }
        if let Some(Modal::Settings(ui)) = &mut modal
            && let Some(request_id) = ui.abandon()
        {
            self.settings_detached.push(request_id);
        }
        if matches!(&modal, Some(Modal::Inspection(_))) {
            // Closing retires the panel's pending read: a late reply must not
            // reopen it or leak into the transcript.
            self.info_for
                .retain(|_, purpose| purpose.inspection().is_none());
        }
        // Closing the permission read UI cancels that read. Its late reply
        // must never be treated as an unrelated Alt+P cycle.
        if (matches!(&modal, Some(Modal::PermissionRead { .. }))
            || matches!(
                &modal,
                Some(Modal::Picker {
                    kind: PickerKind::Permissions { .. },
                    ..
                })
            ))
            && matches!(self.permission_change, Some(PermissionChange::Reading(_)))
        {
            self.permission_change = None;
        }
        if let Some(Modal::Picker {
            kind: PickerKind::Themes { previous },
            ..
        }) = &modal
        {
            previous.apply();
        }
        modal
    }

    fn next_review_request(&mut self) -> u64 {
        self.review_request += 1;
        self.review_request
    }

    fn open_review(&mut self, mut review: Review) -> Option<Effect> {
        let action = review.request(self.next_review_request(), self.bridge);
        self.modal = Some(Modal::Review(review));
        self.review_action(action)
    }

    fn review_action(&mut self, action: ReviewAction) -> Option<Effect> {
        match action {
            ReviewAction::Stay => None,
            ReviewAction::Close => {
                self.modal = None;
                None
            }
            ReviewAction::Read(operation) => Some(Effect::Control(operation)),
            ReviewAction::Resume { session, seq } => self.pick_session(session, Some(seq)),
        }
    }

    /// Open the live Work dashboard without touching the composer, queue or
    /// transcript. Harness remains the only owner of the facts it shows.
    fn open_work(&mut self, now: Instant) -> Option<Effect> {
        if self.connection != Connection::Ready {
            self.notify("Wait for Harness to be ready.", Tone::Warning);
            return None;
        }
        self.cancel_selection();
        self.modal = Some(Modal::Work(Box::new(WorkUi::new(self.bridge, now))));
        // Work is a modal surface: capture must not keep writing into (or
        // listening for) a composer that is not on screen. The focus check
        // only sees the modal after it is installed.
        self.voice_sync_focus();
        // The transport already watches the session for footer counts; this
        // raises the same watch to live-activity mode.
        self.work.read_costs(true, now);
        self.sync_work(now);
        if let Some(Modal::Work(ui)) = &mut self.modal {
            ui.follow_selection(&self.work, now);
            let calls = ui.take_calls();
            self.queue_work_calls(calls);
        }
        None
    }

    fn close_work(&mut self, now: Instant) -> Option<Effect> {
        let Some(Modal::Work(mut ui)) = self.modal.take() else {
            return None;
        };
        ui.close();
        let calls = ui.take_calls();
        self.queue_work_calls(calls);
        self.work.read_costs(false, now);
        self.work.read_whole_workflows(&Default::default(), now);
        self.sync_work(now);
        None
    }

    fn queue_work_calls(&mut self, calls: impl IntoIterator<Item = WorkCall>) {
        for call in calls {
            self.effects.push(Effect::Control(Control::Work(call)));
        }
    }

    /// A higher-priority interaction owns the keyboard now. Work is closed
    /// through its teardown path, not left observing the bridge behind a
    /// hidden modal.
    fn dismiss_for_interaction(&mut self) {
        if matches!(self.modal, Some(Modal::Work(_))) {
            self.close_work(Instant::now());
        } else {
            self.dismiss_modal();
        }
    }

    fn set_picker_items(&mut self, items: Vec<Item>) {
        if let Some(Modal::Picker { picker, .. }) = &mut self.modal {
            picker.set_items(items);
        }
    }

    fn set_thinking(&mut self, mode: &str) {
        let thinking = match mode {
            "full" => Thinking::Full,
            "hidden" => Thinking::Hidden,
            _ => Thinking::Collapsed,
        };
        if thinking != self.thinking {
            self.keep_place();
        }
        self.thinking = thinking;
        self.prefer("thinking", thinking_id(thinking));
        self.sync_tool_inspector();
        self.notify(format!("Thinking: {mode}"), Tone::Info);
    }

    /// The presentation choices the transcript is laid out with.
    pub fn transcript_view(&self) -> View {
        View {
            display: self.display,
            thinking: self.thinking,
            find: self.find.as_ref().and_then(Find::current_match),
            diffs: self.diffs,
        }
    }

    /// `/diffs [on|off]`; no argument toggles. Presentation only, kept
    /// like `/view`: the reader's place survives the relayout.
    fn set_diffs(&mut self, argument: &str) {
        let diffs = match argument {
            "on" => true,
            "off" => false,
            _ => !self.diffs,
        };
        if diffs != self.diffs {
            self.keep_place();
        }
        self.diffs = diffs;
        self.prefer("diffs", diffs);
        self.notify(
            if diffs {
                "Diffs: on · applied edits show their changes"
            } else {
                "Diffs: off · edits show as calls and summaries"
            },
            Tone::Info,
        );
    }

    /// Switch the transcript display mode. Only presentation changes: no
    /// cell is added, removed, reordered, and reasoning keeps its setting.
    fn set_display(&mut self, display: Display) {
        if display != Display::Detailed {
            self.display_restore = display;
        }
        if display != self.display {
            self.keep_place();
        }
        self.display = display;
        self.sync_tool_inspector();
        let detail = Display::MODES
            .iter()
            .find(|(mode, ..)| *mode == display)
            .map_or("", |(_, _, detail)| *detail);
        self.notify(
            format!(
                "View: {} · {detail}{}",
                display.id(),
                if display == Display::Detailed {
                    " · ctrl+o returns"
                } else {
                    ""
                }
            ),
            Tone::Info,
        );
    }

    /// Before a relayout, remember what is at the top of the page so the
    /// reader stays on it. Following the live tail needs no anchor.
    fn keep_place(&mut self) {
        // A transcript selection holds the old layout; release it. The
        // composer and chrome selections are unaffected by a relayout.
        self.cancel_transcript_selection();
        if self.viewport.away_from_tail() {
            let top = self.viewport.displayed_top();
            self.anchor = self.transcript.anchor(top);
        }
        self.keep_other_place();
    }

    /// Arrivals since the user last followed the live tail.
    pub fn unseen(&self) -> Arrivals {
        self.transcript.arrivals().since(self.seen)
    }

    fn set_enter(&mut self, mode: &str) {
        self.steer = mode == "steer";
        self.prefer("enter", if self.steer { "steer" } else { "queue" });
        self.notify(
            if self.steer {
                "Enter steers the running turn"
            } else {
                "Enter queues a follow-up turn"
            },
            Tone::Info,
        );
    }

    /// User prompts Harness has queued, oldest first.
    pub fn queued(&self) -> impl Iterator<Item = &str> {
        self.queue
            .iter()
            .filter(|entry| entry.user)
            .map(|entry| entry.text.as_str())
    }

    /// Everything waiting above the composer: first what Harness has queued,
    /// then the shell commands and prompts waiting here. With a subagent on
    /// screen, the messages it has not read.
    pub fn waiting(&self) -> impl Iterator<Item = &str> {
        let main = (!self.viewing()).then(|| self.queued().chain(self.shell.waiting()));
        self.agent_messages().chain(main.into_iter().flatten())
    }

    pub fn busy(&self) -> bool {
        self.admitting || self.running
    }

    /// The open compaction Esc (or Ctrl-C on an empty prompt) cancels: one
    /// between turns, such as a manual `/compact`, which Harness runs while
    /// the session reports idle. Inside a turn the turn's interrupt stops it.
    pub fn cancellable_compaction(&self) -> Option<&str> {
        if self.bridge && !self.running {
            self.compacting.as_deref()
        } else {
            None
        }
    }

    fn cancel_compaction(&mut self) -> Option<Effect> {
        let id = self.cancellable_compaction()?.to_owned();
        self.notify("Cancelling compaction", Tone::Warning);
        Some(Effect::Control(Control::CancelCompaction { id }))
    }

    /// True while the front interaction is a plan review. Its panel leaves the
    /// transcript readable, so the ordinary selection path stays available.
    pub fn plan_review_active(&self) -> bool {
        self.interactions
            .front()
            .is_some_and(Interaction::is_plan_review)
    }

    /// A stable activity label while Harness waits for the user. The first
    /// string is the full form and the second fits narrow terminals.
    pub fn awaiting_response(&self) -> Option<(&'static str, &'static str)> {
        let interaction = self.interactions.front()?;
        if interaction.is_plan_review() {
            Some(("Plan ready · awaiting approval", "Plan ready"))
        } else if interaction.is_questions() {
            Some(("Waiting for your response", "Waiting"))
        } else {
            None
        }
    }

    /// A history replay has started and its end has not been applied yet.
    pub fn replaying(&self) -> bool {
        self.replaying
    }

    /// A page glide is in flight.
    pub fn gliding(&self) -> bool {
        self.shown_viewport().animating()
    }

    /// The footer token counter is catching up with confirmed output usage.
    pub fn token_animating(&self) -> bool {
        !self.viewing() && self.token_display.animating()
    }

    /// The cumulative output-token count the footer draws. This trails
    /// `usage.1` only while a short presentation catch-up runs.
    pub fn output_tokens_shown(&self) -> u64 {
        self.token_display.shown()
    }

    pub fn work_frame_cadence(&self) -> Option<Duration> {
        match &self.modal {
            Some(Modal::Work(ui)) if self.interactions.is_empty() => ui.frame_cadence(&self.work),
            _ => None,
        }
    }

    /// Timed lifecycle work is independent of what any frame happens to show.
    pub fn deadline(&self, now: Instant) -> Option<Instant> {
        [
            self.toast.as_ref().map(|(_, _, at)| *at + TOAST),
            self.quit_armed.map(|at| at + TOAST),
            self.reasoning_flash.map(|at| at + REASONING_FLASH),
            self.agent_flash().map(|at| at + REASONING_FLASH),
            self.reasoning_cycle
                .as_ref()
                .and_then(|cycle| cycle.confirm_by),
            match &self.modal {
                Some(Modal::Work(ui)) => ui.deadline(now),
                _ => None,
            },
            self.work_deadline(),
            self.stop_confirm.deadline(),
            self.sessions_prefetch_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Advances the footer token counter for a frame that is already being
    /// drawn. Continuous streaming or input can submit frames faster than the
    /// periodic animation tick, so the presentation value must follow every
    /// frame rather than only the scheduled 16 ms one.
    pub fn advance_tokens(&mut self, now: Instant) {
        self.token_display.tick(now);
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        let mut redraw = self.work_tick(now);
        self.stop_confirm.tick(now);
        self.sessions_prefetch_tick(now);
        if let Some(Modal::Work(ui)) = &mut self.modal
            && ui.deadline(now).is_some_and(|at| now >= at)
        {
            redraw = true;
            ui.tick(&self.work, now);
            let calls = ui.take_calls();
            self.queue_work_calls(calls);
        }
        if self
            .toast
            .as_ref()
            .is_some_and(|(_, _, at)| now >= *at + TOAST)
        {
            self.toast = None;
            redraw = true;
        }
        if self.quit_armed.is_some_and(|at| now >= at + TOAST) {
            self.quit_armed = None;
        }
        if self
            .reasoning_flash
            .is_some_and(|at| now >= at + REASONING_FLASH)
        {
            self.reasoning_flash = None;
            redraw = true;
        }
        redraw |= self.end_agent_flash(now);
        if self
            .reasoning_cycle
            .as_ref()
            .and_then(|cycle| cycle.confirm_by)
            .is_some_and(|deadline| now >= deadline)
        {
            // Acknowledged but never confirmed: release the latch.
            self.reasoning_cycle = None;
            redraw = true;
        }
        redraw
    }

    /// Notify the footer toast. This is a display boundary, so protocol errors
    /// and route names pass through the canonical multiline sanitizer before
    /// being stored; the footer further flattens it to one line.
    pub fn notify(&mut self, text: impl Into<String>, tone: Tone) {
        self.toast = Some((safe_text_owned(text.into()), tone, Instant::now()));
    }

    pub fn suggestions(&self) -> Vec<Suggestion> {
        if self.modal.is_some() || self.find.is_some() || self.showing_history_entry() {
            return Vec::new();
        }
        if self.draft.is_visible_single_line() {
            let viewing = self.viewing();
            // Enter must refuse it, not complete it to another command.
            if viewing && self.plugin_command(self.draft.text()).is_some() {
                return Vec::new();
            }
            let mut found: Vec<_> = commands::suggestions(self.draft.text())
                .into_iter()
                .filter(|(command, ..)| !viewing || command.works_beside_agents())
                .map(|(command, name, detail)| Suggestion {
                    accept: Accept::Command(command),
                    label: name.into(),
                    detail: detail.into(),
                })
                .collect();
            self.add_named(&mut found);
            if !found.is_empty() {
                return found;
            }
        }
        self.file_suggestions()
    }

    /// Adds what plugins and skills offer for a `/name` draft after the
    /// commands. A command keeps its name, and only a name typed in full moves
    /// to the front.
    fn add_named(&self, found: &mut Vec<Suggestion>) {
        let Some(query) = self
            .draft
            .text()
            .strip_prefix('/')
            .filter(|query| !query.contains(char::is_whitespace))
        else {
            return;
        };
        let query = query.to_lowercase();
        // A reserved name that is not on the menu must not complete to another.
        if commands::exact(self.draft.text()).is_some()
            && !found.iter().any(|row| row.label[1..] == query)
        {
            return;
        }
        let row = |(name, detail): &(String, String)| Suggestion {
            accept: Accept::Named,
            label: format!("/{name}"),
            detail: detail.clone(),
        };
        let free = |name: &str| {
            let name = format!("/{name}");
            commands::exact(&name).is_none() && self.plugin_command(&name).is_none()
        };
        // A subagent takes skills, but commands act on the main agent.
        let plugins = self.plugin_commands.rows.iter().filter(|_| !self.viewing());
        let skills = self.skills.rows.iter().filter(|(name, _)| free(name));
        let offered: Vec<_> = plugins.chain(skills).collect();
        let matching = |prefix: bool| {
            let query = query.as_str();
            offered.iter().copied().filter(move |(name, _)| {
                let name = name.to_lowercase();
                name.starts_with(query) == prefix && name.contains(query)
            })
        };
        found.extend(matching(true).chain(matching(false)).map(row));
        if let Some(index) = found
            .iter()
            .position(|row| row.accept == Accept::Named && row.label[1..].to_lowercase() == query)
        {
            let exact = found.remove(index);
            found.insert(0, exact);
        }
    }

    fn file_mention(&self) -> Option<Mention> {
        let mention = self.lookup()?;
        (self.files.dismissed != Some(mention.range.start)).then_some(mention)
    }

    /// The path being typed: an `@` mention, or in a shell command the word
    /// Tab was pressed on.
    fn lookup(&self) -> Option<Mention> {
        if self.shell_draft() {
            let word = self.files.shell.and_then(|_| self.draft.shell_word())?;
            return (self.files.shell == Some(word.range.start)).then_some(word);
        }
        self.draft.mention()
    }

    fn file_suggestions(&self) -> Vec<Suggestion> {
        if self.files.files.is_empty() {
            return Vec::new();
        }
        let Some(mention) = self.file_mention() else {
            return Vec::new();
        };
        let typed = &self.draft.text()[mention.range.clone()];
        let shell = self.shell_draft();
        // Until Harness answers this query, keep only the earlier matches that
        // still contain it, so Enter cannot insert a path that was typed past.
        let current = self.files.answered.as_deref() == Some(mention.query.as_str());
        let query = mention.query.to_lowercase();
        let found: Vec<_> = self
            .files
            .files
            .iter()
            .filter(|file| current || file.path.to_lowercase().contains(&query))
            .filter_map(|file| {
                Some(Suggestion {
                    accept: Accept::File(if shell {
                        shell::shell_path(&file.path, file.directory)?
                    } else {
                        mention_text(file, mention.quoted)?
                    }),
                    label: if file.directory {
                        format!("{}/", file.path)
                    } else {
                        file.path.clone()
                    },
                    detail: String::new(),
                })
            })
            .collect();
        // A mention already typed in full leaves Enter to the prompt.
        if found
            .iter()
            .any(|row| matches!(&row.accept, Accept::File(text) if text == typed && !text.ends_with('/')))
        {
            return Vec::new();
        }
        found
    }

    /// Asks Harness for whatever the draft's completion still needs.
    fn track_completion(&mut self) {
        if !self.bridge
            || self.connection != Connection::Ready
            || self.replaying
            || self.modal.is_some()
            || self.find.is_some()
            || self.showing_history_entry()
            || !self.interactions.is_empty()
        {
            return;
        }
        let unread = match self.skills.read_live {
            None => true,
            Some(live) => self.session_live && !live,
        };
        if unread
            && !self.skills.reading
            && self.draft.is_visible_single_line()
            && self.draft.text().starts_with('/')
            && !self.draft.text().contains(char::is_whitespace)
        {
            self.skills.reading = true;
            self.skills.read_live = Some(self.session_live);
            self.effects.push(Effect::Control(Control::CompleteSkills));
        }
        let Some(mention) = self.lookup() else {
            self.files.dismissed = None;
            self.files.shell = None;
            self.files.completing = false;
            self.files.answered = None;
            self.files.files.clear();
            return;
        };
        if self
            .files
            .dismissed
            .is_some_and(|start| start != mention.range.start)
        {
            self.files.dismissed = None;
        }
        if self.files.dismissed.is_some()
            || self.files.pending.is_some()
            || self.files.answered.as_deref() == Some(mention.query.as_str())
        {
            return;
        }
        self.files.last_id += 1;
        let request_id = self.files.last_id;
        self.files.pending = Some((request_id, mention.query.clone()));
        self.effects.push(Effect::Control(Control::CompleteFiles {
            request_id,
            query: mention.query,
        }));
    }

    fn file_matches(&mut self, request_id: u64, result: Result<Vec<FileMatch>, String>) {
        let Some((_, query)) = self.files.pending.take_if(|(id, _)| *id == request_id) else {
            return;
        };
        self.files.answered = Some(query);
        match result {
            Ok(files) => self.files.files = files,
            Err(reason) => {
                self.files.files.clear();
                if !std::mem::replace(&mut self.files.warned, true) {
                    self.notify(
                        format!("File suggestions unavailable: {}", safe_text(&reason)),
                        Tone::Warning,
                    );
                }
            }
        }
        self.popup = 0;
        self.complete_only_path();
        self.track_completion();
    }

    fn skills_matched(&mut self, result: Result<Vec<(String, String)>, String>) {
        self.skills.reading = false;
        self.skills.known = result.is_ok();
        // Without skills the menu still lists every command.
        self.skills.rows = result
            .unwrap_or_default()
            .into_iter()
            .map(|(name, detail)| {
                let detail = detail.lines().next().unwrap_or_default();
                (safe_text(&name), safe_text(detail))
            })
            .collect();
    }

    /// Enter or Tab on the highlighted completion.
    fn accept_suggestion(&mut self, chosen: Suggestion, run: bool) -> Option<Effect> {
        match chosen.accept {
            Accept::File(text) => {
                if let Some(mention) = self.lookup() {
                    // A directory stays open so the next level can follow.
                    let text = if text.ends_with('/') {
                        text
                    } else {
                        text + " "
                    };
                    self.draft.complete_mention(&mention, &text);
                    self.popup = 0;
                }
                None
            }
            Accept::Named if run => {
                self.draft.set(&chosen.label);
                self.popup = 0;
                self.submit()
            }
            Accept::Named => {
                self.draft.set(&format!("{} ", chosen.label));
                self.popup = 0;
                None
            }
            Accept::Command(command) if run => {
                if command == Command::Resume
                    && !commands::exact(self.draft.text()).is_some_and(|input| {
                        input.command == Command::Resume && input.argument.is_empty()
                    })
                {
                    self.draft.set("/resume ");
                    self.popup = 0;
                    return None;
                }
                self.run(command)
            }
            // Keep partial `/res` useful for typing an ID: accept the
            // suggested argument-taking command with its space and do not
            // open the picker.
            Accept::Command(Command::Resume) => {
                self.draft.set(&format!("{} ", chosen.label));
                None
            }
            Accept::Command(_) => {
                self.draft.set(&chosen.label);
                None
            }
        }
    }

    fn push(&mut self, cell: Cell) {
        self.transcript.push(cell);
    }

    pub fn catalog_status(&mut self, result: std::io::Result<String>) {
        let revision = self.transcript.revision();
        self.push(match result {
            Ok(message) => Cell::Notice(safe_text(&message)),
            Err(error) => Cell::Error(safe_text(&format!("Catalog: {error}"))),
        });
        if self.transcript.revision() != revision {
            self.sync_tool_inspector();
        }
        self.viewport.follow_tail();
    }
}

fn thinking_id(mode: Thinking) -> &'static str {
    match mode {
        Thinking::Collapsed => "collapsed",
        Thinking::Full => "full",
        Thinking::Hidden => "hidden",
    }
}

#[cfg(test)]
mod tests;
