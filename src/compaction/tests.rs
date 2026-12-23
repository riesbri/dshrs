use super::*;
use CompactionOutcome::*;
use serde_json::json;

fn start(id: &str, turn: Value) -> Value {
    json!({"compactionId": id, "turn": turn})
}

fn ended(id: &str, outcome: CompactionOutcome) -> Compaction {
    Compaction::Ended {
        id: id.into(),
        outcome,
    }
}

fn run(tracker: &mut Tracker, events: &[(&str, Value)]) -> Vec<Compaction> {
    events
        .iter()
        .flat_map(|(kind, data)| tracker.event(kind, data, false, false))
        .collect()
}

#[test]
fn success_requires_a_matching_summary_and_error_free_end() {
    let mut tracker = Tracker::default();
    assert_eq!(
        run(
            &mut tracker,
            &[
                ("compaction/start", start("a", json!(3))),
                ("compaction/summary", json!({"compactionId": "other"})),
                ("compaction/summary", json!({"compactionId": "a"})),
                ("compaction/end", start("a", json!(3))),
            ]
        ),
        [
            Compaction::Started {
                id: "a".into(),
                turn: Some(3)
            },
            ended("a", Succeeded)
        ]
    );
    // An error-free close without a summary is not a committed replacement.
    assert_eq!(
        run(
            &mut tracker,
            &[
                ("compaction/start", start("b", Value::Null)),
                ("compaction/end", start("b", Value::Null)),
            ]
        ),
        [
            Compaction::Started {
                id: "b".into(),
                turn: None
            },
            ended("b", Unconfirmed)
        ]
    );
}

#[test]
fn failures_keep_one_concise_line() {
    let mut tracker = Tracker::default();
    let long = "x".repeat(400);
    let facts = run(
        &mut tracker,
        &[
            ("compaction/start", start("a", Value::Null)),
            ("compaction/summary", json!({"compactionId": "a"})),
            (
                "compaction/end",
                json!({"compactionId": "a", "turn": null, "error": format!("\n  rate limited: {long}\nstack")}),
            ),
        ],
    );
    let [
        _,
        Compaction::Ended {
            outcome: Failed(detail),
            ..
        },
    ] = facts.as_slice()
    else {
        panic!("{facts:?}");
    };
    assert!(detail.starts_with("rate limited: xxx") && detail.ends_with('…'));
    assert_eq!(detail.chars().count(), DETAIL_LIMIT);
}

#[test]
fn failure_detail_limit_counts_chars_not_bytes() {
    // Three bytes per char: a byte limit would cut far earlier or split one.
    let exact = "压缩失败".repeat(DETAIL_LIMIT / 4);
    assert_eq!(exact.chars().count(), DETAIL_LIMIT);
    assert_eq!(concise(&json!(format!("{exact}\nstack"))), exact);

    let long = format!("{exact}超");
    let detail = concise(&json!(long));
    assert_eq!(detail.chars().count(), DETAIL_LIMIT);
    assert!(detail.len() > DETAIL_LIMIT);
    assert!(detail.ends_with('…'));
    let kept: String = exact.chars().take(DETAIL_LIMIT - 1).collect();
    assert_eq!(detail, format!("{kept}…"));
}

#[test]
fn a_repeated_start_is_the_same_attempt_whatever_its_turn() {
    // Upstream ids are per-attempt UUIDs: the same id is a redelivery, and
    // the first start's turn stays the owner.
    let mut tracker = Tracker::default();
    let facts = run(
        &mut tracker,
        &[
            ("compaction/start", start("a", json!(2))),
            ("compaction/start", start("a", json!(5))),
            ("compaction/start", start("a", Value::Null)),
            ("compaction/end", start("a", json!(5))),
            ("compaction/end", start("a", Value::Null)),
            ("compaction/summary", json!({"compactionId": "a"})),
            ("compaction/end", start("a", json!(2))),
        ],
    );
    assert_eq!(
        facts,
        [
            Compaction::Started {
                id: "a".into(),
                turn: Some(2)
            },
            ended("a", Succeeded)
        ]
    );
}

