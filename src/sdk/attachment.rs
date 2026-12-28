//! Attaching to a session: resume, history replay and the restored route.

use super::decode::{RouteSelection, session_route};
use super::{
    BridgeCall, Control, PendingCall, PendingRequest, SdkSession, TOUCH_TIMEOUT, TicketKind,
    unix_ms,
};
use crate::{
    bridge::Bridge,
    phase,
    transport::{ModelChange, Update},
    work::model as work,
};
use serde_json::{Value, json};
use std::{
    io,
    time::{Duration, Instant},
};

pub(super) struct Resume {
    pub(super) request: PendingRequest,
    pub(super) session: String,
    /// Harness's saved selection, when it differs from the initialize route.
    pub(super) restore: Option<RouteSelection>,
}

/// A resume waiting for Harness's saved model selection before it can send
/// `session/resume`, which would otherwise record the launch route.
pub(super) struct ResumeLookup {
    pub(super) session: String,
    pub(super) deadline: Instant,
}

/// A resumed session whose saved model selection is being applied before
/// attach, so no prompt can use the initialize route in the meantime.
pub(super) struct ResumeRestore {
    pub(super) session: String,
    pub(super) saved: RouteSelection,
}

pub(super) struct History {
    pub(super) deadline: Instant,
    pub(super) request: Option<u64>,
    pub(super) held: Vec<Value>,
}

pub(super) const REPLAY_TIMEOUT: Duration = Duration::from_secs(5);

/// Resume loads history and repairs an interrupted turn.
pub(super) const RESUME_TIMEOUT: Duration = Duration::from_secs(120);

/// Reading the saved selection from Harness's persisted projection is bounded
/// like the other session reads; a slow or unavailable bridge resumes on the
/// launch route instead of blocking the transition.
pub(super) const ROUTE_LOOKUP_TIMEOUT: Duration = Duration::from_secs(6);

/// How many per-process session-open timestamps are remembered and sent to
/// the bridge; matches the bridge's `OPENED_SESSION_LIMIT`. Opening more
/// sessions evicts the oldest remembered timestamp within the same process.
pub(super) const OPENED_SESSION_LIMIT: usize = 1024;

impl SdkSession {
    pub(super) fn request_resume(&mut self, session: &str) -> io::Result<()> {
        if self.model_pending() {
            self.reject_resume("Wait for the current model selection before resuming".into());
            return Ok(());
        }
        if self.cwd_change.is_some() {
            self.reject_resume("Wait for /cd to finish before resuming".into());
            return Ok(());
        }
        if self.resume_in_progress() {
            // One transition is already queued; a duplicate request must not
            // disturb it or emit a rollback for its in-flight switch.
            return Ok(());
        }
        if self.resume_ready_pending() || self.cwd_read_pending() {
            self.reject_resume("Wait for Harness to finish opening the current session".into());
            return Ok(());
        }
        if !self.needs_session && session == self.session {
            self.reject_resume("That session is already attached.".into());
            return Ok(());
        }
        if self.bridge.is_some() {
            self.resume_lookup = Some(ResumeLookup {
                session: session.to_owned(),
                deadline: Instant::now() + ROUTE_LOOKUP_TIMEOUT,
            });
            self.emit(Update::Resuming);
            self.request_resume_route();
            return Ok(());
        }
        self.send_resume(session.to_owned(), None, false)
    }

    /// Ask the bridge for the session's saved selection before Harness resume
    /// replaces it. A late bridge connection gets the same read; a missing one
    /// falls back when the lookup deadline expires.
    pub(super) fn request_resume_route(&mut self) {
        if self.closed || self.resume.is_some() || self.resume_restore.is_some() {
            return;
        }
        let Some(lookup) = &self.resume_lookup else {
            return;
        };
        if self
            .bridge_calls
            .values()
            .any(|pending| matches!(pending.call, BridgeCall::ResumeRoute { .. }))
            || !self.bridge.as_ref().is_some_and(Bridge::connected)
        {
            return;
        }
        let session = lookup.session.clone();
        phase::mark("resume_route_queued", "-");
        self.bridge_call(
            "session/route",
            json!({"sessionId": session}),
            BridgeCall::ResumeRoute { session },
        );
    }

