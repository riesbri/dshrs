//! Outstanding bridge calls: their deadlines, replies and failure messages.

use super::attachment::ROUTE_LOOKUP_TIMEOUT;
use super::{
    MODEL_SELECT_TIMEOUT, ModelRequest, STEER_TIMEOUT, SdkSession, auth_id, controls::FileQuery,
};
use crate::{
    bridge::{Lost, Refused},
    custom_wire, review_wire,
    send::SendHandle,
    settings,
    transport::{
        Catalog, HistoryRead, ProviderReadError, QueueClear, RecallFailure, SignInOutcome, Update,
    },
    work::model as work,
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const PROVIDER_READ_TIMEOUT: Duration = Duration::from_secs(6);

/// Longer than the bridge gives each provider, so its answer, which names a
/// slow one, arrives first.
const MODELS_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Longer than the bridge's own deadline on one title batch, so its per-row
/// answer normally arrives first.
const TITLE_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// The only deadline for Work dashboard reads and controls: the dashboard has
/// no timer of its own and reports the outcome `fail_call` gives.
pub(super) const WORK_CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// Longer than the bridge's own limit on the read, so its reason arrives.
const CONVERSATION_TIMEOUT: Duration = Duration::from_secs(15);

/// A backstop for calls with no tighter bound, so a lost reply can never pin
/// a request (or a deduplicated retry) until the bridge reconnects.
pub(super) const BRIDGE_CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Custom-provider discovery; the bridge itself gives up after 20 seconds.
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(25);

/// A bridge refusal as a standalone message.
fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// What each call and the history replay report when the bridge is retired.
pub(super) fn lost_messages(lost: Lost) -> (&'static str, &'static str) {
    match lost {
        Lost::Closed => (
            "The Harness bridge disconnected",
            "Earlier messages are unavailable: the Harness bridge disconnected.",
        ),
        Lost::WriteFailed => (
            "The Harness bridge connection failed",
            "Earlier messages are unavailable: the Harness bridge connection failed.",
        ),
        Lost::Stalled => (
            "The Harness bridge stopped reading requests",
            "Earlier messages are unavailable: the Harness bridge stopped reading requests.",
        ),
        Lost::Oversized => (
            "The Harness bridge sent a frame larger than its protocol allows",
            "Earlier messages are unavailable: the Harness bridge sent an oversized frame.",
        ),
        Lost::NotUtf8 => (
            "The Harness bridge sent a frame that is not UTF-8",
            "Earlier messages are unavailable: the Harness bridge sent a frame that is not UTF-8.",
        ),
    }
}

pub(super) enum BridgeCall {
    Interrupt,
    SelectModel(ModelRequest),
    History,
    Review(ReviewRead),
    Providers {
        request_id: u64,
    },
    Models,
    /// An action whose result is a `{message}` for the transcript.
    Action,
    // Authorization belongs to the launch profile, not the attached session.
    Auth {
        attempt: u64,
        operation: AuthCall,
    },
    SessionInfo {
        request_id: u64,
    },
    /// Reads the route Harness restored for a reopened session, so the
    /// footer shows it. Scoped to the session it was sent for.
    RouteRead {
        session: String,
    },
    /// Reads a persisted session's saved model selection before
    /// `session/resume` records the initialize route over it.
    ResumeRoute {
        session: String,
    },
    /// Applies the saved model selection after `session/resume`, before the
    /// session is attached and prompts are admitted.
    RestoreModel {
        session: String,
    },
    Permissions {
        request_id: u64,
    },
    ApplyPermission,
    /// A profile-wide listing tagged with the refresh generation that asked
    /// for it. Only the newest generation may reach the frontend.
    Sessions {
        generation: u64,
    },
    /// Exact titles for visible session rows.
    SessionTitles {
        request_id: u64,
    },
    Skills,
    /// Skills for the slash menu.
    CompleteSkills,
    CompleteFiles(FileQuery),
    Attach,
    Steer,
    /// Takes queued prompts back for editing; Harness's splices update the rows.
    RecallQueue,
    /// Cancels the open standalone compaction; its own command reply reports
    /// the outcome.
    CancelCompaction,
    /// Runs the user's shell command until it ends.
    Shell {
        run: u64,
    },
    StopShell,
    /// Runs a plugin's slash command until it ends.
    Command,
    StopCommand,
    /// Withdraws the queued user prompts; Harness's splices update the rows.
    ClearQueue,
    /// A `/work` read, observation, interrupt or job stop.
    Work {
        call: work::WorkCall,
    },
    /// A custom-provider editor operation; profile-wide, like provider actions.
    Custom {
        request_id: u64,
        call: custom_wire::CustomCall,
    },
    /// A reviewed Harness settings operation; profile-wide.
    Settings {
        request_id: u64,
        call: settings::SettingsCall,
    },
}

/// An outstanding bridge call and when it gives up.
pub(super) struct PendingCall {
    pub(super) call: BridgeCall,
    pub(super) deadline: Option<Instant>,
    /// Whether the call can still be withdrawn unsent. Dropping the pending
    /// call drops its handle, which cancels a frame still queued: forgetting
    /// a call for any reason means it is never written afterwards. `None`
    /// (tests building calls directly) counts as possibly sent.
    pub(super) send: Option<SendHandle>,
}

impl From<BridgeCall> for PendingCall {
    fn from(call: BridgeCall) -> Self {
        let deadline = call.deadline();
        Self {
            call,
            deadline,
            send: None,
        }
    }
}

impl PendingCall {
    /// `deadline` must be the one the frame was queued with, so the writer
    /// and `expire_bridge_calls` act on the same instant.
    pub(super) fn queued(call: BridgeCall, send: SendHandle, deadline: Option<Instant>) -> Self {
        Self {
            call,
            deadline,
            send: Some(send),
        }
    }

    /// Ends the call locally: withdraws its frame if it was never begun and
    /// reports whether it may have reached Harness.
    pub(super) fn settle(self) -> (BridgeCall, bool) {
        let sent = !self.send.as_ref().is_some_and(SendHandle::cancel);
        (self.call, sent)
    }
}

/// Why a bridge call ended without a reply.
pub(super) enum CallFailure {
    /// It was never written: no bridge is connected.
    Unavailable,
    /// The bridge refused to queue it; it was never written.
    Refused(Refused),
    /// Writing the SDK touch that precedes it failed; it may have reached Harness.
    /// The bridge was retired: `sent` is false only when the call was
    /// withdrawn from the queue before the writer began it.
    Disconnected {
        error: &'static str,
        sent: bool,
    },
    TimedOut {
        sent: bool,
    },
}

impl CallFailure {
    pub(super) fn sent(&self) -> bool {
        match self {
            Self::Unavailable | Self::Refused(_) => false,
            Self::Disconnected { sent, .. } | Self::TimedOut { sent } => *sent,
        }
    }
}

impl BridgeCall {
    /// When a call sent now gives up: the one deadline for both the queued
    /// frame and the pending call.
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.timeout().map(|timeout| Instant::now() + timeout)
    }

    pub(super) fn timeout(&self) -> Option<Duration> {
        match self {
            // History is bounded by `History::deadline`, which also releases
            // the live events it holds.
            Self::History => None,
            // A sign-in waits for the user (a browser, a device code); Esc
            // cancels it. Its prompt answers and cancellation are bounded.
            Self::Auth {
                operation: AuthCall::SignIn,
                ..
            } => None,
            // It takes as long as the user lets it; Esc stops it.
            Self::Shell { .. } | Self::Command => None,
            Self::Providers { .. }
            | Self::SessionInfo { .. }
            | Self::RouteRead { .. }
            | Self::Permissions { .. } => Some(PROVIDER_READ_TIMEOUT),
            Self::Models => Some(MODELS_READ_TIMEOUT),
            Self::SessionTitles { .. } => Some(TITLE_READ_TIMEOUT),
            Self::ResumeRoute { .. } => Some(ROUTE_LOOKUP_TIMEOUT),
            Self::RestoreModel { .. } => Some(MODEL_SELECT_TIMEOUT),
            Self::Steer
            | Self::ApplyPermission
            | Self::CancelCompaction
            | Self::ClearQueue
            | Self::StopShell
            | Self::StopCommand
            | Self::RecallQueue => Some(STEER_TIMEOUT),
            Self::CompleteSkills | Self::CompleteFiles(_) => Some(PROVIDER_READ_TIMEOUT),
            Self::SelectModel(_) => Some(MODEL_SELECT_TIMEOUT),
            // A finished subagent's whole log may have to be read, also to
            // continue it with a message or to change its model.
            Self::Work {
                call:
                    work::WorkCall::Conversation { .. }
                    | work::WorkCall::Message { .. }
                    | work::WorkCall::Facts { .. }
                    | work::WorkCall::SelectModel { .. },
            } => Some(CONVERSATION_TIMEOUT),
            Self::Work { .. } => Some(WORK_CALL_TIMEOUT),
            Self::Custom { call, .. } => Some(match call {
                custom_wire::CustomCall::Describe { .. } => PROVIDER_READ_TIMEOUT,
                // Longer than the bridge's own discovery deadline, so its
                // cancelled/timed-out answer normally arrives first.
                custom_wire::CustomCall::Discover(_) => DISCOVERY_TIMEOUT,
                custom_wire::CustomCall::Cancel { .. } => STEER_TIMEOUT,
                _ => BRIDGE_CALL_TIMEOUT,
            }),
            Self::Settings { call, .. } => Some(match call {
                settings::SettingsCall::List => PROVIDER_READ_TIMEOUT,
                settings::SettingsCall::Update { .. }
                | settings::SettingsCall::Subagents { .. } => BRIDGE_CALL_TIMEOUT,
            }),
            Self::Interrupt
            | Self::Review(_)
            | Self::Action
            | Self::Auth { .. }
            | Self::Sessions { .. }
            | Self::Skills
            | Self::Attach => Some(BRIDGE_CALL_TIMEOUT),
        }
    }

    pub(super) fn session_scoped(&self) -> bool {
        matches!(
            self,
            Self::Interrupt
                | Self::SelectModel(_)
                | Self::History
                | Self::SessionInfo { .. }
                | Self::RouteRead { .. }
                | Self::ResumeRoute { .. }
                | Self::RestoreModel { .. }
                | Self::Permissions { .. }
                | Self::ApplyPermission
                | Self::Skills
                | Self::Attach
                | Self::Steer { .. }
                | Self::CancelCompaction
                | Self::ClearQueue
                | Self::Shell { .. }
                | Self::Command
                | Self::StopCommand
                | Self::Review(_)
                | Self::Work { .. }
        )
    }
}

