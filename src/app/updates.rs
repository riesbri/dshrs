//! Applies transport updates to the presentation state.

use super::{
    App, CWD_UNCONFIRMED, Connection, InfoFor, LaunchResume, RouteSource, SessionsFeed, Tone,
};
use crate::{
    attachments,
    display::{safe_text, safe_text_owned},
    interaction::Interaction,
    modal::{Modal, PickerKind},
    picker::Item,
    review_ui::Review,
    transcript::{Cell, Shell, Started},
    transport::{
        AppliedDiffs, Approval, Compaction, CompactionOutcome, ProviderReadError, Questions,
        SessionCatalog, Todo, Update,
    },
};
use std::time::Instant;

pub(super) fn display_todos(mut todos: Vec<Todo>) -> Vec<Todo> {
    for todo in &mut todos {
        todo.text = safe_text(&todo.text);
    }
    todos
}

impl App {
    pub fn apply(&mut self, update: Update) {
        self.apply_at(update, Instant::now());
    }

    /// Applies an update as of `now`. The clock is explicit so tests can drive
    /// the token counter deterministically.
    pub(crate) fn apply_at(&mut self, update: Update, now: Instant) {
        let revision = self.transcript.revision();
        self.apply_update(update, now);
        // Refresh the inspector only if this update actually changed the
        // transcript (including through early-returning branches); unrelated
        // updates reuse its cached rows.
        if self.transcript.revision() != revision {
            self.on_page(Self::sync_tool_inspector);
        }
        self.restore_paste_editor();
        self.advance_launch();
        self.advance_shell();
        self.track_verb(now);
        self.hold_waiting_calls(now);
        self.refresh_sessions_prefetch(now);
    }

