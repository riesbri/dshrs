//! The `Transport` implementation: what the frontend asks of the session.

use super::{
    AuthCall, BridgeCall, CallFailure, Control, ReviewRead, SdkSession, TOUCH_TIMEOUT,
    controls::FileQuery, lost_messages, session_id,
};
use crate::{
    attachments::Image,
    bridge::{Bridge, Lost},
    custom_wire, phase,
    send::SendHandle,
    transport::{
        Control as Operation, Inbound, ModelChange, Outcome, QueueClear, RecallFailure, Reply,
        Transport, Update,
    },
    work::model as work,
};
use serde_json::json;
use std::{
    io,
    time::{Duration, Instant},
};

/// An ordinary query only queues the prompt; it does not run the turn.
pub(super) const ADMISSION_TIMEOUT: Duration = Duration::from_secs(60);

/// Native commands execute their handler, and compaction can legitimately be
/// slow. This is a backstop, not a bound on an agent turn.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(300);

const CWD_TIMEOUT: Duration = Duration::from_secs(30);

impl Transport for SdkSession {
    fn deadline(&self) -> Option<Instant> {
        [
            self.initialize.as_ref().map(|request| request.deadline),
            if self.admission_abandoned {
                None
            } else {
                self.admission.as_ref().map(|request| request.deadline)
            },
            self.resume.as_ref().map(|resume| resume.request.deadline),
            self.resume_lookup.as_ref().map(|lookup| lookup.deadline),
            self.cwd_change.as_ref().map(|request| request.deadline),
            self.bridge_due,
        ]
        .into_iter()
        .flatten()
        .chain(self.controls.values().map(|pending| pending.deadline))
        .chain(self.history.iter().map(|history| history.deadline))
        .chain(
            self.bridge_calls
                .values()
                .filter_map(|pending| pending.deadline),
        )
        .min()
    }

    fn submit(&mut self, text: &str, images: &[Image]) -> io::Result<()> {
        if crate::commands::exact(text)
            .is_some_and(|input| input.command == crate::commands::Command::Permission)
        {
            self.emit(Update::Rejected(
                "Permission changes require a checked Harness preset".into(),
            ));
            return Ok(());
        }
        if self.cwd_change.is_some() {
            self.emit(Update::Rejected("Wait for /cd to finish".into()));
            return Ok(());
        }
        if self.session_unready() {
            self.emit(Update::Rejected(
                "No session is ready to receive a prompt".into(),
            ));
            return Ok(());
        }
        if self.admission.is_some() {
            self.emit(Update::SubmissionUncertain(
                "An earlier submission is still unconfirmed; wait for Harness to answer it, or \
                 use /new to detach."
                    .into(),
            ));
            return Ok(());
        }
        if self.model_fence {
            self.emit(Update::Rejected(
                "The selected model may have been removed; choose one with /model before sending"
                    .into(),
            ));
            return Ok(());
        }
        if self.model_pending() || self.model_unconfirmed {
            self.emit(Update::Rejected(
                "Wait for or reselect the model before sending".into(),
            ));
            return Ok(());
        }
        let native = crate::commands::exact(text)
            .is_some_and(|input| input.native_form() == crate::commands::NativeForm::Supported);
        let timeout = if native {
            COMMAND_TIMEOUT
        } else {
            ADMISSION_TIMEOUT
        };
        match self.sdk.query(&self.session, text, images, timeout) {
            Ok(request) => {
                phase::mark(
                    "prompt_queued",
                    format_args!("id={} native={}", request.id, u8::from(native)),
                );
                self.admission = Some(request);
            }
            Err(error) => {
                phase::mark(
                    "prompt_not_sent",
                    format_args!("native={}", u8::from(native)),
                );
                self.emit(Update::Rejected(format!("Submission not sent: {error}")));
                return Ok(());
            }
        }
        self.admission_abandoned = false;
        self.admission_native = native;
        Ok(())
    }

