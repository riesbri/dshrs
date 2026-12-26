//! What Harness last said about the attached session's work. The list under
//! the prompt and `/work` both read it, so there is one read for both.

use super::model::{SubagentItem, WorkCall, WorkEvent, WorkSnapshot, WorkSummary};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Between reads when a subagent started, ended or got its name.
const ROSTER_INTERVAL: Duration = Duration::from_millis(200);
/// Between reads when only what a subagent is doing changed.
const ACTIVITY_INTERVAL: Duration = Duration::from_secs(1);
const RETRY: Duration = Duration::from_secs(2);

/// Process-wide, so that a late reply never answers a newer request.
pub fn next_request_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed) + 1
}

/// Harness's clock, carried on from the last snapshot.
#[derive(Clone, Copy, Debug, Default)]
struct Clock {
    base_ms: u64,
    at: Option<Instant>,
}

#[derive(Debug, Default)]
pub struct WorkStore {
    /// Counts and capabilities, kept current while nothing is being read.
    pub summary: WorkSummary,
    snapshot: Option<WorkSnapshot>,
    clock: Clock,
    /// Why the last read failed.
    error: Option<String>,
    pending: Option<u64>,
    /// When the next read may go out; `None` while the snapshot is current.
    due: Option<Instant>,
    last_read: Option<Instant>,
    costs: bool,
    /// The next read must answer even at the known revision.
    whole: bool,
}

