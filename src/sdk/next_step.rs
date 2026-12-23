//! Harness's next-step inbox (steers), rebuilt from durable splices.

use super::{SdkSession, content_text};
use crate::transport::Update;
use serde_json::Value;
use std::collections::VecDeque;

/// What Harness's next-step inbox currently holds, reconstructed from durable
/// `agent/inbox/spliced` events for the attached session.
///
/// Verified against the pinned Harness runtime (`@deepseek-ai/dsh-agent-loop`
/// 0.3.0-rc.4, `src/inbox.ts` and `src/agent.ts`; unchanged since 0.2.2-rc.5):
/// - Insertion (`ReactLoopInbox.append`/`prepend`/`splice`/`steer`): a durable
///   splice with `target: "next-step"`, `start`, optional `removedCount`,
///   `inserted: [UserMessage]` (each carrying `id`, `content`, `source.kind`)
///   and no `outcome`.
/// - Claim (`ReactLoopInbox.claim`, called at each step boundary): removes all
///   next-step entries through `mutate(..., discardRemoved=false)`, which
///   records `target: "next-step"`, `start: 0`, `removedCount: N`,
///   `inserted: []` and **no `outcome`**. The event carries no removed ids.
/// - Cancellation or replacement (`clear`, `remove`, `replace`, `splice`)
///   passes `discardRemoved=true`, so a removal carries `outcome: "canceled"`.
/// - At step start (`ReactLoopAgent.step`, only after a pre-step hook returns
///   `enter` and the step opens) Harness appends a durable `user/message` for
///   every message in `decision.messages` (except the runtime-context message
///   it de-duplicates), with the possibly rewritten identity/content. A
///   pre-step hook can rewrite `decision.messages` or return
///   `{kind: "reject"}`, in which case the turn closes with durable `turn/end`
///   reason `blocked` and no `user/message`. Rewriting the batch to empty at
///   the first step closes `completed` with no `user/message` either. The
///   claim splice therefore proves only that Harness removed the entry, never
///   that it entered the conversation.
///
/// Lifecycle: insertion reserves a pending entry; a claim moves it into
/// `claimed` (presented as claimed, without a transcript copy); only the
/// durable authoritative `user/message` confirms it. Exact identity is
/// preferred, while a hook that rewrites identity/content is correlated by
/// claimed-batch order. A claimed batch ends unconfirmed on a later step
/// event that follows the user-message admission point, a new claim, or
/// `turn/end` without a matching authoritative message. A partial history
/// window can leave unknown placeholders whose user entries cannot be named;
/// they are never guessed to be pending or confirmed.
#[derive(Default)]
pub(super) struct NextStep {
    /// Positional next-step inbox entries; `None` stands for an entry outside
    /// a partial history window, kept so later splice indices stay aligned.
    pub(super) entries: Vec<Option<NextStepEntry>>,
    pub(super) next_key: u64,
    /// User next-step entries removed by the current claim splice, in claim
    /// order, awaiting the durable authoritative `user/message`. Unknown slots
    /// from a partial history window stay in position so an ambiguous durable
    /// message cannot consume a later known steer by fallback.
    pub(super) claimed: VecDeque<ClaimedSlot>,
    /// A splice exceeded the bounded reconstruction or was malformed; pending
    /// presentation was cleared and next-step events are ignored until a
    /// session reset or history replay rebuilds the state.
    pub(super) sync_lost: bool,
    /// Positional next-turn ids reconstructed from durable splices, used only
    /// to tell an ordinary claimed prompt's durable `user/message` apart from
    /// a rewritten claimed next-step steer in the same step batch.
    pub(super) next_turn_ids: Vec<Option<String>>,
    pub(super) next_turn_claimed: VecDeque<String>,
}

#[derive(Clone)]
pub(super) struct NextStepEntry {
    pub(super) key: u64,
    pub(super) id: Option<String>,
    /// Only nonempty user messages are presented as pending steers; other
    /// entries still occupy positions so later splices stay aligned.
    pub(super) presented: bool,
}

