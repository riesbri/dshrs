//! Decodes Harness JSON payloads into transport types.

use crate::transport::{
    AppliedDiffs, FileDiff, PermissionList, PermissionPreset, ProviderModels, SessionCatalog,
    SessionEntry, SessionInfo, SessionTitle, SessionUsage, Todo, TodoStatus, Update,
};
use serde_json::Value;

pub(super) fn command_done(execution: &Value) -> Option<Update> {
    execution["commandId"]
        .as_str()
        .filter(|id| !id.is_empty())?;
    let outcome = &execution["result"];
    let error = match outcome["kind"].as_str()? {
        "success" if outcome.get("text").is_none_or(Value::is_string) => false,
        "error" if outcome["text"].is_string() => true,
        _ => return None,
    };
    Some(Update::CommandDone {
        text: outcome["text"].as_str().unwrap_or_default().to_owned(),
        error,
    })
}

pub(super) fn permission_list(result: &Value) -> Option<PermissionList> {
    let revision = result["revision"]
        .as_str()
        .filter(|value| !value.is_empty())?
        .to_owned();
    let current = result["current"]
        .as_str()
        .filter(|value| !value.is_empty())?
        .to_owned();
    let mut values = std::collections::HashSet::new();
    let options = result["options"]
        .as_array()?
        .iter()
        .map(|option| {
            let value = option["value"].as_str()?;
            if value.is_empty() || !values.insert(value) {
                return None;
            }
            Some(PermissionPreset {
                value: value.to_owned(),
                name: option["name"].as_str()?.to_owned(),
                description: option["description"].as_str().map(str::to_owned),
                sandbox: option["sandbox"].as_str()?.to_owned(),
                approval: option["approval"].as_str()?.to_owned(),
            })
        })
        .collect::<Option<_>>()?;
    Some(PermissionList {
        revision,
        current,
        options,
    })
}

pub(super) fn auth_id(value: &Value) -> Option<u64> {
    // The bundled bridge uses JavaScript safe integers for these ids.
    value.as_u64().filter(|id| (1..=(1 << 53) - 1).contains(id))
}

pub(super) fn model_catalog(result: &Value) -> Vec<ProviderModels> {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    result["providers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| ProviderModels {
            provider: text(&entry["provider"]).unwrap_or_default(),
            models: entry["models"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|model| {
                    let id = text(&model["id"]).unwrap_or_default();
                    let name = text(&model["name"]).unwrap_or_else(|| id.clone());
                    (id, name)
                })
                .collect(),
            error: text(&entry["error"]),
        })
        .collect()
}

pub(super) fn todo_snapshot(value: &Value) -> Option<Vec<Todo>> {
    value
        .as_array()?
        .iter()
        .map(|item| {
            let status = match item["status"].as_str()? {
                "pending" => TodoStatus::Pending,
                "in_progress" => TodoStatus::Active,
                "completed" => TodoStatus::Done,
                _ => return None,
            };
            Some(Todo {
                text: item["content"].as_str()?.to_owned(),
                status,
            })
        })
        .collect()
}

pub(super) fn session_catalog(result: &Value) -> SessionCatalog {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let entries: Vec<SessionEntry> = result["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            let title = text(&entry["title"]).filter(|title| !title.is_empty());
            let title_unavailable = entry["titleUnavailable"].as_bool().unwrap_or(false);
            SessionEntry {
                id: text(&entry["id"]).unwrap_or_default(),
                title_loaded: title.is_some() || title_unavailable,
                title,
                opened_ms: entry["openedAt"]
                    .as_u64()
                    .or_else(|| entry["createdAt"].as_u64())
                    .unwrap_or(0),
                cwd: text(&entry["cwd"]),
                live: entry["live"].as_bool().unwrap_or(false),
                delegated: entry["delegated"].as_bool().unwrap_or(false),
                title_unavailable,
                resume_id: text(&entry["resumeId"]),
            }
        })
        .collect();
    // Totals come from the bridge; fall back to the shown counts so a
    // reply without them never under-reports what is on screen.
    let shown = |delegated: bool| entries.iter().filter(|e| e.delegated == delegated).count();
    SessionCatalog {
        root_total: result["rootTotal"]
            .as_u64()
            .map_or_else(|| shown(false), |total| (total as usize).max(shown(false))),
        delegated_total: result["delegatedTotal"]
            .as_u64()
            .map_or_else(|| shown(true), |total| (total as usize).max(shown(true))),
        entries,
    }
}

/// Decodes the exact-title reply for requested session rows. A malformed
/// payload is refused so the frontend keeps the rows it already has.
pub(super) fn session_titles(result: &Value) -> Option<Vec<SessionTitle>> {
    result["sessions"]
        .as_array()?
        .iter()
        .map(|entry| {
            let id = entry["id"].as_str().filter(|id| !id.is_empty())?;
            let title = entry["title"]
                .as_str()
                .filter(|title| !title.is_empty())
                .map(str::to_owned);
            Some(SessionTitle {
                id: id.to_owned(),
                unavailable: title.is_none()
                    && entry["titleUnavailable"].as_bool().unwrap_or(false),
                title,
            })
        })
        .collect()
}

/// Hunks one tool result may carry into presentation; more are counted, not kept.
pub(super) const DIFF_HUNKS: usize = 64;

/// Bytes of old plus new text one hunk may carry; a larger hunk is counted, not kept.
pub(super) const DIFF_HUNK_BYTES: usize = 128 * 1024;

