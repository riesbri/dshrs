//! Translates SDK notifications and session events into updates.

use super::{
    BRIDGE_GRACE, BridgeCall, Control, MAX_HELD_EVENTS, RESUME_TIMEOUT, STEER_REJECTED_REASON,
    STEER_UNCONFIRMED_REASON, SdkSession, TicketKind, command_done, content_text, schedules,
    todo_snapshot,
};
use crate::{
    conversation::{self, Entry},
    phase,
    transport::{Queued, Stream, SubagentOutcome, Transport, Update},
};
use serde_json::{Value, json};
use std::{io, path::Path, time::Instant};

impl SdkSession {
    pub(super) fn translate(&mut self, frame: &Value) -> io::Result<()> {
        if let (Some(method), Some(id)) = (frame["method"].as_str(), frame.get("id")) {
            return self.request_from_harness(method, id.clone(), &frame["params"]);
        }
        if let Some(method) = frame["method"].as_str() {
            let params = &frame["params"];
            if method == "subagent.started" {
                if let (Some(parent), Some(child)) = (
                    params["parentSessionId"].as_str(),
                    params["childSessionId"].as_str(),
                ) && (parent == self.session || self.descendants.contains(parent))
                {
                    self.descendants.insert(child.to_owned());
                }
                return Ok(());
            }
            if method == "user-question.cancelled" {
                if let Some(request) = params["requestId"].as_str() {
                    let before = self.tickets.len();
                    self.tickets.retain(|_, ticket| {
                        !matches!(&ticket.kind, TicketKind::Question(id) if id == request)
                    });
                    if self.tickets.len() != before {
                        self.emit(Update::QuestionsWithdrawn {
                            request: request.to_owned(),
                        });
                    }
                }
                return Ok(());
            }
            if self.needs_session {
                return Ok(());
            }
            if let Some(session) = params["sessionId"].as_str()
                && method == "session.event"
                && (session == self.session || self.descendants.contains(session))
            {
                let event = &params["event"];
                if session != self.session {
                    if event["type"] == "subagent/catalog"
                        && let Some(child) = event["data"]["childId"].as_str()
                        && !child.is_empty()
                    {
                        self.descendants.insert(child.to_owned());
                    }
                    self.descendant_calls.event(session, event);
                }
                // Live approvals belong to the request's session, including
                // descendants, regardless of the root's transcript/replay cut.
                self.track_approval_event(session, event);
            }
            if params["sessionId"] != self.session.as_str() {
                return Ok(());
            }
            if matches!(method, "session.event" | "session.status") {
                self.fresh_session = false;
            }
            match method {
                "session.event" => {
                    if self
                        .history
                        .as_ref()
                        .is_some_and(|history| history.held.len() >= MAX_HELD_EVENTS)
                    {
                        self.finish_history(Some("Earlier messages are unavailable: too much live activity during replay."));
                    }
                    match &mut self.history {
                        Some(history) => history.held.push(params["event"].clone()),
                        None => self.event(&params["event"]),
                    }
                }
                "session.status" => {
                    self.running = params["status"] == "running";
                    self.emit(Update::Running(self.running));
                }
                _ => {}
            }
            return Ok(());
        }
        let id = frame["id"].as_u64();
        let error = frame["error"]["message"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| frame.get("error").map(|error| error.to_string()));
        if id.is_some()
            && self
                .initialize
                .as_ref()
                .is_some_and(|request| Some(request.id) == id)
        {
            phase::mark(
                "initialize_acked",
                format_args!("id={} error={}", id.unwrap_or(0), u8::from(error.is_some())),
            );
            self.initialize = None;
            match error {
                Some(error) => {
                    // The usual cause: the route lives in another profile's patch.
                    let hint = if error.contains("no adapter registered")
                        || error.contains("has no configured model")
                    {
                        format!(
                            " The {} profile has no such route: add it with /providers after \
                             starting on a configured model, or pass --patch with the \
                             cordis.patch.yml of the profile that defines it. A model added \
                             by /update-catalog is gone after a rollback or a Harness \
                             update: start with another --model and run it again.",
                            self.profile
                        )
                    } else {
                        String::new()
                    };
                    self.close(io::Error::other(format!(
                        "Harness rejected initialization: {error}.{hint}"
                    )));
                }
                None => {
                    if let Some(due) = &mut self.bridge_due {
                        *due = Instant::now() + BRIDGE_GRACE;
                    }
                    if let Some(session) = self.resume_on_ready.take() {
                        self.needs_session = true;
                        self.request_resume(&session)?;
                    } else {
                        phase::mark("ready_emitted", "source=startup");
                        self.emit(Update::Ready);
                    }
                }
            }
        } else if id.is_some()
            && self
                .admission
                .as_ref()
                .is_some_and(|request| Some(request.id) == id)
        {
            self.admission = None;
            let abandoned = std::mem::take(&mut self.admission_abandoned);
            let expected_native = std::mem::take(&mut self.admission_native);
            phase::mark(
                "prompt_receipt",
                format_args!(
                    "id={} native={} abandoned={} error={}",
                    id.unwrap_or(0),
                    u8::from(expected_native),
                    u8::from(abandoned),
                    u8::from(error.is_some())
                ),
            );
            let result = &frame["result"];
            if expected_native {
                let command = result["execution"]["commandId"]
                    .as_str()
                    .filter(|_| error.is_none() && result["kind"] == "command");
                self.compaction_reply(command);
            }
            if let Some(error) = error {
                self.emit(Update::Rejected(error));
                return Ok(());
            }
            if abandoned {
                self.emit(Update::Notice(
                    "Harness confirmed the earlier submission after the deadline.".into(),
                ));
            }
            self.fresh_session = false;
            if result["kind"] == "command" {
                let Some(outcome) = command_done(&result["execution"]) else {
                    self.emit(Update::Rejected(
                        "Harness sent an invalid command acknowledgement; the command may already have run".into(),
                    ));
                    self.wait_for_settlement()?;
                    return Ok(());
                };
                self.emit(Update::Accepted);
                self.emit(outcome);
            } else if result["messageId"].is_string() && expected_native {
                // A receipt means Harness already enqueued this as model input.
                // Interrupt is best effort; it cannot retract a queued message.
                self.emit(Update::Rejected(
                    "Harness treated the native command as a prompt; it may already have been delivered".into(),
                ));
                self.interrupt()?;
                self.wait_for_settlement()?;
                return Ok(());
            } else if result["messageId"].is_string() {
                self.emit(Update::Accepted);
            } else {
                self.emit(Update::Rejected(
                    "Harness did not acknowledge the prompt".into(),
                ));
                return Ok(());
            }
            self.wait_for_settlement()?;
        } else if self
            .resume
            .as_ref()
            .is_some_and(|resume| Some(resume.request.id) == id)
        {
            let resume = self.resume.take().expect("matched resume request");
            let already_open =
                format!("SDK session is already open or opening: {}", resume.session);
            phase::mark(
                "resume_reply",
                format_args!(
                    "id={} error={} already_open={}",
                    id.unwrap_or(0),
                    u8::from(error.is_some()),
                    u8::from(error.as_deref() == Some(already_open.as_str()))
                ),
            );
            if let Some(error) = error {
                if error == already_open {
                    self.touch(
                        Control::ResumeAfterTouch {
                            session: resume.session,
                        },
                        RESUME_TIMEOUT,
                    );
                    return Ok(());
                }
                // SDK JSON-RPC flattens the native error to -32603 and its exact
                // message, losing the original SessionAlreadyOwnedError type.
                if frame["error"]["code"] == -32603
                    && error
                        == format!(
                            "session \"{}\" is already owned by an active write handle",
                            resume.session
                        )
                {
                    self.emit(Update::ResumeConflict {
                        session: resume.session,
                        message: error,
                        startup: self.needs_session,
                    });
                    return Ok(());
                }
                self.fail_resume(format!("Could not resume {}: {error}", resume.session));
            } else {
                self.resume_accepted(resume)?;
            }
        } else if id.is_some()
            && self
                .cwd_change
                .as_ref()
                .is_some_and(|request| Some(request.id) == id)
        {
            self.cwd_change = None;
            // A committed directory change also required an Agent.
            if error.is_none() {
                self.fresh_session = false;
            }
            if let Some(error) = error {
                self.emit(Update::CwdFailed(format!(
                    "Could not change directory: {error} · check the path and permissions, then retry /cd"
                )));
            } else if let Some(cwd) = frame["result"]["cwd"]
                .as_str()
                .filter(|path| Path::new(path).is_absolute())
            {
                self.emit(Update::Cwd(cwd.to_owned()));
            } else {
                // A mutation may have committed. Don't admit a prompt against an unknown cwd.
                self.close(io::Error::other(
                    "Harness did not confirm the directory change; reopen the session to check its cwd",
                ));
            }
        } else if let Some(pending) = id.and_then(|id| self.controls.remove(&id)) {
            // All these controls use an SDK cwd request, which requires an Agent.
            if error.is_none() {
                self.fresh_session = false;
            }
            match (pending.call, error) {
                (Control::Cwd, error) => {
                    phase::mark(
                        "cwd_reply",
                        format_args!("ok={}", u8::from(error.is_none())),
                    );
                    if let Some(error) = error {
                        self.fail_touch(Control::Cwd, &error);
                    } else if let Some(cwd) = frame["result"]["cwd"]
                        .as_str()
                        .filter(|path| Path::new(path).is_absolute())
                    {
                        self.emit(Update::Cwd(cwd.to_owned()));
                    } else {
                        self.emit(Update::Failed(
                            "Harness did not confirm the session directory; retry /cd or reopen the session".into(),
                        ));
                    }
                    self.finish_resume_readiness();
                }
                (Control::ResumeAfterTouch { session }, None) => {
                    let Some(cwd) = frame["result"]["cwd"]
                        .as_str()
                        .filter(|path| Path::new(path).is_absolute())
                    else {
                        self.fail_resume(format!(
                            "Could not resume {session}: Harness did not confirm the directory"
                        ));
                        return Ok(());
                    };
                    self.attach(session, false)?;
                    self.emit(Update::SessionChanged {
                        session: self.session.clone(),
                        resumed: true,
                    });
                    self.emit(Update::Cwd(cwd.to_owned()));
                    self.begin_history();
                }
                (Control::ResumeAfterTouch { session }, Some(error)) => {
                    self.fail_resume(format!("Could not resume {session}: {error}"))
                }
                (Control::SelectAfterTouch(request), error) if request.session == self.session => {
                    if let Some(error) = error {
                        if request.reapply {
                            self.reapplied_selection = None;
                        }
                        self.fail_model(request.reapply, error);
                    } else {
                        self.select_model(request);
                    }
                }
                (Control::SelectAfterTouch(_), _) => {}
                (
                    Control::InfoAfterTouch {
                        request_id,
                        include_model,
                    },
                    None,
                ) => {
                    self.bridge_call(
                        "session/info",
                        json!({"sessionId": self.session, "includeModel": include_model}),
                        BridgeCall::SessionInfo { request_id },
                    );
                }
                (Control::PermissionsAfterTouch { request_id }, None) => self.bridge_call(
                    "permissions/list",
                    json!({"sessionId": self.session}),
                    BridgeCall::Permissions { request_id },
                ),
                (Control::PermissionsAfterTouch { request_id }, Some(error)) => {
                    self.emit(Update::Permissions {
                        request_id,
                        result: Err(error),
                    })
                }
                (Control::SkillsAfterTouch, None) => self.bridge_call(
                    "skills/list",
                    json!({"sessionId": self.session}),
                    BridgeCall::Skills,
                ),
                (Control::SkillsAfterTouch, Some(error)) => {
                    self.emit(Update::Failed(format!("Could not list skills: {error}")))
                }
                (Control::CompleteAfterTouch(read), None) => {
                    let params = json!({"sessionId": self.session, "query": read.query});
                    self.bridge_call("files/complete", params, BridgeCall::CompleteFiles(read));
                }
                (Control::CompleteAfterTouch(read), Some(error)) => {
                    self.emit(read.failed(error.to_string()))
                }
                (Control::ShellAfterTouch { run, command }, None) => self.bridge_call(
                    "session/shell/run",
                    json!({"sessionId": self.session, "run": run, "command": command}),
                    BridgeCall::Shell { run },
                ),
                (Control::ShellAfterTouch { run, .. }, Some(error)) => {
                    self.shell_failed(run, &error)
                }
                (Control::CommandAfterTouch { line }, None) => self.bridge_call(
                    "session/command/run",
                    json!({"sessionId": self.session, "line": line}),
                    BridgeCall::Command,
                ),
                (Control::CommandAfterTouch { .. }, Some(error)) => {
                    self.emit(Update::Rejected(error))
                }
                (Control::AttachAfterTouch { path }, None) => self.bridge_call(
                    "files/attach",
                    json!({"sessionId": self.session, "path": path}),
                    BridgeCall::Attach,
                ),
                (Control::AttachAfterTouch { path }, Some(error)) => {
                    self.emit(Update::Failed(format!("Could not attach {path}: {error}")))
                }
                (Control::InfoAfterTouch { request_id, .. }, Some(error)) => {
                    self.info_failed(request_id, error);
                }
            }
        } else if self
            .settlement
            .as_ref()
            .is_some_and(|wait| Some(wait.id) == id)
        {
            self.settlement = None;
            self.emit(Update::Settled { error });
        }
        Ok(())
    }