pub(super) struct ClaimedSteer {
    pub(super) key: u64,
    pub(super) id: Option<String>,
}

pub(super) enum ClaimedSlot {
    Known(ClaimedSteer),
    Unknown,
}

/// Bound positional reconstruction and all tracked next-step state against
/// malformed coordinates or repeated inserts that would otherwise grow without
/// bound.
pub(super) const MAX_NEXT_STEP_SLOTS: usize = 4096;

/// Honest reason strings carried to presentation when a claimed steer never
/// gets an authoritative durable `user/message`.
pub(super) const STEER_REJECTED_REASON: &str = "Harness rejected the steer";

pub(super) const STEER_UNCONFIRMED_REASON: &str = "Harness did not confirm the steered message";

impl NextStep {
    /// Drops entries and correlation state for a session switch or replay,
    /// keeping `next_key` monotonic so a late old update cannot alias a new row.
    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.claimed.clear();
        self.sync_lost = false;
        self.next_turn_ids.clear();
        self.next_turn_claimed.clear();
    }

    /// Tracks next-turn ids so a durable prompt message is not mistaken for a
    /// hook-rewritten claimed steer. Bounded like the positional inbox and
    /// best-effort: malformed tracking events only clear this auxiliary map.
    pub(super) fn track_next_turn_splice(&mut self, data: &Value) {
        let Some(start) = data
            .get("start")
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
        else {
            self.next_turn_ids.clear();
            return;
        };
        let removed = match data.get("removedCount") {
            None | Some(Value::Null) => 0,
            Some(value) => match value.as_u64().and_then(|value| usize::try_from(value).ok()) {
                Some(removed) => removed,
                None => {
                    self.next_turn_ids.clear();
                    return;
                }
            },
        };
        let Some(inserted) = data.get("inserted").and_then(Value::as_array) else {
            self.next_turn_ids.clear();
            return;
        };
        let Some(required) = start.checked_add(removed) else {
            self.next_turn_ids.clear();
            return;
        };
        let effective_len = self.next_turn_ids.len().max(required);
        let Some(new_len) = effective_len
            .checked_sub(removed)
            .and_then(|len| len.checked_add(inserted.len()))
        else {
            self.next_turn_ids.clear();
            return;
        };
        if start > MAX_NEXT_STEP_SLOTS
            || required > MAX_NEXT_STEP_SLOTS
            || inserted.len() > MAX_NEXT_STEP_SLOTS
            || new_len > MAX_NEXT_STEP_SLOTS
        {
            self.next_turn_ids.clear();
            return;
        }
        if self.next_turn_ids.len() < required {
            self.next_turn_ids.resize(required, None);
        }
        let removed_entries: Vec<Option<String>> =
            self.next_turn_ids.drain(start..start + removed).collect();
        let canceled = data.get("outcome").and_then(Value::as_str) == Some("canceled");
        if !canceled && removed > 0 {
            for id in removed_entries.into_iter().flatten() {
                if self.next_turn_claimed.len() == 256 {
                    self.next_turn_claimed.pop_front();
                }
                self.next_turn_claimed.push_back(id);
            }
        }
        let insert_at = start.min(self.next_turn_ids.len());
        let entries: Vec<Option<String>> = inserted
            .iter()
            .map(|entry| {
                (entry["source"]["kind"] == "user")
                    .then(|| {
                        entry["id"]
                            .as_str()
                            .filter(|id| !id.is_empty())
                            .map(str::to_owned)
                    })
                    .flatten()
            })
            .collect();
        self.next_turn_ids.splice(insert_at..insert_at, entries);
    }

    /// Removes a claimed next-turn id when its durable prompt message arrives.
    pub(super) fn take_next_turn_claimed(&mut self, id: &str) -> bool {
        let Some(index) = self
            .next_turn_claimed
            .iter()
            .position(|claimed| claimed == id)
        else {
            return false;
        };
        self.next_turn_claimed.remove(index);
        true
    }

    fn next_key(&mut self) -> u64 {
        self.next_key = self.next_key.wrapping_add(1);
        self.next_key
    }

    /// Enter desynchronized state once: clear all bounded state so stale
    /// claims cannot arrive later, and refuse further next-step events until
    /// [`Self::clear`] rebuilds from a session reset or history replay.
    fn lose_sync(&mut self, updates: &mut Vec<Update>, reason: &str) {
        self.entries.clear();
        self.claimed.clear();
        if !self.sync_lost {
            self.sync_lost = true;
            updates.push(Update::SteerSyncLost(reason.to_owned()));
        }
    }

    /// Resolves the open claim batch as unconfirmed; each presented entry
    /// becomes a terminal update so presentation removes its row and never
    /// publishes the unverified submitted text to the transcript.
    pub(super) fn finalize_claimed(&mut self, reason: &str, updates: &mut Vec<Update>) {
        for slot in self.claimed.drain(..) {
            if let ClaimedSlot::Known(entry) = slot {
                updates.push(Update::SteerUnconfirmed {
                    key: entry.key,
                    reason: reason.to_owned(),
                });
            }
        }
    }

    /// Consumes one claimed entry for an authoritative user message: an exact
    /// id match wins, else claimed-batch order pairs a rewritten identity or
    /// content. Returns the entry and emits confirmation with the
    /// authoritative text, never the originally inserted text.
    pub(super) fn confirm_claimed(
        &mut self,
        id: Option<&str>,
        display: &str,
        updates: &mut Vec<Update>,
    ) -> bool {
        // Exact durable identity always wins, even beside unknown slots.
        if let Some(id) = id
            && let Some(index) = self.claimed.iter().position(
                |slot| matches!(slot, ClaimedSlot::Known(entry) if entry.id.as_deref() == Some(id)),
            )
        {
            let Some(ClaimedSlot::Known(entry)) = self.claimed.remove(index) else {
                return false;
            };
            updates.push(Update::SteerConfirmed {
                key: entry.key,
                text: display.to_owned(),
            });
            return true;
        }
        // An unmatched durable message when any unknown positional slot exists
        // is ambiguous: consume the unknown slot instead of guessing that it
        // belongs to the next known steer. Exact ids can still confirm known
        // entries later.
        if let Some(index) = self
            .claimed
            .iter()
            .position(|slot| matches!(slot, ClaimedSlot::Unknown))
        {
            self.claimed.remove(index);
            return false;
        }
        // With a fully known claimed batch, an unmatched message is a hook
        // rewrite correlated by claimed-batch order.
        let Some(ClaimedSlot::Known(entry)) = self.claimed.pop_front() else {
            return false;
        };
        updates.push(Update::SteerConfirmed {
            key: entry.key,
            text: display.to_owned(),
        });
        true
    }

    /// Confirms a pending entry directly when its durable `user/message`
    /// arrived after a missed/out-of-window claim splice, keeping the
    /// positional reconstruction aligned by removing the entry.
    pub(super) fn confirm_pending_by_id(&mut self, id: &str) -> Option<u64> {
        let index = self.entries.iter().position(|entry| {
            entry
                .as_ref()
                .is_some_and(|entry| entry.presented && entry.id.as_deref() == Some(id))
        })?;
        self.entries.remove(index).map(|entry| entry.key)
    }
}