impl WorkStore {
    pub fn snapshot(&self) -> Option<&WorkSnapshot> {
        self.snapshot.as_ref()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Harness's time at `now`, in Unix milliseconds.
    pub fn ms_at(&self, now: Instant) -> u64 {
        let elapsed = self
            .clock
            .at
            .map_or(0, |at| now.saturating_duration_since(at).as_millis() as u64);
        self.clock.base_ms.saturating_add(elapsed)
    }

    /// When it will be `ms` for Harness, or was read to be past it.
    pub fn instant_of(&self, ms: u64) -> Option<Instant> {
        let ahead = ms.saturating_sub(self.clock.base_ms);
        self.clock.at?.checked_add(Duration::from_millis(ahead))
    }

    /// Forgets the roster, which nothing shows and nobody keeps current. The
    /// counts stay: Harness reports them unasked.
    pub fn forget(&mut self) {
        *self = Self {
            summary: self.summary,
            ..Self::default()
        };
    }

    /// Asks for a read as soon as one is allowed.
    pub fn refresh(&mut self, now: Instant) {
        self.due = Some(now);
    }

    /// Whether reads also ask what each subagent has used.
    pub fn read_costs(&mut self, costs: bool, now: Instant) {
        self.costs = costs;
        if costs {
            self.whole = true;
            self.refresh(now);
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.due.filter(|_| self.pending.is_none())
    }

    pub fn tick(&mut self, now: Instant) -> Option<WorkCall> {
        self.deadline().filter(|due| now >= *due)?;
        let request_id = next_request_id();
        self.pending = Some(request_id);
        self.due = None;
        self.last_read = Some(now);
        let known = self.snapshot.as_ref().map(|snapshot| snapshot.revision);
        Some(WorkCall::Snapshot {
            request_id,
            since: known.filter(|_| !std::mem::take(&mut self.whole)),
            costs: self.costs,
        })
    }

    /// Takes in an event of the attached session.
    pub fn apply(&mut self, event: &WorkEvent, now: Instant) {
        if let Some(summary) = event.summary()
            && summary.revision >= self.summary.revision
        {
            self.summary = summary;
        }
        match event {
            WorkEvent::Changed {
                revision,
                counts,
                activity,
                ..
            } => {
                let known = self.snapshot.as_ref();
                if known.is_some_and(|snapshot| *revision <= snapshot.revision) {
                    return;
                }
                let roster = !activity || known.is_none_or(|snapshot| snapshot.counts != *counts);
                let interval = if roster {
                    ROSTER_INTERVAL
                } else {
                    ACTIVITY_INTERVAL
                };
                let at = self.last_read.map_or(now, |last| last + interval);
                self.due = Some(self.due.map_or(at, |due| due.min(at)));
            }
            WorkEvent::Snapshot {
                request_id, result, ..
            } => {
                if self.pending != Some(*request_id) {
                    return;
                }
                self.pending = None;
                match result {
                    Ok(Some(snapshot)) => {
                        self.error = None;
                        let known = self.snapshot.as_ref();
                        if known.is_none_or(|known| known.revision <= snapshot.revision) {
                            self.clock = Clock {
                                base_ms: snapshot.now_ms,
                                at: Some(now),
                            };
                            self.snapshot = Some(snapshot.clone());
                        } else {
                            self.due = Some(now + ROSTER_INTERVAL);
                        }
                    }
                    Ok(None) => self.error = None,
                    Err(reason) => {
                        self.error = Some(reason.clone());
                        self.due = Some(now + RETRY);
                    }
                }
            }
            _ => {}
        }
    }

    /// The open run of the subagent with session `child_id`, a workflow's
    /// agents included.
    pub fn run_of(&self, child_id: &str) -> Option<&SubagentItem> {
        let snapshot = self.snapshot.as_ref()?;
        let members = snapshot
            .workflows
            .iter()
            .flat_map(|item| &item.members)
            .filter_map(|member| member.subagent.as_ref());
        snapshot
            .subagents
            .iter()
            .chain(members)
            .find(|item| item.id == child_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work::model::WorkCounts;

    fn changed(revision: u64, activity: bool) -> WorkEvent {
        WorkEvent::Changed {
            session: "s".into(),
            revision,
            available: true,
            capabilities: Default::default(),
            counts: WorkCounts::default(),
            activity,
        }
    }

    fn answer(store: &mut WorkStore, call: WorkCall, revision: u64, now: Instant) {
        let value = serde_json::json!({"sessionId": "s", "revision": revision, "now": 5_000,
            "available": true, "capabilities": {}, "counts": {}});
        let event = crate::work::model::complete(call, &value, None, "s").unwrap();
        store.apply(&event, now);
    }

    #[test]
    fn one_read_at_a_time_and_activity_alone_is_read_less_often() {
        let now = Instant::now();
        let mut store = WorkStore::default();
        store.refresh(now);
        let call = store.tick(now).expect("the first read");
        store.apply(&changed(2, false), now);
        assert_eq!(store.deadline(), None, "a read is out");
        answer(&mut store, call, 1, now);
        assert_eq!(store.deadline(), Some(now + ROSTER_INTERVAL));
        let later = now + ROSTER_INTERVAL;
        let call = store.tick(later).unwrap();
        answer(&mut store, call, 2, later);
        assert_eq!(store.deadline(), None);
        store.apply(&changed(3, true), later);
        assert_eq!(store.deadline(), Some(later + ACTIVITY_INTERVAL));
        assert_eq!(store.ms_at(later + Duration::from_secs(2)), 7_000);
    }

    #[test]
    fn a_failed_read_keeps_what_is_known_and_is_tried_again() {
        let now = Instant::now();
        let mut store = WorkStore::default();
        store.refresh(now);
        let call = store.tick(now).unwrap();
        answer(&mut store, call, 1, now);
        store.refresh(now);
        let Some(WorkCall::Snapshot { request_id, .. }) = store.tick(now) else {
            panic!("a read")
        };
        let failed = WorkEvent::Snapshot {
            request_id,
            session: "s".into(),
            result: Err("timed out".into()),
        };
        store.apply(&failed, now);
        assert!(store.snapshot().is_some());
        assert_eq!(store.error(), Some("timed out"));
        assert_eq!(store.deadline(), Some(now + RETRY));
    }

    #[test]
    fn asking_for_costs_reads_the_known_revision_again() {
        let now = Instant::now();
        let mut store = WorkStore::default();
        store.refresh(now);
        let call = store.tick(now).unwrap();
        answer(&mut store, call, 1, now);
        store.read_costs(true, now);
        assert!(matches!(
            store.tick(now),
            Some(WorkCall::Snapshot {
                since: None,
                costs: true,
                ..
            })
        ));
    }
}