    fn apply_update(&mut self, update: Update, now: Instant) {
        // Only the transport can tell whether a durable fact belongs to the
        // rendered attempt. It sends a separate, scoped Stream::Clear.
        match update {
            Update::Ready => self.runtime_ready(),
            Update::Resuming => {
                crate::phase::mark("resuming_applied", "-");
                self.dismiss_permission();
                self.connection = Connection::Resuming;
                self.restart_activity_clock();
            }
            Update::ResumeConflict {
                session,
                message,
                startup,
            } => self.resume_conflicted(session, &message, startup),
            Update::ResumeRejected(reason) => {
                // The resume never reached Harness: restore the previous
                // session's visible state and view without touching any
                // genuinely queued switch.
                self.connection = Connection::Ready;
                self.sync_activity_clock();
                self.reject_switch(&reason);
            }
            Update::ResumeFailed(reason) => {
                self.restore_failed_switch(Connection::Ready);
                self.notify_failure(&reason);
            }
            Update::NewSessionRejected(reason) => {
                // `/new` staged the outgoing composer before dispatch; a
                // refusal must put it back and preserve the connection state
                // (including startup's Unattached).
                self.reject_switch(&reason);
            }
            Update::StartupResumeFailed(reason) => self.startup_resume_failed(&reason),
            Update::Disconnected(reason) => self.disconnected(&reason),
            Update::Accepted if self.admitting => self.submission_accepted(),
            Update::Accepted if self.uncertain_submission.is_some() => {
                self.accept_late_submission();
            }
            Update::Accepted => {} // Late or duplicate receipt.
            Update::AdmissionUncertain(reason) => self.hold_uncertain_admission(&reason),
            Update::Rejected(reason) => self.submission_rejected(&reason),
            Update::SubmissionUncertain(reason) => self.submission_uncertain(&reason),
            Update::CommandDone { text, error } => self.command_done(&text, error),
            Update::Inbox {
                start,
                removed,
                inserted,
                canceled,
            } => self.inbox_changed(start, removed, inserted, canceled),
            // A disconnected or desynchronized session must not resurrect
            // pending rows from stale transport updates.
            Update::SteerInserted { .. }
            | Update::SteerClaimed { .. }
            | Update::SteerConfirmed { .. }
            | Update::SteerCanceled { .. }
            | Update::SteerUnconfirmed { .. }
                if self.steer_updates_ignored() => {}
            Update::SteerInserted {
                key,
                id,
                text,
                before,
            } => {
                self.steers.inserted(key, id, text, before, self.replaying);
            }
            Update::SteerClaimed { key } => {
                self.steers.claimed(key);
            }
            Update::SteerConfirmed { key, text } => {
                // The single authoritative copy in transcript chronology,
                // including any content rewritten by a Harness pre-step hook.
                // Reading history is never pulled to the tail by this arrival.
                if let Some(text) = self.steers.confirmed(key, &text) {
                    self.push(Cell::User(safe_text(&format!("{text} ↳ steer"))));
                }
            }
            Update::SteerCanceled { key } => {
                let recovery = self.steers.canceled(key, &mut self.draft);
                if self.stash_steer_recovery(recovery) {
                    self.notify_steer_fallback();
                }
            }
            Update::SteerUnconfirmed { key, reason } => self.steer_unconfirmed(key, &reason),
            Update::SteerSyncLost(reason) => self.steer_sync_lost(&reason),
            Update::TurnStarted => {
                // An interrupt stops one turn, not the queued one after it.
                self.stopping = false;
                self.turn_started();
            }
            Update::TurnEnded { problem } => self.turn_ended(problem),
            Update::Reply(text) => self.reply_committed(text),
            Update::Reasoning(thought) => self.reasoning_committed(thought),
            Update::ToolCall {
                id,
                name,
                arguments,
            } => self.tool_called(id, name, arguments, now),
            Update::ToolResult {
                id,
                output,
                error,
                diffs,
            } => self.tool_finished(id, output, error, diffs),
            Update::ToolTook { id, elapsed } => self.transcript.set_took(&id, elapsed),
            Update::Usage {
                input,
                output,
                prompt_tokens,
                route,
            } => self.usage_reported(input, output, prompt_tokens, route.as_deref(), now),
            Update::Running(running) => {
                if running {
                    self.session_live = true;
                }
                self.set_running(running);
            }
            Update::Title(title) => {
                self.note_session_title(&title);
                self.title = safe_text_owned(title);
            }
            Update::Model(model) => self.set_route(model, RouteSource::Event),
            Update::RouteCorrected { route, effort } => self.route_corrected(route, effort),
            Update::ModelChange(change) => self.model_changed(change),
            Update::PermissionInvalidated => {
                // Intent and individual knob events are not effective status.
                self.invalidate_permission();
            }
            Update::Permissions { request_id, result } => {
                self.permissions_loaded(request_id, result)
            }
            Update::PermissionApplied => self.finish_permission_change(true, None),
            Update::PermissionRejected(reason) => self.finish_permission_change(
                false,
                Some((
                    format!(
                        "Could not change permissions: {} · draft kept",
                        safe_text(&reason)
                    ),
                    Tone::Error,
                )),
            ),
            Update::PermissionUncertain(reason) => self.finish_permission_change(
                false,
                Some((
                    format!(
                        "Permission change unconfirmed: {} · check /permissions",
                        safe_text(&reason)
                    ),
                    Tone::Warning,
                )),
            ),
            Update::PlanMode(active) => self.plan_mode_changed(active),
            Update::Todos(todos) => {
                let todos = display_todos(todos);
                self.observed_todos = Some(todos.clone());
                self.transcript.push_todos(todos);
            }
            Update::Effort(effort) => self.set_effort_value(effort, RouteSource::Event),
            Update::Attached(file) => {
                self.notify(
                    format!("Attached {} ({})", file.name, attachments::size(file.bytes)),
                    Tone::Info,
                );
                self.stage(file);
            }
            Update::SessionInfo { request_id, result } => self.session_info(request_id, result),
            Update::Sessions(catalog) => self.sessions_listed(catalog),
            Update::SessionTitles { request_id, result } => {
                self.session_titles_loaded(request_id, result);
            }
            Update::SkillMatches(result) => self.skills_matched(result),
            Update::PluginCommands(listed) => self.plugin_commands_listed(listed),
            Update::FileMatches { request_id, result } => {
                self.on_page(|app| app.file_matches(request_id, result));
            }
            Update::QueueRecalled(result) => self.queue_recalled(result),
            Update::Skills(skills) => self.skills_listed(skills),
            Update::Notice(text) => self.push(Cell::Notice(safe_text_owned(text))),
            Update::SubagentStarted {
                child,
                title,
                model,
            } => self.transcript.push_started(Started {
                child,
                title: safe_text_owned(title),
                model: model.map(safe_text_owned),
            }),
            Update::SubagentModel { child, model } => self
                .transcript
                .set_subagent_model(&child, safe_text_owned(model)),
            Update::SubagentSettled { summary, outcome } => {
                self.push(Cell::SubagentSettled {
                    summary: safe_text_owned(summary),
                    outcome,
                });
            }
            Update::Shell { run, state } => self.shell_changed(run, state),
            Update::ShellRecorded {
                run,
                command,
                state,
            } => {
                if self.replaying {
                    self.prompted = true;
                    self.remember_replayed_shell(&command);
                }
                self.push(Cell::Shell(Shell {
                    run,
                    command: safe_text_owned(command),
                    state,
                }));
            }
            Update::QueueCleared(outcome) => self.queue_cleared(outcome),
            Update::Approval(approval) => self.approval_requested(approval),
            Update::ApprovalSettled { ticket } => {
                self.interactions.retain(|interaction| {
                    !interaction.is_approval() || interaction.ticket() != ticket
                });
            }
            Update::Questions(set) => self.questions_asked(set),
            Update::QuestionsWithdrawn { request } => self.questions_withdrawn(&request),
            Update::SessionChanged { session, resumed } => self.session_changed(session, resumed),
            Update::Cwd(path) => self.cwd_changed(&path),
            Update::CwdFailed(message) => {
                self.cwd_pending = false;
                self.push(Cell::Error(safe_text(&message)));
                self.viewport.follow_tail();
            }
            Update::Failed(message) => self.operation_failed(&message),
            Update::CommandWithdrawn => self.plugin_command_withdrawn(),
            Update::CommandNotStopped(message) => self.plugin_command_not_stopped(&message),
            Update::InterruptFailed(message) => {
                self.stopping = false;
                self.operation_failed(&message);
            }
            Update::Bridge(connected) => self.bridge_changed(connected),
            Update::NoBridge => self.bridge_not_coming(),
            Update::Settings { request_id, result } => self.settings_replied(request_id, result),
            Update::Custom { request_id, result } => self.custom_replied(request_id, result),
            Update::Providers { request_id, result } => self.providers_listed(request_id, result),
            Update::Models(catalog) => self.models_listed(catalog),
            Update::ActionDone(message) => {
                self.models.clear();
                self.push(Cell::Notice(safe_text(&message)));
                self.viewport.follow_tail();
                let refresh = self.request_providers();
                self.effects.push(refresh);
            }
            Update::AuthNotice {
                attempt,
                message,
                url,
                code,
            } => self.auth_noticed(attempt, &message, url, code),
            Update::AuthPrompt(prompt) => {
                if self.accepts_auth_input(prompt.attempt) {
                    self.cancel_selection();
                    self.dismiss_for_interaction();
                    self.interactions.push_back(Interaction::auth(prompt));
                }
            }
            Update::AuthPromptWithdrawn { attempt, prompt } => {
                self.interactions
                    .retain(|interaction| interaction.auth_prompt() != Some((attempt, prompt)));
            }
            Update::SignInDone { attempt, result } => self.sign_in_done(attempt, result),
            Update::SignInControlFailed {
                attempt,
                cancel,
                message,
            } => self.sign_in_control_failed(attempt, cancel, &message),
            Update::Stream(stream) => self.stream(stream, now),
            Update::HistoryStart => self.history_started(),
            Update::HistoryEnd {
                complete,
                oldest_seq,
            } => self.history_ended(complete, oldest_seq),
            Update::Echo(text) => self.push(Cell::User(safe_text_owned(text))),
            Update::HistoricalInput(text) => {
                if self.replaying && !text.is_empty() {
                    // Replay does not say what was pasted.
                    self.prompted = true;
                    self.remember_replayed(text);
                }
            }
            update @ (Update::Turns { .. }
            | Update::OlderHistory { .. }
            | Update::SessionSearch { .. }
            | Update::TurnChanges { .. }
            | Update::TurnDiff { .. }) => {
                if let Some(Modal::Review(review)) = &mut self.modal {
                    review.apply(update);
                }
            }
            Update::Settled { error } => self.settled(error),
            Update::Compaction(Compaction::Started { id, .. }) => {
                // An automatic attempt is a checkpoint inside its turn: the
                // turn's own state is left alone.
                self.session_live = true;
                self.compacting = Some(id);
                self.sync_activity_clock();
            }
            Update::Compaction(Compaction::Ended { id, outcome }) => {
                self.compaction_ended(&id, outcome)
            }
            Update::Work(event) => self.work_changed(event, now),
        }
        self.voice_sync_focus();
        self.reconcile_composer_selection();
    }

