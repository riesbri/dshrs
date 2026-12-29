//! Control requests over the SDK: model selection, touches, resume and their deadlines.

use super::{BridgeCall, PendingRequest, SdkSession, valid_route};
use crate::{
    bridge::Bridge,
    phase,
    sdk_writer::PendingSend,
    transport::{ModelChange, Update},
};
use serde_json::{Value, json};
use std::{
    io,
    time::{Duration, Instant},
};

/// Session touches only materialize/read the Agent. Model selection already
/// used this bound before the other touch-then-act controls were added.
pub(super) const TOUCH_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) const STEER_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) const MODEL_SELECT_TIMEOUT: Duration = Duration::from_secs(8);

/// `skills/list` rows as `(name, description)`.
pub(super) fn skill_rows(result: &Value) -> Vec<(String, String)> {
    result["skills"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|skill| {
            let text = |field: &Value| field.as_str().map(str::to_owned);
            (
                text(&skill["name"]).unwrap_or_default(),
                text(&skill["description"]).unwrap_or_default(),
            )
        })
        .collect()
}

/// `commands/changed` rows as `(name, description)`, with how to use them.
pub(super) fn command_rows(params: &Value) -> Vec<(String, String)> {
    let row = |command: &Value| {
        let name = command["name"].as_str()?.to_owned();
        let mut detail = command["description"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if let Some(hint) = command["hint"].as_str() {
            detail = format!("{detail} · {hint}");
        }
        Some((name, detail))
    };
    let commands = params["commands"].as_array().into_iter().flatten();
    commands.filter_map(row).collect()
}

/// One `@` lookup. It fails quietly: the draft is unaffected.
#[derive(Clone)]
pub(super) struct FileQuery {
    pub(super) request_id: u64,
    pub(super) query: String,
}

impl FileQuery {
    pub(super) fn failed(self, reason: String) -> Update {
        Update::FileMatches {
            request_id: self.request_id,
            result: Err(reason),
        }
    }
}

pub(super) enum Control {
    Cwd,
    /// The session exists in Harness now; apply this model route to it.
    SelectAfterTouch(ModelRequest),
    /// A resume was accepted as already open/opening; attach once the session
    /// is actually materialized and its cwd is known.
    ResumeAfterTouch {
        session: String,
    },
    /// The session exists in Harness now; read its projections.
    InfoAfterTouch {
        request_id: u64,
        include_model: bool,
    },
    PermissionsAfterTouch {
        request_id: u64,
    },
    /// The session exists in Harness now; list skills with its cwd and scope.
    SkillsAfterTouch,
    /// The session exists in Harness now; read completions for it.
    CompleteAfterTouch(FileQuery),
    /// The session exists in Harness now; run this command in it.
    ShellAfterTouch {
        run: u64,
        command: String,
    },
    /// The session exists in Harness now; run this plugin command in it.
    CommandAfterTouch {
        line: String,
    },
    /// The session exists in Harness now; store this file for it.
    AttachAfterTouch {
        path: String,
    },
}

pub(super) struct PendingControl {
    pub(super) call: Control,
    pub(super) deadline: Instant,
    pub(super) send: Option<PendingSend>,
}

impl PendingControl {
    pub(super) fn expired(&self, now: Instant) -> bool {
        now >= self.deadline
    }
}

pub(super) struct ModelRequest {
    pub(super) session: String,
    pub(super) route: String,
    pub(super) effort: Option<String>,
    pub(super) reapply: bool,
}

impl SdkSession {
    pub(super) fn model_pending(&self) -> bool {
        self.controls
            .values()
            .any(|pending| matches!(pending.call, Control::SelectAfterTouch(_)))
            || self
                .bridge_calls
                .values()
                .any(|pending| matches!(pending.call, BridgeCall::SelectModel(_)))
    }

    pub(super) fn resume_ready_pending(&self) -> bool {
        self.controls
            .values()
            .any(|pending| matches!(pending.call, Control::ResumeAfterTouch { .. }))
    }

    /// Whether no session can take a request yet: it is closed, still being
    /// opened or replayed, or waiting for its directory.
    pub(super) fn session_unready(&self) -> bool {
        self.closed
            || self.needs_session
            || self.initialize.is_some()
            || self.resume_in_progress()
            || self.resume_ready_pending()
            || self.cwd_read_pending()
            || self.history.is_some()
    }

    pub(super) fn cwd_read_pending(&self) -> bool {
        self.controls
            .values()
            .any(|pending| matches!(pending.call, Control::Cwd))
    }

    pub(super) fn model_state(&self) -> ModelChange {
        if self.model_unconfirmed || self.model_fence {
            ModelChange::Unconfirmed
        } else {
            ModelChange::Stable
        }
    }

    pub(super) fn fail_model(&mut self, unconfirmed: bool, error: impl std::fmt::Display) {
        self.model_unconfirmed |= unconfirmed;
        self.emit(Update::ModelChange(self.model_state()));
        self.emit(Update::Failed(format!("Could not switch model: {error}")));
    }

    pub(super) fn select_model(&mut self, request: ModelRequest) {
        let (provider, model) = request
            .route
            .split_once('/')
            .expect("route validated before touch");
        let mut params = json!({"sessionId": self.session, "provider": provider, "model": model});
        if let Some(effort) = &request.effort {
            params["reasoningEffort"] = json!(effort);
        }
        self.bridge_call("session/model", params, BridgeCall::SelectModel(request));
    }

    /// Harness creates sessions lazily; a cwd read makes this one exist first.
    pub(super) fn touch_then_select(
        &mut self,
        route: String,
        effort: Option<String>,
        reapply: bool,
    ) {
        if self.model_pending() {
            self.emit(Update::Failed(
                "Wait for the current model selection".into(),
            ));
            return;
        }
        if !valid_route(&route) {
            self.fail_model(reapply, "Expected PROVIDER/MODEL");
            return;
        }
        if self.admission.is_some() {
            self.fail_model(
                reapply,
                "An earlier submission is still unconfirmed; wait for Harness to answer it, or \
                 use /new to detach",
            );
            return;
        }
        if self.session_unready() {
            self.fail_model(reapply, "Wait for Harness to finish opening the session");
            return;
        }
        if !self.bridge.as_ref().is_some_and(Bridge::connected) {
            self.fail_model(reapply, "Harness bridge is not connected");
            return;
        }
        self.retire_route_read();
        let call = Control::SelectAfterTouch(ModelRequest {
            session: self.session.clone(),
            route: route.clone(),
            effort: effort.clone(),
            reapply,
        });
        if self.touch(call, TOUCH_TIMEOUT) {
            if reapply {
                self.reapplied_selection = Some((route, effort));
            }
            self.emit(Update::ModelChange(ModelChange::Pending));
        }
    }

    pub(super) fn touch(&mut self, call: Control, timeout: Duration) -> bool {
        let session = match &call {
            Control::ResumeAfterTouch { session } => session,
            _ => &self.session,
        };
        match self.sdk.request(
            "session/working-directory/get",
            json!({"sessionId": session}),
            timeout,
        ) {
            Ok(request) => {
                if matches!(call, Control::Cwd) {
                    phase::mark("cwd_queued", format_args!("id={}", request.id));
                }
                self.controls.insert(
                    request.id,
                    PendingControl {
                        call,
                        deadline: request.deadline,
                        send: request.send,
                    },
                );
                true
            }
            Err(error) => {
                self.fail_touch(call, &format!("request not sent: {error}"));
                false
            }
        }
    }

    /// Why the queue cannot be changed now, if it cannot.
    pub(super) fn queue_refusal(&self) -> Option<&'static str> {
        if self.admission.is_some() {
            // The unconfirmed prompt may or may not be queued yet.
            Some("An earlier submission is still unconfirmed; wait for Harness to answer it")
        } else if self.session_unready() {
            Some("No session is ready")
        } else {
            None
        }
    }

    pub(super) fn fail_touch(&mut self, call: Control, reason: &str) {
        match call {
            Control::SelectAfterTouch(request) => {
                if request.reapply {
                    self.reapplied_selection = None;
                }
                self.fail_model(request.reapply, reason)
            }
            Control::Cwd => self.emit(Update::Failed(format!(
                "Could not read the session directory: {reason}"
            ))),
            Control::ResumeAfterTouch { session } => self.fail_resume(format!(
                "Could not confirm {session} is ready: {reason}; retry /resume"
            )),
            Control::InfoAfterTouch { request_id, .. } => self.info_failed(request_id, reason),
            Control::PermissionsAfterTouch { request_id } => self.emit(Update::Permissions {
                request_id,
                result: Err(reason.into()),
            }),
            Control::SkillsAfterTouch => {
                self.emit(Update::Failed(format!("Could not list skills: {reason}")))
            }
            Control::CompleteAfterTouch(read) => self.emit(read.failed(reason.into())),
            Control::ShellAfterTouch { run, .. } => self.shell_failed(run, reason),
            Control::CommandAfterTouch { .. } => self.emit(Update::Rejected(reason.into())),
            Control::AttachAfterTouch { path } => {
                self.emit(Update::Failed(format!("Could not attach {path}: {reason}")))
            }
        }
    }

    /// Remove the owner before handling failure; an expired or withdrawn
    /// touch can never launch a dependent bridge call.
    fn expire_controls(&mut self, now: Instant) {
        let mut expired: Vec<_> = self
            .controls
            .iter()
            .filter(|(_, pending)| pending.expired(now))
            .map(|(&id, _)| id)
            .collect();
        expired.sort_unstable();
        for id in expired {
            let pending = self.controls.remove(&id).expect("expired control");
            let reason = if pending.send.as_ref().is_some_and(PendingSend::cancel) {
                "Timed out before the request was sent"
            } else {
                "Timed out waiting for Harness session metadata"
            };
            let confirming_cwd = matches!(pending.call, Control::Cwd);
            self.fail_touch(pending.call, reason);
            if confirming_cwd {
                self.finish_resume_readiness();
            }
        }
    }

    pub(super) fn fail_resume(&mut self, message: String) {
        if self.needs_session {
            self.emit(Update::StartupResumeFailed(message));
        } else {
            self.emit(Update::ResumeFailed(message));
        }
    }

    /// A resume refused before an RPC was queued has its own outcome so the
    /// app rolls back only the rejected transition, never an in-flight one.
    pub(super) fn reject_resume(&mut self, message: String) {
        if self.needs_session {
            self.emit(Update::StartupResumeFailed(message));
        } else {
            self.emit(Update::ResumeRejected(message));
        }
    }

    pub(super) fn wait_for_settlement(&mut self) -> io::Result<()> {
        if self.settlement.is_none() {
            // Its dedicated slot is not shared with ordinary or reply traffic.
            // An obsolete wait ahead of this query has already left the FIFO.
            self.settlement = Some(self.sdk.wait(&self.session).map_err(|error| io::Error::other(
                format!("Harness acknowledged the submission, but settlement cannot be observed: {error}"),
            ))?);
        }
        Ok(())
    }

    pub(super) fn expire_sdk_requests(&mut self, now: Instant) {
        if self.closed {
            return;
        }
        if self
            .initialize
            .as_ref()
            .is_some_and(|request| request.expired(now))
        {
            let unsent = self
                .initialize
                .take()
                .is_some_and(|request| request.cancel());
            self.close(io::Error::other(if unsent {
                "Timed out before the initialization request was sent"
            } else {
                "Timed out waiting for Harness to initialize"
            }));
            return;
        }
        if !self.admission_abandoned
            && self
                .admission
                .as_ref()
                .is_some_and(|request| request.expired(now))
        {
            if self.admission.as_ref().is_some_and(PendingRequest::cancel) {
                self.admission = None;
                self.admission_native = false;
                self.emit(Update::Rejected(
                    "Timed out before the submission was sent".into(),
                ));
            } else {
                self.admission_abandoned = true;
                self.emit(Update::AdmissionUncertain(if self.admission_native {
                "Timed out waiting for Harness to finish the command; it may still be running or \
                 may have completed. Wait for Harness to confirm it, or use /new to detach."
                    .into()
            } else {
                "Timed out waiting for Harness to acknowledge the prompt; it may have been \
                 queued. Wait for Harness to confirm it, or use /new to detach."
                    .into()
                }));
            }
        }
        if self
            .resume
            .as_ref()
            .is_some_and(|resume| resume.request.expired(now))
        {
            let resume = self.resume.take().expect("matched resume request");
            if resume.request.cancel() {
                self.fail_resume(format!(
                    "Timed out before the resume of {} was sent; retry /resume",
                    resume.session
                ));
            } else {
                self.fail_resume(format!(
                    "Timed out waiting for Harness to reopen {}; it may still open. Retry /resume.",
                    resume.session
                ));
            }
        }
        if let Some(session) = self
            .resume_lookup
            .as_ref()
            .filter(|lookup| now >= lookup.deadline)
            .map(|lookup| lookup.session.clone())
        {
            self.resume_route_fallback(&session);
        }
        if self
            .cwd_change
            .as_ref()
            .is_some_and(|request| request.expired(now))
        {
            let request = self.cwd_change.take().expect("expired cwd mutation");
            if request.cancel() {
                self.emit(Update::CwdFailed(
                    "Timed out before the directory change was sent".into(),
                ));
            } else {
                // A started mutation may have committed. Admit no prompt against an unknown cwd.
                self.close(io::Error::other(
                    "Timed out waiting for Harness to confirm the directory change; the change may \
                     have applied. Reopen the session to check its cwd",
                ));
                return;
            }
        }
        self.expire_controls(now);
    }
}
