use super::*;

fn snapshot() -> Value {
    json!({
        "sessionId": "s",
        "revision": 7,
        "now": 1000,
        "available": true,
        "capabilities": {"jobs": true, "subagents": true, "workflows": true,
                         "interrupt": true, "jobStop": true, "conversations": false},
        "counts": {"workflows": 1, "subagents": 1, "jobs": 1},
        "workflows": [{
            "id": "w1", "label": "audit", "startedAt": 10, "state": "running",
            "phase": "Verification", "membersStarted": 2, "membersActive": 1
        }],
        "subagents": [{
            "id": "child", "runId": "epoch-1", "backend": "spawn", "label": "Architect",
            "local": true, "startedAt": 20, "busy": true, "interruptible": true,
            "mode": "continuable", "residency": "resident",
            "activity": {"word": "reading", "title": "src/app.rs"}
        }],
        "jobs": [{
            "id": "bash-1", "kind": "bash", "label": "cargo test",
            "state": "running", "startedAt": 30, "progress": "3/10",
            "ownership": "this-session"
        }]
    })
}

#[test]
fn snapshot_parses_roster_and_authoritative_counts() {
    let event = complete(
        WorkCall::Snapshot {
            request_id: 4,
            since: None,
            costs: false,
            whole_workflows: Vec::new(),
        },
        &snapshot(),
        None,
        "s",
    )
    .unwrap();
    let WorkEvent::Snapshot {
        request_id, result, ..
    } = event
    else {
        panic!("not a snapshot")
    };
    assert_eq!(request_id, 4);
    let snapshot = result.unwrap().unwrap();
    assert_eq!(snapshot.revision, 7);
    assert_eq!(
        snapshot.counts,
        WorkCounts {
            workflows: 1,
            subagents: 1,
            jobs: 1,
            schedules: 0
        }
    );
    let subagent = &snapshot.subagents[0];
    assert_eq!(subagent.key(), WorkKey::subagent("epoch-1"));
    assert_eq!(subagent.name(), "Architect");
    assert_eq!(
        subagent.activity.as_ref().unwrap().word,
        ActivityWord::Reading
    );
    assert_eq!(
        subagent.activity.as_ref().unwrap().title.as_deref(),
        Some("src/app.rs")
    );
    assert_eq!(
        snapshot.workflows[0].progress_label(),
        "1 active · 2 started"
    );
}

#[test]
fn detail_adds_route_tokens_and_timing() {
    let value = snapshot();
    let mut item = value["subagents"][0].clone();
    item["route"] = json!({"provider": "deepseek", "model": "v4", "reasoningEffort": "high"});
    item["tokens"] = json!(1234);
    item["timing"] = json!({"settledMs": 500, "active": {"since": 700, "through": 900}});
    item["outputTail"] = json!("newest answer");
    let event = complete(
        WorkCall::Detail {
            request_id: 9,
            run_id: "epoch-1".into(),
        },
        &json!({"sessionId": "s", "found": true, "kind": "subagent", "item": item}),
        None,
        "s",
    )
    .unwrap();
    let WorkEvent::Detail { result, .. } = event else {
        panic!("not detail")
    };
    let item = result.unwrap().unwrap();
    assert_eq!(item.route.as_ref().unwrap().label(), "deepseek/v4");
    assert_eq!(item.tokens, Some(1234));
    assert_eq!(item.timing.unwrap().active_ms(true, 1500), 1_300);
    assert_eq!(item.output_tail.as_deref(), Some("newest answer"));
}

/// A foreign reply never shows another session's work, but a request the
/// dashboard waits on still ends: it has no timer of its own.
#[test]
fn foreign_sessions_and_stale_responses_are_rejected() {
    let mut value = snapshot();
    value["sessionId"] = json!("other");
    let snapshot = complete(
        WorkCall::Snapshot {
            request_id: 1,
            since: None,
            costs: false,
            whole_workflows: Vec::new(),
        },
        &value,
        None,
        "s",
    );
    assert!(
        matches!(&snapshot, Some(WorkEvent::Snapshot { request_id: 1, session, result: Err(message) })
                if session == "s" && message.contains("another session")),
        "{snapshot:?}"
    );
    let stop = complete(
        WorkCall::StopJob {
            request_id: 2,
            job_id: "job-1".into(),
        },
        &json!({"sessionId": "other", "status": "requested"}),
        None,
        "s",
    );
    assert!(
        matches!(&stop, Some(WorkEvent::Action { request_id: 2, status: ActionStatus::Uncertain, message, .. })
                if message.ends_with("may already have been applied.")),
        "{stop:?}"
    );
    assert!(
        complete(
            WorkCall::Watch { active: true },
            &json!({"sessionId": "other", "revision": 2}),
            None,
            "s"
        )
        .is_none()
    );
    assert!(
        notification(
            "work/changed",
            &json!({"sessionId": "other", "revision": 2, "counts": {}}),
            "s"
        )
        .is_none()
    );
}

