//! Transient steering presentation state.
//!
//! Harness owns the next-step inbox, claims and durable `user/message`
//! chronology. The SDK translator reconstructs Harness's positional inbox from
//! `agent/inbox/spliced` events and emits typed lifecycle updates
//! ([`crate::transport::Update`]). This module owns only the transient
//! frontend projection between those updates and `App`/`View`; it is not a
//! second inbox and never decides what Harness delivers.
//!
//! Invariants made explicit here and tested in this module and `app`/`view`:
//!
//! - **Authoritative consumption only.** A pending row becomes one transcript
//!   copy only when Harness's durable `user/message` confirms it. Admission
//!   receipts, claims, replies, timers and turn/stream ends never confirm; a
//!   rewritten hook message publishes its authoritative content once.
//! - **Replay generation scope (P1).** Retired identities guard against
//!   duplicate live events within a presentation generation, but history
//!   reconstruction starts a new generation so previously processed durable
//!   identities can be replayed repeatedly. Retirements from older
//!   generations never block replay and still reject stale live stragglers.
//! - **Draft recovery is lossless (P2/P5).** The composer is the priority. An
//!   empty composer receives the exact hidden [`Composer`] (cursor and
//!   collapsed-paste metadata intact). Newer edits are kept verbatim and their
//!   cursor/collapsed metadata follows them when a recovered draft is placed
//!   before them. A batch restores in forward (original) order, not reversed.
//!   When combining would exceed the composer limit, the existing composer is
//!   untouched and the recovered draft is reported as a bounded fallback
//!   (the caller stores it in prompt history for recall); neither text is
//!   dropped.
//! - **Explicit desynchronization (P4).** After next-step tracking loses
//!   synchronization nothing is admitted or presented as a steer until a real
//!   reset/replay (history start, session reset, disconnect/reconnect) clears
//!   the status. Steering never silently falls back to queue semantics.
//! - **No unexpected viewport movement (P6).** This module never asks the
//!   viewport to follow the tail; receipt uncertainty for a steer restores its
//!   draft/state without repositioning a reader.
//! - **Stable selection geometry (P7).** While a selection is active, its
//!   pending-row reservation is a frozen snapshot taken when the selection
//!   began (including zero while reading history). Pending arrivals or
//!   removals during the selection never change the reserved row count, so
//!   the transcript does not shift under the pointer.
//! - **Ordered presentation.** Pending rows follow Harness next-step order
//!   (`before` anchors); repeated identical text keeps separate rows; local
//!   unkeyed submissions stay after keyed rows until their insertion arrives.

use crate::composer::Composer;

/// A steering message waiting to be admitted or consumed by Harness.
///
/// Presentation only: Harness's next-step inbox and durable `user/message`
/// remain authoritative. The entry is created when Enter dispatches a steer,
/// carries Harness's message id and next-step ordering once its durable
/// insertion splice arrives, becomes claimed when a claim splice removes it,
/// and leaves this list only on its authoritative confirmation (with the
/// confirmed content moved into the transcript), cancellation, or honest
/// unconfirmed/rejected branch.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingSteer {
    /// Stable presentation identity within this frontend session.
    pub uid: u64,
    /// The transport's transient next-step entry key once insertion is seen.
    pub key: Option<u64>,
    /// Harness's durable message id once the insertion event names one.
    pub id: Option<String>,
    /// The exact text sent to (or inserted by) Harness. The transcript copy
    /// uses the authoritative confirmation content instead of this text.
    pub text: String,
    pub state: PendingSteerState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingSteerState {
    /// Enter was accepted locally and sent to the bridge; neither the bridge
    /// receipt nor a durable insertion event has arrived.
    Submitting,
    /// Harness admitted the steer (through either the bridge receipt or its
    /// durable insertion splice) but has not claimed it for a step.
    Pending,
    /// Harness removed the next-step entry for a step. It is not consumed
    /// yet: only the durable authoritative `user/message` confirms it, while a
    /// pre-step rejection or rewritten-away batch ends unconfirmed.
    Claimed,
}