    pub(super) fn runtime_ready(&mut self) {
        crate::phase::mark("ready_applied", "-");
        self.connection = Connection::Ready;
        self.session_attached = true;
        self.restart_activity_clock();
        self.set_running(self.running);
        if self.bridge {
            self.refresh_context_and_cache();
        }
        // A search hit's navigation fires exactly once, now that
        // the target session is Ready, and only if the attached
        // session is still that hit's session.
        if let Some((session, seq)) = self.pending_search_navigation.take()
            && session == self.info.session
            && let Some(effect) = self.open_review(Review::older_at_seq(seq))
        {
            self.effects.push(effect);
        }
    }

    pub(super) fn disconnected(&mut self, reason: &str) {
        let recovery = self.steers.disconnected(&mut self.draft, self.replaying);
        let fallback = self.stash_steer_recovery(recovery);
        if fallback {
            self.notify_steer_fallback();
        }
        self.dismiss_permission();
        self.reset_permission_change();
        self.invalidate_permission();
        self.info_for.clear();
        if let Some(Modal::Inspection(panel)) = &mut self.modal
            && panel.is_loading()
        {
            panel.clear_request();
            panel.set_unavailable("Harness disconnected before this snapshot arrived.".into());
        }
        self.pending_search_navigation = None;
        self.rollback_switch();
        self.session_live = false;
        self.sessions_refreshing = false;
        self.connection = Connection::Lost;
        let unrun = self.leave_shell();
        self.report_unrun(unrun);
        self.teardown_attachment(ProviderReadError::RuntimeDisconnected);
        self.cwd_pending = false;
        if self.restore_lifted_command() {
            self.notify(
                if fallback {
                    "Steer and command kept in prompt history (Ctrl+R)"
                } else {
                    "Command kept in prompt history (Ctrl+R)"
                },
                Tone::Info,
            );
        }
        self.admitting = false;
        self.shortcut_submission = false;
        self.submitted_images = 0;
        self.submitted_image_ids.clear();
        self.uncertain_submission = None;
        self.late_command = None;
        self.compacting = None;
        self.set_running(false);
        let _ = self.project_open_sessions(false);
        self.push(Cell::Error(safe_text(reason)));
        self.viewport.follow_tail();
    }