#[test]
fn malformed_rows_are_skipped_without_rejecting_the_snapshot() {
    let mut value = snapshot();
    value["subagents"] = json!([
        {"id": "missing-run", "backend": "spawn"},
        {"id": "child", "runId": "epoch", "backend": "spawn", "state": "running"}
    ]);
    let WorkEvent::Snapshot { result, .. } = complete(
        WorkCall::Snapshot {
            request_id: 1,
            since: None,
            costs: false,
            whole_workflows: Vec::new(),
        },
        &value,
        None,
        "s",
    )
    .unwrap() else {
        panic!()
    };
    let snapshot = result.unwrap().unwrap();
    assert_eq!(snapshot.subagents.len(), 1);
    assert_eq!(snapshot.counts.subagents, 1);
}

#[test]
fn job_output_notification_is_bounded_and_keeps_channels() {
    let text = "x".repeat(MAX_OUTPUT_FRAGMENT + 20);
    let event = notification(
        "work/job-output",
        &json!({
            "sessionId": "s", "jobId": "bash-1", "from": 4, "next": 12,
            "total": 12, "gap": true, "settled": false,
            "chunks": [
                {"at": 4, "text": text, "channel": "stderr", "gapBefore": true},
                {"at": 12, "text": "done"}
            ]
        }),
        "s",
    )
    .unwrap();
    let WorkEvent::JobOutput { job_id, output, .. } = event else {
        panic!()
    };
    assert_eq!(job_id, "bash-1");
    assert!(output.gap);
    assert_eq!(output.chunks[0].text.chars().count(), MAX_OUTPUT_FRAGMENT);
    assert_eq!(output.chunks[0].channel, Some(OutputChannel::Stderr));
    assert!(output.chunks[0].gap_before);
}

#[test]
fn changed_event_carries_cheap_counts_and_activity_flag() {
    let event = notification(
        "work/changed",
        &json!({
            "sessionId": "s", "revision": 12, "available": true,
            "capabilities": {"jobs": true, "subagents": true},
            "counts": {"workflows": 1, "subagents": 3, "jobs": 2},
            "activity": true
        }),
        "s",
    )
    .unwrap();
    let WorkEvent::Changed {
        revision,
        counts,
        activity,
        ..
    } = event
    else {
        panic!()
    };
    assert_eq!(revision, 12);
    assert_eq!(
        counts,
        WorkCounts {
            workflows: 1,
            subagents: 3,
            jobs: 2,
            schedules: 0
        }
    );
    assert!(activity);
}

#[test]
fn request_shapes_never_accept_a_ui_supplied_session() {
    let (method, params) = call_request(&WorkCall::Watch { active: true }, "s");
    assert_eq!(method, "work/watch");
    assert_eq!(params, json!({"sessionId": "s", "active": true}));
    let (method, params) = call_request(
        &WorkCall::Interrupt {
            request_id: 3,
            run_id: "epoch".into(),
        },
        "s",
    );
    assert_eq!(method, "work/interrupt");
    assert_eq!(params["sessionId"], "s");
    assert_eq!(params["runId"], "epoch");
    assert_eq!(WorkKey::subagent("epoch").as_wire(), "subagent:epoch");
}

#[test]
fn watch_failure_does_not_erase_the_dashboard_silently() {
    let event = complete(
        WorkCall::Watch { active: true },
        &Value::Null,
        Some("no bridge"),
        "s",
    )
    .unwrap();
    assert!(matches!(event, WorkEvent::Failed(message) if message.contains("no bridge")));
}

#[test]
fn malformed_action_and_ownership_degrade_explicitly() {
    let event = complete(
        WorkCall::StopJob {
            request_id: 11,
            job_id: "j".into(),
        },
        &json!({"sessionId": "s", "jobId": "j", "message": "done"}),
        None,
        "s",
    )
    .unwrap();
    assert!(matches!(
        event,
        WorkEvent::Action {
            status: ActionStatus::Uncertain,
            ..
        }
    ));
    let mut job = json!({
        "id": "j", "kind": "bash", "label": "test", "state": "running",
        "startedAt": 0, "ownership": "unowned"
    });
    assert_eq!(parse_job(&job).unwrap().ownership, Ownership::Unowned);
    job.as_object_mut().unwrap().remove("ownership");
    assert_eq!(parse_job(&job).unwrap().ownership, Ownership::Unowned);
}

#[test]
fn overlong_identities_are_rejected_not_collapsed() {
    let mut value = snapshot();
    let long = "x".repeat(513);
    value["jobs"][0]["id"] = json!(long);
    let WorkEvent::Snapshot { result, .. } = complete(
        WorkCall::Snapshot {
            request_id: 1,
            since: None,
            costs: false,
            whole_workflows: Vec::new(),
        },
        &value,
        None,
        "s",
    )
    .unwrap() else {
        panic!()
    };
    assert!(result.unwrap().unwrap().jobs.is_empty());
}