    /// Emits the historical prompt-recall body of a durable `user/message`.
    fn replay_historical_input(&mut self, data: &Value) {
        let body = data["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if !body.trim().is_empty() {
            self.emit(Update::HistoricalInput(body));
        }
    }

    /// What a replayed `user/message` has always emitted: the committed prompt
    /// and its recall text. A known steer keeps the `↳ steer` marker on its
    /// one final transcript copy.
    fn replay_user_message(&mut self, data: &Value, display: &str, steer: bool) {
        if !display.trim().is_empty() {
            self.emit(Update::Echo(if steer {
                format!("{display} ↳ steer")
            } else {
                display.to_owned()
            }));
        }
        self.replay_historical_input(data);
    }

    fn track_compaction(&mut self, kind: &str, data: &Value) {
        let own_command = self.admission.is_some() && self.admission_native;
        for fact in self
            .compaction
            .event(kind, data, self.replaying, own_command)
        {
            self.emit(Update::Compaction(fact));
        }
    }

    /// The reply to this client's native command arrived; an end it does not
    /// report is shown on its own.
    fn compaction_reply(&mut self, command: Option<&str>) {
        if let Some(fact) = self.compaction.command_reply(command) {
            self.emit(Update::Compaction(fact));
        }
    }

    /// Emits every `subagent-settled` entry in an inbox splice. Harness puts
    /// these in `next-step` for a running parent and in `next-turn` for an idle
    /// one, so both targets must reach this scan after their inbox bookkeeping.
    fn emit_subagent_settlements(&mut self, data: &Value) {
        for entry in data["inserted"].as_array().into_iter().flatten() {
            let source = &entry["source"];
            if source["kind"] == "subagent-settled"
                && let Some(summary) = source["summary"].as_str()
            {
                let outcome = SubagentOutcome::from_stop_reason(source["stopReason"].as_str());
                let child = source["senderSessionId"].as_str();
                let known = child.and_then(|child| self.subagents.get(child));
                let summary = known
                    .and_then(|known| known.settled(summary))
                    .unwrap_or_else(|| summary.to_owned());
                self.emit(Update::SubagentSettled { summary, outcome });
            }
        }
    }