    pub(super) fn turn_started(&mut self) {
        self.session_live = true;
        // A live turn started after the route changed: its normal end
        // establishes that the new route's request record is current.
        if !self.replaying && !self.context_verified {
            self.context_turn_started = true;
            self.context_turn_saw_activity = false;
        }
        // Harness clears its todo projection at turn/start, not turn/end.
        self.observed_todos = None;
        // Tool runs never span two turns, replayed or live. A live
        // turn starts here, not on the broader running status: that
        // can arrive before `TurnStarted` or outlive `TurnEnded`.
        self.transcript.begin_turn();
        self.transcript.set_live(!self.replaying);
        self.committing = None;
        self.turn_output = false;
        // Replayed turns are over; only live ones mean Harness is working.
        if !self.replaying {
            // Cumulative usage spans turns, so a new turn starts from
            // the confirmed total rather than restarting at zero.
            self.token_display.snap(self.usage.1);
            self.set_running(true);
        }
    }

    pub(super) fn turn_ended(&mut self, problem: Option<String>) {
        self.stopping = false;
        // The turn's runs are settled from this frame on; an
        // interrupted call with no result is unresolved, not running.
        self.transcript.set_live(false);
        self.committing = None;
        if !self.replaying {
            crate::phase::mark(
                "turn_ended_applied",
                format_args!("problem={}", u8::from(problem.is_some())),
            );
        }
        if self.context_turn_started {
            self.context_turn_started = false;
            let saw_activity = std::mem::take(&mut self.context_turn_saw_activity);
            // A turn that ended with a problem may have stopped before
            // its request recorded a fresh capacity and usage sample,
            // and a completed turn with no assistant activity spent
            // no model call at all (empty first decision). Neither
            // establishes that the new route's record is current.
            if problem.is_none() && saw_activity {
                self.context_verified = true;
            }
        }
        // Finish the presentation now instead of carrying a catch-up
        // into settlement or the next turn.
        self.token_display.snap(self.usage.1);
        if problem.as_deref() == Some(crate::conversation::INTERRUPTED) && !self.replaying {
            self.note_running_subagents();
        }
        match problem {
            Some(problem) => self.push(Cell::Error(safe_text(&problem))),
            None if !self.turn_output && !self.replaying => {
                self.push(Cell::Notice("No reply from Harness for this turn.".into()))
            }
            None => {}
        }
    }