#[test]
fn snapshot_availability_is_the_bridge_field_not_derived_capabilities() {
    let mut value = snapshot();
    value["available"] = json!(false);
    let WorkEvent::Snapshot { result, .. } = complete(
        WorkCall::Snapshot {
            request_id: 1,
            since: None,
            costs: false,
            whole_workflows: Vec::new(),
        },
        &value,
        None,
        "s",
    )
    .unwrap() else {
        panic!()
    };
    let parsed = result.unwrap().unwrap();
    assert!(!parsed.available);
    assert!(parsed.capabilities.jobs);
}

#[test]
fn counts_label_matches_the_overview_wording() {
    assert_eq!(
        WorkCounts {
            workflows: 1,
            subagents: 3,
            jobs: 2,
            schedules: 0
        }
        .label()
        .as_deref(),
        Some("1 workflow · 3 subagents · 2 jobs")
    );
    assert_eq!(WorkCounts::default().label(), None);
}

#[test]
fn a_waiting_schedule_counts_as_work_but_not_as_running() {
    let counts = WorkCounts {
        schedules: 2,
        ..WorkCounts::default()
    };
    assert_eq!(counts.label().as_deref(), Some("2 schedules"));
    assert!(!counts.is_running());
}

#[test]
fn a_schedule_without_a_revision_says_so_when_it_is_changed() {
    let mut item = json!({"id": "a", "title": "Old", "state": "waiting", "next": 1,
        "target": "this-session", "here": true, "updatedAt": null});
    assert_eq!(ScheduleItem::parse(&item).unwrap().updated_at, None);
    item["updatedAt"] = json!("2026-12-23T12:33:00.024Z");
    let revision = ScheduleItem::parse(&item).unwrap().updated_at;
    assert_eq!(revision.as_deref(), Some("2026-12-23T12:33:00.024Z"));
    let call = WorkCall::Schedule {
        request_id: 1,
        id: "a".into(),
        action: ScheduleAction::Delete,
        updated_at: None,
    };
    // Harness reads null as "never changed", and a missing field as "any".
    let (_, params) = call_request(&call, "s");
    assert_eq!(params.get("expectedUpdatedAt"), Some(&Value::Null));
}

#[test]
fn a_snapshot_says_how_finished_work_ended() {
    let mut value = snapshot();
    value["others"] = json!([{"id": "done", "label": "Reviewer", "depth": 1, "running": false,
        "parentId": "s", "runId": "r1", "outcome": "failed", "startedAt": 5, "endedAt": 9,
        "task": "Review it", "result": "No route"}]);
    value["finishedJobs"] = json!([{"id": "j9", "kind": "bash", "label": "make",
        "state": "completed", "startedAt": 1, "endedAt": 4, "exitCode": 0}]);
    value["slots"] = json!({"running": 1, "limit": 8});
    let call = WorkCall::Snapshot {
        request_id: 1,
        since: None,
        costs: false,
        whole_workflows: Vec::new(),
    };
    let Some(WorkEvent::Snapshot { result, .. }) = complete(call, &value, None, "s") else {
        panic!("a snapshot")
    };
    let snapshot = result.unwrap().unwrap();
    let ended = snapshot.others[0].ended.as_ref().unwrap();
    assert_eq!(ended.outcome, Outcome::Failed);
    assert_eq!((ended.started_at_ms, ended.ended_at_ms), (5, 9));
    assert_eq!(ended.result.as_deref(), Some("No route"));
    assert_eq!(snapshot.finished_jobs[0].exit_code, Some(0));
    assert_eq!(snapshot.slots, Some((1, 8)));
}

#[test]
fn a_message_goes_to_its_subagent_and_an_unconfirmed_one_may_have_arrived() {
    let call = WorkCall::Message {
        request_id: 4,
        child_id: "child".into(),
        text: "look again".into(),
    };
    let (method, params) = call_request(&call, "s");
    assert_eq!(method, "work/message");
    assert_eq!(params["childId"], "child");
    assert_eq!(params["text"], "look again");
    assert_eq!(params["delivery"], "steer");
    let answered = |result: Value| match complete(call.clone(), &result, None, "s") {
        Some(WorkEvent::Action {
            status, message_id, ..
        }) => (status, message_id),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        answered(
            json!({"sessionId": "s", "status": "requested", "message": "", "messageId": "m1"})
        ),
        (ActionStatus::Requested, Some("m1".into()))
    );
    assert_eq!(
        answered(json!({"sessionId": "other", "status": "requested"})).0,
        ActionStatus::Uncertain
    );
}