pub(super) enum AuthCall {
    SignIn,
    Answer { prompt: u64 },
    Cancel,
}

impl AuthCall {
    pub(super) fn failed(self, attempt: u64, message: String) -> Update {
        match self {
            Self::SignIn => Update::SignInDone {
                attempt,
                result: Err(message),
            },
            Self::Answer { .. } | Self::Cancel => Update::SignInControlFailed {
                attempt,
                cancel: matches!(self, Self::Cancel),
                message,
            },
        }
    }

    pub(super) fn complete(
        self,
        attempt: u64,
        result: &Value,
        error: Option<&str>,
    ) -> Option<Update> {
        if let Some(error) = error {
            return Some(self.failed(attempt, error.to_owned()));
        }
        if auth_id(&result["attempt"]) != Some(attempt) {
            return Some(self.failed(
                attempt,
                "Missing or invalid attempt in sign-in reply".into(),
            ));
        }
        match self {
            Self::SignIn => Some(Update::SignInDone {
                attempt,
                result: match result["status"].as_str() {
                    Some("authorized") => Ok(SignInOutcome::Authorized),
                    Some("cancelled") => Ok(SignInOutcome::Cancelled),
                    _ => Err("Unknown sign-in outcome from Harness".into()),
                },
            }),
            Self::Answer { prompt }
                if result["accepted"] == true && auth_id(&result["prompt"]) == Some(prompt) =>
            {
                None
            }
            Self::Cancel if result["accepted"] == true => None,
            _ => Some(self.failed(
                attempt,
                "Invalid sign-in acknowledgement from bridge".into(),
            )),
        }
    }
}