/// Pending steering rows shown at once, between transcript and activity.
pub const MAX_PENDING_ROWS: usize = 3;
/// Bound on remembered retired identities. Old generations are kept only to
/// reject stale live updates; memory stays bounded across long sessions.
const MAX_RETIRED: usize = 1024;

/// A draft that could not be combined with the composer without exceeding its
/// limit. The caller must keep it recoverable (prompt history) without
/// touching the current draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveredFallback {
    pub text: String,
    pub pasted: bool,
}

/// What a draft recovery did to the composer.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DraftRecoveryReport {
    /// The composer was mutated (so history browsing must be cleared).
    pub changed: bool,
    /// Recovered drafts that did not fit; the current draft is untouched.
    pub fallbacks: Vec<RecoveredFallback>,
}

/// Result of a failed steer bridge admission (rejection or uncertainty).
#[derive(Debug, Default)]
pub struct AdmissionFailure {
    pub was_steer: bool,
    pub recovery: DraftRecoveryReport,
}

/// Result of a claimed/unclaimed steer retiring without authoritative text.
#[derive(Debug, Default)]
pub struct UnconfirmedOutcome {
    pub local: bool,
    pub recovery: DraftRecoveryReport,
}

#[derive(Debug)]
struct Retired {
    key: Option<u64>,
    id: Option<String>,
    generation: u64,
}

/// Tracks where the auto-restored prefix currently sits at the front of the
/// composer. The prefix is a sequence of recovered drafts in original order;
/// `rest_start` is the byte offset where newer user content begins (after the
/// separator). The prefix fingerprint verifies the user did not edit it, while
/// edits in the newer content are allowed and preserved in place.
#[derive(Default)]
struct RecoveryTrack {
    prefix_len: Option<usize>,
    prefix_fingerprint: u64,
    rest_start: usize,
}

impl RecoveryTrack {
    fn reset(&mut self) {
        self.prefix_len = None;
        self.prefix_fingerprint = 0;
        self.rest_start = 0;
    }

    fn record(&mut self, draft: &Composer, prefix_len: usize, rest_start: usize) {
        self.prefix_len = Some(prefix_len);
        self.prefix_fingerprint = fingerprint(&draft.text().as_bytes()[..prefix_len]);
        self.rest_start = rest_start;
    }

    /// The recovered prefix boundary when the tracked prefix is still intact
    /// and the separator before newer content still contains only newlines.
    fn boundary(&self, draft: &Composer) -> Option<usize> {
        let prefix_len = self.prefix_len?;
        let text = draft.text();
        if prefix_len > text.len()
            || !text.is_char_boundary(prefix_len)
            || self.rest_start < prefix_len
            || self.rest_start > text.len()
            || !text.is_char_boundary(self.rest_start)
            || fingerprint(&text.as_bytes()[..prefix_len]) != self.prefix_fingerprint
            || !text.as_bytes()[prefix_len..self.rest_start]
                .iter()
                .all(|byte| *byte == b'\n')
        {
            return None;
        }
        Some(prefix_len)
    }
}

fn fingerprint(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// The separator placed between a recovered draft and the text after it,
/// preserving the existing blank-line convention without adding redundant
/// newlines when either side already ends/starts with one.
fn join_separator(left: &str, right: &str) -> String {
    let mut separator = String::with_capacity(2);
    if !left.ends_with('\n') {
        separator.push('\n');
    }
    if !right.starts_with('\n') {
        separator.push('\n');
    }
    separator
}

/// Transient projection of steering presentation, hidden drafts and row
/// geometry. See the module docs for the invariants this type owns.
#[derive(Default)]
pub struct SteerPresentation {
    entries: Vec<PendingSteer>,
    next_uid: u64,
    /// The local steer whose bridge receipt is still outstanding.
    submitting: Option<u64>,
    /// Hidden original composer drafts, retained through admission until the
    /// steer is terminal (confirmed/canceled/unconfirmed) so recovery can
    /// restore exact cursor and collapsed-paste metadata.
    drafts: std::collections::HashMap<u64, Composer>,
    /// Presentation ids created by this frontend's Enter.
    local: std::collections::HashSet<u64>,
    /// Next-step tracking desynchronized; steering admission and stale
    /// lifecycle updates are refused until a reset/replay clears it.
    sync_lost: bool,
    /// Session/replay generation for retired identities (P1).
    generation: u64,
    retired: std::collections::VecDeque<Retired>,
    recovery: RecoveryTrack,
    /// Frozen pending-row reservation while a transcript selection is active.
    selection_rows: Option<usize>,
}

impl std::fmt::Debug for SteerPresentation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SteerPresentation")
            .field("entries", &self.entries)
            .field("submitting", &self.submitting)
            .field("sync_lost", &self.sync_lost)
            .field("generation", &self.generation)
            .finish()
    }
}