    /// The bridge answered the saved-route read, or failed it. A failed read
    /// resumes without restoring a selection, letting Harness report missing
    /// or locked sessions exactly as before.
    pub(super) fn resume_route_replied(
        &mut self,
        session: &str,
        result: &Value,
        error: Option<&str>,
    ) -> io::Result<()> {
        if !self
            .resume_lookup
            .as_ref()
            .is_some_and(|lookup| lookup.session == session)
        {
            return Ok(());
        }
        phase::mark(
            "resume_route_reply",
            format_args!("ok={}", u8::from(error.is_none())),
        );
        self.resume_lookup = None;
        let restore = if error.is_none() {
            session_route(result).filter(|saved| saved.route() != self.launch_route)
        } else {
            None
        };
        self.send_resume(session.to_owned(), restore, true)
    }

    /// Sends the SDK resume after its optional saved-route read. `announced`
    /// says `Resuming` was already emitted while the lookup was in flight.
    fn send_resume(
        &mut self,
        session: String,
        restore: Option<RouteSelection>,
        announced: bool,
    ) -> io::Result<()> {
        let request = match self.sdk.request(
            "session/resume",
            json!({"sessionId": session}),
            RESUME_TIMEOUT,
        ) {
            Ok(request) => request,
            Err(error) => {
                let message = format!("Resume of {session} was not sent: {error}");
                if announced {
                    self.fail_resume(message);
                } else {
                    self.reject_resume(message);
                }
                return Ok(());
            }
        };
        phase::mark("resume_queued", format_args!("id={}", request.id));
        self.resume = Some(Resume {
            request,
            session,
            restore,
        });
        if !announced {
            self.emit(Update::Resuming);
        }
        Ok(())
    }

    /// The saved-route read timed out, was refused, or the bridge retired.
    /// Continue with the SDK resume so the transition never hangs on the
    /// optional read.
    pub(super) fn resume_route_fallback(&mut self, session: &str) {
        if self.closed
            || !self
                .resume_lookup
                .as_ref()
                .is_some_and(|lookup| lookup.session == session)
        {
            return;
        }
        self.resume_lookup = None;
        self.bridge_calls.retain(|_, pending| {
            !matches!(
                &pending.call,
                BridgeCall::ResumeRoute { session: pending } if pending == session
            )
        });
        let _ = self.send_resume(session.to_owned(), None, true);
    }

    pub(super) fn resume_in_progress(&self) -> bool {
        self.resume.is_some() || self.resume_lookup.is_some() || self.resume_restore.is_some()
    }

    /// Applies a resumed session's saved selection through Harness's own
    /// `session/model` validation and durable selection before attaching it.
    pub(super) fn restore_resumed_selection(&mut self, session: String, saved: RouteSelection) {
        self.resume_restore = Some(ResumeRestore {
            session: session.clone(),
            saved: saved.clone(),
        });
        let mut params = json!({
            "sessionId": session,
            "provider": saved.provider,
            "model": saved.model,
        });
        if let Some(effort) = saved.effort {
            params["reasoningEffort"] = json!(effort);
        }
        phase::mark("resume_restore_queued", "-");
        self.bridge_call(
            "session/model",
            params,
            BridgeCall::RestoreModel { session },
        );
    }

    /// A restore reply ends the wait, whether Harness accepted the selection or
    /// reported that it is unavailable. The session still opens; the route
    /// read after readiness reports what Harness actually kept.
    pub(super) fn finish_resume_restore(
        &mut self,
        session: &str,
        error: Option<&str>,
    ) -> io::Result<()> {
        let Some(restore) = self
            .resume_restore
            .take()
            .filter(|restore| restore.session == session)
        else {
            return Ok(());
        };
        phase::mark(
            "resume_restore_reply",
            format_args!("ok={}", u8::from(error.is_none())),
        );
        if let Some(error) = error {
            self.emit(Update::Failed(format!(
                "Could not restore the resumed session's model {}: {error}",
                restore.saved.route()
            )));
        }
        self.attach_resumed(&restore.session)?;
        if error.is_none() {
            self.restored_selection = Some((restore.saved.route(), restore.saved.effort));
        }
        Ok(())
    }

    pub(super) fn attach_resumed(&mut self, session: &str) -> io::Result<()> {
        self.attach(session.to_owned(), false)?;
        self.emit(Update::SessionChanged {
            session: self.session.clone(),
            resumed: true,
        });
        self.touch(Control::Cwd, TOUCH_TIMEOUT);
        self.begin_history();
        Ok(())
    }

    /// A successful SDK resume applies its saved selection before attach, or
    /// attaches directly when Harness already matches the initialize route.
    pub(super) fn resume_accepted(&mut self, resume: Resume) -> io::Result<()> {
        let Resume {
            session, restore, ..
        } = resume;
        if let Some(saved) = restore.filter(|saved| saved.route() != self.launch_route) {
            self.restore_resumed_selection(session, saved);
            Ok(())
        } else {
            self.attach_resumed(&session)
        }
    }

