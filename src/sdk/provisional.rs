//! Which provisional stream the frontend is showing, and when it is retired.

use crate::transport::Stream;
use serde_json::Value;

/// Reconcile the attached session's provisional stream without ordering the
/// socket against stdout. The App sees only accepted presentation updates.
#[derive(Default)]
pub(super) struct Provisional {
    pub(super) active: Option<Attempt>,
    /// The attempt last retired by a durable event, and that event's
    /// sequence: a committed `end` arriving after the SDK event can still
    /// attribute the preview, but only if it names that same commit.
    pub(super) retired: Option<(String, u64)>,
    pub(super) retired_through: Option<u64>,
    // Failed replay has no bridge FIFO cut. A fresh durable turn start
    // supplies a safe floor even when reopening the same session ID.
    pub(super) awaiting_turn: bool,
}

pub(super) struct Attempt {
    pub(super) id: String,
    pub(super) start_offset: u64,
    pub(super) ended: bool,
}

impl Provisional {
    pub(super) fn frame(&mut self, params: &Value) -> Option<Stream> {
        if self.awaiting_turn {
            return None;
        }
        let kind = params["kind"].as_str()?;
        let id = params["attemptId"].as_str().filter(|id| !id.is_empty())?;
        if kind == "start" {
            let start_offset = params["startOffset"].as_u64()?;
            if self.retired_through.is_some_and(|seq| seq >= start_offset)
                || self
                    .active
                    .as_ref()
                    .is_some_and(|a| a.id == id || a.start_offset > start_offset)
            {
                return None;
            }
            self.active = Some(Attempt {
                id: id.into(),
                start_offset,
                ended: false,
            });
            return Some(Stream::Start);
        }
        if kind == "end"
            && self.active.as_ref().is_none_or(|a| a.id != id)
            && let Some((retired, seq)) = self.retired.take()
        {
            // The SDK event retired this attempt first. Attribute it only
            // if the bridge confirms that same event was its commit.
            return (retired == id
                && params["outcome"]["kind"].as_str() == Some("committed")
                && params["outcome"]["eventType"].as_str() == Some("assistant/message")
                && params["outcome"]["seq"].as_u64() == Some(seq))
            .then_some(Stream::Owned(seq));
        }
        let active = self.active.as_mut().filter(|a| a.id == id && !a.ended)?;
        match kind {
            "text" => params["text"]
                .as_str()
                .map(|text| Stream::Text(text.into())),
            "reasoning" => params["text"]
                .as_str()
                .map(|text| Stream::Reasoning(text.into())),
            "tool" => Some(Stream::Tool {
                index: params["index"].as_u64()?,
                name: params["name"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned),
                bytes: params["bytes"].as_u64()?,
            }),
            "end" => match params["outcome"]["kind"].as_str()? {
                "abandoned" => self.clear(),
                "committed"
                    if matches!(
                        params["outcome"]["eventType"].as_str(),
                        Some("assistant/message" | "assistant/attempt")
                    ) && params["outcome"]["seq"].as_u64()? >= active.start_offset =>
                {
                    // Stop accepting deltas, but leave the preview on screen
                    // until the authoritative SDK event replaces it.
                    active.ended = true;
                    let seq = params["outcome"]["seq"].as_u64()?;
                    (params["outcome"]["eventType"].as_str() == Some("assistant/message"))
                        .then_some(Stream::Owned(seq))
                }
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn event(&mut self, seq: u64, kind: &str) -> Option<Stream> {
        let attachment_floor = kind == "turn/start" && std::mem::take(&mut self.awaiting_turn);
        if attachment_floor
            || matches!(kind, "assistant/message" | "assistant/attempt" | "turn/end")
        {
            self.retired_through = Some(self.retired_through.map_or(seq, |last| last.max(seq)));
            // Session.seq at Start was the next append offset: equality is
            // already terminal, whereas an older event cannot clear a successor.
            if self.active.as_ref().is_some_and(|a| seq >= a.start_offset) {
                // Retired, not attributed: this event may be the attempt's
                // own commit or a later one that supersedes it.
                let attempt = self.active.as_ref().map(|a| (a.id.clone(), a.ended));
                if let Some((id, false)) = attempt {
                    self.retired = Some((id, seq));
                }
                return self.clear();
            }
        }
        None
    }

    pub(super) fn clear(&mut self) -> Option<Stream> {
        self.active.take().map(|_| Stream::Clear)
    }
}