#[test]
fn a_second_held_end_releases_the_displaced_one() {
    let mut tracker = Tracker::default();
    let first = json!({"compactionId": "m", "turn": null, "sourceCommandId": "cmd-1"});
    tracker.event("compaction/start", &first, false, true);
    assert_eq!(
        tracker.event(
            "compaction/end",
            &json!({"compactionId": "m", "turn": null, "sourceCommandId": "cmd-1", "error": "e"}),
            false,
            true
        ),
        [ended("m", Reported)]
    );
    let second = json!({"compactionId": "n", "turn": null, "sourceCommandId": "cmd-2"});
    tracker.event("compaction/start", &second, false, true);
    assert_eq!(
        tracker.event("compaction/end", &second, false, true),
        [ended("m", Failed("e".into())), ended("n", Reported)]
    );
    // The reply reports the attempt still held, and nothing else is left.
    assert_eq!(tracker.command_reply(Some("cmd-2")), None);
    assert!(tracker.held.is_none());
}

#[test]
fn a_repeated_reply_neither_releases_nor_reports_twice() {
    let mut tracker = Tracker::default();
    let manual = json!({"compactionId": "m", "turn": null, "sourceCommandId": "cmd-1"});
    tracker.event("compaction/start", &manual, false, true);
    tracker.event("compaction/end", &manual, false, true);
    assert_eq!(tracker.command_reply(Some("cmd-1")), None);

    // Another attempt is held for the next command; a late copy of the
    // first reply must not release it as a standalone notice.
    let next = json!({"compactionId": "n", "turn": null, "sourceCommandId": "cmd-2"});
    tracker.event("compaction/start", &next, false, true);
    assert_eq!(
        tracker.event("compaction/end", &next, false, true),
        [ended("n", Reported)]
    );
    assert_eq!(tracker.command_reply(Some("cmd-1")), None);
    assert!(tracker.held.is_some());
    assert_eq!(tracker.command_reply(Some("cmd-2")), None);
    assert!(tracker.held.is_none());
    assert_eq!(tracker.command_reply(Some("cmd-2")), None);
    assert_eq!(
        tracker.replied.iter().filter(|id| *id == "cmd-2").count(),
        1
    );
}

#[test]
fn an_end_after_its_reply_is_reported_even_with_another_command_in_flight() {
    let mut tracker = Tracker::default();
    // The cancelled command replied first; a later command is now waiting.
    tracker.command_reply(Some("cmd-9"));
    let late = json!({"compactionId": "n", "turn": null, "sourceCommandId": "cmd-9"});
    tracker.event("compaction/start", &late, false, true);
    assert_eq!(
        tracker.event(
            "compaction/end",
            &json!({"compactionId": "n", "turn": null, "error": "aborted"}),
            false,
            true
        ),
        [ended("n", Reported)]
    );
    // Not held: the waiting command's reply has nothing to release.
    assert!(tracker.held.is_none());
    assert_eq!(tracker.command_reply(Some("cmd-10")), None);
}

#[test]
fn mismatched_duplicate_and_late_ends_are_ignored() {
    let mut tracker = Tracker::default();
    let facts = run(
        &mut tracker,
        &[
            // No attempt is open: a late end from before attachment.
            ("compaction/end", start("old", Value::Null)),
            ("compaction/start", start("a", json!(2))),
            ("compaction/start", start("a", json!(2))),
            ("compaction/end", start("b", json!(2))),
            ("compaction/end", start("a", json!(5))),
            ("compaction/end", json!({"turn": 2})),
            ("compaction/summary", json!({"compactionId": "a"})),
            ("compaction/end", start("a", json!(2))),
            ("compaction/end", start("a", json!(2))),
            ("compaction/start", json!({"compactionId": "", "turn": 2})),
        ],
    );
    assert_eq!(
        facts,
        [
            Compaction::Started {
                id: "a".into(),
                turn: Some(2)
            },
            ended("a", Succeeded)
        ]
    );
    assert!(tracker.open.is_none());
}

#[test]
fn a_missing_end_is_abandoned_by_its_turn_or_a_newer_attempt() {
    let mut tracker = Tracker::default();
    let facts = run(
        &mut tracker,
        &[
            ("compaction/start", start("a", json!(1))),
            ("turn/end", json!({"turn": 1})),
            ("compaction/start", start("b", Value::Null)),
            // A turn does not own a standalone manual attempt.
            ("turn/end", json!({"turn": 2})),
            ("compaction/start", start("c", Value::Null)),
        ],
    );
    assert_eq!(
        facts,
        [
            Compaction::Started {
                id: "a".into(),
                turn: Some(1)
            },
            ended("a", Abandoned),
            Compaction::Started {
                id: "b".into(),
                turn: None
            },
            ended("b", Abandoned),
            Compaction::Started {
                id: "c".into(),
                turn: None
            },
        ]
    );
}