pub(super) enum ReviewRead {
    Older {
        id: u64,
        read: HistoryRead,
    },
    Search {
        id: u64,
        query: String,
        cursor: Option<String>,
    },
    Turns {
        id: u64,
        before_turn: Option<u64>,
    },
    Changes {
        id: u64,
        seq: u64,
    },
    Diff {
        id: u64,
        seq: u64,
        index: usize,
    },
}

impl ReviewRead {
    pub(super) fn complete(self, result: Result<&Value, String>) -> Update {
        match self {
            Self::Older { id, read } => Update::OlderHistory {
                request_id: id,
                read,
                result: result.and_then(review_wire::older),
            },
            Self::Search { id, query, cursor } => Update::SessionSearch {
                request_id: id,
                query,
                cursor,
                result: result.map(review_wire::search),
            },
            Self::Turns { id, before_turn } => Update::Turns {
                request_id: id,
                before_turn,
                result: result.map(review_wire::turns),
            },
            Self::Changes { id, seq } => Update::TurnChanges {
                request_id: id,
                seq,
                result: result.map(review_wire::changes),
            },
            Self::Diff { id, seq, index } => Update::TurnDiff {
                request_id: id,
                seq,
                index,
                result: result.map(review_wire::diff),
            },
        }
    }
}

impl SdkSession {
    /// Drops an unusable bridge and fails every outstanding call. A lost
    /// connection, a rejected protocol and a failed write all end here so later
    /// bridge operations see exactly the same unavailable state. The socket is
    /// shut down first: nothing more is written, the reader thread exits, and
    /// the plugin sees the connection close. There is no reconnection, so no
    /// later frame or reply can reach a retired call.
    ///
    /// Each call is then withdrawn: one the writer never began is reported as
    /// not sent, any other as possibly applied. The socket is closed first,
    /// so a frame the writer claims after this point cannot reach Harness;
    /// reporting it as possibly sent is merely conservative.
    pub(super) fn retire_bridge(&mut self, error: &'static str, history_warning: &str) {
        if let Some(mut bridge) = self.bridge.take() {
            bridge.shutdown();
        }
        self.bridge_due = None;
        self.work_watch = None;
        self.reset_provisional();
        let mut calls: Vec<_> = std::mem::take(&mut self.bridge_calls).into_iter().collect();
        calls.sort_unstable_by_key(|(id, _)| *id);
        for (_, pending) in calls {
            let (call, sent) = pending.settle();
            self.fail_call(call, CallFailure::Disconnected { error, sent });
        }
        if let Some(session) = self
            .resume_lookup
            .as_ref()
            .map(|lookup| lookup.session.clone())
        {
            self.resume_route_fallback(&session);
        }
        // After the calls, so the frontend's own disconnected state is final.
        self.emit(Update::Bridge(false));
        self.finish_history(Some(history_warning));
    }