    pub(super) fn retire_file_staging(&mut self) {
        // Retire both phases by RPC identity. A late SDK reply cannot start a
        // bridge save, and a late bridge reply cannot stage a reference. The
        // bridge may already have saved the file; its lifetime is Harness's.
        self.controls
            .retain(|_, pending| !matches!(pending.call, Control::AttachAfterTouch { .. }));
        self.bridge_calls
            .retain(|_, pending| !matches!(pending.call, BridgeCall::Attach));
    }

    /// Withdraw old SDK and bridge work before scheduling cancellations.
    /// A frame already begun carries its original session or RPC id. The
    /// cancellation replies precede successor SDK work in the FIFO; there is
    /// no reason to delay changing the local attachment until they drain.
    pub(super) fn attach(&mut self, session: String, fresh_session: bool) -> io::Result<()> {
        self.bridge_calls
            .retain(|_, pending| !pending.call.session_scoped());
        // A listing asked for by the previous attachment must not complete a
        // refresh after this switch.
        self.invalidate_sessions_listing();
        self.retire_session_titles();
        self.admission = None;
        self.admission_abandoned = false;
        self.admission_native = false;
        self.settlement = None;
        self.controls.clear();
        self.work_watch = None;
        let tickets = std::mem::take(&mut self.tickets);
        for (_, ticket) in tickets {
            self.reply_to_harness(
                ticket.id,
                if matches!(ticket.kind, TicketKind::Question(_)) {
                    json!({"cancelled": true})
                } else {
                    json!({"outcome": "cancelled"})
                },
                "cancel the previous session's interaction",
            )?;
        }
        self.reset_provisional();
        self.session = session;
        let latest = self.opened_sessions.values().copied().max().unwrap_or(0);
        let opened = unix_ms().max(latest.saturating_add(1));
        self.opened_sessions.insert(self.session.clone(), opened);
        if self.opened_sessions.len() > OPENED_SESSION_LIMIT
            && let Some(oldest) = self
                .opened_sessions
                .iter()
                .min_by_key(|(_, ms)| **ms)
                .map(|(id, _)| id.clone())
        {
            self.opened_sessions.remove(&oldest);
        }
        self.needs_session = false;
        self.fresh_session = fresh_session;
        self.resume_lookup = None;
        self.resume_restore = None;
        self.restored_selection = None;
        // Harness restores a reopened session's own route; a fresh one starts
        // on the initialize route (or the reapplied /model choice).
        self.route_read_due = !fresh_session;
        self.route_read_attempts = 0;
        self.running = false;
        self.last_seq = None;
        self.reapplied_selection = None;
        self.history = None;
        self.compaction.reset();
        self.steers.clear();
        self.approval_audits.clear();
        self.call_times = Default::default();
        self.descendant_calls.clear();
        if std::mem::take(&mut self.model_unconfirmed) && !self.model_fence {
            // A different session starts on a known route again.
            self.emit(Update::ModelChange(ModelChange::Stable));
        }
        self.subagents.clear();
        self.descendants.clear();
        self.shells.clear();
        self.subagent_models.clear();
        self.scheduling.clear();
        self.work_active = false;
        self.sync_work_watch();
        Ok(())
    }

    /// Keep exactly one watched session. `active` gates live child activity;
    /// the roster/count watch remains alive for the footer when Work is closed.
    pub(super) fn sync_work_watch(&mut self) {
        if self.session.is_empty() {
            return;
        }
        let Some(bridge) = self.bridge.as_mut().filter(|bridge| bridge.connected()) else {
            self.work_watch = None;
            return;
        };
        let wanted = self.work_active;
        if self
            .work_watch
            .as_ref()
            .is_some_and(|(session, active)| *session == self.session && *active == wanted)
        {
            return;
        }
        let watch = work::WorkCall::Watch { active: wanted };
        let (method, params) = work::call_request(&watch, &self.session);
        let call = BridgeCall::Work { call: watch };
        let deadline = call.deadline();
        let request = bridge.request(method, params, deadline);
        match request {
            Ok((id, send)) => {
                self.bridge_calls
                    .insert(id, PendingCall::queued(call, send, deadline));
                self.work_watch = Some((self.session.clone(), wanted));
            }
            Err(refused) => {
                // The optional Work watch must never fail a session attach or
                // the bridge handshake; the dashboard will show its own state.
                // Nothing was sent, so the next open asks again.
                self.work_watch = None;
                self.emit(Update::Work(work::WorkEvent::Failed(format!(
                    "Could not watch Harness work: {refused}"
                ))));
            }
        }
    }