impl std::ops::Deref for SteerPresentation {
    type Target = [PendingSteer];

    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

impl<const N: usize> PartialEq<[PendingSteer; N]> for SteerPresentation {
    fn eq(&self, other: &[PendingSteer; N]) -> bool {
        self.entries.as_slice() == other.as_slice()
    }
}

impl PartialEq<Vec<PendingSteer>> for SteerPresentation {
    fn eq(&self, other: &Vec<PendingSteer>) -> bool {
        self.entries == *other
    }
}

impl SteerPresentation {
    /// Message ids of this composer's steers Harness has not used yet.
    pub fn withdrawable(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|entry| {
                entry.state == PendingSteerState::Pending && self.local.contains(&entry.uid)
            })
            .filter_map(|entry| entry.id.clone())
            .collect()
    }

    pub fn is_desynchronized(&self) -> bool {
        self.sync_lost
    }

    #[cfg(test)]
    pub fn has_submitting(&self) -> bool {
        self.submitting.is_some()
    }

    #[cfg(test)]
    pub(crate) fn set_entries(&mut self, entries: Vec<PendingSteer>) {
        self.entries = entries;
    }

    #[cfg(test)]
    pub(crate) fn push(&mut self, entry: PendingSteer) {
        self.entries.push(entry);
    }

    /// Pending rows that should be reserved between transcript and activity.
    /// While a selection holds the old layout this is the frozen snapshot,
    /// not a fresh count of the current pending set.
    pub fn pending_rows(&self, following_tail: bool) -> usize {
        if let Some(rows) = self.selection_rows {
            return rows;
        }
        if following_tail {
            self.entries.len().min(MAX_PENDING_ROWS)
        } else {
            0
        }
    }

    /// Freeze the pre-selection row reservation at the gesture's press point,
    /// before the viewport freezes or new stream content can make it look like
    /// history. A selection started while reading history reserves zero rows.
    pub fn begin_selection(&mut self, following_tail: bool) {
        self.selection_rows = Some(if following_tail {
            self.entries.len().min(MAX_PENDING_ROWS)
        } else {
            0
        });
    }

    /// Release a selection's frozen pending-row reservation.
    pub fn end_selection(&mut self) {
        self.selection_rows = None;
    }

    /// Safety net for selections created outside `mouse_down_at` (for example
    /// tests calling `selection.begin` directly): freeze once while active and
    /// clear when inactive. Gestures already frozen with `begin_selection`
    /// keep the reservation captured at press time.
    pub fn reconcile_selection(&mut self, active: bool, following_tail: bool) {
        if !active {
            self.end_selection();
        } else if self.selection_rows.is_none() {
            self.begin_selection(following_tail);
        }
    }

    /// A new history replay or session generation. Pending presentation and
    /// hidden drafts are dropped, sync loss clears, and retired identities are
    /// scoped to the new generation: replay reconstruction is never blocked by
    /// an earlier generation's retirements, while older retirements remain
    /// available to reject stale live updates.
    fn new_generation(&mut self) {
        for entry in std::mem::take(&mut self.entries) {
            self.retire(entry.key, entry.id);
        }
        self.generation = self.generation.wrapping_add(1);
        self.submitting = None;
        self.drafts.clear();
        self.local.clear();
        self.sync_lost = false;
        self.selection_rows = None;
        self.recovery.reset();
    }