    fn resume(&mut self, session: &str) -> io::Result<()> {
        self.request_resume(session)
    }

    fn set_cwd(&mut self, path: &str) -> io::Result<()> {
        if self.cwd_change.is_some() {
            // This refusal does not complete the first change.
            self.emit(Update::Failed("Wait for the previous /cd to finish".into()));
            return Ok(());
        }
        if self.session_unready() {
            self.emit(Update::CwdFailed(
                "Wait for Harness to finish opening the session before retrying /cd".into(),
            ));
        } else if self.running {
            self.emit(Update::CwdFailed(
                "Wait for the running turn to finish before retrying /cd".into(),
            ));
        } else if self.admission.is_some() {
            self.emit(Update::CwdFailed(
                "An earlier submission is still unconfirmed; wait for Harness to answer it, or \
                 use /new to detach and retry /cd"
                    .into(),
            ));
        } else if self.settlement.is_some() {
            self.emit(Update::CwdFailed(
                "Harness has not confirmed that the last turn settled; retry /cd, or use /new to \
                 detach if it stays unconfirmed"
                    .into(),
            ));
        } else {
            match self.sdk.request(
                "session/working-directory/set",
                json!({"sessionId": self.session, "path": path}),
                CWD_TIMEOUT,
            ) {
                Ok(request) => self.cwd_change = Some(request),
                Err(error) => self.emit(Update::CwdFailed(format!(
                    "Directory change not sent: {error}"
                ))),
            }
        }
        Ok(())
    }