    /// Catch up without assuming which transport connects or responds first.
    pub(super) fn begin_history(&mut self) {
        if self.bridge.is_some() {
            self.reset_provisional();
            // Until the successful bridge FIFO cut, or a fresh durable turn
            // if replay fails, a queued Start can belong to an old attachment.
            self.provisional.awaiting_turn = true;
            self.history = Some(History {
                deadline: Instant::now() + REPLAY_TIMEOUT,
                request: None,
                held: Vec::new(),
            });
            self.request_history();
        } else {
            self.emit(Update::Failed(
                "Earlier messages are unavailable: the Harness bridge is not connected.".into(),
            ));
            self.finish_resume_readiness();
        }
    }

    pub(super) fn request_history(&mut self) {
        if let Some(history) = self
            .history
            .as_mut()
            .filter(|history| history.request.is_none())
            && let Some(bridge) = self.bridge.as_mut().filter(|bridge| bridge.connected())
        {
            // History has no call deadline of its own: the replay deadline is
            // the authoritative one, and also bounds the queued frame.
            match bridge.request(
                "session/history",
                json!({"sessionId": self.session}),
                Some(history.deadline),
            ) {
                Ok((id, send)) => {
                    phase::mark("history_queued", format_args!("id={id}"));
                    history.request = Some(id);
                    self.bridge_calls
                        .insert(id, PendingCall::queued(BridgeCall::History, send, None));
                }
                // Nothing was sent: release the held live events now.
                Err(refused) => self.finish_history(Some(&format!(
                    "Could not request earlier messages: {refused}"
                ))),
            }
        }
    }

    pub(super) fn finish_history(&mut self, warning: Option<&str>) {
        if let Some(history) = self.history.take() {
            if let Some(id) = history.request {
                self.bridge_calls.remove(&id);
            }
            let has_warning = warning.is_some();
            let held = history.held.len();
            if let Some(warning) = warning {
                self.emit(Update::Failed(warning.to_owned()));
            }
            for event in history.held {
                self.event(&event);
            }
            phase::mark(
                "history_finished",
                format_args!("warning={} held={}", u8::from(has_warning), held),
            );
            // A new command must not enter the snapshot and also be echoed as live input.
            self.finish_resume_readiness();
        }
    }

    // A resumed attachment is presented as ready only when both transports
    // have finished their prerequisites. Either one may resolve first.
    pub(super) fn finish_resume_readiness(&mut self) {
        if self.history.is_none() && !self.cwd_read_pending() {
            phase::mark("ready_emitted", "source=resume");
            self.emit(Update::Ready);
            self.request_route_read();
        }
    }

    /// Once a reopened session is ready, read the route Harness restored for
    /// it (`AgentModel.current()`): a replayed window may hold no
    /// `model/selection`, leaving the launch route on display. Only a read;
    /// Harness's per-session choice is authoritative, so nothing is selected.
    /// Without a connected bridge the displayed route stays as it is.
    pub(super) fn request_route_read(&mut self) {
        if !self.route_read_due
            || self.closed
            || self.resume_in_progress()
            || self.resume_ready_pending()
            || self.history.is_some()
            || self.cwd_read_pending()
            || !self.bridge.as_ref().is_some_and(Bridge::connected)
        {
            return;
        }
        self.route_read_due = false;
        self.route_read_attempts += 1;
        // Only `current` is used: the context meter's capacity comes from its
        // own read's `contextPressure`, not the model metadata.
        self.bridge_call(
            "session/info",
            json!({"sessionId": self.session, "includeModel": false}),
            BridgeCall::RouteRead {
                session: self.session.clone(),
            },
        );
    }

    /// A newer authoritative route (a live `model/selection` or an explicit
    /// /model) supersedes an outstanding read or its pending retry; its reply
    /// must not undo it. A first read not yet issued still runs: it is newer.
    pub(super) fn retire_route_read(&mut self) {
        if self.route_read_attempts > 0 {
            self.route_read_due = false;
        }
        self.bridge_calls
            .retain(|_, pending| !matches!(pending.call, BridgeCall::RouteRead { .. }));
    }

    /// A failed or expired read for the attached session is retried once,
    /// now or when the bridge is next ready. Other sessions' reads are dead.
    pub(super) fn route_read_failed(&mut self, session: &str) {
        if session == self.session && self.route_read_attempts < 2 {
            self.route_read_due = true;
            self.request_route_read();
        }
    }
}
