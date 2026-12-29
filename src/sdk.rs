mod attachment;
mod bridge_frames;
mod calls;
mod controls;
mod decode;
mod events;
mod next_step;
mod operations;
pub(crate) mod process;
mod provisional;
mod requests;
mod schedules;

use attachment::{History, RESUME_TIMEOUT, Resume, ResumeLookup, ResumeRestore};
use calls::{AuthCall, BridgeCall, CallFailure, PendingCall, ReviewRead, lost_messages};
use controls::{
    Control, MODEL_SELECT_TIMEOUT, ModelRequest, PendingControl, STEER_TIMEOUT, TOUCH_TIMEOUT,
};
pub(crate) use decode::{applied_diffs, content_text, session_info};
use decode::{
    auth_id, command_done, model_catalog, permission_list, session_catalog, session_titles,
    todo_snapshot,
};
use next_step::{NextStep, STEER_REJECTED_REASON, STEER_UNCONFIRMED_REASON};
use operations::valid_route;
use process::{Owner, PendingRequest, PendingWait, Sdk, node_failure};
use provisional::Provisional;
use requests::{ApprovalAudit, DescendantCalls, Ticket, TicketKind};

use crate::{
    bridge::Bridge,
    catalog::overlay::Selected,
    cli::Options,
    compaction,
    optimization::Optimization,
    phase,
    sdk_writer::PendingSend,
    send::SendHandle,
    spare::{self, Ready},
    transport::{ProviderReadError, Update},
    wake::Waker,
};
use serde_json::json;
use std::{
    collections::{HashMap, VecDeque},
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// A single session over an owned SDK subprocess.
pub struct SdkSession {
    sdk: Sdk,
    session: String,
    log: PathBuf,
    initialize: Option<PendingRequest>,
    admission: Option<PendingRequest>,
    /// The admission deadline fired and Harness has not answered yet. The id
    /// stays latched until a late reply, detach or disconnect clears it.
    admission_abandoned: bool,
    /// Whether the outstanding submission was advertised as a native command.
    admission_native: bool,
    settlement: Option<PendingWait>,
    cwd_change: Option<PendingRequest>,
    running: bool,
    last_seq: Option<u64>,
    closed: bool,
    pending: VecDeque<Update>,
    /// Bridge frames since the last SDK opportunity; persists across turns.
    bridge_streak: usize,
    provisional: Provisional,
    /// How long the turn's tool calls run.
    call_times: crate::conversation::CallTimes,
    /// Requests from Harness awaiting the user, by ticket.
    tickets: HashMap<u64, Ticket>,
    approval_audits: VecDeque<ApprovalAudit>,
    /// Pending call arguments of descendant sessions, for their approvals.
    descendant_calls: DescendantCalls,
    next_ticket: u64,
    /// Outstanding control requests by JSON-RPC id.
    controls: HashMap<u64, PendingControl>,
    /// Session to reopen once initialization succeeds.
    resume_on_ready: Option<String>,
    /// The route given to Harness `initialize`, used as the fallback when a
    /// reopened session has no recorded model selection.
    launch_route: String,
    /// A resume waiting for Harness's saved session route before it can send
    /// `session/resume` (which would otherwise record the launch route).
    resume_lookup: Option<ResumeLookup>,
    /// A resumed session whose saved route Harness is applying before attach.
    resume_restore: Option<ResumeRestore>,
    /// A saved selection applied by resume whose confirming `model/selection`
    /// event may still arrive after attach; adopted silently as a correction.
    restored_selection: Option<(String, Option<String>)>,
    /// Subagent sessions already announced.
    subagents: std::collections::HashMap<String, events::Announced>,
    descendants: std::collections::HashSet<String>,
    /// Shell commands the transcript already shows.
    shells: std::collections::HashSet<u64>,
    /// Models of children the transcript has not announced yet.
    subagent_models: std::collections::HashMap<String, String>,
    /// `schedule_create` calls without a result yet.
    scheduling: std::collections::HashSet<String>,
    bridge: Option<Bridge>,
    /// When to stop waiting for the prepared bridge's first frame.
    bridge_due: Option<Instant>,
    /// The embedded native-frontend optimization overlay for the SDK profile.
    _optimization: Option<Optimization>,
    /// Outstanding bridge requests by id.
    bridge_calls: HashMap<u64, PendingCall>,
    /// Identity of the newest requested session listing. Only the listing
    /// matching this generation may emit progress, a reply or a failure;
    /// attachment changes and newer requests make older ones obsolete.
    sessions_generation: u64,
    /// Latest successful attachment time per session id in this frontend,
    /// sent with each listing so A→B→A updates last-opened order. Only the
    /// newest OPENED_SESSION_LIMIT entries are retained; older timestamps can
    /// be evicted within a long-running process, not only across restarts.
    opened_sessions: HashMap<String, u64>,
    /// Session and activity state of the one live Work watch, when sent.
    work_watch: Option<(String, bool)>,
    /// Whether the dashboard wants live activity, independent of bridge readiness.
    work_active: bool,
    resume: Option<Resume>,
    needs_session: bool,
    /// The current ID was generated here and may not have an SDK Agent yet.
    fresh_session: bool,
    /// Live session events held while history loads, replayed after it.
    history: Option<History>,
    /// Translating replayed history rather than live events.
    replaying: bool,
    /// Compaction attempts of the attached session.
    compaction: compaction::Tracker,
    /// Harness's next-step inbox, reconstructed from durable splices so a
    /// steer's pending row can be matched to its claim and final message.
    steers: NextStep,
    /// A route chosen with /model, reapplied to sessions started with /new.
    route: Option<(String, Option<String>)>,
    /// The retained route currently being reapplied to a fresh session. Its
    /// confirming `model/selection` event is the new session's starting state,
    /// so it is adopted silently instead of announcing a model/reasoning change.
    reapplied_selection: Option<(String, Option<String>)>,
    /// A reopened session's route is still to be read once it is ready.
    route_read_due: bool,
    /// Route reads issued for this attachment; one failed read is retried.
    route_read_attempts: u8,
    model_unconfirmed: bool,
    /// A custom-provider change may have removed the selected model. Unlike
    /// `model_unconfirmed` it survives session changes and is lifted only by
    /// the frontend (the write failed) or an explicit, confirmed /model.
    model_fence: bool,
    profile: String,
}

/// The handshake can wait for the plugin tree and initial MCP discovery.
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(120);
/// How long after Harness is ready the bridge plugin may still connect before
/// the launch goes on without it. A later connection still counts.
const BRIDGE_GRACE: Duration = Duration::from_secs(10);
const MAX_HELD_EVENTS: usize = 512;

/// Where the Harness launched by this process writes its diagnostics.
pub(crate) fn log_path() -> PathBuf {
    std::env::temp_dir().join(format!("dshrs-{}.log", std::process::id()))
}

/// Order patch layers for a launch: the embedded native-frontend overlay
/// first (it is an implementation detail of the official SDK profile), then
/// the user's explicit patches in order, then the embedded bridge patch.
pub(crate) fn launch_patches<'a>(
    optimization: Option<&'a Path>,
    user: &'a [PathBuf],
    bridge: Option<&'a Path>,
) -> Vec<&'a Path> {
    let mut patches: Vec<&Path> = Vec::new();
    if let Some(optimization) = optimization {
        patches.push(optimization);
    }
    patches.extend(user.iter().map(PathBuf::as_path));
    if let Some(bridge) = bridge {
        patches.push(bridge);
    }
    patches
}