    fn control(&mut self, operation: Operation) -> io::Result<()> {
        let (method, params, call) = match operation {
            Operation::OlderHistory { request_id, read } => (
                "session/older",
                self.review_target(json!({"beforeSeq": read.before_seq, "limit": read.limit})),
                BridgeCall::Review(ReviewRead::Older {
                    id: request_id,
                    read,
                }),
            ),
            Operation::SessionSearch {
                request_id,
                query,
                cursor,
            } => {
                let mut params = json!({"query": query, "limit": 40});
                if let Some(cursor) = &cursor {
                    params["cursor"] = json!(cursor);
                }
                (
                    "sessions/search",
                    params,
                    BridgeCall::Review(ReviewRead::Search {
                        id: request_id,
                        query,
                        cursor,
                    }),
                )
            }
            Operation::Turns {
                request_id,
                before_turn,
            } => {
                let mut params = self.review_target(json!({"limit": 50}));
                if let Some(turn) = before_turn {
                    params["beforeTurn"] = json!(turn);
                }
                (
                    "session/turns",
                    params,
                    BridgeCall::Review(ReviewRead::Turns {
                        id: request_id,
                        before_turn,
                    }),
                )
            }
            Operation::TurnChanges { request_id, seq } => (
                "session/changes",
                json!({"sessionId": self.session, "seq": seq}),
                BridgeCall::Review(ReviewRead::Changes {
                    id: request_id,
                    seq,
                }),
            ),
            Operation::TurnDiff {
                request_id,
                seq,
                index,
            } => (
                "session/diff",
                json!({"sessionId": self.session, "seq": seq, "index": index}),
                BridgeCall::Review(ReviewRead::Diff {
                    id: request_id,
                    seq,
                    index,
                }),
            ),
            Operation::Providers { request_id } => {
                self.request_providers(request_id);
                return Ok(());
            }
            Operation::Models => ("models/list", json!({}), BridgeCall::Models),
            Operation::SetKey {
                provider,
                key,
                shared_with,
            } => (
                "providers/set-key",
                json!({"provider": provider, "key": key.expose(), "sharedWith": shared_with}),
                BridgeCall::Action,
            ),
            Operation::FenceModel { armed } => {
                // Ordered before the custom write it guards: no prompt can
                // slip between Harness applying a removal and its reply.
                self.model_fence = armed;
                self.emit(Update::ModelChange(self.model_state()));
                return Ok(());
            }
            Operation::Custom { request_id, call } => {
                let (method, params) = custom_wire::request(&call);
                (method, params, BridgeCall::Custom { request_id, call })
            }
            Operation::Settings { request_id, call } => {
                let (method, params) = call.request();
                (method, params, BridgeCall::Settings { request_id, call })
            }
            Operation::ClearKey {
                provider,
                shared_with,
            } => (
                "providers/clear-key",
                json!({"provider": provider, "sharedWith": shared_with}),
                BridgeCall::Action,
            ),
            Operation::Activate { provider } => (
                "providers/activate",
                json!({"provider": provider}),
                BridgeCall::Action,
            ),
            Operation::Deactivate { provider } => (
                "providers/deactivate",
                json!({"provider": provider}),
                BridgeCall::Action,
            ),
            Operation::Forget { key } => {
                ("providers/forget", json!({"key": key}), BridgeCall::Action)
            }
            Operation::SignIn {
                attempt,
                key,
                method,
            } => {
                let mut params = json!({"attempt": attempt, "key": key});
                if let Some(method) = method {
                    params["method"] = json!(method);
                }
                (
                    "providers/sign-in",
                    params,
                    BridgeCall::Auth {
                        attempt,
                        operation: AuthCall::SignIn,
                    },
                )
            }
            Operation::Answer {
                attempt,
                prompt,
                value,
            } => (
                "providers/answer",
                json!({"attempt": attempt, "prompt": prompt, "value": value}),
                BridgeCall::Auth {
                    attempt,
                    operation: AuthCall::Answer { prompt },
                },
            ),
            Operation::CancelSignIn { attempt } => (
                "providers/cancel",
                json!({"attempt": attempt}),
                BridgeCall::Auth {
                    attempt,
                    operation: AuthCall::Cancel,
                },
            ),
            Operation::SessionInfo {
                request_id,
                include_model,
            } => {
                self.touch(
                    Control::InfoAfterTouch {
                        request_id,
                        include_model,
                    },
                    TOUCH_TIMEOUT,
                );
                return Ok(());
            }
            Operation::AttachFile { path } => {
                self.touch(Control::AttachAfterTouch { path }, TOUCH_TIMEOUT);
                return Ok(());
            }
            Operation::DetachFiles => {
                self.retire_file_staging();
                return Ok(());
            }
            Operation::PermissionStatus { request_id } => (
                "session/info",
                json!({"sessionId": self.session, "includeModel": false}),
                BridgeCall::SessionInfo { request_id },
            ),
            Operation::ApplyPermission(selection) => {
                if self.session_unready()
                    || self.cwd_change.is_some()
                    || self.model_pending()
                    || self.model_unconfirmed
                    || self.admission.is_some()
                {
                    self.emit(Update::PermissionRejected(
                        "The session is not ready to change permissions".into(),
                    ));
                    return Ok(());
                }
                (
                    "permissions/apply",
                    json!({"sessionId": self.session, "revision": selection.revision, "value": selection.value,
                        "sandbox": selection.sandbox, "approval": selection.approval}),
                    BridgeCall::ApplyPermission,
                )
            }
            Operation::Permissions { request_id } => {
                let call = BridgeCall::Permissions { request_id };
                if !self.bridge.as_ref().is_some_and(Bridge::connected) {
                    self.fail_call(call, CallFailure::Unavailable);
                } else if !self.fresh_session {
                    self.bridge_call("permissions/list", json!({"sessionId": self.session}), call);
                } else {
                    self.touch(Control::PermissionsAfterTouch { request_id }, TOUCH_TIMEOUT);
                }
                return Ok(());
            }
            Operation::Sessions => {
                self.request_sessions();
                return Ok(());
            }
            Operation::SessionTitles { request_id, ids } => {
                self.request_session_titles(request_id, ids);
                return Ok(());
            }
            Operation::Skills => {
                if !self.bridge.as_ref().is_some_and(Bridge::connected) {
                    self.emit(Update::Failed(
                        "Skills need the Harness bridge, which is not connected".into(),
                    ));
                    return Ok(());
                }
                self.touch(Control::SkillsAfterTouch, TOUCH_TIMEOUT);
                return Ok(());
            }
            // Opening the slash menu must not create a session: before the
            // first prompt the bridge lists the directory's skills instead.
            Operation::CompleteSkills => (
                "skills/list",
                json!({"sessionId": self.session, "allowUnmaterialized": true}),
                BridgeCall::CompleteSkills,
            ),
            Operation::CompleteFiles { request_id, query } => {
                let read = FileQuery { request_id, query };
                if self.bridge.as_ref().is_some_and(Bridge::connected) {
                    self.touch(Control::CompleteAfterTouch(read), TOUCH_TIMEOUT);
                } else {
                    self.emit(read.failed("the Harness bridge is not connected".into()));
                }
                return Ok(());
            }
            Operation::RunShell { run, command } => {
                self.shells.insert(run);
                if self.session_unready() {
                    self.shell_failed(run, "No session is ready");
                } else if !self.bridge.as_ref().is_some_and(Bridge::connected) {
                    self.shell_failed(run, "The Harness bridge is not connected");
                } else {
                    self.touch(Control::ShellAfterTouch { run, command }, TOUCH_TIMEOUT);
                }
                return Ok(());
            }
            Operation::StopShell { run } => {
                // One that still waits for its session is simply not sent.
                let unsent = self.controls.iter().find_map(|(&id, pending)| {
                    matches!(pending.call, Control::ShellAfterTouch { run: waiting, .. } if waiting == run)
                        .then_some(id)
                });
                if let Some(id) = unsent {
                    self.controls.remove(&id);
                    self.shell_failed(run, "Stopped before it started");
                    return Ok(());
                }
                if !self.bridge.as_ref().is_some_and(Bridge::connected) {
                    return Ok(());
                }
                (
                    "session/shell/stop",
                    json!({"run": run}),
                    BridgeCall::StopShell,
                )
            }
            Operation::RunCommand { line } => {
                let refused = if self.session_unready() {
                    Some("No session is ready to run a command")
                } else if self.cwd_change.is_some() {
                    Some("Wait for /cd to finish")
                } else if self.admission.is_some() {
                    Some("An earlier submission is still unconfirmed")
                } else if !self.bridge.as_ref().is_some_and(Bridge::connected) {
                    Some("The Harness bridge is not connected")
                } else {
                    None
                };
                if let Some(reason) = refused {
                    self.emit(Update::Rejected(reason.into()));
                } else {
                    self.touch(Control::CommandAfterTouch { line }, TOUCH_TIMEOUT);
                }
                return Ok(());
            }
            Operation::StopCommand => {
                // One that still waits for its session is simply not sent.
                let unsent = self.controls.iter().find_map(|(&id, pending)| {
                    matches!(pending.call, Control::CommandAfterTouch { .. }).then_some(id)
                });
                if let Some(id) = unsent {
                    self.controls.remove(&id);
                    self.emit(Update::CommandWithdrawn);
                    return Ok(());
                }
                // Nor is one the writer has not begun.
                let withdrawn = self.bridge_calls.iter().find_map(|(&id, pending)| {
                    (matches!(pending.call, BridgeCall::Command)
                        && pending.send.as_ref().is_some_and(SendHandle::cancel))
                    .then_some(id)
                });
                if let Some(id) = withdrawn {
                    self.bridge_calls.remove(&id);
                    self.emit(Update::CommandWithdrawn);
                    return Ok(());
                }
                (
                    "session/command/stop",
                    json!({"sessionId": self.session}),
                    BridgeCall::StopCommand,
                )
            }
            Operation::RecallQueue { steers } => {
                let refused = if self.bridge_calls.values().any(|pending| {
                    matches!(
                        pending.call,
                        BridgeCall::RecallQueue | BridgeCall::ClearQueue
                    )
                }) {
                    Some("the queue is already being changed")
                } else {
                    self.queue_refusal()
                };
                if let Some(reason) = refused {
                    self.emit(Update::QueueRecalled(Err(RecallFailure {
                        reason: reason.into(),
                        uncertain: false,
                    })));
                    return Ok(());
                }
                (
                    "session/queue/recall",
                    json!({"sessionId": self.session, "steers": steers}),
                    BridgeCall::RecallQueue,
                )
            }
            Operation::CancelCompaction { id } => (
                "session/compaction/cancel",
                json!({"sessionId": self.session, "compactionId": id}),
                BridgeCall::CancelCompaction,
            ),
            Operation::ClearQueue => {
                let refused = if self
                    .bridge_calls
                    .values()
                    .any(|pending| matches!(pending.call, BridgeCall::ClearQueue))
                {
                    Some("A queue clear is already in progress")
                } else {
                    self.queue_refusal()
                };
                if let Some(reason) = refused {
                    self.emit(Update::QueueCleared(QueueClear::Unsent(reason.into())));
                    return Ok(());
                }
                (
                    "session/queue/clear",
                    self.review_target(json!({})),
                    BridgeCall::ClearQueue,
                )
            }
            Operation::Steer { text } => {
                if self.admission.is_some() {
                    self.emit(Update::SubmissionUncertain(
                        "An earlier submission is still unconfirmed; wait for Harness to answer \
                         it, or use /new to detach."
                            .into(),
                    ));
                    return Ok(());
                }
                if self.session_unready() {
                    self.emit(Update::Rejected(
                        "No session is ready to receive a steer".into(),
                    ));
                    return Ok(());
                }
                (
                    "session/steer",
                    json!({"sessionId": self.session, "text": text}),
                    BridgeCall::Steer,
                )
            }
            Operation::SelectModel { route, effort } => {
                self.touch_then_select(route, effort, false);
                return Ok(());
            }
            Operation::Work(call) => {
                if let work::WorkCall::Watch { active } = call {
                    self.work_active = active;
                    self.sync_work_watch();
                    return Ok(());
                }
                let (method, params) = work::call_request(&call, &self.session);
                (method, params, BridgeCall::Work { call })
            }
        };
        self.bridge_call(method, params, call);
        Ok(())
    }

