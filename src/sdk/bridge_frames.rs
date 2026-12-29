//! Frames arriving from the bridge plugin.

use super::{
    BridgeCall, PendingCall, SdkSession, auth_id, command_done,
    controls::{FileQuery, command_rows, skill_rows},
    model_catalog, permission_list, session_catalog, session_info, session_titles, valid_route,
};
use crate::{
    attachments::Image,
    custom_wire, phase, settings, shell,
    transport::{
        AuthPrompt, Catalog, FileMatch, ProviderReadError, ProviderRow, QueueClear, QueueRecall,
        RecallFailure, SignIn, Update,
    },
    work::model as work,
};
use serde_json::Value;
use std::{io, time::Instant};

impl SdkSession {
    pub(super) fn bridge_frame(&mut self, frame: &Value) -> io::Result<()> {
        if frame["method"] == "bridge/ready" {
            self.bridge_due = None;
            // The plugin is embedded, so a mismatch means a managed-binary /
            // scratch-plugin boundary was crossed. Refuse the optional bridge
            // rather than interpret a protocol this binary does not own.
            let version = frame["params"]["version"].as_u64();
            phase::mark(
                "bridge_ready",
                format_args!("version={}", version.unwrap_or(0)),
            );
            if version != Some(crate::bridge::PROTOCOL_VERSION) {
                self.emit(Update::Failed(match version {
                    Some(version) => {
                        format!("Harness bridge protocol {version} is not supported by this dshrs")
                    }
                    None => "Harness bridge omitted its protocol version".into(),
                }));
                self.work_active = false;
                // The rejected protocol must not stay reachable: retire the
                // connection so later bridge operations behave as unavailable.
                self.retire_bridge(
                    "The Harness bridge rejected this dshrs",
                    "Earlier messages are unavailable: the Harness bridge was rejected.",
                );
                return Ok(());
            }
            // Before the bridge counts as connected: Enter must already know them.
            if frame["params"]["commands"].is_array() {
                self.emit(Update::PluginCommands(command_rows(&frame["params"])));
            }
            self.emit(Update::Bridge(true));
            self.sync_work_watch();
            self.request_resume_route();
            self.request_history();
            self.request_route_read();
            return Ok(());
        }
        if let Some(method @ ("auth/notice" | "auth/prompt" | "auth/prompt-withdrawn")) =
            frame["method"].as_str()
        {
            let params = &frame["params"];
            let Some(attempt) = auth_id(&params["attempt"]) else {
                return Ok(());
            };
            let text = |value: &Value| value.as_str().map(str::to_owned);
            if method == "auth/notice" {
                self.emit(Update::AuthNotice {
                    attempt,
                    message: text(&params["message"]).unwrap_or_default(),
                    url: text(&params["url"]),
                    code: text(&params["code"]),
                });
            } else if let Some(prompt) = auth_id(&params["prompt"]) {
                self.emit(if method == "auth/prompt" {
                    Update::AuthPrompt(AuthPrompt {
                        attempt,
                        prompt,
                        kind: text(&params["kind"]).unwrap_or_else(|| "text".into()),
                        message: text(&params["message"]).unwrap_or_default(),
                        placeholder: text(&params["placeholder"]),
                        options: params["options"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|option| {
                                (
                                    text(&option["id"]).unwrap_or_default(),
                                    text(&option["label"]).unwrap_or_default(),
                                )
                            })
                            .collect(),
                    })
                } else {
                    Update::AuthPromptWithdrawn { attempt, prompt }
                });
            }
            return Ok(());
        }
        if frame["method"] == "session/stream" {
            let params = &frame["params"];
            if !self.needs_session
                && !self.closed
                && self.history.is_none()
                && params["sessionId"] == self.session.as_str()
                && let Some(stream) = self.provisional.frame(params)
            {
                self.emit(Update::Stream(stream));
            }
            return Ok(());
        }
        if frame["method"] == "session/shell-output" {
            let params = &frame["params"];
            if params["sessionId"] == self.session.as_str()
                && let (Some(run), Some(text)) = (params["run"].as_u64(), params["text"].as_str())
            {
                self.emit(Update::Shell {
                    run,
                    state: shell::State::Running(shell::plain(text)),
                });
            }
            return Ok(());
        }
        if frame["method"] == "commands/changed" {
            self.emit(Update::PluginCommands(command_rows(&frame["params"])));
            return Ok(());
        }
        if frame["method"] == "subagent/model" {
            let params = &frame["params"];
            if !self.needs_session
                && params["sessionId"] == self.session.as_str()
                && let (Some(child), Some(model)) =
                    (params["childId"].as_str(), params["model"].as_str())
            {
                let (child, model) = (child.to_owned(), model.to_owned());
                // The bridge and the SDK are separate channels: either may
                // report a new child first.
                if self.subagents.contains_key(&child) {
                    self.emit(Update::SubagentModel { child, model });
                } else {
                    self.subagent_models.insert(child, model);
                }
            }
            return Ok(());
        }
        if let Some(
            method @ ("work/changed"
            | "work/job-output"
            | "work/conversation"
            | "work/conversation-event"
            | "work/conversation-stream"),
        ) = frame["method"].as_str()
        {
            // The parser also enforces the attached-session fence. A stale
            // notification for a replaced watch can never reach the UI.
            if let Some(event) = work::notification(method, &frame["params"], &self.session) {
                self.emit(Update::Work(event));
            }
            return Ok(());
        }
        if frame["method"] == "models/progress" {
            let params = &frame["params"];
            let request = params["id"]
                .as_u64()
                .and_then(|id| self.bridge_calls.get(&id))
                .map(|pending| &pending.call);
            if let Some(BridgeCall::Models) = request {
                self.emit(Update::Models(Catalog::Partial(model_catalog(params))));
            }
            return Ok(());
        }
        let Some(id) = frame["id"].as_u64() else {
            return Ok(());
        };
        // A reply explicitly tagged for a different attempt cannot consume a
        // live call, even if it also carries that call's JSON-RPC id.
        if let Some(PendingCall {
            call: BridgeCall::Auth { attempt, .. },
            ..
        }) = self.bridge_calls.get(&id)
            && auth_id(&frame["result"]["attempt"])
                .or_else(|| auth_id(&frame["error"]["data"]["attempt"]))
                .is_some_and(|received| received != *attempt)
        {
            return Ok(());
        }
        let Some(PendingCall { call, .. }) = self.bridge_calls.remove(&id) else {
            return Ok(());
        };
        let error = frame["error"]["message"].as_str();
        let result = &frame["result"];
        let text = |value: &Value| value.as_str().map(str::to_owned);
        match (call, error) {
            (BridgeCall::Review(read), error) => {
                self.emit(read.complete(error.map(str::to_owned).map_or(Ok(result), Err)));
            }
            (BridgeCall::Providers { request_id, .. }, error) => {
                // A missing/malformed payload isn't an authoritative empty directory.
                let result = if let Some(error) = error {
                    Err(ProviderReadError::Request(error.to_owned()))
                } else {
                    result["rows"]
                        .as_array()
                        .filter(|rows| {
                            rows.iter().all(|row| {
                                row["provider"].as_str().is_some_and(|id| !id.is_empty())
                                    && matches!(
                                        row["state"].as_str(),
                                        Some("active" | "configured" | "dormant")
                                    )
                            })
                        })
                        .ok_or(ProviderReadError::InvalidResponse)
                };
                let result = result.map(|rows| {
                    rows.iter()
                        .map(|row| ProviderRow {
                            provider: text(&row["provider"]).unwrap_or_default(),
                            display_name: text(&row["displayName"]).unwrap_or_default(),
                            state: text(&row["state"]).unwrap_or_default(),
                            addressable: row["settingsPath"]
                                .as_array()
                                .is_some_and(|path| !path.is_empty()),
                            takes_key: row["credentialField"].is_string(),
                            key_ref: text(&row["credentialRef"]),
                            key_configured: row["key"]["configured"].as_bool(),
                            key_shared_with: row["sharedWith"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(&text)
                                .collect(),
                            env_auth: row["envAuth"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(&text)
                                .collect(),
                            sign_in: row["signIn"].is_object().then(|| SignIn {
                                key: text(&row["signIn"]["key"]).unwrap_or_default(),
                                label: text(&row["signIn"]["label"]).unwrap_or_default(),
                                methods: row["signIn"]["methods"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .map(|method| {
                                        (
                                            text(&method["id"]).unwrap_or_default(),
                                            text(&method["label"]).unwrap_or_default(),
                                        )
                                    })
                                    .collect(),
                                signed_in: row["signIn"]["signedIn"].as_bool(),
                            }),
                            base_url: text(&row["defaultBaseURL"]),
                            custom: row["custom"] == true,
                            error: text(&row["error"]),
                        })
                        .collect()
                });
                self.emit(Update::Providers { request_id, result });
            }
            (BridgeCall::Custom { request_id, call }, error) => {
                let result = match error {
                    Some(error) => Err(custom_wire::CustomError {
                        message: error.to_owned(),
                        unconfirmed: false,
                    }),
                    None => {
                        custom_wire::reply(&call, result).ok_or_else(|| custom_wire::CustomError {
                            message: "Harness sent an unreadable custom provider reply".into(),
                            unconfirmed: call.writes(),
                        })
                    }
                };
                self.emit(Update::Custom { request_id, result });
            }
            (BridgeCall::Settings { request_id, call }, error) => {
                let result = match error {
                    Some(error) => Err(settings::SettingsError::confirmed(error.to_owned())),
                    None => settings::reply(&call, result).map_err(|message| {
                        let message =
                            format!("Harness sent an unreadable settings reply: {message}");
                        if call.writes() {
                            settings::SettingsError::unconfirmed(message)
                        } else {
                            settings::SettingsError::confirmed(message)
                        }
                    }),
                };
                self.emit(Update::Settings { request_id, result });
            }
            (BridgeCall::Models, error) => self.emit(Update::Models(match error {
                Some(error) => Catalog::Failed(error.to_owned()),
                None => Catalog::Ready(model_catalog(result)),
            })),
            (BridgeCall::Action, Some(error)) => self.emit(Update::Failed(error.to_owned())),
            (BridgeCall::Action, None) => self.emit(Update::ActionDone(
                text(&result["message"]).unwrap_or_default(),
            )),
            (BridgeCall::Auth { attempt, operation }, error) => {
                if let Some(update) = operation.complete(attempt, result, error) {
                    self.emit(update);
                }
            }
            (BridgeCall::Skills, Some(error)) => self.emit(Update::Failed(error.to_owned())),
            (BridgeCall::Permissions { request_id }, error) => self.emit(Update::Permissions {
                request_id,
                result: match error {
                    Some(error) => Err(error.to_owned()),
                    None => permission_list(result)
                        .ok_or_else(|| "Invalid permission metadata from Harness".into()),
                },
            }),
            (BridgeCall::ApplyPermission, Some(error)) => {
                self.emit(Update::PermissionUncertain(error.to_owned()));
            }
            (BridgeCall::ApplyPermission, None) => {
                if let Some(reason) = text(&result["rejected"]) {
                    self.emit(Update::PermissionRejected(reason));
                } else if let Some(outcome) = command_done(&result["execution"]) {
                    match outcome {
                        Update::CommandDone { error: false, .. } => {
                            self.emit(Update::PermissionApplied);
                        }
                        Update::CommandDone { text, error: true } => {
                            self.emit(Update::PermissionRejected(text));
                        }
                        _ => unreachable!("command_done only returns CommandDone"),
                    }
                } else {
                    self.emit(Update::PermissionUncertain(
                        "Harness sent no valid permission command acknowledgement".into(),
                    ));
                }
            }
            (BridgeCall::SessionInfo { request_id, .. }, Some(error)) => {
                self.info_failed(request_id, error);
            }
            (BridgeCall::SessionInfo { request_id, .. }, None) => {
                self.emit(Update::SessionInfo {
                    request_id,
                    result: Ok(Box::new(session_info(result))),
                });
            }
            (BridgeCall::RouteRead { session }, error) => {
                phase::mark(
                    "route_read_reply",
                    format_args!(
                        "ok={} current={}",
                        u8::from(error.is_none()),
                        u8::from(session == self.session)
                    ),
                );
                // A failed read leaves the displayed route as it was (and is
                // retried once); a reply for a superseded attachment is not
                // this session's route.
                if error.is_some() {
                    self.route_read_failed(&session);
                } else if session == self.session {
                    let info = session_info(result);
                    if let Some(route) = info.route.filter(|route| valid_route(route)) {
                        self.emit(Update::RouteCorrected {
                            route,
                            effort: info.effort,
                        });
                    }
                }
            }
            (BridgeCall::ResumeRoute { session }, error) => {
                self.resume_route_replied(&session, result, error)?;
            }
            (BridgeCall::RestoreModel { session }, error) => {
                self.finish_resume_restore(&session, error)?;
            }
            (BridgeCall::Sessions { generation }, error) => {
                if generation == self.sessions_generation {
                    self.emit(Update::Sessions(match error {
                        Some(error) => Err(error.to_owned()),
                        None => Ok(session_catalog(result)),
                    }));
                }
            }
            (BridgeCall::SessionTitles { request_id }, error) => {
                self.emit(Update::SessionTitles {
                    request_id,
                    result: match error {
                        Some(error) => Err(error.to_owned()),
                        None => session_titles(result).ok_or_else(|| {
                            "Harness sent an unreadable session titles reply".into()
                        }),
                    },
                });
            }
            (BridgeCall::Skills, None) => self.emit(Update::Skills(skill_rows(result))),
            (BridgeCall::CompleteSkills, error) => self.emit(Update::SkillMatches(match error {
                Some(error) => Err(error.to_owned()),
                None => Ok(skill_rows(result)),
            })),
            (BridgeCall::CompleteFiles(read), Some(error)) => {
                self.emit(read.failed(error.to_owned()))
            }
            (BridgeCall::CompleteFiles(FileQuery { request_id, .. }), None) => {
                let files = result["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|file| {
                        Some(FileMatch {
                            path: text(&file["path"])?,
                            directory: file["kind"] == "directory",
                        })
                    })
                    .collect();
                self.emit(Update::FileMatches {
                    request_id,
                    result: Ok(files),
                });
            }
            (BridgeCall::Shell { run }, Some(error)) => self.shell_failed(run, error),
            (BridgeCall::Shell { run }, None) => self.emit(Update::Shell {
                run,
                state: shell::State::finished(
                    result,
                    result["output"].as_str().unwrap_or_default(),
                ),
            }),
            (BridgeCall::Command, Some(error)) => self.emit(Update::Rejected(error.to_owned())),
            (BridgeCall::Command, None) => match (result["kind"].as_str(), text(&result["text"])) {
                (Some(kind @ ("success" | "error")), Some(text)) => {
                    self.emit(Update::Accepted);
                    self.emit(Update::CommandDone {
                        text,
                        error: kind == "error",
                    });
                }
                _ => self.emit(Update::SubmissionUncertain(
                    "Harness sent an unreadable command result".into(),
                )),
            },
            (call @ (BridgeCall::StopShell | BridgeCall::StopCommand), error) => {
                if let Some(error) = error {
                    let message = format!("Could not stop the command: {error}");
                    self.emit(match call {
                        BridgeCall::StopCommand => Update::CommandNotStopped(message),
                        _ => Update::Failed(message),
                    });
                }
            }
            (BridgeCall::RecallQueue, error) => {
                let texts: Option<Vec<String>> = result["texts"]
                    .as_array()
                    .and_then(|texts| texts.iter().map(text).collect());
                self.emit(Update::QueueRecalled(match (error, texts) {
                    (Some(error), _) => Err(RecallFailure {
                        reason: error.to_owned(),
                        uncertain: false,
                    }),
                    (None, Some(texts)) => Ok(QueueRecall {
                        texts,
                        steers: result["steers"].as_u64().unwrap_or(0) as usize,
                        kept: result["kept"].as_u64().unwrap_or(0) as usize,
                        error: text(&result["error"]),
                    }),
                    (None, None) => Err(RecallFailure {
                        reason: "Harness sent an unreadable queue reply".into(),
                        uncertain: true,
                    }),
                }));
            }
            (BridgeCall::Attach, Some(error)) => {
                self.emit(Update::Failed(format!("Could not attach: {error}")))
            }
            (BridgeCall::Attach, None) => self.emit(Update::Attached(Image {
                name: text(&result["name"]).unwrap_or_else(|| "file".into()),
                mime: "",
                bytes: result["bytes"].as_u64().unwrap_or(0),
                data: Default::default(),
                file: Some(result["attachment"].to_string()),
            })),
            (BridgeCall::SelectModel(request), error) => {
                if request.session == self.session {
                    let selected = &result["current"];
                    let matches = request
                        .route
                        .split_once('/')
                        .is_some_and(|(provider, model)| {
                            selected["provider"] == provider
                                && selected["model"] == model
                                && selected["reasoningEffort"].as_str() == request.effort.as_deref()
                        });
                    if let Some(error) = error {
                        if request.reapply {
                            self.reapplied_selection = None;
                        }
                        self.fail_model(request.reapply, error);
                    } else if !matches {
                        if request.reapply {
                            self.reapplied_selection = None;
                        }
                        self.fail_model(
                            true,
                            "Harness did not confirm the requested route and effort",
                        );
                    } else {
                        if !request.reapply {
                            self.route = Some((request.route, request.effort));
                            // Only an explicit choice lifts a removal fence; a
                            // reapplied route that exists again does not.
                            self.model_fence = false;
                        }
                        self.model_unconfirmed = false;
                        self.emit(Update::ModelChange(self.model_state()));
                    }
                }
            }
            (BridgeCall::Steer, Some(error)) => self.emit(Update::Rejected(error.to_owned())),
            (BridgeCall::Steer, None) if result["accepted"] == true => self.emit(Update::Accepted),
            (BridgeCall::Steer, None) => self.emit(Update::SubmissionUncertain(
                "Harness did not acknowledge the steer".into(),
            )),
            (BridgeCall::Interrupt, Some(error)) => self.emit(Update::InterruptFailed(format!(
                "Could not interrupt: {error}"
            ))),
            (BridgeCall::Interrupt, None) => {}
            (BridgeCall::CancelCompaction, Some(error)) => self.emit(Update::Failed(format!(
                "Could not cancel compaction: {error}"
            ))),
            // Cancelled or already over: the command's own reply reports it.
            (BridgeCall::CancelCompaction, None) => {}
            (BridgeCall::ClearQueue, Some(error)) => {
                self.emit(Update::QueueCleared(QueueClear::Rejected(error.to_owned())))
            }
            (BridgeCall::ClearQueue, None) => {
                let count = |key: &str| result[key].as_u64().map(|count| count as usize);
                self.emit(Update::QueueCleared(
                    match (count("cleared"), count("missing"), text(&result["error"])) {
                        (Some(cleared), _, Some(error)) => QueueClear::Partial {
                            cleared,
                            error,
                            cleanup: result["cleanup"] == true,
                        },
                        (Some(cleared), Some(missing), None) => {
                            QueueClear::Done { cleared, missing }
                        }
                        _ => QueueClear::Unknown("Harness sent an unreadable queue reply".into()),
                    },
                ));
            }
            (BridgeCall::Work { call, .. }, error) => {
                if let Some(update) = self.settle_work_call(call, result, error) {
                    self.emit(update);
                }
            }
            (BridgeCall::History, error) => {
                if let Some(error) = error {
                    self.emit(Update::Failed(format!("Could not load history: {error}")));
                } else {
                    let started = Instant::now();
                    let events = frame["result"]["events"].as_array().map_or(0, Vec::len);
                    let has_more = result["hasMore"].as_bool().unwrap_or(false);
                    let queued_before = self.pending.len();
                    self.emit(Update::HistoryStart);
                    self.replaying = true;
                    self.provisional.awaiting_turn = false;
                    self.last_seq = None;
                    // Rebuild the next-step inbox from this page alone; live
                    // events held during replay follow past the cut.
                    self.steers.clear();
                    for event in frame["result"]["events"].as_array().into_iter().flatten() {
                        self.event(event);
                    }
                    self.replaying = false;
                    self.emit(Update::HistoryEnd {
                        complete: !has_more,
                        oldest_seq: result["events"]
                            .as_array()
                            .and_then(|events| events.first()?.get("seq")?.as_u64()),
                    });
                    phase::mark(
                        "history_translate_done",
                        format_args!(
                            "events={} has_more={} translate_us={} queued_updates={}",
                            events,
                            u8::from(has_more),
                            started.elapsed().as_micros(),
                            self.pending.len().saturating_sub(queued_before)
                        ),
                    );
                }
                self.finish_history(None);
            }
        }
        Ok(())
    }
}