    pub(super) fn reply_committed(&mut self, text: String) {
        if !self.replaying {
            crate::phase::mark("reply_applied", format_args!("bytes={}", text.len()));
        }
        if !text.trim().is_empty() {
            self.push(Cell::Assistant(safe_text_owned(text)));
            self.turn_output = true;
            self.note_context_turn_activity();
        }
    }

    pub(super) fn tool_called(
        &mut self,
        id: String,
        name: String,
        arguments: String,
        now: Instant,
    ) {
        self.committing = None;
        self.turn_output = true;
        self.note_context_turn_activity();
        self.push(Cell::tool_call(id, name, arguments));
        if !self.replaying {
            self.transcript.start_call(now);
        }
    }

    pub(super) fn tool_finished(
        &mut self,
        id: String,
        output: String,
        error: bool,
        diffs: Option<AppliedDiffs>,
    ) {
        if let Some(unmatched) = self.transcript.finish_tool(id, output, error, diffs) {
            self.push(unmatched);
        }
    }

    pub(super) fn plan_mode_changed(&mut self, active: bool) {
        // A /plan command reports the change itself; announce only
        // changes Harness makes on its own (such as an approved plan).
        if active != self.plan_mode && !self.admitting {
            self.push(Cell::Notice(
                if active {
                    "Plan mode on"
                } else {
                    "Plan mode off"
                }
                .into(),
            ));
        }
        if active != self.plan_mode && self.connection == Connection::Ready && !self.replaying {
            self.notify(
                if active {
                    "Plan mode on"
                } else {
                    "Plan mode off"
                },
                Tone::Info,
            );
        }
        self.plan_mode = active;
    }