    /// Fails every call past its deadline, oldest first.
    pub(super) fn expire_bridge_calls(&mut self, now: Instant) {
        let mut expired: Vec<u64> = self
            .bridge_calls
            .iter()
            .filter(|(_, pending)| pending.deadline.is_some_and(|deadline| now >= deadline))
            .map(|(&id, _)| id)
            .collect();
        expired.sort_unstable();
        for id in expired {
            if let Some(pending) = self.bridge_calls.remove(&id) {
                // A call still queued behind a stalled writer is withdrawn
                // here and reported as not sent.
                let (call, sent) = pending.settle();
                self.fail_call(call, CallFailure::TimedOut { sent });
            }
        }
    }

    /// The one place a bridge call ends without a reply. A call that may have
    /// reached Harness is reported as uncertain or unconfirmed, never retried.
    pub(super) fn fail_call(&mut self, call: BridgeCall, failure: CallFailure) {
        let sent = failure.sent();
        let reason = |timed_out: &str| match &failure {
            CallFailure::Unavailable => "Harness bridge is not connected".to_owned(),
            CallFailure::Refused(refused) => capitalized(refused.message()),
            CallFailure::Disconnected { error, sent: true } => (*error).to_owned(),
            CallFailure::Disconnected { error, sent: false } => {
                format!("{error} before the request was sent")
            }
            CallFailure::TimedOut { sent: true } => timed_out.to_owned(),
            CallFailure::TimedOut { sent: false } => {
                "Timed out before the Harness bridge accepted the request".to_owned()
            }
        };
        const TIMED_OUT: &str = "Timed out waiting for the Harness bridge";
        let update = match call {
            // `finish_history` reports it and releases the held live events.
            BridgeCall::History => return,
            // The route read is a best-effort correction; the display keeps
            // what it had, and the read is retried once.
            BridgeCall::RouteRead { session } => return self.route_read_failed(&session),
            BridgeCall::ResumeRoute { session } => {
                return self.resume_route_fallback(&session);
            }
            BridgeCall::RestoreModel { session } => {
                if !self.closed {
                    let why = reason("Timed out waiting for the restored model selection");
                    if let Err(error) = self.finish_resume_restore(&session, Some(&why)) {
                        self.close(error);
                    }
                }
                return;
            }
            // A lost bridge leaves a sign-in's outcome unknown, which the
            // frontend reports for the whole attempt on `Bridge(false)`.
            BridgeCall::Auth { .. } if matches!(failure, CallFailure::Disconnected { .. }) => {
                return;
            }
            BridgeCall::Interrupt if matches!(failure, CallFailure::Unavailable) => {
                Update::InterruptFailed(
                    "Interrupt needs the Harness bridge, which is not connected.".into(),
                )
            }
            BridgeCall::Interrupt if !sent => {
                Update::InterruptFailed(format!("Interrupt not sent: {}.", reason(TIMED_OUT)))
            }
            BridgeCall::Interrupt => Update::InterruptFailed(format!(
                "Interrupt not confirmed: {}. It may already have been applied.",
                reason(TIMED_OUT)
            )),
            BridgeCall::CancelCompaction if matches!(failure, CallFailure::Unavailable) => {
                Update::Failed(
                    "Cancelling compaction needs the Harness bridge, which is not connected."
                        .into(),
                )
            }
            BridgeCall::CancelCompaction if !sent => {
                Update::Failed(format!("Cancel not sent: {}.", reason(TIMED_OUT)))
            }
            BridgeCall::CancelCompaction => Update::Failed(format!(
                "Cancel not confirmed: {}. It may already have been applied.",
                reason(TIMED_OUT)
            )),
            BridgeCall::ClearQueue if matches!(failure, CallFailure::Unavailable) => {
                Update::QueueCleared(QueueClear::Unsent(
                    "Clearing the queue needs the Harness bridge, which is not connected".into(),
                ))
            }
            BridgeCall::ClearQueue if !sent => {
                Update::QueueCleared(QueueClear::Unsent(reason(TIMED_OUT)))
            }
            BridgeCall::ClearQueue => Update::QueueCleared(QueueClear::Unknown(reason(TIMED_OUT))),
            BridgeCall::SelectModel(request) => {
                if request.reapply {
                    self.reapplied_selection = None;
                }
                let error =
                    reason("Timed out waiting for model validation; selection was not confirmed");
                return self.fail_model(sent || request.reapply, error);
            }
            BridgeCall::Review(read) => read.complete(Err(reason(TIMED_OUT))),
            BridgeCall::Providers { request_id } => Update::Providers {
                request_id,
                result: Err(match failure {
                    CallFailure::Unavailable => ProviderReadError::BridgeUnavailable,
                    CallFailure::Refused(refused) => {
                        ProviderReadError::Request(capitalized(refused.message()))
                    }
                    CallFailure::Disconnected { .. } => ProviderReadError::BridgeDisconnected,
                    CallFailure::TimedOut { .. } => ProviderReadError::TimedOut,
                }),
            },
            BridgeCall::Models => Update::Models(Catalog::Failed(reason(
                "Timed out waiting for the model catalog.",
            ))),
            BridgeCall::Custom { request_id, call } => Update::Custom {
                request_id,
                result: Err(custom_wire::CustomError {
                    message: reason(TIMED_OUT),
                    unconfirmed: sent && call.writes(),
                }),
            },
            BridgeCall::Settings { request_id, call } => Update::Settings {
                request_id,
                result: Err(settings::SettingsError {
                    message: reason(TIMED_OUT),
                    unconfirmed: sent && call.writes(),
                }),
            },
            BridgeCall::Action if !sent => Update::Failed(reason(TIMED_OUT)),
            BridgeCall::Action => Update::Failed(format!(
                "{} · the change may not have been applied; reopen /providers to check",
                reason(TIMED_OUT)
            )),
            BridgeCall::Auth { attempt, operation } => operation.failed(attempt, reason(TIMED_OUT)),
            BridgeCall::SessionInfo { request_id } => Update::SessionInfo {
                request_id,
                result: Err(reason("Timed out waiting for the model metadata lookup.")),
            },
            BridgeCall::Permissions { request_id } => Update::Permissions {
                request_id,
                result: Err(reason(TIMED_OUT)),
            },
            BridgeCall::ApplyPermission if !sent => Update::PermissionRejected(reason(TIMED_OUT)),
            BridgeCall::ApplyPermission => Update::PermissionUncertain(reason(TIMED_OUT)),
            BridgeCall::Sessions { generation } => {
                if generation != self.sessions_generation {
                    return;
                }
                Update::Sessions(Err(reason("Timed out waiting for the session list.")))
            }
            BridgeCall::SessionTitles { request_id } => Update::SessionTitles {
                request_id,
                result: Err(reason("Timed out waiting for session titles.")),
            },
            BridgeCall::Skills => Update::Failed(reason(TIMED_OUT)),
            BridgeCall::CompleteSkills => Update::SkillMatches(Err(reason(TIMED_OUT))),
            BridgeCall::CompleteFiles(read) => read.failed(reason(TIMED_OUT)),
            BridgeCall::Shell { run } => {
                let error = reason(TIMED_OUT);
                return self.shell_failed(run, &error);
            }
            BridgeCall::Command if !sent => Update::Rejected(reason(TIMED_OUT)),
            BridgeCall::Command => Update::SubmissionUncertain(reason(TIMED_OUT)),
            BridgeCall::StopShell | BridgeCall::StopCommand => {
                let message = format!(
                    "Could not confirm that the command stopped: {}",
                    reason(TIMED_OUT)
                );
                match call {
                    BridgeCall::StopCommand => Update::CommandNotStopped(message),
                    _ => Update::Failed(message),
                }
            }
            BridgeCall::RecallQueue => Update::QueueRecalled(Err(RecallFailure {
                uncertain: sent && !matches!(failure, CallFailure::Unavailable),
                reason: reason(TIMED_OUT),
            })),
            BridgeCall::Attach => {
                Update::Failed(format!("Could not attach: {}", reason(TIMED_OUT)))
            }
            BridgeCall::Steer if !sent => Update::Rejected(reason(TIMED_OUT)),
            BridgeCall::Steer => {
                Update::SubmissionUncertain(reason("Timed out waiting for the steer receipt"))
            }
            BridgeCall::Work { call } => {
                let mut error = reason("Timed out waiting for the Harness work bridge");
                if sent {
                    // A written control may have run even though no reply came.
                    match call {
                        work::WorkCall::Interrupt { .. } => {
                            error.push_str(". The interrupt may already have been applied.");
                        }
                        work::WorkCall::StopJob { .. } | work::WorkCall::StopWorkflow { .. } => {
                            error.push_str(". The stop may already have been applied.");
                        }
                        work::WorkCall::Message { .. } => {
                            error.push_str(". It may already have been delivered.");
                        }
                        work::WorkCall::Schedule { .. } | work::WorkCall::SelectModel { .. } => {
                            error.push_str(". The change may already have been applied.");
                        }
                        _ => {}
                    }
                }
                match self.settle_work_call(call, &Value::Null, Some(&error)) {
                    Some(Update::Work(event)) if sent => Update::Work(event.uncertain()),
                    Some(update) => update,
                    None => return,
                }
            }
        };
        self.emit(update);
    }