impl SdkSession {
    /// Launches Harness, or takes over the `spare` one, and sends `initialize`
    /// without waiting; `poll` reports `Ready` or `Disconnected` once Harness
    /// answers.
    pub fn start(
        options: &Options,
        catalog: Option<&Selected>,
        cwd: &Path,
        spare: Option<Ready>,
        waker: Waker,
    ) -> io::Result<Self> {
        if let Some(spare) = spare {
            let hung_up = spare.hung_up();
            let mut owner = Owner::Holder(spare.holder);
            let sdk = if hung_up || owner.exited() {
                Err(io::Error::other("the spare ended"))
            } else {
                Sdk::attach(owner, spare.input, spare.output, spare.noise, waker.clone())
            };
            match sdk {
                Ok(sdk) => {
                    let bridge = Bridge::adopt(spare.bridge, spare.received, waker);
                    return Self::initialize(options, cwd, sdk, Some(bridge), None, spare.log);
                }
                // It was sent nothing yet, so launching another repeats nothing.
                Err(error) => spare::record(&format!("cold: {error}")),
            }
        }
        phase::mark("bridge_prepare_start", "-");
        let log = log_path();
        // Without the bridge, dshrs still works; it only loses interrupt and history.
        let bridge = options
            .bridge
            .then(|| Bridge::prepare(waker.clone()))
            .and_then(Result::ok);
        // A failed overlay write must not block startup; like the bridge it is
        // best-effort and can be omitted safely.
        let optimization = Optimization::prepare(&options.profile, catalog)
            .ok()
            .flatten();
        phase::mark(
            "optimization_prepared",
            format_args!("applied={}", u8::from(optimization.is_some())),
        );
        phase::mark(
            "bridge_prepare_done",
            format_args!(
                "requested={} ok={}",
                u8::from(options.bridge),
                u8::from(bridge.is_some())
            ),
        );
        let patches = launch_patches(
            optimization.as_ref().map(Optimization::patch),
            &options.patches,
            bridge.as_ref().and_then(Bridge::patch),
        );
        phase::mark("sdk_launch_start", "-");
        let command = process::command(
            &options.dsh,
            &options.profile,
            options.home.as_deref(),
            &patches,
        );
        let sdk = Sdk::spawn(command, &log, waker)?;
        Self::initialize(options, cwd, sdk, bridge, optimization, log)
    }