    pub(super) fn skills_listed(&mut self, skills: Vec<(String, String)>) {
        if self.picker_kind() == Some(&PickerKind::Skills) {
            let items = skills
                .into_iter()
                .map(|(name, description)| Item {
                    search: String::new(),
                    label: format!("/{name}"),
                    badge: None,
                    detail: description.lines().next().unwrap_or_default().to_owned(),
                    value: name,
                })
                .collect();
            self.set_picker_items(items);
        }
    }

    pub(super) fn approval_requested(&mut self, approval: Approval) {
        self.cancel_selection();
        let details = if approval.child_session.is_some() {
            approval
                .arguments
                .as_deref()
                .map(crate::transcript::call_details)
        } else {
            approval
                .call
                .as_deref()
                .and_then(|call| self.transcript.call_details(call))
        };
        self.interactions
            .push_back(Interaction::approval(approval, details));
        self.dismiss_for_interaction();
    }

    pub(super) fn questions_asked(&mut self, set: Questions) {
        for item in &set.items {
            if let Some(detail) = &item.detail {
                let title = item.header.as_deref().unwrap_or("Details");
                self.push(Cell::Assistant(safe_text(&format!(
                    "**{title}**\n\n{detail}"
                ))));
            }
        }
        self.cancel_selection();
        self.viewport.follow_tail();
        self.interactions.push_back(Interaction::questions(set));
        self.dismiss_for_interaction();
    }

    pub(super) fn questions_withdrawn(&mut self, request: &str) {
        let before = self.interactions.len();
        self.interactions
            .retain(|interaction| interaction.request() != Some(request));
        if self.interactions.len() != before {
            self.cancel_selection();
            self.push(Cell::Notice("Harness withdrew its question.".into()));
        }
    }

    pub(super) fn cwd_changed(&mut self, path: &str) {
        self.cwd_pending = false;
        // Project skills belong to the directory.
        self.skills.read_live = None;
        self.skills.known = false;
        if path.is_empty() {
            self.info.cwd = CWD_UNCONFIRMED.into();
            self.push(Cell::Error(
                "Harness did not report the session directory; retry /cd".into(),
            ));
        } else {
            self.info.cwd = crate::transcript::display_path(std::path::Path::new(path));
            self.push(Cell::Notice(format!(
                "Working directory: {}",
                safe_text(&self.info.cwd)
            )));
        }
        self.transcript.set_header(self.info.clone());
        self.viewport.follow_tail();
    }

    pub(super) fn operation_failed(&mut self, message: &str) {
        if message.starts_with("Could not switch model") {
            // Effort-only failures report Stable, so release the latch
            // here instead of relying on Unconfirmed.
            self.reasoning_cycle = None;
        }
        // An open picker waiting on Harness says why it stays empty.
        if let Some(Modal::Picker { picker, kind }) = &mut self.modal
            && !matches!(kind, PickerKind::Providers | PickerKind::ProviderActions(_))
            && picker.items.is_empty()
        {
            picker.empty = safe_text(message);
            return;
        }
        self.push(Cell::Error(safe_text(message)));
        self.viewport.follow_tail();
    }

    /// The launch does not wait for a bridge: there is none, or it is gone.
    pub(super) fn bridge_not_coming(&mut self) {
        if let Some(launch) = &mut self.launch {
            launch.unbridged = true;
        }
        if self
            .launch
            .take_if(|launch| launch.resume != LaunchResume::No)
            .is_some()
        {
            self.notify_failure("Could not reopen a session: the Harness bridge is not connected");
        }
    }