impl SdkSession {
    /// Replays one `agent/inbox/spliced` targeting `next-step` through the
    /// positional inbox reconstruction and returns the presentation updates it
    /// implies. All splice bounds and the resulting length are validated
    /// before mutation; overflow or malformed coordinates clear the state and
    /// emit a single [`Update::SteerSyncLost`] instead of retaining stale rows.
    pub(super) fn next_step_splice(&mut self, data: &Value) -> Vec<Update> {
        let mut updates = Vec::new();
        if self.steers.sync_lost {
            return updates;
        }
        let Some(start) = data
            .get("start")
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
        else {
            self.steers
                .lose_sync(&mut updates, "The next-step inbox sent an invalid position");
            return updates;
        };
        let removed = match data.get("removedCount") {
            None | Some(Value::Null) => 0,
            Some(value) => match value.as_u64().and_then(|value| usize::try_from(value).ok()) {
                Some(removed) => removed,
                None => {
                    self.steers.lose_sync(
                        &mut updates,
                        "The next-step inbox sent an invalid removal count",
                    );
                    return updates;
                }
            },
        };
        let Some(inserted) = data.get("inserted").and_then(Value::as_array) else {
            self.steers.lose_sync(
                &mut updates,
                "The next-step inbox sent an invalid insertion list",
            );
            return updates;
        };
        let has_outcome = data.get("outcome").is_some_and(|value| !value.is_null());
        let canceled = data.get("outcome").and_then(Value::as_str) == Some("canceled");
        if has_outcome && !canceled {
            self.steers
                .lose_sync(&mut updates, "The next-step inbox sent an unknown outcome");
            return updates;
        }
        // A claim removes the whole list through `mutate(..., false)`, which
        // omits `outcome` entirely and carries an empty `inserted`; cancellations
        // always carry `canceled`.
        let claim = !has_outcome && removed > 0 && inserted.is_empty();
        let Some(required) = start.checked_add(removed) else {
            self.steers
                .lose_sync(&mut updates, "The next-step inbox position overflowed");
            return updates;
        };
        if start > MAX_NEXT_STEP_SLOTS
            || required > MAX_NEXT_STEP_SLOTS
            || inserted.len() > MAX_NEXT_STEP_SLOTS
        {
            self.steers.lose_sync(
                &mut updates,
                "The next-step inbox exceeded the tracked bound",
            );
            return updates;
        }
        // A partial history window can start after earlier insertions or
        // removals: unknown slots keep later splice positions aligned. Validate
        // the resulting collection length before resizing or mutating so
        // repeated valid-sized prepends cannot grow past the bound.
        let effective_len = self.steers.entries.len().max(required);
        let Some(new_len) = effective_len
            .checked_sub(removed)
            .and_then(|len| len.checked_add(inserted.len()))
        else {
            self.steers
                .lose_sync(&mut updates, "The next-step inbox length overflowed");
            return updates;
        };
        if new_len > MAX_NEXT_STEP_SLOTS {
            self.steers.lose_sync(
                &mut updates,
                "The next-step inbox exceeded the tracked bound",
            );
            return updates;
        }
        if claim {
            // A newer step boundary means the previous claimed batch can no
            // longer receive its authoritative durable user/message.
            self.steers
                .finalize_claimed(STEER_UNCONFIRMED_REASON, &mut updates);
        }
        if self.steers.entries.len() < required {
            self.steers.entries.resize(required, None);
        }
        let removed_entries: Vec<Option<NextStepEntry>> =
            self.steers.entries.drain(start..start + removed).collect();
        let insert_at = start.min(self.steers.entries.len());
        // The next surviving presented user entry anchors the inserted batch
        // in Harness next-step order (prepends/middle inserts included).
        let before = self.steers.entries[insert_at..]
            .iter()
            .flatten()
            .find(|entry| entry.presented)
            .map(|entry| entry.key);
        for entry in removed_entries {
            let Some(entry) = entry else {
                if claim {
                    self.steers.claimed.push_back(ClaimedSlot::Unknown);
                }
                continue;
            };
            if !entry.presented {
                continue;
            }
            if claim {
                updates.push(Update::SteerClaimed { key: entry.key });
                self.steers
                    .claimed
                    .push_back(ClaimedSlot::Known(ClaimedSteer {
                        key: entry.key,
                        id: entry.id,
                    }));
            } else {
                updates.push(Update::SteerCanceled { key: entry.key });
            }
        }
        let mut entries = Vec::with_capacity(inserted.len());
        for entry in inserted {
            let user = entry["source"]["kind"] == "user";
            let text = content_text(&entry["content"]);
            let id = entry["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            let key = self.steers.next_key();
            let presented = user && !text.trim().is_empty();
            if presented {
                updates.push(Update::SteerInserted {
                    key,
                    id: id.clone(),
                    text,
                    before,
                });
            }
            entries.push(Some(NextStepEntry { key, id, presented }));
        }
        self.steers.entries.splice(insert_at..insert_at, entries);
        updates
    }
}