    fn interrupt(&mut self) -> io::Result<()> {
        let params = json!({"sessionId": self.session});
        self.bridge_call("session/interrupt", params, BridgeCall::Interrupt);
        Ok(())
    }

    fn respond(&mut self, ticket: u64, reply: Reply) -> io::Result<()> {
        let Some(ticket) = self.tickets.remove(&ticket) else {
            return Ok(());
        };
        let result = match reply {
            Reply::Approval(outcome) => json!({"outcome": match outcome {
                Outcome::AllowOnce => "allowed-once",
                Outcome::Reject => "rejected",
                Outcome::Cancel => "cancelled",
            }}),
            Reply::Answers(answers) => json!({"answers": answers.into_iter().map(|answer| {
                let mut value = json!({"id": answer.id, "selected": answer.selected});
                if let Some(custom) = answer.custom {
                    value["custom"] = json!(custom);
                }
                value
            }).collect::<Vec<_>>()}),
            Reply::Dismissed => json!({"cancelled": true}),
        };
        self.reply_to_harness(ticket.id, result, "answer Harness")
    }

    fn new_session(&mut self) -> io::Result<Option<String>> {
        if self.closed {
            self.emit(Update::NewSessionRejected(
                "Harness is disconnected; restart to open a session".into(),
            ));
            return Ok(None);
        }
        if self.cwd_change.is_some()
            || self.resume_in_progress()
            || self.initialize.is_some()
            || self.model_pending()
        {
            self.emit(Update::NewSessionRejected(
                "A session, directory or model change is in progress; try /new when it finishes"
                    .into(),
            ));
            return Ok(None);
        }
        let unconfirmed = self.model_unconfirmed;
        self.attach(session_id()?, true)?;
        self.pending.retain(|update| {
            matches!(
                update,
                Update::AuthNotice { .. }
                    | Update::AuthPrompt(_)
                    | Update::AuthPromptWithdrawn { .. }
                    | Update::SignInDone { .. }
                    | Update::SignInControlFailed { .. }
                    | Update::Providers { .. }
                    | Update::Bridge(_)
                    | Update::NoBridge
            )
        });
        if unconfirmed && !self.model_fence {
            self.emit(Update::ModelChange(ModelChange::Stable));
        }
        // New SDK sessions start on the initialize route; keep the /model choice.
        if let Some((route, effort)) = self.route.clone() {
            self.touch_then_select(route, effort, true);
        }
        Ok(Some(self.session.clone()))
    }