    /// Shows a finished shell command the transcript does not have: one from
    /// before a resume, or that ended while another session was open.
    fn emit_shell(&mut self, message: &Value) {
        if let Some((run, command, state)) = crate::shell::recorded(message)
            && self.shells.insert(run)
        {
            self.emit(Update::ShellRecorded {
                run,
                command,
                state,
            });
        }
    }

    fn emit_entries(&mut self, kind: &str, data: &Value) {
        for entry in conversation::entries(kind, data) {
            self.emit(match entry {
                Entry::Reply(text) => Update::Reply(text),
                Entry::Reasoning(text) => Update::Reasoning(text),
                Entry::ToolCall {
                    id,
                    name,
                    arguments,
                } => Update::ToolCall {
                    id,
                    name,
                    arguments,
                },
                Entry::ToolResult {
                    id,
                    output,
                    error,
                    diffs,
                } => Update::ToolResult {
                    id,
                    output,
                    error,
                    diffs,
                },
            });
        }
    }

    pub(super) fn event(&mut self, event: &Value) {
        let Some(seq) = event["seq"].as_u64() else {
            return;
        };
        if self.last_seq.is_some_and(|last| seq <= last) {
            return;
        }
        self.last_seq = Some(seq);
        let kind = event["type"].as_str().unwrap_or_default();
        if let Some(clear) = self.provisional.event(seq, kind) {
            self.emit(Update::Stream(clear));
        }
        // Only reasoning needs attributing to a preview (an expanded thought).
        if kind == "assistant/message"
            && event["data"]["message"]["content"]
                .as_array()
                .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "reasoning"))
        {
            self.emit(Update::Stream(Stream::Commit(seq)));
        }
        let data = &event["data"];
        let took = self.call_times.event(event);
        // These events can only follow the point where a step appends its
        // authoritative user messages (or open a newer turn). A claimed steer
        // still unresolved here never entered the conversation, so retire it
        // honestly before presenting the event itself.
        if matches!(
            kind,
            "turn/start"
                | "request/header"
                | "developer/message"
                | "request/context"
                | "assistant/message"
                | "assistant/attempt"
                | "tool/call"
                | "tool/result"
                | "step/end"
        ) && !self.steers.claimed.is_empty()
        {
            let mut updates = Vec::new();
            self.steers
                .finalize_claimed(STEER_UNCONFIRMED_REASON, &mut updates);
            for update in updates {
                self.emit(update);
            }
        }
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        match kind {
            "assistant/message" => {
                self.emit_entries(kind, data);
                let usage = &data["usage"];
                if usage.is_object() {
                    // Prompt-side counts are disjoint in Harness: uncached
                    // input plus cache reads and writes. Output-only or empty
                    // objects keep the legacy accounting but carry no proof
                    // that the provider reported prompt usage.
                    let input_tokens = usage["inputTokens"].as_u64();
                    let cache_read = usage["cacheReadTokens"].as_u64();
                    let cache_write = usage["cacheWriteTokens"].as_u64();
                    let prompt_tokens =
                        (input_tokens.is_some() || cache_read.is_some() || cache_write.is_some())
                            .then(|| {
                                input_tokens
                                    .unwrap_or(0)
                                    .saturating_add(cache_read.unwrap_or(0))
                                    .saturating_add(cache_write.unwrap_or(0))
                            });
                    let source = &data["message"]["source"];
                    let route = match (source["provider"].as_str(), source["model"].as_str()) {
                        (Some(provider), Some(model))
                            if !provider.is_empty() && !model.is_empty() =>
                        {
                            Some(format!("{provider}/{model}"))
                        }
                        _ => None,
                    };
                    self.emit(Update::Usage {
                        // Keep the historical tally: uncached input plus cache
                        // reads, without cache writes.
                        input: input_tokens
                            .unwrap_or(0)
                            .saturating_add(cache_read.unwrap_or(0)),
                        output: usage["outputTokens"].as_u64().unwrap_or(0),
                        prompt_tokens,
                        route,
                    });
                }
            }
            "tool/call" | "tool/result" => {
                self.emit_entries(kind, data);
                if let Some((id, elapsed)) = took {
                    self.emit(Update::ToolTook { id, elapsed });
                }
                self.announce_schedule(kind, data);
            }
            "agent/inbox/spliced" if data["target"] == "next-turn" => {
                self.steers.track_next_turn_splice(data);
                self.emit(Update::Inbox {
                    // Harness marks withdrawn entries; a claim has no outcome.
                    canceled: data["outcome"] == "canceled",
                    start: data["start"].as_u64().unwrap_or(0) as usize,
                    removed: data["removedCount"].as_u64().unwrap_or(0) as usize,
                    inserted: data["inserted"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|entry| Queued {
                            text: content_text(&entry["content"]),
                            user: entry["source"]["kind"]
                                .as_str()
                                .is_none_or(|kind| kind == "user"),
                        })
                        .collect(),
                });
                self.emit_subagent_settlements(data);
            }
            "agent/inbox/spliced" => {
                if data["target"] == "next-step" {
                    let updates = self.next_step_splice(data);
                    for update in updates {
                        self.emit(update);
                    }
                }
                for entry in data["inserted"].as_array().into_iter().flatten() {
                    self.emit_shell(entry);
                }
                self.emit_subagent_settlements(data);
            }
            "subagent/catalog" => {
                let child = text(&data["childId"]);
                if !child.is_empty() {
                    self.descendants.insert(child.clone());
                }
                if !self.subagents.contains_key(&child) {
                    let fold = |value: &Value| {
                        text(value).split_whitespace().collect::<Vec<_>>().join(" ")
                    };
                    let name = fold(&data["name"]);
                    let title = Some(fold(&data["label"]))
                        .filter(|label| !label.is_empty())
                        .unwrap_or_else(|| name.clone());
                    let announced = Announced {
                        name,
                        title: title.clone(),
                    };
                    self.subagents.insert(child.clone(), announced);
                    let model = self.subagent_models.remove(&child);
                    self.emit(Update::SubagentStarted {
                        child,
                        title,
                        model,
                    });
                }
            }
            "turn/start" => {
                self.steers.next_turn_claimed.clear();
                self.emit(Update::TurnStarted);
            }
            "turn/end" => {
                self.steers.next_turn_claimed.clear();
                self.track_compaction(kind, data);
                let reason = &data["reason"];
                let reason_kind = reason["kind"].as_str().unwrap_or("completed");
                if !self.steers.claimed.is_empty() {
                    let steer_reason = if reason_kind == "blocked" {
                        STEER_REJECTED_REASON
                    } else {
                        STEER_UNCONFIRMED_REASON
                    };
                    let mut updates = Vec::new();
                    self.steers.finalize_claimed(steer_reason, &mut updates);
                    for update in updates {
                        self.emit(update);
                    }
                } else {
                    self.steers.claimed.clear();
                }
                let problem = conversation::turn_problem(reason);
                self.emit(Update::TurnEnded { problem });
            }
            "session/title" => self.emit(Update::Title(text(&data["title"]))),
            "model/selection" => {
                // A replayed selection is older than the route read, which
                // runs after readiness and wins; only a live one supersedes it.
                if !self.replaying {
                    self.retire_route_read();
                }
                let route = format!("{}/{}", text(&data["provider"]), text(&data["model"]));
                let effort = data["reasoningEffort"].as_str().map(str::to_owned);
                // The retained /model choice is reapplied to a fresh session
                // after `/new`, which Harness records as a live
                // `model/selection` event. That is the new session's starting
                // state, not a user switch: adopt it silently so it does not
                // replace the new-session notice with a Model/Reasoning toast.
                let reapplied = !self.replaying
                    && self.reapplied_selection.as_ref().is_some_and(
                        |(applied_route, applied_effort)| {
                            applied_route == &route && applied_effort == &effort
                        },
                    );
                let restored = self.restored_selection.as_ref().is_some_and(
                    |(applied_route, applied_effort)| {
                        applied_route == &route && applied_effort == &effort
                    },
                );
                if restored || (!self.replaying && self.restored_selection.is_some()) {
                    self.restored_selection = None;
                }
                self.reapplied_selection = None;
                if reapplied || restored {
                    self.emit(Update::RouteCorrected { route, effort });
                } else {
                    self.emit(Update::Model(route));
                    self.emit(Update::Effort(effort));
                }
            }
            "permission/preset" | "sandbox/mode" | "approval/policy" => {
                self.emit(Update::PermissionInvalidated)
            }
            "plan/mode" => self.emit(Update::PlanMode(data["active"].as_bool().unwrap_or(false))),
            "todo/write" => {
                if let Some(todos) = todo_snapshot(&data["todos"]) {
                    self.emit(Update::Todos(todos));
                }
            }
            "compaction/start" | "compaction/summary" | "compaction/end" => {
                self.track_compaction(kind, data)
            }
            "llm/retry-started" => self.emit(Update::Notice("Retrying the model request…".into())),
            "goal/change" => {
                let objective = text(&data["goal"]["objective"]);
                if !objective.is_empty() {
                    self.emit(Update::Notice(format!("Goal: {objective}")));
                }
            }
            // The page of history may begin after its insertion.
            "user/message" if data["source"]["kind"] == "user-shell" => self.emit_shell(data),
            "user/message" if data["source"]["kind"] == "schedule" => {
                for run in schedules::runs(&content_text(&data["content"])) {
                    self.emit(Update::Notice(run));
                }
            }
            "user/message"
                if data["source"]["kind"] == "user" && event["surfaceOp"]["op"] != "replace" =>
            {
                let display = content_text(&data["content"]);
                let id = data["id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned);
                // Harness is authoritative for what actually entered the
                // conversation: rewrite the pending row with this message's
                // content, never the originally submitted text guessed from
                // queue removal. The same event confirms a missed claim when
                // its durable id still names a tracked pending entry.
                let from_next_turn = id
                    .as_deref()
                    .is_some_and(|id| self.steers.take_next_turn_claimed(id));
                let mut updates = Vec::new();
                if !from_next_turn
                    && self
                        .steers
                        .confirm_claimed(id.as_deref(), &display, &mut updates)
                {
                    for update in updates {
                        self.emit(update);
                    }
                    if self.replaying {
                        self.replay_historical_input(data);
                    }
                } else if !from_next_turn
                    && let Some(id) = id.as_deref()
                    && let Some(key) = self.steers.confirm_pending_by_id(id)
                {
                    self.emit(Update::SteerConfirmed {
                        key,
                        text: display.clone(),
                    });
                    if self.replaying {
                        self.replay_historical_input(data);
                    }
                } else if self.replaying {
                    self.replay_user_message(data, &display, false);
                }
            }
            "command/run" if self.replaying => {
                let args = text(&data["args"]);
                let command = format!("/{}{args}", text(&data["name"]));
                self.emit(Update::HistoricalInput(command.clone()));
                self.emit(Update::Echo(command));
            }
            "command/done" if self.replaying => {
                let result = text(&data["text"]);
                if !result.is_empty() {
                    self.emit(Update::Notice(result));
                }
            }
            "approval/decided" => self.emit(Update::Notice(format!(
                "Approval {}",
                text(&data["outcome"]).replace('-', " ")
            ))),
            _ => {}
        }
    }
}

/// What Harness calls a subagent, and what the list of subagents calls it.
pub(super) struct Announced {
    name: String,
    title: String,
}

impl Announced {
    /// Harness's summary under the title the user knows. None if it is not one
    /// of the sentences known to dshrs.
    fn settled(&self, summary: &str) -> Option<String> {
        let what = summary
            .strip_prefix("Background subagent ")?
            .strip_prefix(self.name.as_str())?
            .strip_prefix(' ')?;
        let what = match what {
            // What it can still be sent is advice to the main agent.
            "finished and will do no further work unless you send it more."
            | "finished. It cannot receive follow-up messages." => "finished",
            "was stopped before it finished."
            | "ran out of room before it finished."
            | "declined the task."
            | "failed before it finished." => what,
            _ => return None,
        };
        Some(format!("{} {what}", self.title))
    }
}