    fn initialize(
        options: &Options,
        cwd: &Path,
        mut sdk: Sdk,
        bridge: Option<Bridge>,
        optimization: Option<Optimization>,
        log: PathBuf,
    ) -> io::Result<Self> {
        let initialize = sdk.request(
            "initialize",
            json!({
                "cwd": cwd, "provider": options.provider, "model": options.model,
                "approvalRequests": true, "capabilities": {"userQuestions": true}
            }),
            INITIALIZE_TIMEOUT,
        )?;
        phase::mark("initialize_queued", format_args!("id={}", initialize.id));
        Ok(Self {
            sdk,
            session: session_id()?,
            log,
            initialize: Some(initialize),
            admission: None,
            admission_abandoned: false,
            admission_native: false,
            settlement: None,
            cwd_change: None,
            running: false,
            last_seq: None,
            closed: false,
            pending: bridge
                .is_none()
                .then_some(Update::NoBridge)
                .into_iter()
                .collect(),
            bridge_streak: 0,
            provisional: Provisional::default(),
            call_times: crate::conversation::CallTimes::default(),
            tickets: HashMap::new(),
            approval_audits: VecDeque::new(),
            descendant_calls: DescendantCalls::default(),
            next_ticket: 0,
            controls: HashMap::new(),
            resume_on_ready: options.resume.clone(),
            launch_route: format!("{}/{}", options.provider, options.model),
            resume_lookup: None,
            resume_restore: None,
            restored_selection: None,
            subagents: Default::default(),
            descendants: Default::default(),
            shells: Default::default(),
            subagent_models: Default::default(),
            scheduling: Default::default(),
            bridge_due: bridge
                .is_some()
                .then(|| Instant::now() + INITIALIZE_TIMEOUT + BRIDGE_GRACE),
            bridge,
            _optimization: optimization,
            bridge_calls: HashMap::new(),
            sessions_generation: 0,
            opened_sessions: HashMap::new(),
            work_watch: None,
            work_active: false,
            resume: None,
            needs_session: false,
            fresh_session: true,
            history: None,
            replaying: false,
            compaction: Default::default(),
            steers: NextStep::default(),
            route: None,
            reapplied_selection: None,
            route_read_due: false,
            route_read_attempts: 0,
            model_unconfirmed: false,
            model_fence: false,
            profile: options.profile.clone(),
        })
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    /// Returns true if stdout advanced or its terminal failure was handled.
    fn poll_sdk_frame(&mut self, remaining: &mut usize) -> bool {
        if self.closed {
            return false;
        }
        match self.sdk.next() {
            Ok(Some(frame)) => {
                *remaining -= 1;
                if let Err(error) = self.translate(&frame) {
                    // A failed answer closes the session, not the frontend.
                    self.close(error);
                }
            }
            Ok(None) => return false,
            Err(error) => self.close(error),
        }
        true
    }

    #[cfg(test)]
    fn poll_update(&mut self) -> io::Result<Option<Update>> {
        let mut remaining = usize::MAX;
        match crate::transport::Transport::poll(self, &mut remaining)? {
            crate::transport::Inbound::Update(update) => Ok(Some(update)),
            crate::transport::Inbound::Empty => Ok(None),
            crate::transport::Inbound::Exhausted => unreachable!("unlimited test budget"),
        }
    }

    fn reset_provisional(&mut self) {
        if let Some(clear) = std::mem::take(&mut self.provisional).clear() {
            self.emit(Update::Stream(clear));
        }
    }

    fn emit(&mut self, update: Update) {
        self.pending.push_back(update);
    }

    /// The SDK can no longer be reached or trusted: fail what waits on it.
    fn close(&mut self, error: io::Error) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.sdk.writer.force();
        self.reset_provisional();
        if let Some(request_id) = self.take_provider_read() {
            self.emit(Update::Providers {
                request_id,
                result: Err(ProviderReadError::RuntimeDisconnected),
            });
        }
        // The session is over for the frontend. Its calls still queued are
        // withdrawn now, before `Disconnected`, so none can begin after the
        // loss is reported; they are reported as not sent. Calls already
        // begun settle as before, and profile-wide calls belong to the
        // bridge, which may outlive the SDK.
        let mut queued: Vec<u64> = self
            .bridge_calls
            .iter()
            .filter(|(_, pending)| pending.call.session_scoped())
            .filter(|(_, pending)| pending.send.as_ref().is_some_and(SendHandle::cancel))
            .map(|(&id, _)| id)
            .collect();
        queued.sort_unstable();
        for id in queued {
            if let Some(pending) = self.bridge_calls.remove(&id) {
                let failure = CallFailure::Disconnected {
                    error: "Harness disconnected",
                    sent: false,
                };
                self.fail_call(pending.call, failure);
            }
        }
        let pending_permission = self
            .bridge_calls
            .values()
            .any(|pending| matches!(pending.call, BridgeCall::ApplyPermission));
        self.bridge_calls
            .retain(|_, pending| !matches!(pending.call, BridgeCall::ApplyPermission));
        let admission = self.admission.take();
        self.admission_abandoned = false;
        self.admission_native = false;
        self.initialize = None;
        self.settlement = None;
        self.tickets.clear();
        if let Some(admission) = admission {
            self.emit(if admission.cancel() {
                Update::Rejected("Harness disconnected before the submission was sent".into())
            } else {
                Update::SubmissionUncertain(
                    "Harness disconnected before acknowledging submission".into(),
                )
            });
        }
        if let Some(resume) = self.resume.take() {
            let reason = if resume.request.cancel() {
                "before the request was sent"
            } else {
                "before confirming the request"
            };
            self.fail_resume(format!(
                "Harness disconnected {reason} to reopen {}",
                resume.session
            ));
        }
        if let Some(lookup) = self.resume_lookup.take() {
            self.bridge_calls
                .retain(|_, pending| !matches!(pending.call, BridgeCall::ResumeRoute { .. }));
            self.fail_resume(format!(
                "Harness disconnected before reopening {}",
                lookup.session
            ));
        }
        if let Some(restore) = self.resume_restore.take() {
            self.bridge_calls
                .retain(|_, pending| !matches!(pending.call, BridgeCall::RestoreModel { .. }));
            self.fail_resume(format!(
                "Harness disconnected while restoring the model of {}",
                restore.session
            ));
        }
        if let Some(cwd) = self.cwd_change.take() {
            self.emit(Update::CwdFailed(if cwd.cancel() {
                "Harness disconnected before the directory change was sent".into()
            } else {
                "Harness disconnected before confirming the directory change; it may have applied"
                    .into()
            }));
        }
        let mut controls: Vec<_> = self.controls.drain().collect();
        controls.sort_unstable_by_key(|&(id, _)| id);
        for (_, pending) in controls {
            let reason = if pending.send.as_ref().is_some_and(PendingSend::cancel) {
                "Harness disconnected before the request was sent"
            } else {
                "Harness disconnected before answering the request"
            };
            self.fail_touch(pending.call, reason);
        }
        if pending_permission {
            self.emit(Update::PermissionUncertain(
                "Harness disconnected before acknowledging the permission change".into(),
            ));
        }
        if let Some(id) = self.history.take().and_then(|history| history.request) {
            self.bridge_calls.remove(&id);
        }
        self.emit(Update::Disconnected(format!(
            "{error}. {}Harness log: {}",
            node_failure(&self.log),
            self.log.display()
        )));
    }
}

/// Wall-clock Unix milliseconds, clamped to zero for an unavailable clock.
fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// Harness accepts client-chosen ids; an unknown id starts a new session.
fn session_id() -> io::Result<String> {
    Ok(format!(
        "rust-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos()
    ))
}

#[cfg(test)]
mod tests;
