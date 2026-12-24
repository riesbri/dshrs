//! What a session event adds to a conversation. The attached session and a
//! subagent's conversation read the same events through this.

use crate::{
    sdk::{applied_diffs, content_text},
    transport::{AppliedDiffs, Thought},
};
use serde_json::Value;
use std::{collections::HashMap, time::Duration};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Reply(String),
    Reasoning(Thought),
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
        "assistant/message" => {
            let blocks = data["message"]["content"].as_array();
            let blocks = || blocks.into_iter().flatten();
            let thoughts = blocks().filter(|block| block["type"] == "reasoning");
            let mut times = thinking_times(&data["stream"], thoughts.count()).into_iter();
            blocks()
                .filter_map(|block| match block["type"].as_str() {
                    Some("text") => Some(Entry::Reply(text(&block["text"]))),
                    Some("reasoning") => Some(Entry::Reasoning(Thought {
                        text: text(&block["text"]),
                        elapsed: times.next(),
                    })),
                    _ => None,
                })
                .collect()
        }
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

/// How long each of a message's `count` thoughts took, from the timed stream
/// Harness records with it. Empty unless the stream has exactly that many.
fn thinking_times(stream: &Value, count: usize) -> Vec<Duration> {
    // First and last time by block, in the order the blocks started.
    let mut spans: Vec<(u64, u64, u64)> = Vec::new();
    for record in stream.as_array().into_iter().flatten() {
        if record["type"] != "reasoning-chunks" {
            continue;
        }
        let (Some(index), Some(start)) = (record["index"].as_u64(), record["time0"].as_u64())
        else {
            return Vec::new();
        };
        let gaps = record["dt"].as_array().into_iter().flatten();
        let end = gaps
            .filter_map(Value::as_u64)
            .fold(start, u64::saturating_add);
        match spans.iter_mut().find(|(block, ..)| *block == index) {
            Some((_, _, last)) => *last = end,
            None => spans.push((index, start, end)),
        }
    }
    if spans.len() != count {
        return Vec::new();
    }
    spans
        .into_iter()
        .map(|(_, start, end)| Duration::from_millis(end.saturating_sub(start)))
        .collect()
}

/// Times tool calls by the times Harness records on its events.
#[derive(Default)]
pub struct CallTimes {
    /// When each unfinished call of the turn started, later by the time it
    /// waited for approvals.
    started: HashMap<String, u64>,
    /// The call each open approval is for, and when it was asked. The type
    /// lets an approval name no call, but whatever asks in the pinned Harness
    /// names one; a wait without one would count as running.
    asked: HashMap<String, (String, u64)>,
}

impl CallTimes {
    /// Takes the session's next event. When it is a call's result, returns
    /// the call and how long it ran.
    pub fn event(&mut self, event: &Value) -> Option<(String, Duration)> {
        let data = &event["data"];
        let time = event["time"].as_u64()?;
        let text = |value: &Value| value.as_str().map(str::to_owned);
        match event["type"].as_str()? {
            "turn/start" => *self = Self::default(),
            "tool/call" => {
                self.started.insert(text(&data["callId"])?, time);
            }
            "approval/asked" => {
                self.asked
                    .insert(text(&data["id"])?, (text(&data["callId"])?, time));
            }
            "approval/decided" => {
                let (call, asked) = self.asked.remove(data["id"].as_str()?)?;
                if let Some(started) = self.started.get_mut(&call) {
                    *started = started.saturating_add(time.saturating_sub(asked));
                }
            }
            "tool/result" => {
                let id = data["message"]["toolCallId"].as_str()?;
                let (id, started) = self.started.remove_entry(id)?;
                return Some((id, Duration::from_millis(time.saturating_sub(started))));
            }
            _ => {}
        }
        None
    }
}

/// How a turn the user stopped ended.
pub const INTERRUPTED: &str = "Interrupted.";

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
        "aborted" if reason["reason"]["kind"] == "user" => Some(INTERRUPTED.into()),
        "aborted" => Some(format!(
            "Turn aborted ({}).",
            reason["reason"]["kind"].as_str().unwrap_or("unknown")
        )),
        "blocked" => Some("Turn blocked by Harness policy.".into()),
        "interrupted" => Some("Turn interrupted.".into()),
        other => Some(format!("Turn ended: {other}.")),
    }
}