#[test]
fn replay_reports_history_without_opening_live_attempts() {
    let mut tracker = Tracker::default();
    let replay =
        |tracker: &mut Tracker, kind: &str, data: Value| tracker.event(kind, &data, true, false);
    assert!(replay(&mut tracker, "compaction/start", start("a", json!(1))).is_empty());
    replay(
        &mut tracker,
        "compaction/summary",
        json!({"compactionId": "a"}),
    );
    assert_eq!(
        replay(&mut tracker, "compaction/end", start("a", json!(1))),
        [ended("a", Succeeded)]
    );
    // A replayed manual attempt is reported by the replayed command/done.
    replay(
        &mut tracker,
        "compaction/start",
        json!({"compactionId": "m", "turn": null, "sourceCommandId": "cmd-1"}),
    );
    assert_eq!(
        replay(&mut tracker, "compaction/end", start("m", Value::Null)),
        [ended("m", Reported)]
    );
    // An attempt left open in history is not resurrected, and its turn's
    // end does not report anything either.
    replay(&mut tracker, "compaction/start", start("x", json!(4)));
    assert!(replay(&mut tracker, "turn/end", json!({"turn": 4})).is_empty());
    // A history attempt that ends live reports its outcome, never a start.
    replay(&mut tracker, "compaction/start", start("y", Value::Null));
    assert_eq!(
        tracker.event(
            "compaction/end",
            &json!({"compactionId": "y", "turn": null, "error": "boom"}),
            false,
            false
        ),
        [ended("y", Failed("boom".into()))]
    );
}

#[test]
fn own_command_reply_reports_its_attempt_once() {
    let manual = json!({"compactionId": "m", "turn": null, "sourceCommandId": "cmd-1"});
    let mut tracker = Tracker::default();
    tracker.event("compaction/start", &manual, false, true);
    tracker.event(
        "compaction/summary",
        &json!({"compactionId": "m"}),
        false,
        true,
    );
    assert_eq!(
        tracker.event("compaction/end", &manual, false, true),
        [ended("m", Reported)]
    );
    assert_eq!(tracker.command_reply(Some("cmd-1")), None);
    assert_eq!(tracker.command_reply(Some("cmd-1")), None);

    // A different reply (another client's attempt) releases the held end.
    let other = json!({"compactionId": "p", "turn": null, "sourceCommandId": "cmd-5"});
    tracker.event("compaction/start", &other, false, true);
    tracker.event(
        "compaction/end",
        &json!({"compactionId": "p", "turn": null, "error": "e"}),
        false,
        true,
    );
    assert_eq!(
        tracker.command_reply(Some("cmd-2")),
        Some(ended("p", Failed("e".into())))
    );
    // So does a reply without a command execution.
    let other = json!({"compactionId": "q", "turn": null, "sourceCommandId": "cmd-6"});
    tracker.event("compaction/start", &other, false, true);
    tracker.event("compaction/end", &other, false, true);
    assert_eq!(tracker.command_reply(None), Some(ended("q", Unconfirmed)));

    // A cancelled command can reply before its attempt closes.
    let late = json!({"compactionId": "n", "turn": null, "sourceCommandId": "cmd-9"});
    tracker.command_reply(Some("cmd-9"));
    tracker.event("compaction/start", &late, false, false);
    assert_eq!(
        tracker.event(
            "compaction/end",
            &json!({"compactionId": "n", "turn": null, "error": "aborted"}),
            false,
            false
        ),
        [ended("n", Reported)]
    );

    // Without an own command in flight, another client's manual attempt
    // reports its own outcome.
    let other = json!({"compactionId": "o", "turn": null, "sourceCommandId": "cmd-x"});
    tracker.event("compaction/start", &other, false, false);
    tracker.event(
        "compaction/summary",
        &json!({"compactionId": "o"}),
        false,
        false,
    );
    assert_eq!(
        tracker.event("compaction/end", &other, false, false),
        [ended("o", Succeeded)]
    );
}
