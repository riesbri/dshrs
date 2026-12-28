//! One subagent's conversation as the bridge reports it.

use super::model::{OtherSubagent, SubagentItem, WorkflowMember};
use crate::{
    conversation::{self, Entry},
    transport::Stream,
};
use serde_json::Value;

/// One committed step of the conversation.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// What the subagent was told, by its parent or a user.
    Prompt {
        id: Option<String>,
        /// The agent that wrote it; none for the user.
        from: Option<String>,
        text: String,
    },
    TurnStarted,
    TurnEnded(Option<String>),
    /// The unfinished output became (or was replaced by) what follows.
    Committed,
    Entry(Entry),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ConversationUpdate {
    /// The conversation so far. Later updates continue exactly from here.
    Opened {
        steps: Vec<Step>,
        /// Older messages were left out.
        truncated: bool,
        /// It began as a copy of its parent's conversation, which is left out.
        inherited: bool,
        running: bool,
        /// The model it runs on, with its effort.
        model: Option<String>,
        /// Reasoning and text of the step in progress.
        unfinished: Option<(String, String)>,
    },
    Steps(Vec<Step>),
    Stream(Stream),
    Failed(String),
}

impl ConversationUpdate {
    pub(super) fn parse(method: &str, params: &Value) -> Option<Self> {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        match method {
            "work/conversation" => Some(Self::Opened {
                steps: params["events"]
                    .as_array()?
                    .iter()
                    .flat_map(steps)
                    .collect(),
                truncated: params["truncated"] == true,
                inherited: params["inherited"] == true,
                running: params["running"] == true,
                model: super::model::parse_route(&params["route"]).map(|route| route.described()),
                unfinished: params["unfinished"]
                    .as_object()
                    .map(|step| (text(&step["reasoning"]), text(&step["text"]))),
            }),
            "work/conversation-event" => Some(Self::Steps(steps(&params["event"]))),
            "work/conversation-stream" => Some(Self::Stream(match params["kind"].as_str()? {
                "start" => Stream::Start,
                "text" => Stream::Text(text(&params["text"])),
                "reasoning" => Stream::Reasoning(text(&params["text"])),
                "tool" => Stream::Tool {
                    index: params["index"].as_u64()?,
                    name: params["name"].as_str().map(str::to_owned),
                    bytes: params["bytes"].as_u64()?,
                },
                // A committed step is retired by its event, which may come later.
                "end" if params["outcome"]["kind"] != "committed" => Stream::Clear,
                _ => return None,
            })),
            _ => None,
        }
    }
}

fn steps(event: &Value) -> Vec<Step> {
    let kind = event["type"].as_str().unwrap_or_default();
    let data = &event["data"];
    match kind {
        "user/message" => vec![Step::Prompt {
            id: data["id"].as_str().map(str::to_owned),
            from: data["from"].as_str().map(str::to_owned),
            text: crate::sdk::content_text(&data["content"]),
        }],
        "turn/start" => vec![Step::TurnStarted],
        "turn/end" => vec![Step::TurnEnded(conversation::turn_problem(&data["reason"]))],
        "assistant/attempt" => vec![Step::Committed],
        "assistant/message" => std::iter::once(Step::Committed)
            .chain(
                conversation::entries(kind, data)
                    .into_iter()
                    .map(Step::Entry),
            )
            .collect(),
        _ => conversation::entries(kind, data)
            .into_iter()
            .map(Step::Entry)
            .collect(),
    }
}

/// Which subagent a conversation belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// Its durable session id: later runs continue the same conversation.
    pub child_id: String,
    pub name: String,
}

impl Target {
    pub fn run(item: &SubagentItem) -> Self {
        Self {
            child_id: item.id.clone(),
            name: item.name().to_owned(),
        }
    }

    pub fn member(member: &WorkflowMember) -> Self {
        Self {
            child_id: member.child_id.clone(),
            name: member.label.clone(),
        }
    }

    pub fn other(other: &OtherSubagent) -> Self {
        Self {
            child_id: other.id.clone(),
            name: other.name().to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Reading,
    Running,
    Idle,
    Failed(String),
}