    pub fn history_start(&mut self) {
        self.new_generation();
    }

    pub fn session_reset(&mut self) {
        self.new_generation();
    }

    fn retire(&mut self, key: Option<u64>, id: Option<String>) {
        if key.is_none() && id.is_none() {
            return;
        }
        if self.retired.len() == MAX_RETIRED {
            self.retired.pop_front();
        }
        self.retired.push_back(Retired {
            key,
            id,
            generation: self.generation,
        });
    }

    /// Whether an insertion identity was already retired. Live updates are
    /// checked against every generation so a stale pre-replay event cannot
    /// resurrect a row; replay reconstruction only honors retirements made in
    /// the current replay generation so the same history can be replayed.
    fn retired(&self, key: u64, id: Option<&str>, replaying: bool) -> bool {
        self.retired.iter().any(|entry| {
            if replaying && entry.generation != self.generation {
                return false;
            }
            entry.key == Some(key) || id.is_some_and(|id| entry.id.as_deref() == Some(id))
        })
    }

    /// Enter was accepted locally and dispatched as a steer. The exact draft
    /// is hidden internally so recovery can restore it verbatim; `text` is the
    /// wire text shown by the pending row.
    pub fn begin_local(&mut self, text: &str, hidden: Composer) -> u64 {
        self.recovery.reset();
        self.next_uid = self.next_uid.wrapping_add(1);
        let uid = self.next_uid;
        self.drafts.insert(uid, hidden);
        self.local.insert(uid);
        self.entries.push(PendingSteer {
            uid,
            key: None,
            id: None,
            text: text.to_owned(),
            state: PendingSteerState::Submitting,
        });
        self.submitting = Some(uid);
        uid
    }

