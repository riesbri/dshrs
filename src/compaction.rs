//! Correlates Harness compaction lifecycle events for the attached session.
//!
//! Harness brackets every summarizing attempt with `compaction/start` and one
//! `compaction/end` carrying the same `compactionId` and turn owner
//! (`packages/compaction/compaction/src/types.ts` at the pinned release). A
//! successful attempt records `compaction/summary` (and its surface
//! replacement) before an error-free end; an unsuccessful one ends with an
//! `error`. A manual `/compact` attempt names its `sourceCommandId`, and the
//! command's own result reports that attempt in Harness's words.
//!
//! The tracker turns those events into at most one end per opened attempt.
//! Unmatched, duplicate, late and mismatched ends are dropped, replay never
//! opens a live attempt, and nothing becomes success without a recorded
//! summary.

use crate::transport::{Compaction, CompactionOutcome};
use serde_json::Value;
use std::collections::VecDeque;

/// A failure detail longer than this is cut; the full chain stays in the log.
const DETAIL_LIMIT: usize = 160;
/// Own command replies remembered to recognize an end that arrives after them.
const REMEMBERED_REPLIES: usize = 8;

struct Open {
    id: String,
    turn: Option<u64>,
    command: Option<String>,
    summarized: bool,
    /// Opened by a live event, so the frontend shows it as in progress.
    live: bool,
}

#[derive(Default)]
pub struct Tracker {
    open: Option<Open>,
    /// An end held for this client's own `/compact` reply, by command id. The
    /// reply reports the outcome; a different reply releases the end instead.
    held: Option<(String, Compaction)>,
    /// Command ids whose reply this client already showed.
    replied: VecDeque<String>,
}

fn nonempty(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

/// The first non-empty line of Harness's error chain, bounded.
fn concise(error: &Value) -> String {
    let text = match error {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    // One pass over chars, never bytes: a multi-byte character is either kept
    // whole or dropped, and the ellipsis replaces the last kept one.
    let mut chars = line.chars();
    let mut cut: String = chars.by_ref().take(DETAIL_LIMIT).collect();
    if chars.next().is_some() {
        cut.pop();
        cut.push('…');
    }
    cut
}

impl Tracker {
    /// Forgets everything; the next session starts with no open attempt.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Translates one session event. `own_command` is true while this client
    /// awaits the reply to a native command it submitted.
    pub fn event(
        &mut self,
        kind: &str,
        data: &Value,
        replaying: bool,
        own_command: bool,
    ) -> Vec<Compaction> {
        let mut facts = Vec::new();
        match kind {
            "compaction/start" => {
                let Some(id) = nonempty(&data["compactionId"]) else {
                    return facts;
                };
                // compaction-basic mints a fresh `randomUUID()` per attempt and
                // appends exactly one start for it (`region.ts` at the pinned
                // release), so a repeated id is the same attempt delivered
                // twice, never a new one. Its first start owns the turn; an end
                // must still match that turn.
                if self.open.as_ref().is_some_and(|open| open.id == id) {
                    return facts;
                }
                // One attempt holds the lock at a time: a newer start means the
                // previous one can no longer be running, whatever its outcome.
                if let Some(stale) = self.open.take()
                    && stale.live
                {
                    facts.push(Compaction::Ended {
                        id: stale.id,
                        outcome: CompactionOutcome::Abandoned,
                    });
                }
                let turn = data["turn"].as_u64();
                self.open = Some(Open {
                    id: id.clone(),
                    turn,
                    command: nonempty(&data["sourceCommandId"]),
                    summarized: false,
                    live: !replaying,
                });
                if !replaying {
                    facts.push(Compaction::Started { id, turn });
                }
            }
            "compaction/summary" => {
                if let Some(open) = &mut self.open
                    && data["compactionId"].as_str() == Some(open.id.as_str())
                {
                    open.summarized = true;
                }
            }
            "compaction/end" => {
                let matches = self.open.as_ref().is_some_and(|open| {
                    data["compactionId"].as_str() == Some(open.id.as_str())
                        && data["turn"].as_u64() == open.turn
                });
                if !matches {
                    return facts;
                }
                let open = self.open.take().expect("matched open attempt");
                let outcome = match data.get("error").filter(|error| !error.is_null()) {
                    Some(error) => CompactionOutcome::Failed(concise(error)),
                    None if open.summarized => CompactionOutcome::Succeeded,
                    None => CompactionOutcome::Unconfirmed,
                };
                let command = open.command.or_else(|| nonempty(&data["sourceCommandId"]));
                let outcome = match command {
                    // A replayed `command/done` follows and reports the attempt.
                    Some(_) if replaying => CompactionOutcome::Reported,
                    Some(command) if self.replied.contains(&command) => CompactionOutcome::Reported,
                    Some(command) if own_command => {
                        let fact = Compaction::Ended {
                            id: open.id.clone(),
                            outcome,
                        };
                        // Only one native command is in flight, so a second
                        // held end means the first one's reply never named it.
                        // Show the displaced end rather than lose it.
                        if let Some((_, displaced)) = self.held.replace((command, fact)) {
                            facts.push(displaced);
                        }
                        CompactionOutcome::Reported
                    }
                    _ => outcome,
                };
                facts.push(Compaction::Ended {
                    id: open.id,
                    outcome,
                });
            }
            // An automatic attempt is strictly enclosed by its turn.
            "turn/end" => {
                if let Some(open) = self.open.take_if(|open| open.turn.is_some())
                    && open.live
                {
                    facts.push(Compaction::Ended {
                        id: open.id,
                        outcome: CompactionOutcome::Abandoned,
                    });
                }
            }
            _ => {}
        }
        facts
    }

    /// This client's native command settled. `command` is the reply's command
    /// id; `None` when the reply carried no command execution.
    ///
    /// A repeated reply for an already shown command changes nothing: it
    /// neither releases a held end nor reports one twice.
    ///
    /// Returns a held end that this reply does not report.
    pub fn command_reply(&mut self, command: Option<&str>) -> Option<Compaction> {
        if let Some(command) = command {
            if self.replied.iter().any(|seen| seen == command) {
                return None;
            }
            if self.replied.len() == REMEMBERED_REPLIES {
                self.replied.pop_front();
            }
            self.replied.push_back(command.to_owned());
        }
        let (held, fact) = self.held.take()?;
        (Some(held.as_str()) != command).then_some(fact)
    }
}

#[cfg(test)]
mod tests;