    pub(super) fn bridge_changed(&mut self, connected: bool) {
        self.bridge = connected;
        if !connected {
            self.bridge_not_coming();
            self.plugin_commands_listed(Vec::new());
            self.dismiss_permission();
            self.reset_permission_change();
            if !self.permission.is_empty()
                || self.info_for.values().any(|p| *p == InfoFor::Permission)
            {
                self.invalidate_permission();
            }
            self.teardown_attachment(ProviderReadError::BridgeDisconnected);
            if let Some(Modal::ProviderEditor(editor)) = &mut self.modal {
                editor.disconnect();
            }
            // A guarded write's outcome is now unknown: keep its fence.
            self.fence_write = None;
            if self.custom_detached.take().is_some() {
                self.notify(
                    "Harness bridge disconnected · a custom provider change is unconfirmed",
                    Tone::Error,
                );
            }
            self.models.clear();
            self.sessions = SessionCatalog::default();
            self.sessions_complete = false;
            self.sessions_refreshing = false;
            self.sessions_feed = SessionsFeed::Unavailable;
            self.sessions_titles_pending = None;
            let error = "Harness bridge disconnected";
            if let Some(kind) = self.models_picker() {
                self.update_catalog_picker(kind, Some(Vec::new()), error, error);
            }
            let _ = self.project_open_sessions(true);
        } else if self.connection == Connection::Ready {
            self.refresh_context_and_cache();
        }
    }

    pub(super) fn history_started(&mut self) {
        crate::phase::mark("replay_start_applied", "-");
        self.cancel_selection();
        self.replaying = true;
        // Replay rebuilds next-step pending entries from its own events
        // in a fresh generation so retired identities do not block it.
        self.steers.history_start();
        // Replayed usage is historical: adopt the confirmed total at
        // once and never animate it into the next live turn.
        self.token_display.snap(self.usage.1);
    }

    pub(super) fn history_ended(&mut self, complete: bool, oldest_seq: Option<u64>) {
        self.cancel_selection();
        self.replaying = false;
        self.token_display.snap(self.usage.1);
        self.older_anchor = oldest_seq.filter(|seq| !complete && *seq > 0);
        self.push(Cell::Notice(
            if complete {
                "History restored from Harness · new activity follows"
            } else {
                "Most recent history restored from Harness · new activity follows"
            }
            .into(),
        ));
        self.viewport.follow_tail();
        self.refresh_context_and_cache();
        crate::phase::mark(
            "replay_end_applied",
            format_args!("complete={}", u8::from(complete)),
        );
    }

    pub(super) fn settled(&mut self, error: Option<String>) {
        crate::phase::mark(
            "settled_applied",
            format_args!("error={}", u8::from(error.is_some())),
        );
        // This is turn settlement, not a receipt for the current submission.
        self.session_live = true;
        self.set_running(false);
        if let Some(error) = error {
            self.push(Cell::Error(safe_text(&error)));
        }
        self.refresh_context_and_cache();
    }

    pub(super) fn compaction_ended(&mut self, id: &str, outcome: CompactionOutcome) {
        // The tracker emits an end only for an attempt it opened, live
        // or replayed; `compacting` is just the live status, so an end
        // for another id leaves it alone but still reports below.
        if self.compacting.as_deref() == Some(id) {
            self.compacting = None;
            self.sync_activity_clock();
        }
        // A background notice: the viewport follows only if it was
        // already at the tail.
        let observed = match outcome {
            CompactionOutcome::Succeeded => {
                self.push(Cell::Notice("✓ Context compacted".into()));
                true
            }
            CompactionOutcome::Failed(detail) if detail.trim().is_empty() => {
                self.push(Cell::Error("Compaction failed".into()));
                true
            }
            CompactionOutcome::Failed(detail) => {
                self.push(Cell::Error(format!(
                    "Compaction failed: {}",
                    safe_text(&detail)
                )));
                true
            }
            CompactionOutcome::Unconfirmed => {
                self.push(Cell::Notice(
                    "Compaction ended without a recorded summary".into(),
                ));
                true
            }
            // These assert nothing about history. A reported manual
            // attempt is followed by its command's settlement, an
            // abandoned automatic one by its turn's, a replayed one
            // by HistoryEnd, and each of those refreshes context.
            CompactionOutcome::Reported | CompactionOutcome::Abandoned => false,
        };
        if observed {
            self.session_live = true;
            // Even a failed attempt may have changed history before
            // its error.
            self.refresh_context();
        }
    }
}
