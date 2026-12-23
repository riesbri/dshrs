//! What a session event adds to a conversation. The attached session and a
//! subagent's conversation read the same events through this.

use crate::{
    sdk::{applied_diffs, content_text},
    transport::AppliedDiffs,
};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Reply(String),
    Reasoning(String),
    ToolCall {
        id: String,
        name: String,
        arguments: String,
    },
    ToolResult {
        id: String,
        output: String,
        error: bool,
        diffs: Option<AppliedDiffs>,
    },
}

/// The model output or tool activity an event records, in order.
pub fn entries(kind: &str, data: &Value) -> Vec<Entry> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    match kind {
        "assistant/message" => data["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| match block["type"].as_str() {
                Some("text") => Some(Entry::Reply(text(&block["text"]))),
                Some("reasoning") => Some(Entry::Reasoning(text(&block["text"]))),
                _ => None,
            })
            .collect(),
        "tool/call" => vec![Entry::ToolCall {
            id: text(&data["callId"]),
            name: text(&data["name"]),
            arguments: text(&data["arguments"]),
        }],
        "tool/result" => {
            let message = &data["message"];
            let output = content_text(&message["content"]);
            let mut error = message["isError"].as_bool().unwrap_or(false);
            let output = match data["error"]["name"].as_str() {
                Some(name) => {
                    error = true;
                    if output.is_empty() {
                        name.to_owned()
                    } else {
                        output
                    }
                }
                None => output,
            };
            // A failed call applied nothing, whatever its meta says.
            let diffs = if error {
                None
            } else {
                applied_diffs(&data["meta"])
            };
            vec![Entry::ToolResult {
                id: text(&message["toolCallId"]),
                output,
                error,
                diffs,
            }]
        }
        _ => Vec::new(),
    }
}

/// Why a turn ended, unless it simply completed.
pub fn turn_problem(reason: &Value) -> Option<String> {
    match reason["kind"].as_str().unwrap_or("completed") {
        "completed" => None,
        "error" => Some(format!(
            "Turn failed: {}",
            reason["error"]["message"]
                .as_str()
                .unwrap_or("unknown error")
        )),
        "max-tokens" => Some("Turn stopped at the output token limit.".into()),
        "aborted" if reason["reason"]["kind"] == "user" => Some("Interrupted.".into()),
        "aborted" => Some(format!(
            "Turn aborted ({}).",
            reason["reason"]["kind"].as_str().unwrap_or("unknown")
        )),
        "blocked" => Some("Turn blocked by Harness policy.".into()),
        "interrupted" => Some("Turn interrupted.".into()),
        other => Some(format!("Turn ended: {other}.")),
    }
}