    fn poll(&mut self, remaining: &mut usize) -> io::Result<Inbound> {
        // Harness's stdin is gone but its stdout may stay open, so no EOF
        // will come: report the loss now, as a disconnect.
        if let Some(reason) = self.sdk.writer.take_failure() {
            self.close(io::Error::other(format!(
                "Could not write to Harness: {reason}"
            )));
        }
        let now = Instant::now();
        self.expire_sdk_requests(now);
        // A stalled call fails visibly instead of pending until the bridge
        // reconnects; `deadline` makes the loop wake for it.
        self.expire_bridge_calls(now);
        if self.bridge_due.take_if(|due| now >= *due).is_some() {
            self.emit(Update::NoBridge);
        }
        if self
            .history
            .as_ref()
            .is_some_and(|history| now >= history.deadline)
        {
            self.finish_history(Some(
                "Earlier messages are unavailable: timed out waiting for Harness history.",
            ));
        }
        // Prefer short bridge bursts (usually provisional stream data) before
        // SDK commits, but never wait for the bridge to empty to check stdout.
        const BRIDGE_BURST: usize = 8;
        loop {
            if let Some(update) = self.pending.pop_front() {
                return Ok(Inbound::Update(update));
            }
            if *remaining == 0 {
                return Ok(Inbound::Exhausted);
            }
            let sdk_first = self.bridge_streak == BRIDGE_BURST;
            if sdk_first {
                self.bridge_streak = 0;
                if self.poll_sdk_frame(remaining) {
                    continue;
                }
            }
            // Take the frame outside the bridge borrow so a protocol rejection
            // can drop the connection from `bridge_frame`.
            match self.bridge.as_mut().map(Bridge::next) {
                Some(Ok(Some(frame))) => {
                    *remaining -= 1;
                    self.bridge_streak += 1;
                    self.bridge_frame(&frame)?;
                    continue;
                }
                Some(Err(lost)) => {
                    let (error, history_warning) = lost_messages(lost);
                    if matches!(lost, Lost::Oversized | Lost::NotUtf8) {
                        // A protocol violation, like a rejected version, is
                        // reported even when no call is waiting on the bridge.
                        self.emit(Update::Failed(error.to_owned()));
                    }
                    self.retire_bridge(error, history_warning);
                    continue;
                }
                Some(Ok(None)) | None => {}
            }
            self.bridge_streak = 0;
            if sdk_first || !self.poll_sdk_frame(remaining) {
                return Ok(Inbound::Empty);
            }
        }
    }
}

/// A `provider/model` route with both parts present.
pub(super) fn valid_route(route: &str) -> bool {
    route
        .split_once('/')
        .is_some_and(|(provider, model)| !provider.is_empty() && !model.is_empty())
}
