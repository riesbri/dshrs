//! Model output that is still streaming, before Harness commits it.

use crate::{
    display::{safe_text, safe_text_owned},
    transport::Stream,
};

/// Model output streaming in before Harness commits it.
#[derive(Default)]
pub struct Live {
    pub text: String,
    pub reasoning: String,
    /// The latest tool call whose arguments stream: sizes only.
    pub tool: Option<LiveTool>,
    /// The kind of the latest delta: the working verb follows it.
    pub latest: Option<LiveKind>,
}

/// What kind of provisional output arrived last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveKind {
    Text,
    Reasoning,
    Tool,
}

/// A tool call the model is still writing (`Stream::Tool`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveTool {
    pub index: u64,
    pub name: Option<String>,
    pub bytes: u64,
}

impl LiveTool {
    /// `Write`, or `tool call` before the name is known.
    pub fn label(&self) -> String {
        self.name
            .as_deref()
            .map(crate::transcript::display_name)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "tool call".into())
    }

    /// `Preparing Write… · 12.0 KB`, or without a size before any bytes:
    /// the active run's hint, or the provisional row before a run exists.
    pub fn status(&self) -> String {
        if self.bytes == 0 {
            format!("Preparing {}…", self.label())
        } else {
            format!(
                "Preparing {}… · {}",
                self.label(),
                crate::attachments::size(self.bytes)
            )
        }
    }
}

impl Live {
    /// Adds one delta. The other [`Stream`] kinds start, end or attribute an
    /// attempt, which belongs to whoever holds this.
    pub fn push(&mut self, delta: Stream) {
        match delta {
            Stream::Text(text) => {
                let text = safe_text_owned(text);
                if !text.is_empty() {
                    self.latest = Some(LiveKind::Text);
                }
                self.text.push_str(&text);
            }
            Stream::Reasoning(text) => {
                let text = safe_text_owned(text);
                if !text.is_empty() {
                    self.latest = Some(LiveKind::Reasoning);
                }
                self.reasoning.push_str(&text);
            }
            // A later call supersedes an earlier one; a delayed frame for an
            // earlier call never brings it back.
            Stream::Tool { index, name, bytes }
                if self.tool.as_ref().is_none_or(|tool| index >= tool.index) =>
            {
                let name = name.map(|name| safe_text(&name));
                let known = self.tool.as_ref().filter(|tool| tool.index == index);
                // Order by arrival: after newer text or reasoning, a frame
                // that reports nothing new about the call (a resend, or a
                // coalesced size that was already shown) does not make
                // the call the latest output again.
                let advanced = known
                    .is_none_or(|tool| bytes > tool.bytes || (name.is_some() && name != tool.name));
                let name = name.or_else(|| known.and_then(|tool| tool.name.clone()));
                if advanced || self.latest == Some(LiveKind::Tool) {
                    self.latest = Some(LiveKind::Tool);
                }
                self.tool = Some(LiveTool { index, name, bytes });
            }
            _ => {}
        }
    }
}