    pub(super) fn shell_failed(&mut self, run: u64, reason: &str) {
        self.emit(Update::Shell {
            run,
            state: crate::shell::State::Failed(crate::shell::plain(reason)),
        });
    }

    /// Settles one Work call from the transport. A failed watch clears the
    /// recorded watch so the next open asks again.
    pub(super) fn settle_work_call(
        &mut self,
        call: work::WorkCall,
        result: &Value,
        error: Option<&str>,
    ) -> Option<Update> {
        if error.is_some() && matches!(call, work::WorkCall::Watch { .. }) {
            // A failed watch must be retryable by the next open.
            self.work_watch = None;
        }
        work::complete(call, result, error, &self.session).map(Update::Work)
    }

    /// Forgets the in-flight provider read, if any, so its late reply is ignored.
    pub(super) fn take_provider_read(&mut self) -> Option<u64> {
        // At most one provider read is tracked.
        let (id, request_id) = self
            .bridge_calls
            .iter()
            .find_map(|(&id, pending)| match pending.call {
                BridgeCall::Providers { request_id } => Some((id, request_id)),
                _ => None,
            })?;
        self.bridge_calls.remove(&id);
        Some(request_id)
    }

    /// Makes outstanding session listings obsolete and withdraws any frame
    /// still queued. Listings are profile-wide, but a reply belongs to the
    /// attachment that asked for it: after a switch it must neither reach the
    /// frontend nor resolve a newer refresh guard.
    pub(super) fn invalidate_sessions_listing(&mut self) {
        self.sessions_generation = self.sessions_generation.wrapping_add(1);
        self.bridge_calls
            .retain(|_, pending| !matches!(pending.call, BridgeCall::Sessions { .. }));
        // A terminal or Ready update already queued for an older generation is
        // equally obsolete; retire it before it can satisfy a newer refresh.
        self.pending
            .retain(|update| !matches!(update, Update::Sessions(_)));
    }