    /// The bridge acknowledged admission. The row becomes pending; the hidden
    /// draft stays until the steer reaches a terminal state so later
    /// cancellation/rejection can preserve exact metadata.
    pub fn receipt_accepted(&mut self) -> bool {
        let Some(uid) = self.submitting.take() else {
            return false;
        };
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.uid == uid)
            && entry.state == PendingSteerState::Submitting
        {
            entry.state = PendingSteerState::Pending;
        }
        true
    }

    /// The bridge refused or could not confirm a steer admission. A durable
    /// insertion for this entry keeps it pending (Harness already admitted
    /// it); otherwise the local row is removed and its hidden draft restored.
    pub fn admission_failed(&mut self, draft: &mut Composer) -> AdmissionFailure {
        let Some(uid) = self.submitting.take() else {
            return AdmissionFailure::default();
        };
        let mut recovery = DraftRecoveryReport::default();
        if let Some(index) = self.entries.iter().position(|entry| entry.uid == uid) {
            if self.entries[index].key.is_some() {
                if self.entries[index].state == PendingSteerState::Submitting {
                    self.entries[index].state = PendingSteerState::Pending;
                }
            } else {
                let entry = self.entries.remove(index);
                self.retire(entry.key, entry.id.clone());
                let original = self.drafts.remove(&uid);
                let local = self.local.remove(&uid);
                if local {
                    self.restore_recovered(draft, original, &entry.text, &mut recovery);
                }
            }
        } else {
            self.drafts.remove(&uid);
            self.local.remove(&uid);
        }
        AdmissionFailure {
            was_steer: true,
            recovery,
        }
    }

    /// History's durable next-step insertion update.
    pub fn inserted(
        &mut self,
        key: u64,
        id: Option<String>,
        text: String,
        before: Option<u64>,
        replaying: bool,
    ) {
        if self.retired(key, id.as_deref(), replaying) {
            return;
        }
        if self.entries.iter().any(|entry| {
            entry.key == Some(key) || (id.is_some() && entry.id.is_some() && entry.id == id)
        }) {
            return;
        }
        // Match the earliest local steer still waiting for Harness's identity.
        // Insertions reach the frontend in dispatch order and at most one steer
        // awaits a bridge receipt at a time, so repeated identical text keeps
        // its own entries in order.
        let matched = self
            .entries
            .iter()
            .position(|entry| entry.key.is_none() && entry.id.is_none() && entry.text == text);
        let entry = if let Some(index) = matched {
            let mut entry = self.entries.remove(index);
            entry.key = Some(key);
            entry.id = id;
            entry.state = PendingSteerState::Pending;
            entry
        } else {
            self.next_uid = self.next_uid.wrapping_add(1);
            let uid = self.next_uid;
            PendingSteer {
                uid,
                key: Some(key),
                id,
                text,
                state: PendingSteerState::Pending,
            }
        };
        let position = match before {
            Some(anchor) => self
                .entries
                .iter()
                .position(|candidate| candidate.key == Some(anchor))
                .unwrap_or_else(|| self.after_keyed()),
            None => self.after_keyed(),
        };
        self.entries.insert(position, entry);
    }

    /// Index just after the last Harness-keyed (pending or claimed) row, where
    /// local unkeyed submissions follow until their insertion gives an anchor.
    fn after_keyed(&self) -> usize {
        self.entries
            .iter()
            .rposition(|entry| entry.key.is_some())
            .map_or(0, |index| index + 1)
    }

    pub fn claimed(&mut self, key: u64) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.key == Some(key))
            && entry.state != PendingSteerState::Claimed
        {
            entry.state = PendingSteerState::Claimed;
        }
    }

    /// The durable authoritative `user/message` confirmed the entry. Returns
    /// the authoritative text to append once to transcript chronology, if any.
    pub fn confirmed(&mut self, key: u64, text: &str) -> Option<String> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.key == Some(key))?;
        let entry = self.entries.remove(index);
        self.retire(Some(key), entry.id);
        self.drafts.remove(&entry.uid);
        self.local.remove(&entry.uid);
        (!text.trim().is_empty()).then(|| text.to_owned())
    }

    pub fn canceled(&mut self, key: u64, draft: &mut Composer) -> DraftRecoveryReport {
        let mut recovery = DraftRecoveryReport::default();
        let Some(index) = self.entries.iter().position(|entry| entry.key == Some(key)) else {
            return recovery;
        };
        let entry = self.entries.remove(index);
        self.retire(entry.key, entry.id.clone());
        let original = self.drafts.remove(&entry.uid);
        if self.local.remove(&entry.uid) {
            self.restore_recovered(draft, original, &entry.text, &mut recovery);
        }
        recovery
    }

    pub fn unconfirmed(&mut self, key: u64, draft: &mut Composer) -> UnconfirmedOutcome {
        let mut outcome = UnconfirmedOutcome::default();
        let Some(index) = self.entries.iter().position(|entry| entry.key == Some(key)) else {
            return outcome;
        };
        let entry = self.entries.remove(index);
        self.retire(entry.key, entry.id.clone());
        let original = self.drafts.remove(&entry.uid);
        if self.local.remove(&entry.uid) {
            outcome.local = true;
            self.restore_recovered(draft, original, &entry.text, &mut outcome.recovery);
        }
        outcome
    }

    /// Synchronization with Harness's next-step inbox was lost. Pending rows
    /// are removed, local hidden drafts restored (live only), and admission is
    /// disabled until a reset/replay starts a new generation.
    pub fn lose_sync(&mut self, draft: &mut Composer, replaying: bool) -> DraftRecoveryReport {
        let mut report = DraftRecoveryReport::default();
        self.restore_pending_local(draft, replaying, true, &mut report);
        self.sync_lost = true;
        report
    }

    /// Disconnect clears presentation and restores hidden local drafts without
    /// dying into a permanently pending state.
    pub fn disconnected(&mut self, draft: &mut Composer, replaying: bool) -> DraftRecoveryReport {
        let mut report = DraftRecoveryReport::default();
        self.restore_pending_local(draft, replaying, true, &mut report);
        self.submitting = None;
        self.sync_lost = false;
        self.generation = self.generation.wrapping_add(1);
        report
    }

    fn restore_pending_local(
        &mut self,
        draft: &mut Composer,
        replaying: bool,
        reset_tracking: bool,
        report: &mut DraftRecoveryReport,
    ) {
        let entries = std::mem::take(&mut self.entries);
        for entry in &entries {
            self.retire(entry.key, entry.id.clone());
        }
        let mut drafts = std::mem::take(&mut self.drafts);
        let locals = std::mem::take(&mut self.local);
        if reset_tracking {
            self.recovery.reset();
        }
        if replaying {
            return;
        }
        // Forward order: a batch restored into an empty composer or before
        // newer edits keeps its original A then B order.
        for entry in entries {
            if locals.contains(&entry.uid) {
                let original = drafts.remove(&entry.uid);
                self.restore_recovered(draft, original, &entry.text, report);
            }
        }
    }

    /// Restore one recovered draft without ever overwriting newer input or
    /// dropping either side. Safe combinations preserve metadata and keep
    /// batch order by extending the tracked recovered prefix; unsafe ones are
    /// reported for a bounded fallback path and leave the composer untouched.
    fn restore_recovered(
        &mut self,
        draft: &mut Composer,
        original: Option<Composer>,
        fallback_text: &str,
        report: &mut DraftRecoveryReport,
    ) {
        let recovered = original.unwrap_or_else(|| {
            let mut composer = Composer::default();
            composer.set(fallback_text);
            composer
        });
        if recovered.text().is_empty() {
            return;
        }
        if draft.is_empty() {
            *draft = recovered;
            let len = draft.text().len();
            self.recovery.record(draft, len, len);
            report.changed = true;
            return;
        }
        if let Some(prefix_len) = self.recovery.boundary(draft) {
            let rest_start = self.recovery.rest_start;
            let rest = &draft.text()[rest_start..];
            let before = join_separator(&draft.text()[..prefix_len], recovered.text());
            let after = if rest.is_empty() {
                String::new()
            } else {
                join_separator(recovered.text(), rest)
            };
            if draft.splice_recovered(prefix_len..rest_start, &recovered, &before, &after) {
                let new_prefix = prefix_len + before.len() + recovered.text().len();
                let new_rest = new_prefix + after.len();
                self.recovery.record(draft, new_prefix, new_rest);
                report.changed = true;
                return;
            }
        } else {
            // The existing draft is newer user content (or the tracked prefix
            // was edited): keep it intact and place the recovered draft before
            // it, preserving both sides' cursor/collapsed metadata.
            let separator = join_separator(recovered.text(), draft.text());
            if draft.splice_recovered(0..0, &recovered, "", &separator) {
                let prefix_len = recovered.text().len();
                let rest_start = prefix_len + separator.len();
                self.recovery.record(draft, prefix_len, rest_start);
                report.changed = true;
                return;
            }
        }
        // Combining is unsafe (would exceed the composer limit or cut a paste).
        // Leave the newer composer untouched and report the original verbatim
        // text for a bounded recoverable path.
        report.fallbacks.push(RecoveredFallback {
            text: recovered.text().to_owned(),
            pasted: recovered.has_paste(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn composer(text: &str) -> Composer {
        let mut composer = Composer::default();
        composer.set(text);
        composer
    }

    #[test]
    fn join_separator_keeps_blank_line_without_redundant_newlines() {
        assert_eq!(join_separator("A", "B"), "\n\n");
        assert_eq!(join_separator("A\n", "B"), "\n");
        assert_eq!(join_separator("A", "\nB"), "\n");
        assert_eq!(join_separator("A\n", "\nB"), "");
    }

    #[test]
    fn replay_generations_allow_reconstruction_but_reject_stale_live_events() {
        let mut steer = SteerPresentation::default();
        for generation in 0..3 {
            steer.history_start();
            // Same durable id and even the same transient key across replays
            // reconstruct in each new generation.
            steer.inserted(7, Some("durable".into()), "same".into(), None, true);
            steer.claimed(7);
            assert_eq!(
                steer.confirmed(7, "confirmed"),
                Some("confirmed".into()),
                "generation {generation}"
            );
            assert!(steer.is_empty());
        }
        // A stale live insertion for an identity retired in an older
        // generation cannot resurrect after replay.
        steer.inserted(7, Some("durable".into()), "stale".into(), None, false);
        assert!(steer.is_empty());
        steer.inserted(8, Some("durable".into()), "stale".into(), None, false);
        assert!(steer.is_empty());
        // A fresh live identity is still accepted.
        steer.inserted(9, Some("fresh".into()), "fresh".into(), None, false);
        assert_eq!(steer.len(), 1);
        assert_eq!(steer[0].id.as_deref(), Some("fresh"));
    }

    #[test]
    fn batch_recovery_keeps_forward_order_and_metadata() {
        let mut steer = SteerPresentation::default();
        let mut original_a = Composer::default();
        original_a.set("A");
        assert!(original_a.paste_collapsed("paste\na"));
        let mut original_b = Composer::default();
        original_b.set("B");
        assert!(original_b.paste_collapsed("paste\nb"));
        let mut newer = Composer::default();
        newer.set("newer");
        assert!(newer.paste_collapsed("paste\nnewer"));
        let mut draft = newer;
        let newer_cursor = draft.layout(80).cursor;
        let newer_paste = draft.paste_at_cursor().map(str::to_owned);
        // Two local entries restored through cancellation.
        let a = steer.begin_local("A", original_a);
        steer.receipt_accepted();
        steer.inserted(1, Some("a".into()), "A".into(), None, false);
        let b = steer.begin_local("B", original_b);
        steer.receipt_accepted();
        steer.inserted(2, Some("b".into()), "B".into(), None, false);
        assert_ne!(a, b);
        let report = steer.canceled(1, &mut draft);
        assert!(report.changed && report.fallbacks.is_empty());
        let report = steer.canceled(2, &mut draft);
        assert!(report.changed && report.fallbacks.is_empty());
        assert_eq!(draft.text(), "Apaste\na\n\nBpaste\nb\n\nnewerpaste\nnewer");
        // Both recovered drafts' collapsed pastes plus the newer draft's
        // metadata survive, and the newer cursor moved with its content.
        assert_eq!(draft.collapsed_pastes().len(), 3);
        assert_eq!(draft.paste_at_cursor().map(str::to_owned), newer_paste);
        assert_ne!(draft.layout(80).cursor, newer_cursor);
        let prefix_rows = 4usize;
        assert_eq!(
            draft.layout(80).cursor.0,
            newer_cursor.0 + prefix_rows,
            "{:?}",
            draft.layout(80).cursor
        );
    }

    #[test]
    fn overflow_keeps_newer_draft_and_reports_recoverable_fallback() {
        let mut steer = SteerPresentation::default();
        let original = composer("recover");
        let uid = steer.begin_local("recover", original);
        let mut draft = composer(&"x".repeat(crate::composer::LIMIT - 1));
        let before = draft.text().to_owned();
        let revision = draft.revision();
        assert_eq!(uid, 1);
        let failure = steer.admission_failed(&mut draft);
        assert!(failure.was_steer);
        assert_eq!(draft.text(), before);
        assert_eq!(draft.revision(), revision, "newer composer was replaced");
        assert!(!failure.recovery.changed);
        assert_eq!(
            failure.recovery.fallbacks,
            [RecoveredFallback {
                text: "recover".into(),
                pasted: false
            }]
        );
    }

    #[test]
    fn empty_composer_restores_hidden_cursor_and_collapsed_paste_verbatim() {
        let mut steer = SteerPresentation::default();
        let mut hidden = composer("head");
        assert!(hidden.paste_collapsed("collapsed\npaste"));
        hidden.insert('!');
        hidden.left();
        let cursor = hidden.layout(80).cursor;
        let paste = hidden.paste_at_cursor().map(str::to_owned);
        steer.begin_local("head!collapsed\npaste", hidden.clone());
        let mut draft = Composer::default();
        let failure = steer.admission_failed(&mut draft);
        assert!(failure.recovery.changed);
        assert_eq!(draft.text(), hidden.text());
        assert_eq!(draft.collapsed_pastes(), hidden.collapsed_pastes());
        assert_eq!(draft.layout(80).cursor, cursor);
        assert_eq!(draft.paste_at_cursor().map(str::to_owned), paste);
    }
}