/// Bytes of old plus new text all kept hunks of one result may carry.
pub(super) const DIFF_TOTAL_BYTES: usize = 1024 * 1024;

/// The applied hunks of a `write`, `edit` or `apply_patch` result's opaque
/// `meta` (`{diffs: [{path, oldText, newText}], operation?}`), validated the
/// way Harness's own presentation narrows it: anything but an object with a
/// non-empty `diffs` array of well-formed hunks is `None`, so the call keeps
/// its ordinary rendering. Hunks over the size bounds are counted as omitted.
pub(crate) fn applied_diffs(meta: &Value) -> Option<AppliedDiffs> {
    let diffs = meta.as_object()?.get("diffs")?.as_array()?;
    if diffs.is_empty() {
        return None;
    }
    let mut applied = AppliedDiffs::default();
    let mut total = 0;
    for hunk in diffs {
        let hunk = hunk.as_object()?;
        let path = hunk.get("path")?.as_str()?;
        let old = match hunk.get("oldText")? {
            Value::Null => None,
            Value::String(text) => Some(text.as_str()),
            _ => return None,
        };
        let new = hunk.get("newText")?.as_str()?;
        let bytes = old.map_or(0, str::len) + new.len();
        if applied.hunks.len() == DIFF_HUNKS
            || bytes > DIFF_HUNK_BYTES
            || total + bytes > DIFF_TOTAL_BYTES
        {
            applied.omitted += 1;
            continue;
        }
        total += bytes;
        applied.hunks.push(FileDiff {
            path: path.to_owned(),
            old: old.map(str::to_owned),
            new: new.to_owned(),
        });
    }
    Some(applied)
}

/// Joins the text blocks of a message content array.
pub(crate) fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| match block["type"].as_str() {
                Some("text") => block["text"].as_str().map(str::to_owned),
                Some("file") => Some(format!(
                    "▤ {}",
                    block["attachment"]["name"].as_str().unwrap_or("file")
                )),
                Some("image") => {
                    let attachment = &block["attachment"];
                    Some(
                        match (attachment["width"].as_u64(), attachment["height"].as_u64()) {
                            (Some(width), Some(height)) => format!("▣ image {width}×{height}"),
                            _ => "▣ image".into(),
                        },
                    )
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Parses a bridge `session/info` or `work/facts` reply.
pub(crate) fn session_info(result: &Value) -> SessionInfo {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let number = |value: &Value| value.as_u64();
    let current = &result["current"];
    let raw_usage = &result["tokenUsage"];
    let usage = (|| {
        Some(SessionUsage {
            uncached_input: number(&raw_usage["uncachedInputTokens"])?,
            cache_read: number(&raw_usage["cacheReadTokens"])?,
            cache_write: number(&raw_usage["cacheWriteTokens"])?,
            output: number(&raw_usage["outputTokens"])?,
        })
    })();
    let pressure = &result["contextPressure"];
    let breakdown = &result["contextBreakdown"];
    SessionInfo {
        title: text(&result["title"]),
        route: current["provider"].as_str().map(|provider| {
            format!(
                "{provider}/{}",
                current["model"].as_str().unwrap_or_default()
            )
        }),
        effort: text(&current["reasoningEffort"]),
        cwd: text(&result["workingDirectory"]),
        permission: text(&result["permissions"]["currentValue"]),
        context_window: number(&pressure["contextWindow"]).filter(|value| *value > 0),
        request_window: number(&result["requestWindow"]).filter(|value| *value > 0),
        model_window: number(&result["model"]["contextWindow"]).filter(|value| *value > 0),
        efforts: result["model"]["efforts"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|effort| {
                (
                    text(&effort["id"]).unwrap_or_default(),
                    text(&effort["name"]).unwrap_or_default(),
                    text(&effort["description"]).unwrap_or_default(),
                )
            })
            .collect(),
        default_effort: text(&result["model"]["defaultEffort"]),
        // The bridge omits `model` when the lookup fails; a
        // resolved model may legitimately advertise no efforts.
        model_resolved: !result["model"].is_null(),
        // Omitted means the profile doesn't provide this projection;
        // an explicit null is the tool's initial/turn-start value.
        todos: result.get("todos").and_then(|value| match value {
            Value::Null => Some(Vec::new()),
            _ => todo_snapshot(value),
        }),
        usage,
        projected: number(&pressure["projectedTokens"]),
        measured: number(&pressure["pressureTokens"]),
        system_tokens: number(&breakdown["systemTokens"]),
        tools_tokens: number(&breakdown["toolsTokens"]),
        message_tokens: number(&breakdown["messageTokens"]),
    }
}

/// Harness's recorded model selection for a session, before resume overwrites it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RouteSelection {
    pub(super) provider: String,
    pub(super) model: String,
    pub(super) effort: Option<String>,
}

impl RouteSelection {
    pub(super) fn route(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }
}

/// Parses bridge `session/route`'s `current` selection; `None` when the
/// session recorded no selection or the reply carries no usable route.
pub(super) fn session_route(result: &Value) -> Option<RouteSelection> {
    let current = result.get("current")?;
    if current.is_null() {
        return None;
    }
    let provider = current["provider"]
        .as_str()
        .filter(|value| !value.is_empty())?;
    let model = current["model"]
        .as_str()
        .filter(|value| !value.is_empty())?;
    let effort = current["reasoningEffort"]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    Some(RouteSelection {
        provider: provider.to_owned(),
        model: model.to_owned(),
        effort,
    })
}