    /// Drops title batches asked for by the previous attachment.
    pub(super) fn retire_session_titles(&mut self) {
        self.bridge_calls
            .retain(|_, pending| !matches!(pending.call, BridgeCall::SessionTitles { .. }));
        self.pending
            .retain(|update| !matches!(update, Update::SessionTitles { .. }));
    }

    /// Reuses an in-flight listing for the current generation, so repeated
    /// `/sessions` opens share one `sessions/list`. Otherwise starts a new
    /// generation: older listings become obsolete before the fresh request is
    /// sent (or fails unavailable). Title batches are left alone: the frontend
    /// matches them by request id, and may still be waiting for one.
    pub(super) fn request_sessions(&mut self) {
        if self.bridge_calls.values().any(|pending| {
            matches!(
                pending.call,
                BridgeCall::Sessions { generation } if generation == self.sessions_generation
            )
        }) {
            return;
        }
        self.invalidate_sessions_listing();
        let generation = self.sessions_generation;
        let mut params = json!({});
        if !self.opened_sessions.is_empty() {
            params["opened"] = Value::Object(
                self.opened_sessions
                    .iter()
                    .map(|(id, ms)| (id.clone(), json!(ms)))
                    .collect(),
            );
        }
        self.bridge_call("sessions/list", params, BridgeCall::Sessions { generation });
    }

    /// Requests exact titles for rows the picker is about to show.
    pub(super) fn request_session_titles(&mut self, request_id: u64, ids: Vec<String>) {
        self.bridge_call(
            "sessions/titles",
            json!({ "ids": ids }),
            BridgeCall::SessionTitles { request_id },
        );
    }

    pub(super) fn request_providers(&mut self, request_id: u64) {
        // A post-action read must not reuse an older in-flight snapshot.
        self.take_provider_read();
        if self.closed {
            self.emit(Update::Providers {
                request_id,
                result: Err(ProviderReadError::RuntimeDisconnected),
            });
        } else {
            self.bridge_call(
                "providers/list",
                json!({}),
                BridgeCall::Providers { request_id },
            );
        }
    }

    pub(super) fn info_failed(&mut self, request_id: u64, error: impl Into<String>) {
        self.emit(Update::SessionInfo {
            request_id,
            result: Err(error.into()),
        });
    }

    pub(super) fn review_target(&self, mut params: Value) -> Value {
        params["sessionId"] = json!(self.session);
        // The bridge still checks for a live Agent first; a previous SDK
        // request may have materialized it before its response reaches us.
        if self.fresh_session && !self.needs_session && self.initialize.is_none() {
            params["allowUnmaterialized"] = json!(true);
        }
        params
    }

    /// Sends one bridge call. The bridge is optional, so a missing bridge or a
    /// failed write is reported through the call, never returned to the loop.
    pub(super) fn bridge_call(&mut self, method: &str, params: Value, call: BridgeCall) {
        // Models keeps its deduplication: a repeat open joins the pending read.
        // Session listings coalesce in `request_sessions`, before any
        // invalidation, so a repeat joins the current generation.
        if matches!(call, BridgeCall::Models)
            && self
                .bridge_calls
                .values()
                .any(|pending| matches!(pending.call, BridgeCall::Models))
        {
            return;
        }
        let Some(bridge) = self.bridge.as_mut().filter(|bridge| bridge.connected()) else {
            return self.fail_call(call, CallFailure::Unavailable);
        };
        // Queuing never blocks. A write that fails later is published by the
        // writer and retires the bridge from `poll`.
        let deadline = call.deadline();
        match bridge.request(method, params, deadline) {
            Ok((id, send)) => {
                self.bridge_calls
                    .insert(id, PendingCall::queued(call, send, deadline));
            }
            Err(Refused::NotConnected) => self.fail_call(call, CallFailure::Unavailable),
            Err(refused) => self.fail_call(call, CallFailure::Refused(refused)),
        }
    }
}
