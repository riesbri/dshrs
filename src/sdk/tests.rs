use super::attachment::{OPENED_SESSION_LIMIT, REPLAY_TIMEOUT};
use super::calls::{BRIDGE_CALL_TIMEOUT, WORK_CALL_TIMEOUT};
use super::decode::{DIFF_HUNK_BYTES, DIFF_HUNKS, DIFF_TOTAL_BYTES};
use super::next_step::MAX_NEXT_STEP_SLOTS;
use super::operations::ADMISSION_TIMEOUT;
use super::process::{StdoutLine, stdout_line};
use super::requests::{MAX_DESCENDANT_CALL_BYTES, MAX_DESCENDANT_CALLS};
use super::*;
use crate::transport::Transport;
use crate::{
    attachments::Image,
    bridge::Refused,
    custom_wire, settings,
    transport::{
        AppliedDiffs, Approval, AuthPrompt, Catalog, Compaction, CompactionOutcome,
        Control as Operation, FileDiff, Inbound, ModelChange, Outcome, QueueClear, Queued, Reply,
        Secret, SessionInfo, SessionTitle, SessionUsage, SignInOutcome, Stream, SubagentOutcome,
        Todo, TodoStatus,
    },
    work::model as work,
};
use serde_json::Value;
use std::io::{self, BufRead};
use std::{
    io::{BufReader, Write},
    process::Command,
    sync::mpsc::sync_channel,
    thread,
    time::Instant,
};

fn pending(id: u64) -> PendingRequest {
    PendingRequest {
        id,
        send: None,
        deadline: Instant::now() + ADMISSION_TIMEOUT,
    }
}

fn pending_control(call: Control) -> PendingControl {
    PendingControl {
        call,
        send: None,
        deadline: Instant::now() + TOUCH_TIMEOUT,
    }
}

fn session() -> SdkSession {
    let log = std::env::temp_dir().join("dshrs-test.log");
    SdkSession {
        sdk: Sdk::spawn(Command::new("cat"), &log, Waker::detached()).unwrap(),
        session: "s".into(),
        log,
        initialize: None,
        admission: Some(pending(7)),
        admission_abandoned: false,
        admission_native: false,
        settlement: None,
        cwd_change: None,
        running: false,
        last_seq: None,
        call_times: Default::default(),
        closed: false,
        pending: VecDeque::new(),
        bridge_streak: 0,
        provisional: Provisional::default(),
        tickets: HashMap::new(),
        approval_audits: VecDeque::new(),
        descendant_calls: Default::default(),
        next_ticket: 0,
        controls: HashMap::new(),
        resume_on_ready: None,
        launch_route: "fixture/launch".into(),
        resume_lookup: None,
        resume_restore: None,
        restored_selection: None,
        subagents: Default::default(),
        descendants: Default::default(),
        shells: Default::default(),
        subagent_models: Default::default(),
        scheduling: Default::default(),
        bridge: None,
        bridge_due: None,
        _optimization: None,
        bridge_calls: HashMap::new(),
        sessions_generation: 0,
        opened_sessions: HashMap::new(),
        work_watch: None,
        work_active: false,
        resume: None,
        needs_session: false,
        fresh_session: false,
        history: None,
        replaying: false,
        compaction: Default::default(),
        steers: NextStep::default(),
        route: None,
        reapplied_selection: None,
        route_read_due: false,
        route_read_attempts: 0,
        model_unconfirmed: false,
        model_fence: false,
        profile: "sdk".into(),
    }
}

fn event(seq: u64, kind: &str, data: Value) -> Value {
    json!({"method": "session.event", "params": {"sessionId": "s",
            "event": {"type": kind, "seq": seq, "data": data}}})
}

fn event_in(session: &str, seq: u64, kind: &str, data: Value) -> Value {
    json!({"method": "session.event", "params": {"sessionId": session,
            "event": {"type": kind, "seq": seq, "data": data}}})
}

fn approval_request(id: Value, session: &str, call: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "approval/request",
            "params": {"sessionId": session, "callId": call, "toolName": "bash"}})
}

fn next_approval(sdk: &mut SdkSession) -> Approval {
    sdk.pending
        .drain(..)
        .find_map(|update| match update {
            Update::Approval(approval) => Some(approval),
            _ => None,
        })
        .expect("an approval update")
}

#[test]
fn launch_patches_put_embedded_overlay_before_user_patches_and_bridge_last() {
    let user = ["one.yml".into(), "two.yml".into()];
    let overlay = Path::new("/tmp/sdk-optimizations.yml");
    let bridge = Path::new("/tmp/bridge.yml");
    assert_eq!(
        launch_patches(Some(overlay), &user, Some(bridge)),
        [overlay, Path::new("one.yml"), Path::new("two.yml"), bridge]
    );
    assert_eq!(
        launch_patches(None, &user, Some(bridge)),
        [Path::new("one.yml"), Path::new("two.yml"), bridge]
    );
    assert_eq!(
        launch_patches(Some(overlay), &user, None),
        [overlay, Path::new("one.yml"), Path::new("two.yml")]
    );
}

/// Frames written through the pipe-sized buffer arrive whole, in
/// order and newline-delimited, both an ordinary frame and one larger
/// than the buffer (written directly, as an image's base64 is).
#[test]
fn buffered_stdin_frames_round_trip_intact() {
    let log = std::env::temp_dir().join("dshrs-buffered-stdin.log");
    let mut sdk = Sdk::spawn(Command::new("cat"), &log, Waker::detached()).unwrap();
    let large = "b".repeat(512 * 1024);
    let first = sdk
        .request("test/large", json!({"data": large}), TOUCH_TIMEOUT)
        .unwrap();
    let second = sdk
        .request("test/small", json!({"n": 1}), TOUCH_TIMEOUT)
        .unwrap();
    let mut echoed = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while echoed.len() < 2 {
        assert!(
            Instant::now() < deadline,
            "frames did not come back: {echoed:?}"
        );
        match sdk.next().unwrap() {
            Some(frame) => echoed.push(frame),
            None => thread::sleep(Duration::from_millis(1)),
        }
    }
    assert_eq!(echoed[0]["id"], first.id);
    assert_eq!(
        echoed[0]["params"]["data"].as_str().map(str::len),
        Some(large.len())
    );
    assert_eq!(
        echoed[1],
        json!({"jsonrpc": "2.0", "id": second.id, "method": "test/small", "params": {"n": 1}})
    );
}

/// A write to a Harness that has gone away fails without blocking
/// or panicking, closes the input and latches the failure, as before.
#[test]
fn buffered_stdin_write_failure_closes_the_input() {
    let log = std::env::temp_dir().join("dshrs-buffered-stdin-fail.log");
    let mut sdk = Sdk::spawn(Command::new("true"), &log, Waker::detached()).unwrap();
    sdk.owner.wait();
    let request = sdk.request(
        "test/large",
        json!({"data": "c".repeat(256 * 1024)}),
        TOUCH_TIMEOUT,
    );
    let deadline = Instant::now() + TOUCH_TIMEOUT;
    let error = loop {
        if let Some(error) = sdk.writer.take_failure() {
            break error;
        }
        assert!(
            Instant::now() < deadline,
            "writer did not publish the broken pipe"
        );
        thread::yield_now();
    };
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    if let Ok(request) = request {
        assert!(request.cancel(), "nothing reached the pipe");
    }
    assert!(sdk.request("test/after", json!({}), TOUCH_TIMEOUT).is_err());
}

// Consume exactly the first byte (so transmission is proven), then stop
// reading an oversized request until the test sends SIGCONT. Echo the
// byte back before cat so it sees every complete frame in order.
fn blocked_sdk() -> SdkSession {
    let mut sdk = session();
    sdk.admission = None;
    let log = std::env::temp_dir().join(format!("dshrs-stalled-{}.log", session_id().unwrap()));
    let mut command = Command::new("sh");
    command.args([
        "-c",
        r#"
            dd bs=1 count=1 of=/dev/null 2>/dev/null || exit 1
            printf '%s\n' '{"jsonrpc":"2.0","method":"test/first-byte"}'
            kill -STOP $$
            printf '{'
            exec cat
        "#,
    ]);
    sdk.sdk = Sdk::spawn(command, &log, Waker::detached()).unwrap();
    sdk
}

fn wait_for_stalled_reader(sdk: &SdkSession) {
    assert_eq!(
        sdk.sdk.output.recv_timeout(TOUCH_TIMEOUT).unwrap().unwrap()["method"],
        "test/first-byte"
    );
    let deadline = Instant::now() + TOUCH_TIMEOUT;
    let pid = sdk.sdk.owner.pid() as libc::pid_t;
    loop {
        let mut status = 0;
        // SAFETY: this tests the stop state of our owned child; no other
        // thread waits for this child and WNOHANG bounds each probe.
        let result = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG | libc::WUNTRACED) };
        if result == pid {
            assert!(libc::WIFSTOPPED(status));
            break;
        }
        assert_eq!(result, 0);
        assert!(Instant::now() < deadline, "mock Harness did not stop");
        thread::yield_now();
    }
}

fn release_reader(sdk: &SdkSession) {
    // SAFETY: PID belongs to the stopped Child we still own.
    assert_eq!(
        unsafe { libc::kill(sdk.sdk.owner.pid() as libc::pid_t, libc::SIGCONT) },
        0
    );
}

#[test]
fn stalled_queued_prompt_and_cwd_expire_as_unsent_and_never_appear_on_wire() {
    let mut sdk = blocked_sdk();
    let filler = sdk
        .sdk
        .request(
            "test/fill",
            json!({"data": "a".repeat(512 * 1024)}),
            TOUCH_TIMEOUT,
        )
        .unwrap();
    wait_for_stalled_reader(&sdk);
    assert!(!filler.cancel());
    sdk.submit("first draft", &[]).unwrap();
    sdk.expire_sdk_requests(sdk.admission.as_ref().unwrap().deadline);
    assert!(
        matches!(sdk.pending.pop_front(), Some(Update::Rejected(reason)) if reason.contains("not") || reason.contains("before"))
    );
    assert!(sdk.admission.is_none() && !sdk.admission_abandoned);
    sdk.set_cwd("/unsent").unwrap();
    sdk.expire_sdk_requests(sdk.cwd_change.as_ref().unwrap().deadline);
    assert!(
        matches!(sdk.pending.pop_front(), Some(Update::CwdFailed(reason)) if reason.contains("before"))
    );
    assert!(!sdk.closed);
    let probe = sdk
        .sdk
        .request("test/probe", Value::Null, TOUCH_TIMEOUT)
        .unwrap();
    release_reader(&sdk);
    for id in [filler.id, probe.id] {
        let frame = sdk.sdk.output.recv_timeout(TOUCH_TIMEOUT).unwrap().unwrap();
        assert_eq!(frame["id"], id);
    }
}

#[test]
fn new_recovers_from_started_uncertainty_before_stdin_drains() {
    let mut sdk = blocked_sdk();
    let image = Image {
        name: "shot.png".into(),
        mime: "image/png",
        bytes: 390 * 1024,
        data: "A".repeat(520 * 1024).into(),
        file: None,
    };
    sdk.submit("original", &[image]).unwrap();
    let old = sdk.session.clone();
    let admission = sdk.admission.as_ref().unwrap();
    let id = admission.id;
    wait_for_stalled_reader(&sdk);
    sdk.expire_sdk_requests(admission.deadline);
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::AdmissionUncertain(_))
    ));
    sdk.tickets.insert(
        1,
        Ticket {
            id: json!("old-question"),
            kind: TicketKind::Question("old-request".into()),
        },
    );
    let new = sdk
        .new_session()
        .unwrap()
        .expect("/new must not wait for the pipe");
    assert_ne!(new, old);
    assert!(sdk.admission.is_none() && !sdk.admission_abandoned);
    sdk.submit("successor", &[]).unwrap();
    let successor = sdk.admission.as_ref().unwrap().id;
    release_reader(&sdk);
    let recv = || sdk.sdk.output.recv_timeout(TOUCH_TIMEOUT).unwrap().unwrap();
    let original = recv();
    assert_eq!(original["id"], id);
    assert_eq!(original["params"]["sessionId"], old);
    assert_eq!(
        recv(),
        json!({"jsonrpc":"2.0", "id":"old-question", "result":{"cancelled":true}})
    );
    let resumed = recv();
    assert_eq!(resumed["id"], successor);
    assert_eq!(resumed["params"]["sessionId"], new);
    sdk.translate(&json!({"id":id,"result":{"messageId":"old"}}))
        .unwrap();
    assert!(
        sdk.pending.is_empty(),
        "late original receipt cannot reach the successor"
    );
}

#[test]
fn approval_answers_survive_ordinary_backpressure_and_exhaustion_disconnects() {
    let mut sdk = blocked_sdk();
    let filler = sdk
        .sdk
        .request(
            "test/fill",
            json!({"data": "a".repeat(512 * 1024)}),
            TOUCH_TIMEOUT,
        )
        .unwrap();
    wait_for_stalled_reader(&sdk);
    let mut waiting = Vec::new();
    while let Ok(request) = sdk.sdk.request("test/ordinary", Value::Null, TOUCH_TIMEOUT) {
        waiting.push(request);
        assert!(waiting.len() <= 64);
    }
    sdk.request_from_harness(
        "approval/request",
        json!("answer"),
        &json!({"sessionId": "s"}),
    )
    .unwrap();
    let Some(Update::Approval(approval)) = sdk.pending.pop_front() else {
        panic!("approval missing")
    };
    sdk.respond(approval.ticket, Reply::Approval(Outcome::AllowOnce))
        .unwrap();
    assert!(!sdk.closed);
    drop(waiting);
    release_reader(&sdk);
    assert!(!filler.cancel());
    observe_sdk_request(&sdk, "test/fill");
    let response = sdk.sdk.output.recv_timeout(TOUCH_TIMEOUT).unwrap().unwrap();
    assert_eq!(
        response,
        json!({"jsonrpc":"2.0", "id":"answer", "result":{"outcome":"allowed-once"}})
    );

    let mut sdk = blocked_sdk();
    let _filler = sdk
        .sdk
        .request(
            "test/fill",
            json!({"data": "a".repeat(512 * 1024)}),
            TOUCH_TIMEOUT,
        )
        .unwrap();
    wait_for_stalled_reader(&sdk);
    for id in 0..64 {
        sdk.sdk.respond(json!(id), Value::Null).unwrap();
    }
    sdk.request_from_harness(
        "approval/request",
        json!("refused"),
        &json!({"sessionId": "s"}),
    )
    .unwrap();
    let Some(Update::Approval(approval)) = sdk.pending.pop_front() else {
        panic!("approval missing")
    };
    let failure = sdk
        .respond(approval.ticket, Reply::Approval(Outcome::AllowOnce))
        .unwrap_err();
    assert!(failure.to_string().contains("response not sent"));
    assert!(
        matches!(sdk.poll_update().unwrap(), Some(Update::Disconnected(reason)) if reason.contains("response not sent"))
    );
    assert!(sdk.poll_update().unwrap().is_none());
    release_reader(&sdk);
}

#[test]
fn impossible_settlement_refusal_disconnects_without_faking_settlement() {
    let mut sdk = blocked_sdk();
    let _filler = sdk
        .sdk
        .request(
            "test/fill",
            json!({"data": "a".repeat(512 * 1024)}),
            TOUCH_TIMEOUT,
        )
        .unwrap();
    wait_for_stalled_reader(&sdk);
    // Force an invariant violation by occupying the private slot outside
    // the session. Real query receipts cannot overtake the previous wait.
    let _rogue_wait = sdk.sdk.wait("old").unwrap();
    sdk.admission = Some(pending(999));
    let error = sdk
        .translate(&json!({"id":999,"result":{"kind":"prompt","messageId":"accepted"}}))
        .unwrap_err();
    sdk.close(error);
    assert_eq!(sdk.poll_update().unwrap(), Some(Update::Accepted));
    assert!(
        matches!(sdk.poll_update().unwrap(), Some(Update::Disconnected(reason)) if reason.contains("settlement cannot be observed"))
    );
    assert!(sdk.poll_update().unwrap().is_none());
    release_reader(&sdk);
}

fn observe_sdk_request(sdk: &SdkSession, method: &str) {
    let frame = sdk.sdk.output.recv_timeout(TOUCH_TIMEOUT).unwrap().unwrap();
    assert_eq!(frame["method"], method);
}

fn wait_for_update(sdk: &mut SdkSession) -> Update {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(update) = sdk.poll_update().unwrap() {
            return update;
        }
        assert!(
            Instant::now() < deadline,
            "mock bridge/SDK did not send an update"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

fn mock_provider_bridge(sdk: &mut SdkSession) -> BufReader<std::os::unix::net::UnixStream> {
    let bridge = Bridge::prepare(crate::wake::Waker::detached()).unwrap();
    let socket = bridge
        .patch()
        .unwrap()
        .with_file_name(crate::bridge::SOCKET_FILE);
    let peer = std::os::unix::net::UnixStream::connect(socket).unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    sdk.bridge = Some(bridge);
    let mut peer = BufReader::new(peer);
    send_bridge_frame(
        &mut peer,
        json!({"method": "bridge/ready", "params": {"version": 6}}),
    );
    assert_eq!(wait_for_update(sdk), Update::Bridge(true));
    peer
}

/// The next bridge request other than the footer's Work watch.
fn next_bridge_request(peer: &mut BufReader<std::os::unix::net::UnixStream>) -> Value {
    loop {
        let mut line = String::new();
        peer.read_line(&mut line).unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        if request["method"] != "work/watch" {
            return request;
        }
    }
}

/// Answers the pre-resume saved-route lookup with `saved` (or no selection)
/// and lets the resulting SDK resume request be inspected.
fn reply_resume_route(
    sdk: &mut SdkSession,
    peer: &mut BufReader<std::os::unix::net::UnixStream>,
    saved: Option<Value>,
) {
    let request = loop {
        let request = next_bridge_request(peer);
        if request["method"] == "session/route" {
            break request;
        }
    };
    sdk.bridge_frame(&json!({"id": request["id"], "result": {"current": saved}}))
        .unwrap();
}

#[test]
fn custom_provider_calls_correlate_by_request_id_and_survive_new_sessions() {
    let mut sdk = session();
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.control(Operation::Custom {
        request_id: 7,
        call: custom_wire::CustomCall::Describe {
            provider: Some("gw".into()),
        },
    })
    .unwrap();
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "providers/custom/describe");
    assert_eq!(request["params"], json!({"provider": "gw"}));
    // Profile-wide: a session switch does not retire it.
    assert!(
        !BridgeCall::Custom {
            request_id: 7,
            call: custom_wire::CustomCall::Cancel { generation: 1 },
        }
        .session_scoped()
    );
    send_bridge_frame(
        &mut peer,
        json!({"id": request["id"], "result": {"capable": true, "revision": 3,
                "protocols": ["openai-completions"], "levels": [], "modalities": ["text"],
                "discovery": true,
                "route": {"provider": "gw", "models": [{"id": "ns/a"}], "headers": ["X-T"]}}}),
    );
    let Update::Custom { request_id, result } = wait_for_update(&mut sdk) else {
        panic!("custom reply")
    };
    assert_eq!(request_id, 7);
    let Ok(custom_wire::CustomReply::Described(caps)) = result else {
        panic!("described")
    };
    assert_eq!(caps.revision, 3);
    assert_eq!(caps.route.unwrap().models[0].id, "ns/a");
}

#[test]
fn a_custom_write_that_timed_out_after_sending_is_unconfirmed() {
    let mut sdk = session();
    let mut peer = mock_provider_bridge(&mut sdk);
    let save = custom_wire::SaveRequest {
        create: false,
        provider: "gw".into(),
        revision: 1,
        display_name: Some(Some("G".into())),
        base_url: None,
        api: None,
        models: None,
        key: Some(Secret::new("sk-synthetic-sdk".into())),
        credential: custom_wire::Credential::Keep,
        expect_ref: None,
        confirmed: None,
    };
    sdk.control(Operation::Custom {
        request_id: 1,
        call: custom_wire::CustomCall::Save(Box::new(save)),
    })
    .unwrap();
    sdk.control(Operation::Custom {
        request_id: 2,
        call: custom_wire::CustomCall::Describe { provider: None },
    })
    .unwrap();
    let first = next_bridge_request(&mut peer);
    assert_eq!(first["params"]["key"], "sk-synthetic-sdk");
    next_bridge_request(&mut peer);
    sdk.expire_bridge_calls(Instant::now() + Duration::from_secs(60));
    let mut outcomes = vec![];
    while let Some(update) = sdk.poll_update().unwrap() {
        if let Update::Custom { request_id, result } = update {
            outcomes.push((request_id, result.unwrap_err().unconfirmed));
        }
    }
    outcomes.sort_unstable();
    assert_eq!(outcomes, vec![(1, true), (2, false)]);
}

#[test]
fn settings_calls_translate_correlate_and_parse_replies() {
    let mut sdk = session();
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.control(Operation::Settings {
        request_id: 7,
        call: settings::SettingsCall::List,
    })
    .unwrap();
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "settings/describe");
    assert_eq!(request["params"], json!({}));
    assert!(
        !BridgeCall::Settings {
            request_id: 7,
            call: settings::SettingsCall::List,
        }
        .session_scoped()
    );
    send_bridge_frame(
        &mut peer,
        json!({"id": request["id"], "result": {
            "capable": true,
            "settings": [{
                "id": "deepseek-official.modelsTimeoutMs",
                "value": 5000,
                "baseValue": 5000,
                "baseSource": "default",
                "source": "default",
                "revision": 0,
                "editable": true,
            }],
        }}),
    );
    let Update::Settings { request_id, result } = wait_for_update(&mut sdk) else {
        panic!("settings reply");
    };
    assert_eq!(request_id, 7);
    let settings::SettingsReply::Snapshot(snapshot) = result.unwrap() else {
        panic!("snapshot reply");
    };
    assert!(snapshot.capable);
    assert_eq!(snapshot.settings.len(), 1);
    assert_eq!(snapshot.settings[0].value, 5000.0);

    sdk.control(Operation::Settings {
        request_id: 8,
        call: settings::SettingsCall::Update {
            id: settings::SettingId::DeepSeekApiKeyModelTimeout,
            action: settings::SettingsAction::Set(300.0),
            revision: 0,
        },
    })
    .unwrap();
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "settings/update");
    assert_eq!(
        request["params"],
        json!({
            "id": "deepseek-official.modelsTimeoutMs",
            "action": "set",
            "value": 300.0,
            "revision": 0,
        })
    );
    send_bridge_frame(
        &mut peer,
        json!({"id": request["id"], "result": {
            "outcome": "updated",
            "id": "deepseek-official.modelsTimeoutMs",
            "setting": {
                "id": "deepseek-official.modelsTimeoutMs",
                "value": 300,
                "baseValue": 5000,
                "baseSource": "default",
                "source": "user",
                "revision": 1,
                "editable": true,
            },
        }}),
    );
    let Update::Settings { request_id, result } = wait_for_update(&mut sdk) else {
        panic!("settings update reply");
    };
    assert_eq!(request_id, 8);
    assert!(matches!(
        result.unwrap(),
        settings::SettingsReply::Outcome(settings::SettingsOutcome::Updated {
            setting: Some(setting),
        }) if setting.value == 300.0
    ));

    // Malformed replies never produce partial state; writes report that
    // they are unconfirmed while reads are a confirmed failure.
    sdk.control(Operation::Settings {
        request_id: 9,
        call: settings::SettingsCall::List,
    })
    .unwrap();
    let request = next_bridge_request(&mut peer);
    send_bridge_frame(&mut peer, json!({"id": request["id"], "result": "bad"}));
    let Update::Settings { request_id, result } = wait_for_update(&mut sdk) else {
        panic!("malformed read reply");
    };
    assert_eq!(request_id, 9);
    assert!(!result.unwrap_err().unconfirmed);

    sdk.control(Operation::Settings {
        request_id: 10,
        call: settings::SettingsCall::Update {
            id: settings::SettingId::DeepSeekAccountModelTimeout,
            action: settings::SettingsAction::Reset,
            revision: 2,
        },
    })
    .unwrap();
    let request = next_bridge_request(&mut peer);
    assert_eq!(
        request["params"],
        json!({
            "id": "deepseek-account.modelsTimeoutMs",
            "action": "reset",
            "revision": 2,
        })
    );
    send_bridge_frame(&mut peer, json!({"id": request["id"], "result": "bad"}));
    let Update::Settings { request_id, result } = wait_for_update(&mut sdk) else {
        panic!("malformed write reply");
    };
    assert_eq!(request_id, 10);
    assert!(result.unwrap_err().unconfirmed);
}

#[test]
fn a_settings_write_that_timed_out_after_sending_is_unconfirmed() {
    let mut sdk = session();
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.control(Operation::Settings {
        request_id: 1,
        call: settings::SettingsCall::Update {
            id: settings::SettingId::DeepSeekApiKeyModelTimeout,
            action: settings::SettingsAction::Set(300.0),
            revision: 0,
        },
    })
    .unwrap();
    sdk.control(Operation::Settings {
        request_id: 2,
        call: settings::SettingsCall::List,
    })
    .unwrap();
    let _first = next_bridge_request(&mut peer);
    let _second = next_bridge_request(&mut peer);
    sdk.expire_bridge_calls(Instant::now() + Duration::from_secs(60));
    let mut outcomes = vec![];
    while let Some(update) = sdk.poll_update().unwrap() {
        if let Update::Settings { request_id, result } = update {
            outcomes.push((request_id, result.unwrap_err().unconfirmed));
        }
    }
    outcomes.sort_unstable();
    assert_eq!(outcomes, vec![(1, true), (2, false)]);
}

fn send_bridge_frame(peer: &mut BufReader<std::os::unix::net::UnixStream>, frame: Value) {
    writeln!(peer.get_mut(), "{frame}").unwrap();
}

fn provider_wire_id(peer: &mut BufReader<std::os::unix::net::UnixStream>) -> u64 {
    loop {
        let mut line = String::new();
        peer.read_line(&mut line).unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        // The transport raises the footer's Work watch when the bridge
        // announces readiness; it is unrelated to this provider read.
        if request["method"] == "work/watch" {
            continue;
        }
        assert_eq!(request["method"], "providers/list");
        return request["id"].as_u64().unwrap();
    }
}

/// A connected bridge whose `bridge/ready` has not been sent yet.
fn mock_unready_bridge(sdk: &mut SdkSession) -> BufReader<std::os::unix::net::UnixStream> {
    let bridge = Bridge::prepare(crate::wake::Waker::detached()).unwrap();
    let socket = bridge
        .patch()
        .unwrap()
        .with_file_name(crate::bridge::SOCKET_FILE);
    let peer = std::os::unix::net::UnixStream::connect(socket).unwrap();
    peer.set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    sdk.bridge = Some(bridge);
    BufReader::new(peer)
}

#[test]
fn invisible_bridge_flood_exhausts_shared_budget_and_preserves_wire_order() {
    let mut sdk = session();
    let _peer = mock_provider_bridge(&mut sdk);
    assert!(sdk.poll_update().unwrap().is_none());
    let bridge = sdk.bridge.as_mut().unwrap().test_inbound();
    let (send, output) = sync_channel(16);
    sdk.sdk.output = output;
    let delta = |session, text| {
        json!({"method": "session/stream",
            "params": {"sessionId": session, "attemptId": "other:1", "kind": "text", "text": text}})
    };
    for _ in 0..22 {
        bridge(delta("other", "invisible"));
    }
    bridge(json!({"method": "session/stream",
            "params": {"sessionId": "s", "attemptId": "s:1", "kind": "start", "startOffset": 2}}));
    for text in ["first", "second"] {
        bridge(json!({"method": "session/stream",
                "params": {"sessionId": "s", "attemptId": "s:1", "kind": "text", "text": text}}));
    }
    send.send(Ok(event(
        1,
        "approval/asked",
        json!({"id":"a", "callId":"c", "toolName":"write"}),
    )))
    .unwrap();
    send.send(Ok(json!({"method":"approval/request", "id":"ask",
            "params":{"sessionId":"s", "callId":"c", "toolName":"write"}})))
        .unwrap();
    send.send(Ok(event(
        2,
        "approval/decided",
        json!({"id":"a", "outcome":"cancelled"}),
    )))
    .unwrap();

    // Sixteen bridge frames and one SDK frame consume the turn's allowance.
    let mut raw = 17;
    assert!(matches!(sdk.poll(&mut raw).unwrap(), Inbound::Exhausted));
    assert_eq!(raw, 0);
    assert!(matches!(sdk.poll(&mut raw).unwrap(), Inbound::Exhausted));

    // The next allowance delivers both sources without reordering either
    // wire: the accepted start and its two deltas stay FIFO, and both
    // approvals settle after them.
    raw = 64;
    let mut updates = Vec::new();
    while let Inbound::Update(update) = sdk.poll(&mut raw).unwrap() {
        updates.push(update);
    }
    let labels: Vec<_> = updates.iter().map(update_label).collect();
    assert_eq!(
        labels.iter().filter(|label| **label == "start").count(),
        1,
        "{labels:?}"
    );
    assert_eq!(
        labels.iter().filter(|label| **label == "delta").count(),
        2,
        "{labels:?}"
    );
    let first = labels.iter().position(|label| *label == "delta").unwrap();
    let start = labels.iter().position(|label| *label == "start").unwrap();
    assert!(start < first, "{labels:?}");
    let approval = labels
        .iter()
        .position(|label| *label == "commit")
        .unwrap_or(usize::MAX);
    assert!(
        labels.iter().any(|label| matches!(*label, "other")),
        "{labels:?}"
    );
    let _ = approval;
    assert_eq!(
        updates
            .iter()
            .filter(|update| matches!(update,
                Update::Approval(a) if a.ticket == 1))
            .count(),
        1
    );
    assert_eq!(
        updates
            .iter()
            .filter(|update| matches!(update, Update::ApprovalSettled { ticket: 1 }))
            .count(),
        1
    );
    sdk.respond(1, Reply::Approval(Outcome::AllowOnce)).unwrap();
}

#[test]
fn bridge_advances_with_invisible_sdk_frames_waiting() {
    let mut sdk = session();
    let _peer = mock_provider_bridge(&mut sdk);
    assert!(sdk.poll_update().unwrap().is_none());
    let bridge = sdk.bridge.as_mut().unwrap().test_inbound();
    let (send, output) = sync_channel(16);
    sdk.sdk.output = output;
    for _ in 0..16 {
        send.send(Ok(json!({"method":"ignored"}))).unwrap();
    }
    let mut raw = 2;
    assert!(matches!(sdk.poll(&mut raw).unwrap(), Inbound::Exhausted));
    bridge(
        json!({"method":"session/stream", "params":{"sessionId":"s", "attemptId":"s:1", "kind":"start", "startOffset":1}}),
    );
    raw = 2;
    assert!(matches!(
        sdk.poll(&mut raw).unwrap(),
        Inbound::Update(Update::Stream(Stream::Start))
    ));
    assert_eq!(raw, 1);
    assert!(matches!(sdk.poll(&mut raw).unwrap(), Inbound::Exhausted));
}

/// A deterministic two-wire view of the one attached session. Frames are
/// preloaded into the transports, so no socket or thread timing influences
/// ordering; the app is the real one, drawn through the real renderer.
struct Wire {
    sdk: SdkSession,
    app: crate::app::App,
    output: std::sync::mpsc::SyncSender<io::Result<Value>>,
    bridge: Box<dyn Fn(Value)>,
    _peer: BufReader<std::os::unix::net::UnixStream>,
    last_click: Option<std::time::Instant>,
}

impl Wire {
    fn new() -> Self {
        let mut sdk = session();
        let peer = mock_provider_bridge(&mut sdk);
        assert!(sdk.poll_update().unwrap().is_none());
        let bridge = sdk.bridge.as_mut().unwrap().test_inbound();
        let (output, frames) = sync_channel(64);
        sdk.sdk.output = frames;
        let mut app = crate::app::App::new(crate::Info {
            session: "s".into(),
            model: "fixture/fixture".into(),
            cwd: "/tmp".into(),
        });
        app.apply(Update::Ready);
        Self {
            sdk,
            app,
            output,
            bridge: Box::new(bridge),
            _peer: peer,
            last_click: None,
        }
    }

    fn sdk_frame(&self, frame: Value) {
        self.output.send(Ok(frame)).unwrap();
    }

    fn stream(&self, frame: Value) {
        (self.bridge)(frame);
    }

    fn start(&self, attempt: &str, offset: u64) {
        self.start_in("s", attempt, offset);
    }

    fn start_in(&self, session: &str, attempt: &str, offset: u64) {
        self.stream(json!({"method": "session/stream", "params": {
                "sessionId": session, "attemptId": attempt, "kind": "start", "startOffset": offset}}));
    }

    fn text(&self, attempt: &str, text: &str) {
        self.stream(json!({"method": "session/stream", "params": {
                "sessionId": "s", "attemptId": attempt, "kind": "text", "text": text}}));
    }

    fn end(&self, attempt: &str, outcome: Value) {
        self.stream(json!({"method": "session/stream", "params": {
                "sessionId": "s", "attemptId": attempt, "kind": "end", "outcome": outcome}}));
    }

    fn committed(&self, attempt: &str, seq: u64) {
        self.end(
            attempt,
            json!({"kind": "committed", "eventType": "assistant/message", "seq": seq}),
        );
    }

    fn reasoning(&self, attempt: &str, text: &str) {
        self.stream(json!({"method": "session/stream", "params": {
                "sessionId": "s", "attemptId": attempt, "kind": "reasoning", "text": text}}));
    }

    fn tool(&self, attempt: &str, index: u64, name: Option<&str>, bytes: u64) {
        let mut params = json!({
                "sessionId": "s", "attemptId": attempt, "kind": "tool", "index": index, "bytes": bytes});
        if let Some(name) = name {
            params["name"] = json!(name);
        }
        self.stream(json!({"method": "session/stream", "params": params}));
    }

    fn preparing(&self) -> Option<String> {
        self.app.preparing().map(crate::live::LiveTool::status)
    }

    /// A committed `assistant/message` carrying only reasoning.
    fn thought(&self, seq: u64, text: &str) {
        self.event(
            seq,
            "assistant/message",
            json!({"turn": 1, "step": 1,
                "message": {"content": [{"type": "reasoning", "text": text}]}}),
        );
    }

    /// Clicks the streaming thought's `✻` as drawn on an 80×24 screen.
    fn click_marker(&mut self) {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::view::render(&mut self.app, frame))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let (x, y) = (0..24)
            .flat_map(|y| (0..80).map(move |x| (x, y)))
            .find(|&(x, y)| buffer[(x, y)].symbol() == "✻")
            .expect("a thought marker");
        // Each click a second after the last, so none is a double-click.
        let now = self
            .last_click
            .map_or_else(std::time::Instant::now, |last| {
                last + std::time::Duration::from_secs(1)
            });
        self.last_click = Some(now);
        assert!(self.app.mouse_down_at(x, y, now));
        assert_eq!(self.app.mouse_up_at(x, y, now), None);
    }

    /// Whether the committed thought containing `text` is expanded.
    fn committed_thought_expanded(&mut self, text: &str) -> Option<bool> {
        self.app.transcript.thought_expanded(text)
    }

    fn abandoned(&self, attempt: &str) {
        self.end(attempt, json!({"kind": "abandoned"}));
    }

    fn invisible(&self, count: usize) {
        for _ in 0..count {
            self.stream(json!({"method": "session/stream", "params": {
                    "sessionId": "unattached", "attemptId": "unattached:1", "kind": "text", "text": "invisible"}}));
        }
    }

    fn event(&self, seq: u64, kind: &str, data: Value) {
        self.sdk_frame(event(seq, kind, data));
    }

    fn message(&self, seq: u64, turn: u64, text: &str) {
        self.event(
            seq,
            "assistant/message",
            json!({"turn": turn, "step": 1,
                "message": {"content": [{"type": "text", "text": text}]}}),
        );
    }

    /// Applies every queued update and returns their labels in order.
    fn pump(&mut self) -> Vec<&'static str> {
        let updates = drain_poll(&mut self.sdk);
        let order = updates.iter().map(update_label).collect();
        for update in updates {
            self.app.apply(update);
        }
        order
    }

    fn provisional(&mut self, text: &str) -> bool {
        self.app.layout_live(
            80,
            crate::transcript::View::default(),
            std::time::Instant::now(),
        );
        self.app
            .live_rows
            .lines
            .iter()
            .any(|row| row.to_string().contains(text))
    }

    /// Final rendered copies of `text` across the whole screen.
    fn copies(&mut self, text: &str) -> usize {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::view::render(&mut self.app, frame))
            .unwrap();
        terminal.backend().to_string().matches(text).count()
    }

    fn committed_cells(&self, text: &str) -> usize {
        self.app
            .transcript
            .cells()
            .filter(|cell| matches!(cell, crate::transcript::Cell::Assistant(t) if t == text))
            .count()
    }
}

fn update_label(update: &Update) -> &'static str {
    match update {
        Update::Stream(Stream::Start) => "start",
        Update::Stream(Stream::Text(_)) => "delta",
        Update::Stream(Stream::Reasoning(_)) => "reasoning",
        Update::Stream(Stream::Tool { .. }) => "tool",
        Update::Stream(Stream::Clear) => "clear",
        Update::Reply(_) => "commit",
        Update::Settled { .. } => "settled",
        _ => "other",
    }
}

#[test]
fn queued_stream_cannot_reappear_after_an_sdk_commit() {
    let mut wire = Wire::new();
    wire.event(1, "turn/start", json!({"turn": 1}));
    wire.sdk.settlement = Some(PendingWait { id: 8, _send: None });
    // Enough invisible bridge frames that the four SDK frames overtake the
    // old preview at the 8:1 scheduling ratio. The old preview is queued
    // first, exactly as a reader that dequeued it earlier would leave it.
    wire.invisible(48);
    wire.start("attempt-1", 2);
    wire.text("attempt-1", "commit-once");
    wire.committed("attempt-1", 2);
    wire.message(2, 1, "commit-once");
    wire.event(
        3,
        "turn/end",
        json!({"turn": 1, "reason": {"kind": "completed"}}),
    );
    wire.sdk_frame(
        json!({"method": "session.status", "params": {"sessionId": "s", "status": "idle"}}),
    );
    wire.sdk_frame(json!({"id": 8, "result": {}}));

    // The commit is applied before these older bridge frames are even
    // dequeued, so the stale start is rejected outright.
    let order = wire.pump();
    assert!(
        !order.contains(&"start") && !order.contains(&"delta"),
        "{order:?}"
    );
    assert!(
        order.contains(&"commit") && order.contains(&"settled"),
        "{order:?}"
    );
    assert_eq!(wire.committed_cells("commit-once"), 1);
    assert!(!wire.provisional("commit-once"));
    assert_eq!(wire.copies("commit-once"), 1);
    assert!(!wire.app.busy());
}

#[test]
fn late_stream_cannot_reappear_after_sdk_settlement() {
    let mut wire = Wire::new();
    wire.event(1, "turn/start", json!({"turn": 1}));
    wire.sdk.settlement = Some(PendingWait { id: 8, _send: None });
    wire.message(2, 1, "commit-once");
    wire.event(
        3,
        "turn/end",
        json!({"turn": 1, "reason": {"kind": "completed"}}),
    );
    wire.sdk_frame(
        json!({"method": "session.status", "params": {"sessionId": "s", "status": "idle"}}),
    );
    wire.sdk_frame(json!({"id": 8, "result": {}}));
    let order = wire.pump();
    assert!(order.contains(&"settled"), "{order:?}");

    // Both readers published out of order: the whole old attempt arrives
    // only now. It must be rejected, not reopened over the committed reply.
    wire.start("attempt-1", 2);
    wire.text("attempt-1", "commit-once");
    wire.committed("attempt-1", 2);
    assert!(wire.pump().is_empty());
    assert!(!wire.provisional("commit-once"));
    assert_eq!(wire.committed_cells("commit-once"), 1);
    assert_eq!(wire.copies("commit-once"), 1);
    assert!(!wire.app.busy());
}

/// One turn whose first attempt streams `alpha` and is expanded by a
/// click on its marker.
fn expanded_alpha() -> Wire {
    let mut wire = Wire::new();
    wire.event(1, "turn/start", json!({"turn": 1}));
    wire.pump();
    wire.start("attempt-a", 2);
    wire.reasoning("attempt-a", "alpha\nalpha details");
    wire.pump();
    wire.click_marker();
    assert_eq!(wire.copies("alpha details"), 1);
    wire
}

#[test]
fn an_expanded_thought_reaches_its_commit_in_either_delivery_order() {
    // The bridge confirms the commit before the SDK event arrives.
    let mut wire = expanded_alpha();
    wire.committed("attempt-a", 2);
    wire.pump();
    wire.thought(2, "alpha\nalpha details");
    wire.pump();
    assert!(!wire.provisional("alpha"));
    assert_eq!(wire.copies("alpha details"), 1);

    // The SDK event retires the preview first; the confirmation follows.
    let mut wire = expanded_alpha();
    wire.thought(2, "alpha\nalpha details");
    wire.pump();
    wire.committed("attempt-a", 2);
    wire.pump();
    assert_eq!(wire.copies("alpha details"), 1);
}

#[test]
fn a_delayed_commit_keeps_its_expansion_across_a_newer_stream() {
    // The inverse of `older_sdk_commit_cannot_clear_a_newer_stream`: the
    // older attempt is the expanded one.
    let mut wire = expanded_alpha();
    wire.committed("attempt-a", 2);
    wire.start("attempt-b", 10);
    wire.reasoning("attempt-b", "beta\nbeta details");
    wire.pump();
    assert!(wire.provisional("beta"));
    wire.thought(2, "alpha\nalpha details");
    wire.pump();
    // A opens expanded; B is still streaming, collapsed and untouched.
    assert_eq!(wire.copies("alpha details"), 1);
    assert!(wire.provisional("beta"));
    // One row, of which nothing but the latest line shows.
    assert_eq!(wire.copies("beta"), 1);
}

#[test]
fn a_superseding_message_never_inherits_an_expansion() {
    // B's message retires the expanded A preview before the bridge
    // reports A abandoned: retirement is not ownership.
    let mut wire = expanded_alpha();
    wire.thought(2, "beta\nbeta details");
    wire.pump();
    wire.abandoned("attempt-a");
    wire.start("attempt-b", 2);
    wire.committed("attempt-b", 2);
    wire.pump();
    assert_eq!(wire.copies("beta details"), 0);
    assert_eq!(wire.copies("alpha details"), 0);
}

#[test]
fn a_late_confirmation_finds_its_commit_after_the_sdk_moved_on() {
    // The SDK gets two messages ahead of the bridge (bridge FIFO holds).
    let mut wire = expanded_alpha();
    wire.thought(2, "alpha\nalpha details");
    wire.event(
        3,
        "tool/call",
        json!({"callId": "c1", "name": "bash", "arguments": "{}"}),
    );
    wire.event(
        4,
        "tool/result",
        json!({"message": {"toolCallId": "c1", "content": [{"type": "text", "text": "ok"}]}}),
    );
    wire.thought(5, "beta\nbeta details");
    wire.pump();
    wire.committed("attempt-a", 2);
    wire.start("attempt-b", 5);
    wire.committed("attempt-b", 5);
    wire.pump();
    assert_eq!(wire.copies("alpha details"), 1);
    assert_eq!(wire.copies("beta details"), 0);
}

/// `count` streams, each expanded and confirmed before the next starts,
/// then one more stream, then their commits in order.
fn confirmed_streams_ahead_of_the_sdk(count: u64) -> Wire {
    let mut wire = Wire::new();
    wire.event(1, "turn/start", json!({"turn": 1}));
    wire.pump();
    for n in 0..count {
        let attempt = format!("attempt-{n}");
        wire.start(&attempt, 2 + n * 10);
        wire.reasoning(&attempt, &format!("thought {n}\ndetail {n:02}"));
        wire.pump();
        wire.click_marker();
        wire.committed(&attempt, 2 + n * 10);
        wire.pump();
    }
    wire.start("attempt-last", 2 + count * 10);
    wire.pump();
    for n in 0..count {
        wire.thought(2 + n * 10, &format!("thought {n}\ndetail {n:02}"));
        wire.pump();
    }
    wire
}

#[test]
fn confirmed_expansions_wait_until_their_commit_arrives() {
    let mut wire = confirmed_streams_ahead_of_the_sdk(5);
    for n in 0..5 {
        let detail = format!("detail {n:02}");
        assert_eq!(wire.committed_thought_expanded(&detail), Some(true), "{n}");
    }
}

#[test]
fn pending_expansions_overflow_by_forgetting_the_oldest() {
    // A documented bound, not a delivery guarantee: beyond 32 streams
    // ahead of the SDK the oldest expansion is lost, never moved.
    let mut wire = confirmed_streams_ahead_of_the_sdk(33);
    assert_eq!(wire.committed_thought_expanded("detail 00"), Some(false));
    for n in 1..33 {
        let detail = format!("detail {n:02}");
        assert_eq!(wire.committed_thought_expanded(&detail), Some(true), "{n}");
    }
}

#[test]
fn older_sdk_commit_cannot_clear_a_newer_stream() {
    let mut wire = Wire::new();
    // One turn, two steps. Step 1 starts at offset 2 and commits its
    // assistant message at seq 2. Its tool/step events occupy seq 3–9, so
    // step 2's attempt starts at offset 10. Stdout is FIFO, so if seq 2 is
    // still unread, 3–9 are behind it too; the bridge can deliver step 2
    // first. This is a valid durable sequence, not a fabricated older seq
    // inside a later turn.
    wire.event(1, "turn/start", json!({"turn": 1}));
    wire.start("attempt-1", 2);
    wire.text("attempt-1", "first step");
    wire.start("attempt-2", 10);
    wire.text("attempt-2", "next-live-reply");
    wire.pump();
    assert!(wire.provisional("next-live-reply"));

    // The step-1 commit is appended before attempt 2 started, but stdout
    // delivers it after the newer bridge frames. It must be recorded, and
    // it must not clear the newer preview.
    wire.message(2, 1, "old-step");
    let order = wire.pump();
    assert!(order.contains(&"commit"), "{order:?}");
    assert_eq!(wire.committed_cells("old-step"), 1);
    assert!(wire.provisional("next-live-reply"));
    assert!(!wire.provisional("old-step"));
}

#[test]
fn retries_at_the_same_step_stream_again() {
    let mut wire = Wire::new();
    wire.event(1, "turn/start", json!({"turn": 1}));
    wire.start("attempt-1", 2);
    wire.text("attempt-1", "first try");
    wire.abandoned("attempt-1");
    assert!(wire.pump().contains(&"clear"));
    assert!(!wire.provisional("first try"));

    // A failed attempt appends `assistant/attempt` before the retry, so the
    // retry starts at a later cursor with the same turn/step.
    wire.event(2, "assistant/attempt", json!({"turn": 1, "step": 1}));
    wire.start("attempt-2", 3);
    wire.text("attempt-2", "second try");
    assert!(wire.pump().contains(&"start"));
    assert!(wire.provisional("second try"));

    wire.message(3, 1, "second try");
    wire.committed("attempt-2", 3);
    let order = wire.pump();
    assert!(order.contains(&"clear"), "{order:?}");
    assert_eq!(wire.committed_cells("second try"), 1);
    assert!(!wire.provisional("second try"));
    assert_eq!(wire.copies("second try"), 1);
}

#[test]
fn streamed_call_arguments_retire_with_their_attempt() {
    let mut wire = Wire::new();
    wire.event(1, "turn/start", json!({"turn": 1}));
    wire.app.apply(Update::Running(true));
    wire.start("attempt-1", 2);
    wire.reasoning("attempt-1", "plan the edit");
    wire.tool("attempt-1", 0, Some("write"), 0);
    wire.tool("attempt-1", 0, None, 2048);
    // A kind this frontend does not know is ignored, not an error.
    wire.stream(json!({"method": "session/stream", "params": {
            "sessionId": "s", "attemptId": "attempt-1", "kind": "future", "bytes": 1}}));
    // A frame without its size, or with a negative or fractional index,
    // is malformed and dropped.
    for params in [
        json!({"index": 0}),
        json!({"index": -1, "bytes": 5}),
        json!({"index": 0.5, "bytes": 5}),
        json!({"index": "0", "bytes": 5}),
    ] {
        let mut frame = json!({"sessionId": "s", "attemptId": "attempt-1", "kind": "tool"});
        frame
            .as_object_mut()
            .unwrap()
            .extend(params.as_object().unwrap().clone());
        wire.stream(json!({"method": "session/stream", "params": frame}));
    }
    let mut order = wire.pump();
    order.retain(|label| *label != "other"); // the durable turn start
    assert_eq!(order, ["start", "reasoning", "tool", "tool"], "{order:?}");
    assert_eq!(
        wire.preparing().as_deref(),
        Some("Preparing Write… · 2.0 KB")
    );

    // An aborted attempt clears it at once.
    wire.abandoned("attempt-1");
    assert!(wire.pump().contains(&"clear"));
    assert_eq!(wire.preparing(), None);
    assert_eq!(wire.app.working_verb(), Some(crate::app::Verb::Working));

    // The retry's call commits: the durable message retires the preview,
    // and later frames of the ended attempt are ignored.
    wire.event(2, "assistant/attempt", json!({"turn": 1, "step": 1}));
    wire.start("attempt-2", 3);
    wire.tool("attempt-2", 0, Some("write"), 10);
    wire.pump();
    assert_eq!(wire.preparing().as_deref(), Some("Preparing Write… · 10 B"));
    wire.committed("attempt-2", 3);
    wire.event(
        3,
        "assistant/message",
        json!({"turn": 1, "step": 1, "message": {"content": [
                {"type": "tool-call", "id": "c1", "name": "write", "arguments": "{}"}]}}),
    );
    wire.pump();
    wire.tool("attempt-2", 0, Some("write"), 20);
    wire.pump();
    assert_eq!(wire.preparing(), None);

    // A session switch clears it too.
    wire.start("attempt-3", 4);
    wire.tool("attempt-3", 0, Some("edit"), 1);
    wire.pump();
    assert!(wire.preparing().is_some());
    wire.sdk.attach("other".into(), false).unwrap();
    assert!(wire.pump().contains(&"clear"));
    assert_eq!(wire.preparing(), None);
}

#[test]
fn abandonment_clears_only_its_own_attempt() {
    let mut wire = Wire::new();
    wire.event(1, "turn/start", json!({"turn": 1}));
    wire.start("attempt-1", 2);
    wire.abandoned("attempt-1");
    wire.start("attempt-2", 3);
    wire.text("attempt-2", "newer");
    wire.text("attempt-1", "stale delta"); // older attempt never rejoins
    wire.abandoned("attempt-1"); // late duplicate for the retired attempt
    wire.pump();
    assert!(wire.provisional("newer"));
    assert!(!wire.provisional("stale delta"));
    wire.abandoned("attempt-2");
    wire.pump();
    assert!(!wire.provisional("newer"));
}

#[test]
fn attachment_change_and_bridge_loss_clear_provisional_output() {
    let mut wire = Wire::new();
    wire.start("attempt-1", 2);
    wire.text("attempt-1", "preview");
    wire.pump();
    assert!(wire.provisional("preview"));
    wire.sdk.attach("other".into(), false).unwrap();
    let order = wire.pump();
    assert!(order.contains(&"clear"), "{order:?}");
    assert!(!wire.provisional("preview"));
    // A queued frame for the previous attachment can never reopen it.
    wire.start("attempt-1", 2);
    wire.text("attempt-1", "preview");
    assert!(wire.pump().is_empty());

    wire.sdk.attach("s".into(), false).unwrap();
    wire.pump();
    wire.start("attempt-5", 20);
    wire.text("attempt-5", "lost");
    wire.pump();
    assert!(wire.provisional("lost"));
    wire.sdk
        .retire_bridge("The Harness bridge closed", "history unavailable");
    let order = wire.pump();
    assert!(order.contains(&"clear"), "{order:?}");
    assert!(!wire.provisional("lost"));
    wire.sdk_frame(json!({"method": "ignored"}));
    assert!(wire.pump().is_empty());
}

#[test]
fn failed_replay_needs_a_fresh_durable_turn_before_previews() {
    let mut wire = Wire::new();
    wire.sdk.begin_history();
    assert!(wire.sdk.history.is_some());
    wire.start("attempt-1", 9);
    wire.text("attempt-1", "stale");
    assert!(wire.pump().is_empty());
    // The replay fails: the old attachment's queued frames remain fenced.
    wire.sdk.finish_history(Some("timed out"));
    wire.start("attempt-1", 9);
    wire.text("attempt-1", "stale");
    let order = wire.pump();
    assert!(
        !order
            .iter()
            .any(|label| matches!(*label, "start" | "delta" | "clear")),
        "{order:?}"
    );
    // A fresh durable turn establishes the floor at its own seq.
    wire.event(10, "turn/start", json!({"turn": 2}));
    wire.pump();
    // Both sides of the floor: an older start is stale, and a start whose
    // next append offset equals the floor predates that turn's start event.
    for offset in [9, 10] {
        wire.start("attempt-floor", offset);
        wire.text("attempt-floor", "stale");
        assert!(wire.pump().is_empty(), "offset {offset} was accepted");
    }
    // A start after the floor (next append offset 11) streams normally.
    wire.start("attempt-2", 11);
    wire.text("attempt-2", "fresh");
    wire.pump();
    assert!(wire.provisional("fresh"));
}

fn drain_poll(sdk: &mut SdkSession) -> Vec<Update> {
    let mut updates = Vec::new();
    while let Some(update) = sdk.poll_update().unwrap() {
        updates.push(update);
    }
    updates
}

/// A pending call already past its deadline.
fn expired(call: BridgeCall) -> PendingCall {
    PendingCall {
        call,
        deadline: Some(Instant::now() - Duration::from_secs(1)),
        send: None,
    }
}

/// A pending SDK request already past its deadline.
fn expired_request(id: u64) -> PendingRequest {
    PendingRequest {
        id,
        send: None,
        deadline: Instant::now() - Duration::from_secs(1),
    }
}

fn expired_control(call: Control) -> PendingControl {
    PendingControl {
        call,
        send: None,
        deadline: Instant::now() - Duration::from_secs(1),
    }
}

fn work_call_count(sdk: &SdkSession) -> usize {
    sdk.bridge_calls
        .values()
        .filter(|pending| matches!(pending.call, BridgeCall::Work { .. }))
        .count()
}

fn expire_work_calls(sdk: &mut SdkSession) -> Vec<Update> {
    for pending in sdk.bridge_calls.values_mut() {
        if let BridgeCall::Work { .. } = pending.call {
            pending.deadline = Some(Instant::now());
        }
    }
    drain_poll(sdk)
}

#[test]
fn provider_reads_route_absence_rpc_failure_invalid_reply_and_real_empty() {
    let mut sdk = session();
    sdk.control(Operation::Providers { request_id: 1 }).unwrap();
    assert_eq!(
        wait_for_update(&mut sdk),
        Update::Providers {
            request_id: 1,
            result: Err(ProviderReadError::BridgeUnavailable),
        }
    );
    let mut peer = mock_provider_bridge(&mut sdk);
    for (request_id, body, expected) in [
        (
            2,
            json!({"error": {"message": "directory refused"}}),
            Err(ProviderReadError::Request("directory refused".into())),
        ),
        (
            3,
            json!({"result": {}}),
            Err(ProviderReadError::InvalidResponse),
        ),
        (4, json!({"result": {"rows": []}}), Ok(vec![])),
    ] {
        sdk.control(Operation::Providers { request_id }).unwrap();
        let mut frame = body;
        frame["id"] = json!(provider_wire_id(&mut peer));
        send_bridge_frame(&mut peer, frame);
        assert_eq!(
            wait_for_update(&mut sdk),
            Update::Providers {
                request_id,
                result: expected
            }
        );
    }
}

#[test]
fn delayed_provider_reads_expire_ignore_old_frames_and_report_bridge_loss() {
    let mut sdk = session();
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.control(Operation::Providers { request_id: 1 }).unwrap();
    let expired = provider_wire_id(&mut peer);
    assert_eq!(sdk.poll_update().unwrap(), None);
    let Some(PendingCall {
        call: BridgeCall::Providers { .. },
        deadline,
        ..
    }) = sdk.bridge_calls.get_mut(&expired)
    else {
        panic!("mock lookup should still be pending");
    };
    *deadline = Some(Instant::now());
    assert_eq!(
        sdk.poll_update().unwrap(),
        Some(Update::Providers {
            request_id: 1,
            result: Err(ProviderReadError::TimedOut),
        })
    );
    sdk.control(Operation::Providers { request_id: 2 }).unwrap();
    let superseded = provider_wire_id(&mut peer);
    sdk.control(Operation::Providers { request_id: 3 }).unwrap();
    let current = provider_wire_id(&mut peer);
    assert_eq!(
        sdk.bridge_calls
            .values()
            .filter(|pending| matches!(pending.call, BridgeCall::Providers { .. }))
            .count(),
        1
    );
    for id in [expired, superseded] {
        send_bridge_frame(&mut peer, json!({"id": id, "result": {"rows": []}}));
    }
    send_bridge_frame(
        &mut peer,
        json!({"id": current, "result": {"rows": [
            {"provider": "mock-provider", "state": "active", "settingsPath": ["mock-provider"]}
        ]}}),
    );
    assert!(
        matches!(wait_for_update(&mut sdk), Update::Providers { request_id: 3, result: Ok(rows) }
            if rows.len() == 1 && rows[0].provider == "mock-provider" && rows[0].addressable)
    );
    sdk.control(Operation::Providers { request_id: 4 }).unwrap();
    provider_wire_id(&mut peer);
    hang_up(peer);
    // The footer's Work watch fails too; the read fails before the bridge
    // is reported gone.
    let mut updates = Vec::new();
    while updates.last() != Some(&Update::Bridge(false)) {
        updates.push(wait_for_update(&mut sdk));
    }
    assert!(
        updates.contains(&Update::Providers {
            request_id: 4,
            result: Err(ProviderReadError::BridgeDisconnected),
        }),
        "{updates:?}"
    );
}

#[test]
fn pending_provider_read_reports_sdk_loss() {
    let mut sdk = session();
    // No prompt is awaiting admission, so SDK loss reports only the provider read.
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.control(Operation::Providers { request_id: 1 }).unwrap();
    provider_wire_id(&mut peer);
    // EOF simulates the credential-free fake SDK going away before the bridge.
    sdk.sdk.writer.force();
    assert_eq!(
        wait_for_update(&mut sdk),
        Update::Providers {
            request_id: 1,
            result: Err(ProviderReadError::RuntimeDisconnected),
        }
    );
    assert!(matches!(wait_for_update(&mut sdk), Update::Disconnected(_)));
    sdk.control(Operation::Providers { request_id: 2 }).unwrap();
    assert_eq!(
        wait_for_update(&mut sdk),
        Update::Providers {
            request_id: 2,
            result: Err(ProviderReadError::RuntimeDisconnected),
        }
    );
}

#[test]
fn provider_auth_frames_remain_correlated_across_session_changes() {
    let mut sdk = session();
    for (id, attempt, operation) in [
        (71, 10, AuthCall::SignIn),
        (72, 10, AuthCall::Answer { prompt: 1 }),
        (73, 10, AuthCall::Cancel),
        (74, 11, AuthCall::SignIn),
    ] {
        sdk.bridge_calls
            .insert(id, BridgeCall::Auth { attempt, operation }.into());
    }
    sdk.bridge_frame(&json!({"method": "auth/notice", "params": {
        "attempt": 10, "message": "A notice", "url": "https://example.invalid" }
    }))
    .unwrap();
    sdk.new_session().unwrap().unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::AuthNotice { attempt: 10, .. })
    ));
    for frame in [
        json!({"method": "auth/notice", "params": {"url": "https://example.invalid"}}),
        json!({"method": "auth/prompt", "params": {"attempt": 0, "prompt": 1}}),
        json!({"method": "auth/prompt-withdrawn", "params": {"attempt": 10, "prompt": -1}}),
    ] {
        sdk.bridge_frame(&frame).unwrap();
    }
    assert!(sdk.pending.is_empty());
    for frame in [
        json!({"method": "auth/prompt", "params": {"attempt": 10, "prompt": 1}}),
        json!({"method": "auth/prompt-withdrawn", "params": {"attempt": 10, "prompt": 1}}),
        json!({"id": 72, "error": {"message": "no longer waiting"}}),
        json!({"id": 73, "result": {"attempt": 10, "accepted": true}}),
        json!({"id": 71, "result": {"attempt": 10, "status": "cancelled"}}),
        json!({"id": 74, "result": {"attempt": 10, "status": "authorized"}}),
        json!({"id": 74, "error": {"message": "stale", "data": {"attempt": 10}}}),
        json!({"id": 74, "result": {"attempt": 11, "status": "authorized"}}),
    ] {
        sdk.bridge_frame(&frame).unwrap();
    }
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::AuthPrompt(AuthPrompt {
            attempt: 10,
            prompt: 1,
            ..
        }))
    ));
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::AuthPromptWithdrawn {
            attempt: 10,
            prompt: 1
        })
    );
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::SignInControlFailed {
            attempt: 10,
            cancel: false,
            message: "no longer waiting".into(),
        })
    );
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::SignInDone {
            attempt: 10,
            result: Ok(SignInOutcome::Cancelled),
        })
    );
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::SignInDone {
            attempt: 11,
            result: Ok(SignInOutcome::Authorized),
        })
    );
    assert!(sdk.pending.is_empty());
}

#[test]
fn provider_auth_without_bridge_reports_attempt_specific_failures() {
    let mut sdk = session();
    sdk.control(Operation::SignIn {
        attempt: 40,
        key: "fixture/auth".into(),
        method: None,
    })
    .unwrap();
    sdk.control(Operation::CancelSignIn { attempt: 40 })
        .unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::SignInDone {
            attempt: 40,
            result: Err(_)
        })
    ));
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::SignInControlFailed {
            attempt: 40,
            cancel: true,
            ..
        })
    ));
}

#[test]
fn only_fresh_current_session_can_review_without_an_agent() {
    let mut sdk = session();
    sdk.admission = None;
    let target = |sdk: &SdkSession| sdk.review_target(json!({"limit": 50}));
    assert_eq!(target(&sdk), json!({"sessionId": "s", "limit": 50}));

    let fresh = sdk.new_session().unwrap().unwrap();
    let fresh_params = json!({"sessionId": fresh, "limit": 50, "allowUnmaterialized": true});
    assert_eq!(target(&sdk), fresh_params);
    sdk.translate(&event(1, "turn/start", json!({"turn": 1})))
        .unwrap(); // Foreign root cannot revoke the fresh ID's eligibility.
    assert_eq!(target(&sdk), fresh_params);

    sdk.request_resume("missing").unwrap();
    let id = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": id, "error": {"message": "not found"}}))
        .unwrap();
    assert_eq!(target(&sdk), fresh_params);

    sdk.set_cwd(".").unwrap();
    let id = sdk.cwd_change.as_ref().unwrap().id;
    sdk.translate(&json!({"id": id, "result": {"cwd": "/work"}}))
        .unwrap();
    assert_eq!(target(&sdk), json!({"sessionId": fresh, "limit": 50}));

    let next = sdk.new_session().unwrap().unwrap();
    assert_ne!(next, fresh);
    assert_eq!(target(&sdk)["allowUnmaterialized"], true);
    sdk.request_resume(&fresh).unwrap();
    let id = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": id, "error": {
        "message": format!("SDK session is already open or opening: {fresh}")
    }}))
    .unwrap();
    // Already open/opening waits for the readiness cwd read before attach.
    assert_eq!(target(&sdk)["allowUnmaterialized"], true);
    let readiness = sdk.controls.keys().next().copied().unwrap();
    sdk.translate(&json!({"id": readiness, "result": {"cwd": "/saved"}}))
        .unwrap();
    assert_eq!(target(&sdk), json!({"sessionId": fresh, "limit": 50}));
}

/// The diffs a `tool/result` with this `meta` and error flag carries.
fn result_diffs(meta: Option<Value>, is_error: bool) -> Option<AppliedDiffs> {
    let mut sdk = session();
    sdk.pending.clear();
    let mut data = json!({"message": {"toolCallId": "c1",
            "content": [{"type": "text", "text": "Edited a.rs"}], "isError": is_error}});
    if let Some(meta) = meta {
        data["meta"] = meta;
    }
    sdk.translate(&event(1, "tool/result", data)).unwrap();
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    match updates.as_slice() {
        [Update::ToolResult { id, diffs, .. }] if id == "c1" => diffs.clone(),
        other => panic!("{other:?}"),
    }
}

fn valid_meta() -> Value {
    json!({"operation": "update", "diffs": [
        {"path": "a.rs", "oldText": "x\nold\ny", "newText": "x\nnew\ny"},
        {"path": "b.rs", "oldText": null, "newText": "made"},
    ]})
}

#[test]
fn tool_result_meta_carries_validated_bounded_diffs() {
    // Harness's write/edit/apply_patch meta: one entry per applied hunk.
    let valid = valid_meta();
    assert_eq!(
        result_diffs(Some(valid.clone()), false),
        Some(AppliedDiffs {
            hunks: vec![
                FileDiff {
                    path: "a.rs".into(),
                    old: Some("x\nold\ny".into()),
                    new: "x\nnew\ny".into(),
                },
                FileDiff {
                    path: "b.rs".into(),
                    old: None,
                    new: "made".into(),
                },
            ],
            omitted: 0,
        })
    );
    // A failed call applied nothing, whatever its meta says: flagged by
    // `isError` or by a typed `error` on the event.
    assert_eq!(result_diffs(Some(valid.clone()), true), None);
    let mut sdk = session();
    sdk.pending.clear();
    sdk.translate(&event(
        1,
        "tool/result",
        json!({"message": {"toolCallId": "c1", "content": [], "isError": false},
                "error": {"name": "AbortError"}, "meta": valid.clone()}),
    ))
    .unwrap();
    assert!(matches!(
        sdk.pending.drain(..).collect::<Vec<_>>().as_slice(),
        [Update::ToolResult {
            error: true,
            diffs: None,
            ..
        }]
    ));
    // Replayed history carries the same diffs as the live event.
    let mut sdk = session();
    sdk.admission = None;
    sdk.history = Some(History {
        deadline: Instant::now() + REPLAY_TIMEOUT,
        request: Some(50),
        held: Vec::new(),
    });
    sdk.bridge_calls.insert(50, BridgeCall::History.into());
    sdk.bridge_frame(&json!({"id": 50, "result": {"hasMore": false, "events": [
            {"seq": 3, "type": "tool/result", "data": {"message": {"toolCallId": "c1",
                "content": [{"type": "text", "text": "Edited a.rs"}], "isError": false},
                "meta": valid}}]}}))
        .unwrap();
    let replayed: Vec<_> = sdk
        .pending
        .drain(..)
        .filter_map(|update| match update {
            Update::ToolResult { diffs, .. } => Some(diffs),
            _ => None,
        })
        .collect();
    assert_eq!(replayed, [result_diffs(Some(valid_meta()), false)]);
    // Absent or malformed meta falls back to the ordinary rendering:
    // one bad hunk rejects all of them, as Harness's `diffsFromMeta` does.
    for meta in [
        None,
        Some(json!(null)),
        Some(json!([])),
        Some(json!("diffs")),
        Some(json!({})),
        Some(json!({"diffs": []})),
        Some(json!({"diffs": {"path": "a"}})),
        Some(json!({"diffs": [{"path": "a", "oldText": 1, "newText": "b"}]})),
        Some(json!({"diffs": [{"path": "a", "newText": "b"}]})),
        Some(json!({"diffs": [{"oldText": null, "newText": "b"}]})),
        Some(json!({"diffs": [{"path": "a", "oldText": null, "newText": null}]})),
        Some(json!({"diffs": [
            {"path": "a", "oldText": null, "newText": "ok"},
            "not a hunk",
        ]})),
    ] {
        assert_eq!(result_diffs(meta.clone(), false), None, "{meta:?}");
    }
    // Bounds: hunks past the count or over the byte budget are counted.
    let many: Vec<_> = (0..DIFF_HUNKS + 3)
        .map(|n| json!({"path": "a", "oldText": null, "newText": format!("{n}")}))
        .collect();
    let bounded = result_diffs(Some(json!({"diffs": many})), false).unwrap();
    assert_eq!((bounded.hunks.len(), bounded.omitted), (DIFF_HUNKS, 3));
    let huge = "x".repeat(DIFF_HUNK_BYTES + 1);
    let bounded = result_diffs(
        Some(json!({"diffs": [
            {"path": "a", "oldText": null, "newText": huge},
            {"path": "b", "oldText": "1", "newText": "2"},
        ]})),
        false,
    )
    .unwrap();
    assert_eq!(bounded.omitted, 1);
    assert_eq!(bounded.hunks.len(), 1);
    assert_eq!(bounded.hunks[0].path, "b");
    let big = "y".repeat(DIFF_HUNK_BYTES);
    let hunks: Vec<_> = (0..DIFF_TOTAL_BYTES / DIFF_HUNK_BYTES + 2)
        .map(|_| json!({"path": "a", "oldText": null, "newText": big}))
        .collect();
    let bounded = result_diffs(Some(json!({"diffs": hunks})), false).unwrap();
    assert_eq!(bounded.hunks.len(), DIFF_TOTAL_BYTES / DIFF_HUNK_BYTES);
    assert_eq!(bounded.omitted, 2);
}

#[test]
fn translates_recorded_bash_tool_frames() {
    let mut sdk = session();
    let frames = [
        event(
            3,
            "agent/inbox/spliced",
            json!({"target": "next-turn", "start": 0,
                "inserted": [{"content": [{"type": "text", "text": "run it"}]}]}),
        ),
        json!({"method": "session.status", "params": {"sessionId": "s", "status": "running"}}),
        event(4, "turn/start", json!({"turn": 1})),
        event(
            5,
            "agent/inbox/spliced",
            json!({"target": "next-turn", "start": 0, "removedCount": 1, "inserted": []}),
        ),
        json!({"jsonrpc": "2.0", "id": 7, "result": {"kind": "prompt", "messageId": "m"}}),
        event(
            15,
            "assistant/message",
            json!({"message": {
                "content": [
                {"type": "reasoning", "text": "thinking"},
                {"type": "tool-call", "id": "c1", "name": "bash", "arguments": "{}"}],
                "source": {"provider": "fixture", "model": "fixture"}},
                "usage": {"inputTokens": 123, "outputTokens": 89, "cacheReadTokens": 1664}}),
        ),
        event(
            16,
            "tool/call",
            json!({"callId": "c1", "name": "bash", "arguments": "{\"command\": \"echo hi\"}"}),
        ),
        event(
            16,
            "tool/call",
            json!({"callId": "dup", "name": "bash", "arguments": ""}),
        ),
        event(
            19,
            "tool/result",
            json!({"message": {"toolCallId": "c1",
                "content": [{"type": "text", "text": "hi\n"}], "isError": false}}),
        ),
        event(
            22,
            "assistant/message",
            json!({"message": {"content": [{"type": "text", "text": "hi"}]}}),
        ),
        event(24, "turn/end", json!({"reason": {"kind": "completed"}})),
        json!({"method": "session.event", "params": {"sessionId": "other",
                "event": {"type": "assistant/message", "seq": 99, "data": {}}}}),
    ];
    for frame in &frames {
        sdk.translate(frame).unwrap();
    }
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    assert_eq!(
        updates,
        [
            Update::Inbox {
                start: 0,
                removed: 0,
                inserted: vec!["run it".into()],
                canceled: false,
            },
            Update::Running(true),
            Update::TurnStarted,
            Update::Inbox {
                start: 0,
                removed: 1,
                inserted: vec![],
                canceled: false,
            },
            Update::Accepted,
            // A message with reasoning names its sequence first, so an
            // expanded preview can be attributed to it.
            Update::Stream(Stream::Commit(15)),
            Update::Reasoning("thinking".into()),
            Update::Usage {
                input: 1787,
                output: 89,
                prompt_tokens: Some(1787),
                route: Some("fixture/fixture".into())
            },
            Update::ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                arguments: "{\"command\": \"echo hi\"}".into()
            },
            Update::ToolResult {
                id: "c1".into(),
                output: "hi\n".into(),
                error: false,
                diffs: None,
            },
            Update::Reply("hi".into()),
            Update::TurnEnded { problem: None },
        ]
    );
    assert!(sdk.settlement.is_some());
}

fn usage_event(seq: u64, source: Value, usage: Value) -> Value {
    json!({"method": "session.event", "params": {"sessionId": "s",
            "event": {"type": "assistant/message", "seq": seq,
                "data": {"message": {"content": [], "source": source}, "usage": usage}}}})
}

#[test]
fn usage_evidence_disjoins_prompt_and_output_counts() {
    let mut sdk = session();
    sdk.pending.clear();
    let source = json!({"provider": "fixture", "model": "fixture"});
    for (seq, usage) in [
        (1, json!({})),
        (2, json!({"outputTokens": 5})),
        (3, json!({"inputTokens": 0, "outputTokens": 5})),
        (4, json!({"inputTokens": 10, "outputTokens": 5})),
        (
            5,
            json!({"inputTokens": 12, "cacheReadTokens": 30,
                    "cacheWriteTokens": 7, "outputTokens": 5}),
        ),
        (6, json!({"cacheReadTokens": 4})),
        (7, json!({"cacheWriteTokens": 4})),
        (8, json!({"inputTokens": -1, "outputTokens": 5})),
        (9, json!({"cacheReadTokens": 1.5, "outputTokens": 5})),
        (10, json!({"inputTokens": "5", "outputTokens": 5})),
        (11, json!({"totalTokens": 100})),
    ] {
        sdk.translate(&usage_event(seq, source.clone(), usage))
            .unwrap();
    }
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::Usage {
                input: 0,
                output: 0,
                prompt_tokens: None,
                route: Some("fixture/fixture".into())
            },
            Update::Usage {
                input: 0,
                output: 5,
                prompt_tokens: None,
                route: Some("fixture/fixture".into())
            },
            Update::Usage {
                input: 0,
                output: 5,
                prompt_tokens: Some(0),
                route: Some("fixture/fixture".into())
            },
            Update::Usage {
                input: 10,
                output: 5,
                prompt_tokens: Some(10),
                route: Some("fixture/fixture".into())
            },
            Update::Usage {
                input: 42,
                output: 5,
                prompt_tokens: Some(49),
                route: Some("fixture/fixture".into())
            },
            Update::Usage {
                input: 4,
                output: 0,
                prompt_tokens: Some(4),
                route: Some("fixture/fixture".into())
            },
            Update::Usage {
                input: 0,
                output: 0,
                prompt_tokens: Some(4),
                route: Some("fixture/fixture".into())
            },
            Update::Usage {
                input: 0,
                output: 5,
                prompt_tokens: None,
                route: Some("fixture/fixture".into())
            },
            Update::Usage {
                input: 0,
                output: 5,
                prompt_tokens: None,
                route: Some("fixture/fixture".into())
            },
            Update::Usage {
                input: 0,
                output: 5,
                prompt_tokens: None,
                route: Some("fixture/fixture".into())
            },
            Update::Usage {
                input: 0,
                output: 0,
                prompt_tokens: None,
                route: Some("fixture/fixture".into())
            },
        ]
    );
}

#[test]
fn usage_tally_saturates_on_malformed_provider_counts() {
    // Adversarial: a provider reporting near-maximal counts must not
    // overflow the tally arithmetic (panic in debug, wrap in release).
    let mut sdk = session();
    sdk.pending.clear();
    let source = json!({"provider": "fixture", "model": "fixture"});
    sdk.translate(&usage_event(
        1,
        source,
        json!({"inputTokens": u64::MAX, "cacheReadTokens": 1,
                "cacheWriteTokens": 1, "outputTokens": u64::MAX}),
    ))
    .unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [Update::Usage {
            input: u64::MAX,
            output: u64::MAX,
            prompt_tokens: Some(u64::MAX),
            route: Some("fixture/fixture".into())
        }]
    );
}

#[test]
fn late_usage_from_a_finished_turn_is_dropped_before_the_next_turn() {
    let mut sdk = session();
    sdk.pending.clear();
    let source = json!({"provider": "fixture", "model": "fixture"});
    let usage = json!({"inputTokens": 10, "outputTokens": 5});
    sdk.translate(&usage_event(10, source.clone(), usage.clone()))
        .unwrap();
    sdk.translate(&event(
        11,
        "turn/end",
        json!({"reason": {"kind": "completed"}}),
    ))
    .unwrap();
    sdk.translate(&event(12, "turn/start", json!({"turn": 2})))
        .unwrap();
    let first: Vec<_> = sdk.pending.drain(..).collect();
    assert!(
        matches!(
            first.as_slice(),
            [
                Update::Usage { route: Some(route), .. },
                Update::TurnEnded { problem: None },
                Update::TurnStarted
            ] if route == "fixture/fixture"
        ),
        "{first:?}"
    );

    // A delayed same-route notification for the finished turn still has
    // its old sequence number. The SDK drops it before translation, so the
    // App never sees the stale sample after the later turn starts.
    sdk.translate(&usage_event(10, source.clone(), usage.clone()))
        .unwrap();
    sdk.translate(
        &json!({"method": "session.event", "params": {"sessionId": "s",
            "event": {"type": "assistant/message", "seq": 11, "data": {
                "message": {"content": [], "source": source},
                "usage": usage
            }}
        }}),
    )
    .unwrap();
    assert!(sdk.pending.is_empty(), "stale usage reached the App");
}

#[test]
fn usage_without_a_reported_route_is_not_evidence() {
    let mut sdk = session();
    sdk.pending.clear();
    sdk.translate(&usage_event(1, json!({}), json!({"inputTokens": 5})))
        .unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [Update::Usage {
            input: 5,
            output: 0,
            prompt_tokens: Some(5),
            route: None
        }]
    );
}

#[test]
fn usage_from_another_session_is_not_translated() {
    let mut sdk = session();
    sdk.pending.clear();
    // Even a known subagent's usage is scoped to its own session; only the
    // attached session may feed the root route's freshness.
    sdk.descendants.insert("child".into());
    sdk.translate(&json!({"method": "session.event", "params": {
        "sessionId": "child",
        "event": {"type": "assistant/message", "seq": 1, "data": {
            "message": {"content": [],
                "source": {"provider": "fixture", "model": "fixture"}},
            "usage": {"inputTokens": 10, "outputTokens": 5}
        }}
    }}))
    .unwrap();
    assert!(sdk.pending.is_empty(), "a subagent's usage leaked");

    sdk.translate(&usage_event(
        1,
        json!({"provider": "fixture", "model": "fixture"}),
        json!({"inputTokens": 10, "outputTokens": 5}),
    ))
    .unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [Update::Usage {
            input: 10,
            output: 5,
            prompt_tokens: Some(10),
            route: Some("fixture/fixture".into())
        }]
    );
}

fn compaction_updates(sdk: &mut SdkSession) -> Vec<Update> {
    sdk.pending
        .drain(..)
        .filter(|update| {
            matches!(
                update,
                Update::Compaction(_)
                    | Update::Accepted
                    | Update::CommandDone { .. }
                    | Update::HistoryStart
                    | Update::HistoryEnd { .. }
            )
        })
        .collect()
}

fn ended(id: &str, outcome: CompactionOutcome) -> Update {
    Update::Compaction(Compaction::Ended {
        id: id.into(),
        outcome,
    })
}

#[test]
fn compaction_lifecycle_is_scoped_to_the_attached_session() {
    let mut sdk = session();
    let start = json!({"compactionId": "a", "turn": 1});
    // Another root's attempt never reaches this frontend.
    sdk.translate(
        &json!({"method": "session.event", "params": {"sessionId": "other",
            "event": {"type": "compaction/start", "seq": 1, "data": start}}}),
    )
    .unwrap();
    sdk.translate(&event(1, "compaction/start", start.clone()))
        .unwrap();
    sdk.translate(&event(
        2,
        "compaction/summary",
        json!({"compactionId": "a"}),
    ))
    .unwrap();
    sdk.translate(&event(3, "compaction/end", start.clone()))
        .unwrap();
    // A duplicate end is not a second success.
    sdk.translate(&event(4, "compaction/end", start)).unwrap();
    sdk.translate(&event(
        5,
        "compaction/start",
        json!({"compactionId": "b", "turn": 1}),
    ))
    .unwrap();
    sdk.translate(&event(
        6,
        "compaction/end",
        json!({"compactionId": "b", "turn": 1, "error": "summarizer: timeout"}),
    ))
    .unwrap();
    // A turn ending with its attempt still open releases the status.
    sdk.translate(&event(
        7,
        "compaction/start",
        json!({"compactionId": "c", "turn": 2}),
    ))
    .unwrap();
    sdk.translate(&event(
        8,
        "turn/end",
        json!({"turn": 2, "reason": {"kind": "completed"}}),
    ))
    .unwrap();
    assert_eq!(
        compaction_updates(&mut sdk),
        [
            Update::Compaction(Compaction::Started {
                id: "a".into(),
                turn: Some(1)
            }),
            ended("a", CompactionOutcome::Succeeded),
            Update::Compaction(Compaction::Started {
                id: "b".into(),
                turn: Some(1)
            }),
            ended("b", CompactionOutcome::Failed("summarizer: timeout".into())),
            Update::Compaction(Compaction::Started {
                id: "c".into(),
                turn: Some(2)
            }),
            ended("c", CompactionOutcome::Abandoned),
        ]
    );
    // A new attachment forgets the open attempt.
    sdk.translate(&event(
        9,
        "compaction/start",
        json!({"compactionId": "d", "turn": null}),
    ))
    .unwrap();
    sdk.new_session().unwrap();
    sdk.pending.clear();
    sdk.translate(&event(
        1,
        "compaction/end",
        json!({"compactionId": "d", "turn": null}),
    ))
    .unwrap();
    assert!(compaction_updates(&mut sdk).is_empty());
}

/// Esc during this client's own `/compact`: the cancel goes to the
/// bridge, never to the SDK, and the command's own reply is the one
/// result; the cancelled attempt's error end is not shown again.
#[test]
fn cancelling_own_compaction_reports_only_the_command_result() {
    let mut sdk = session();
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.admission_native = true;
    let manual = json!({"compactionId": "m", "turn": null, "sourceCommandId": "c1"});
    sdk.translate(&event(1, "compaction/start", manual.clone()))
        .unwrap();
    let before = sdk.sdk.next_id;
    sdk.control(Operation::CancelCompaction { id: "m".into() })
        .unwrap();
    assert_eq!(sdk.sdk.next_id, before, "nothing goes to the SDK");
    assert!(pending_kinds(&sdk).contains(&"cancel-compaction"));
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "session/compaction/cancel");
    assert_eq!(
        request["params"],
        json!({"sessionId": "s", "compactionId": "m"})
    );
    send_bridge_frame(
        &mut peer,
        json!({"id": request["id"], "result": {"compactionId": "m", "cancelled": true}}),
    );
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while pending_kinds(&sdk).contains(&"cancel-compaction") {
        assert!(Instant::now() < deadline, "no cancel reply");
        seen.extend(drain_poll(&mut sdk));
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        seen,
        [Update::Compaction(Compaction::Started {
            id: "m".into(),
            turn: None
        })]
    );
    sdk.translate(&event(
        2,
        "compaction/end",
        json!({"compactionId": "m", "turn": null, "sourceCommandId": "c1",
                "error": "Request aborted"}),
    ))
    .unwrap();
    sdk.translate(
        &json!({"id": 7, "result": {"kind": "command", "execution": {
            "commandId": "c1", "result": {"kind": "error", "text": "Compaction cancelled."}}}}),
    )
    .unwrap();
    assert!(
        !sdk.pending
            .iter()
            .any(|update| matches!(update, Update::Failed(_) | Update::Rejected(_))),
        "{:?}",
        sdk.pending
    );
    assert_eq!(
        compaction_updates(&mut sdk),
        [
            ended("m", CompactionOutcome::Reported),
            Update::Accepted,
            Update::CommandDone {
                text: "Compaction cancelled.".into(),
                error: true
            },
        ]
    );
}

/// Only Harness's `canceled` outcome marks a withdrawal; a claim and a
/// withdrawn steer keep their existing translation.
#[test]
fn canceled_inbox_splices_are_typed_and_never_echoed() {
    let mut sdk = session();
    sdk.pending.clear();
    let user = |id: &str, text: &str| {
        json!({"id": id, "role": "user", "source": {"kind": "user"},
                "content": [{"type": "text", "text": text}]})
    };
    for frame in [
        event(
            1,
            "agent/inbox/spliced",
            json!({"target": "next-turn", "start": 0, "inserted": [user("b", "B"), user("c", "B")]}),
        ),
        event(
            2,
            "agent/inbox/spliced",
            json!({"target": "next-turn", "start": 0, "removedCount": 1, "inserted": [],
                    "outcome": "canceled"}),
        ),
        event(
            3,
            "agent/inbox/spliced",
            json!({"target": "next-turn", "start": 0, "removedCount": 1, "inserted": [user("c", "B2")],
                    "outcome": "canceled"}),
        ),
        event(
            4,
            "agent/inbox/spliced",
            json!({"target": "next-turn", "start": 0, "removedCount": 1, "inserted": []}),
        ),
        event(
            5,
            "agent/inbox/spliced",
            json!({"target": "next-step", "start": 0, "removedCount": 1, "inserted": [],
                    "outcome": "canceled"}),
        ),
    ] {
        sdk.translate(&frame).unwrap();
    }
    let splice = |start, removed, inserted: Vec<Queued>, canceled| Update::Inbox {
        start,
        removed,
        inserted,
        canceled,
    };
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            splice(0, 0, vec!["B".into(), "B".into()], false),
            splice(0, 1, vec![], true),
            splice(0, 1, vec!["B2".into()], true),
            splice(0, 1, vec![], false),
        ]
    );
}

fn steer_user(id: &str, text: &str) -> Value {
    json!({"id": id, "role": "user", "source": {"kind": "user"},
            "content": [{"type": "text", "text": text}]})
}

fn next_step_insert(entries: Vec<Value>) -> Value {
    json!({"target": "next-step", "start": 0, "inserted": entries})
}

#[test]
fn review_more_partial() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    for frame in [
        event(
            1,
            "agent/inbox/spliced",
            json!({"target":"next-step","start":1,"inserted":[steer_user("b","B")]}),
        ),
        event(2, "agent/inbox/spliced", next_step_claim(2)),
        event(3, "user/message", steer_user("a", "A")),
        event(4, "user/message", steer_user("b", "B")),
    ] {
        sdk.translate(&frame).unwrap();
    }
    assert!(
        sdk.pending
            .iter()
            .any(|u| matches!(u,Update::SteerConfirmed{key:1,text} if text=="B")),
        "{:?}",
        sdk.pending
    );
}
fn next_step_claim(removed: usize) -> Value {
    json!({"target": "next-step", "start": 0, "removedCount": removed, "inserted": []})
}

fn replay_events(sdk: &mut SdkSession, events: Vec<Value>) -> Vec<Update> {
    sdk.admission = None;
    sdk.pending.clear();
    sdk.history = Some(History {
        deadline: Instant::now() + REPLAY_TIMEOUT,
        request: Some(50),
        held: Vec::new(),
    });
    sdk.bridge_calls.insert(50, BridgeCall::History.into());
    sdk.bridge_frame(&json!({"id": 50, "result": {"events": events}}))
        .unwrap();
    sdk.pending.drain(..).collect()
}

#[test]
fn next_step_insert_claim_and_user_message_emit_claim_then_authoritative_copy() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    for frame in [
        event(
            1,
            "agent/inbox/spliced",
            next_step_insert(vec![steer_user("m1", "PLEASE-STEER")]),
        ),
        event(2, "agent/inbox/spliced", next_step_claim(1)),
    ] {
        sdk.translate(&frame).unwrap();
    }
    // A claim is not consumption: it only marks the entry claimed.
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::SteerInserted {
                key: 1,
                id: Some("m1".into()),
                text: "PLEASE-STEER".into(),
                before: None,
            },
            Update::SteerClaimed { key: 1 },
        ]
    );
    sdk.translate(&event(
        3,
        "user/message",
        json!({"id": "m1", "source": {"kind": "user"},
                "content": [{"type": "text", "text": "PLEASE-STEER"}]}),
    ))
    .unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [Update::SteerConfirmed {
            key: 1,
            text: "PLEASE-STEER".into(),
        }]
    );
}

#[test]
fn next_step_hook_rewrite_confirms_authoritative_content_and_identity() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    // Different content and different identity than both inserted and
    // claimed: the harness's accepted message is still correlated by
    // claimed-batch order, and only its rewritten content is published.
    for frame in [
        event(
            1,
            "agent/inbox/spliced",
            next_step_insert(vec![steer_user("old-id", "ORIGINAL")]),
        ),
        event(2, "agent/inbox/spliced", next_step_claim(1)),
        event(
            3,
            "user/message",
            json!({"id": "new-id", "source": {"kind": "user"},
                    "content": [{"type": "text", "text": "REWRITTEN"}]}),
        ),
    ] {
        sdk.translate(&frame).unwrap();
    }
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    assert_eq!(
        updates,
        [
            Update::SteerInserted {
                key: 1,
                id: Some("old-id".into()),
                text: "ORIGINAL".into(),
                before: None,
            },
            Update::SteerClaimed { key: 1 },
            Update::SteerConfirmed {
                key: 1,
                text: "REWRITTEN".into(),
            },
        ]
    );
    assert!(
        !updates
            .iter()
            .any(|update| matches!(update, Update::Echo(_) | Update::Reply(_)))
    );

    // Same identity with rewritten content also confirms the authoritative text.
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    for frame in [
        event(
            1,
            "agent/inbox/spliced",
            next_step_insert(vec![steer_user("same-id", "ORIGINAL")]),
        ),
        event(2, "agent/inbox/spliced", next_step_claim(1)),
        event(
            3,
            "user/message",
            json!({"id": "same-id", "source": {"kind": "user"},
                    "content": [{"type": "text", "text": "EDITED"}]}),
        ),
    ] {
        sdk.translate(&frame).unwrap();
    }
    assert_eq!(
        sdk.pending.drain(..).next_back(),
        Some(Update::SteerConfirmed {
            key: 1,
            text: "EDITED".into(),
        })
    );
}

#[test]
fn next_step_claimed_batch_correlates_in_order_and_ignores_runtime_context() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    let context = json!({"id": "ctx", "role": "user", "source": {"kind": "runtime-context"},
            "content": [{"type": "text", "text": "injected"}]});
    for frame in [
        event(
            1,
            "agent/inbox/spliced",
            next_step_insert(vec![steer_user("a", "A"), context, steer_user("b", "B")]),
        ),
        event(2, "agent/inbox/spliced", next_step_claim(3)),
        // The hook rewrites both messages' identities/content and keeps order.
        event(
            3,
            "user/message",
            json!({"id": "ctx-new", "source": {"kind": "runtime-context"},
                    "content": [{"type": "text", "text": "new context"}]}),
        ),
        event(
            4,
            "user/message",
            json!({"id": "a-new", "source": {"kind": "user"},
                    "content": [{"type": "text", "text": "A rewritten"}]}),
        ),
        event(
            5,
            "user/message",
            json!({"id": "b", "source": {"kind": "user"},
                    "content": [{"type": "text", "text": "B kept id edited"}]}),
        ),
    ] {
        sdk.translate(&frame).unwrap();
    }
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::SteerInserted {
                key: 1,
                id: Some("a".into()),
                text: "A".into(),
                before: None,
            },
            Update::SteerInserted {
                key: 3,
                id: Some("b".into()),
                text: "B".into(),
                before: None,
            },
            Update::SteerClaimed { key: 1 },
            Update::SteerClaimed { key: 3 },
            Update::SteerConfirmed {
                key: 1,
                text: "A rewritten".into(),
            },
            Update::SteerConfirmed {
                key: 3,
                text: "B kept id edited".into(),
            },
        ]
    );
}

#[test]
fn next_step_blocked_or_unconfirmed_claim_never_publishes_a_copy() {
    // Pre-step rejection: durable turn/end blocked, no user/message.
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    for frame in [
        event(
            1,
            "agent/inbox/spliced",
            next_step_insert(vec![steer_user("m1", "REJECT-ME")]),
        ),
        event(2, "agent/inbox/spliced", next_step_claim(1)),
        event(
            3,
            "turn/end",
            json!({"turn": 1, "reason": {"kind": "blocked"}}),
        ),
    ] {
        sdk.translate(&frame).unwrap();
    }
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::SteerInserted {
                key: 1,
                id: Some("m1".into()),
                text: "REJECT-ME".into(),
                before: None,
            },
            Update::SteerClaimed { key: 1 },
            Update::SteerUnconfirmed {
                key: 1,
                reason: STEER_REJECTED_REASON.into(),
            },
            Update::TurnEnded {
                problem: Some("Turn blocked by Harness policy.".into()),
            },
        ]
    );

    // Messages rewritten to empty close the turn completed without any
    // authoritative user/message: honest unconfirmed, no transcript copy.
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    for frame in [
        event(
            1,
            "agent/inbox/spliced",
            next_step_insert(vec![steer_user("m2", "DROP-ME")]),
        ),
        event(2, "agent/inbox/spliced", next_step_claim(1)),
        event(
            3,
            "turn/end",
            json!({"turn": 1, "reason": {"kind": "completed"}}),
        ),
    ] {
        sdk.translate(&frame).unwrap();
    }
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    assert_eq!(
        updates,
        [
            Update::SteerInserted {
                key: 1,
                id: Some("m2".into()),
                text: "DROP-ME".into(),
                before: None,
            },
            Update::SteerClaimed { key: 1 },
            Update::SteerUnconfirmed {
                key: 1,
                reason: STEER_UNCONFIRMED_REASON.into(),
            },
            Update::TurnEnded { problem: None },
        ]
    );
    assert!(
        !updates
            .iter()
            .any(|update| matches!(update, Update::SteerConfirmed { .. } | Update::Echo(_)))
    );

    // One of two claimed messages confirmed, the other rejected: only the
    // confirmed one becomes a transcript copy; the other is unconfirmed.
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    for frame in [
        event(
            1,
            "agent/inbox/spliced",
            next_step_insert(vec![steer_user("a", "A"), steer_user("b", "B")]),
        ),
        event(2, "agent/inbox/spliced", next_step_claim(2)),
        event(
            3,
            "user/message",
            json!({"id": "a", "source": {"kind": "user"},
                    "content": [{"type": "text", "text": "A"}]}),
        ),
        event(
            4,
            "turn/end",
            json!({"turn": 1, "reason": {"kind": "blocked"}}),
        ),
    ] {
        sdk.translate(&frame).unwrap();
    }
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    assert!(updates.contains(&Update::SteerConfirmed {
        key: 1,
        text: "A".into(),
    }));
    assert!(updates.contains(&Update::SteerUnconfirmed {
        key: 2,
        reason: STEER_REJECTED_REASON.into(),
    }));
    assert!(!updates.iter().any(|update| matches!(
        update,
        Update::SteerConfirmed { text, .. } if text == "B"
    )));

    // A claimed batch rewritten away with no user/message is retired before
    // the step's post-admission events.
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    for frame in [
        event(
            1,
            "agent/inbox/spliced",
            next_step_insert(vec![steer_user("m3", "GONE")]),
        ),
        event(2, "agent/inbox/spliced", next_step_claim(1)),
        event(
            3,
            "user/message",
            json!({"id": "ctx", "source": {"kind": "runtime-context"},
                    "content": [{"type": "text", "text": "context only"}]}),
        ),
        event(4, "request/header", json!({"reason": "series"})),
        event(
            5,
            "assistant/message",
            json!({"message": {"content": [{"type": "text", "text": "reply"}]}}),
        ),
    ] {
        sdk.translate(&frame).unwrap();
    }
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    assert_eq!(
        updates,
        [
            Update::SteerInserted {
                key: 1,
                id: Some("m3".into()),
                text: "GONE".into(),
                before: None,
            },
            Update::SteerClaimed { key: 1 },
            Update::SteerUnconfirmed {
                key: 1,
                reason: STEER_UNCONFIRMED_REASON.into(),
            },
            Update::Reply("reply".into()),
        ]
    );
}

#[test]
fn next_step_cancel_replace_and_partial_history_have_honest_updates() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    let context = json!({"id": "ctx", "role": "user", "source": {"kind": "runtime-context"},
            "content": [{"type": "text", "text": "injected"}]});
    for frame in [
        event(
            1,
            "agent/inbox/spliced",
            json!({"target": "next-step", "start": 0,
                    "inserted": [context, steer_user("m1", "one")]}),
        ),
        event(
            2,
            "agent/inbox/spliced",
            json!({"target": "next-step", "start": 0, "removedCount": 1,
                    "inserted": [], "outcome": "canceled"}),
        ),
        event(
            3,
            "agent/inbox/spliced",
            json!({"target": "next-step", "start": 0, "removedCount": 1,
                    "inserted": [steer_user("m2", "two")], "outcome": "canceled"}),
        ),
        // The canceled id is forgotten: a stray live durable user/message is inert.
        event(
            4,
            "user/message",
            json!({"id": "m1", "source": {"kind": "user"},
                    "content": [{"type": "text", "text": "one"}]}),
        ),
        event(5, "agent/inbox/spliced", next_step_claim(1)),
        event(
            6,
            "user/message",
            json!({"id": "m2", "source": {"kind": "user"},
                    "content": [{"type": "text", "text": "two"}]}),
        ),
    ] {
        sdk.translate(&frame).unwrap();
    }
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            // The non-user context took key 1; the user entry is key 2.
            Update::SteerInserted {
                key: 2,
                id: Some("m1".into()),
                text: "one".into(),
                before: None,
            },
            Update::SteerCanceled { key: 2 },
            Update::SteerInserted {
                key: 3,
                id: Some("m2".into()),
                text: "two".into(),
                before: None,
            },
            Update::SteerClaimed { key: 3 },
            Update::SteerConfirmed {
                key: 3,
                text: "two".into(),
            },
        ]
    );

    // A partial history page starts mid-inbox; unknown placeholder slots
    // keep later splices at the right positions, and unknown removals are
    // never guessed to be user entries.
    let mut sdk = session();
    let updates = replay_events(
        &mut sdk,
        vec![
            json!({"seq": 1, "type": "agent/inbox/spliced",
                    "data": {"target": "next-step", "start": 2,
                        "inserted": [steer_user("c", "C")]}}),
            json!({"seq": 2, "type": "agent/inbox/spliced",
                    "data": {"target": "next-step", "start": 3,
                        "inserted": [steer_user("d", "D")]}}),
            json!({"seq": 3, "type": "agent/inbox/spliced",
                    "data": {"target": "next-step", "start": 1, "removedCount": 1,
                        "inserted": [], "outcome": "canceled"}}),
            json!({"seq": 4, "type": "agent/inbox/spliced",
                    "data": {"target": "next-step", "start": 0,
                        "inserted": [steer_user("e", "E")]}}),
            json!({"seq": 5, "type": "agent/inbox/spliced",
                    "data": next_step_claim(4)}),
        ],
    );
    assert_eq!(
        updates,
        [
            Update::HistoryStart,
            Update::SteerInserted {
                key: 1,
                id: Some("c".into()),
                text: "C".into(),
                before: None,
            },
            Update::SteerInserted {
                key: 2,
                id: Some("d".into()),
                text: "D".into(),
                before: None,
            },
            Update::SteerInserted {
                key: 3,
                id: Some("e".into()),
                text: "E".into(),
                before: Some(1),
            },
            Update::SteerClaimed { key: 3 },
            Update::SteerClaimed { key: 1 },
            Update::SteerClaimed { key: 2 },
            Update::HistoryEnd {
                complete: true,
                oldest_seq: Some(1),
            },
            Update::Ready,
        ]
    );

    // A replacement over an entry before the window: the unknown removal
    // emits nothing, and the inserted message still owns position zero.
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    for frame in [
        event(
            1,
            "agent/inbox/spliced",
            json!({"target": "next-step", "start": 0, "removedCount": 1,
                    "inserted": [steer_user("n", "N")], "outcome": "canceled"}),
        ),
        event(2, "agent/inbox/spliced", next_step_claim(1)),
    ] {
        sdk.translate(&frame).unwrap();
    }
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::SteerInserted {
                key: 1,
                id: Some("n".into()),
                text: "N".into(),
                before: None,
            },
            Update::SteerClaimed { key: 1 },
        ]
    );
}

#[test]
fn next_step_ordering_anchors_cover_prepends_middle_inserts_and_removals() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    let insert = |start: usize, entries: Vec<Value>| json!({"target": "next-step", "start": start, "inserted": entries});
    for frame in [
        event(
            1,
            "agent/inbox/spliced",
            insert(0, vec![steer_user("a", "A")]),
        ),
        event(
            2,
            "agent/inbox/spliced",
            insert(1, vec![steer_user("b", "B")]),
        ),
        // Prepend C before A: anchored to A.
        event(
            3,
            "agent/inbox/spliced",
            insert(0, vec![steer_user("c", "C")]),
        ),
        // Middle insert D between C and A: anchored to A.
        event(
            4,
            "agent/inbox/spliced",
            insert(1, vec![steer_user("d", "D")]),
        ),
        // Cancel C: surviving order D, A, B.
        event(
            5,
            "agent/inbox/spliced",
            json!({"target": "next-step", "start": 0, "removedCount": 1,
                    "inserted": [], "outcome": "canceled"}),
        ),
        // Middle insert E after D: anchored to A.
        event(
            6,
            "agent/inbox/spliced",
            insert(1, vec![steer_user("e", "E")]),
        ),
    ] {
        sdk.translate(&frame).unwrap();
    }
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::SteerInserted {
                key: 1,
                id: Some("a".into()),
                text: "A".into(),
                before: None,
            },
            Update::SteerInserted {
                key: 2,
                id: Some("b".into()),
                text: "B".into(),
                before: None,
            },
            Update::SteerInserted {
                key: 3,
                id: Some("c".into()),
                text: "C".into(),
                before: Some(1),
            },
            Update::SteerInserted {
                key: 4,
                id: Some("d".into()),
                text: "D".into(),
                before: Some(1),
            },
            Update::SteerCanceled { key: 3 },
            Update::SteerInserted {
                key: 5,
                id: Some("e".into()),
                text: "E".into(),
                before: Some(1),
            },
        ]
    );
}

#[test]
fn durable_user_message_confirms_missed_claim_and_keeps_prompt_correlation() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    for frame in [
        event(
            1,
            "agent/inbox/spliced",
            next_step_insert(vec![steer_user("m1", "steer")]),
        ),
        event(
            2,
            "user/message",
            json!({"id": "m1", "source": {"kind": "user"},
                    "content": [{"type": "text", "text": "steer"}]}),
        ),
        // The entry left the reconstructed inbox; a later append starts at 0.
        event(
            3,
            "agent/inbox/spliced",
            next_step_insert(vec![steer_user("m2", "second")]),
        ),
        // A queued next-turn prompt is claimed at the same step boundary.
        event(
            4,
            "agent/inbox/spliced",
            json!({"target": "next-turn", "start": 0,
                    "inserted": [steer_user("prompt", "ordinary")]}),
        ),
        event(
            5,
            "agent/inbox/spliced",
            json!({"target": "next-turn", "start": 0, "removedCount": 1,
                    "inserted": []}),
        ),
        event(6, "agent/inbox/spliced", next_step_claim(1)),
        event(
            7,
            "user/message",
            json!({"id": "m2", "source": {"kind": "user"},
                    "content": [{"type": "text", "text": "second"}]}),
        ),
        // Ordinary live prompts are not steers and produce no copy here
        // because their next-turn claim already echoed them.
        event(
            8,
            "user/message",
            json!({"id": "prompt", "source": {"kind": "user"},
                    "content": [{"type": "text", "text": "ordinary"}]}),
        ),
    ] {
        sdk.translate(&frame).unwrap();
    }
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    let expected = [
        Update::SteerInserted {
            key: 1,
            id: Some("m1".into()),
            text: "steer".into(),
            before: None,
        },
        Update::SteerConfirmed {
            key: 1,
            text: "steer".into(),
        },
        Update::SteerInserted {
            key: 2,
            id: Some("m2".into()),
            text: "second".into(),
            before: None,
        },
        Update::SteerClaimed { key: 2 },
        Update::SteerConfirmed {
            key: 2,
            text: "second".into(),
        },
    ];
    assert!(
        updates
            .iter()
            .filter(|update| !matches!(update, Update::Inbox { .. }))
            .eq(expected.iter()),
        "{updates:?}"
    );
    assert!(
        !updates.iter().any(
            |update| matches!(update, Update::SteerConfirmed { text, .. } if text == "ordinary")
        )
    );
}

#[test]
fn next_step_duplicate_frames_replay_reset_malformed_and_sync_recovery() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    let frame = event(
        1,
        "agent/inbox/spliced",
        next_step_insert(vec![steer_user("m1", "once")]),
    );
    sdk.translate(&frame).unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [Update::SteerInserted {
            key: 1,
            id: Some("m1".into()),
            text: "once".into(),
            before: None,
        }]
    );
    sdk.translate(&frame).unwrap();
    assert!(sdk.pending.is_empty(), "duplicate seq emitted again");

    // Replaying a fresh page drops the old pending entry.
    sdk.history = Some(History {
        deadline: Instant::now() + REPLAY_TIMEOUT,
        request: Some(50),
        held: Vec::new(),
    });
    sdk.bridge_calls.insert(50, BridgeCall::History.into());
    sdk.bridge_frame(&json!({"id": 50, "result": {"events": []}}))
        .unwrap();
    sdk.pending.clear();
    sdk.translate(&event(2, "agent/inbox/spliced", next_step_claim(1)))
        .unwrap();
    sdk.translate(&event(
        3,
        "user/message",
        json!({"id": "m1", "source": {"kind": "user"},
                "content": [{"type": "text", "text": "once"}]}),
    ))
    .unwrap();
    assert!(
        sdk.pending.is_empty(),
        "old steer state survived replay: {:?}",
        sdk.pending
    );

    // Absurd coordinates lose synchronization explicitly once and clear
    // state; further events are refused until a replay rebuilds it.
    sdk.translate(&event(
        4,
        "agent/inbox/spliced",
        json!({"target": "next-step", "start": u64::MAX,
                "inserted": [steer_user("huge", "huge")]}),
    ))
    .unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [Update::SteerSyncLost(
            "The next-step inbox exceeded the tracked bound".into()
        )]
    );
    sdk.translate(&event(
        5,
        "agent/inbox/spliced",
        json!({"target": "next-step", "start": 0, "removedCount": u64::MAX,
                "inserted": []}),
    ))
    .unwrap();
    sdk.translate(&event(
        6,
        "agent/inbox/spliced",
        next_step_insert(vec![steer_user("late", "late")]),
    ))
    .unwrap();
    assert!(sdk.pending.is_empty());
    assert!(sdk.steers.entries.is_empty());

    // A fresh history page is the reset path and accepts new splices.
    sdk.translate(&event(
        7,
        "agent/inbox/spliced",
        next_step_insert(vec![steer_user("still-stale", "stale")]),
    ))
    .unwrap();
    assert!(sdk.pending.is_empty(), "sync loss persisted across reset");
    let updates = replay_events(
        &mut sdk,
        vec![json!({"seq": 1, "type": "agent/inbox/spliced",
                "data": next_step_insert(vec![steer_user("fresh", "fresh")])})],
    );
    // Keys stay monotonic across the reset so a late old update cannot
    // alias the fresh row.
    assert!(updates.contains(&Update::SteerInserted {
        key: 2,
        id: Some("fresh".into()),
        text: "fresh".into(),
        before: None,
    }));
}

#[test]
fn next_step_collection_is_bounded_across_repeated_valid_prepends() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    let mut seq = 0u64;
    let insert_batch = |count: usize, offset: usize| {
        (0..count)
            .map(|n| {
                steer_user(
                    &format!("id-{}", offset + n),
                    &format!("steer-{}", offset + n),
                )
            })
            .collect::<Vec<_>>()
    };
    // Fill to exactly the bound with valid-sized prepends.
    let batch = 64;
    for step in 0..MAX_NEXT_STEP_SLOTS / batch {
        seq += 1;
        sdk.translate(&event(
            seq,
            "agent/inbox/spliced",
            json!({"target": "next-step", "start": 0,
                    "inserted": insert_batch(batch, step * batch)}),
        ))
        .unwrap();
        let updates: Vec<_> = sdk.pending.drain(..).collect();
        assert_eq!(updates.len(), batch);
        assert!(sdk.steers.entries.len() <= MAX_NEXT_STEP_SLOTS);
    }
    assert_eq!(sdk.steers.entries.len(), MAX_NEXT_STEP_SLOTS);
    // A same-length replacement at the bound stays valid (resulting length
    // is checked before mutation, not just the previous length).
    seq += 1;
    sdk.translate(&event(
        seq,
        "agent/inbox/spliced",
        json!({"target": "next-step", "start": 0, "removedCount": batch,
                "inserted": insert_batch(batch, 9000), "outcome": "canceled"}),
    ))
    .unwrap();
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    assert_eq!(
        updates
            .iter()
            .filter(|update| matches!(update, Update::SteerCanceled { .. }))
            .count(),
        batch
    );
    assert_eq!(
        updates
            .iter()
            .filter(|update| matches!(update, Update::SteerInserted { .. }))
            .count(),
        batch
    );
    assert_eq!(sdk.steers.entries.len(), MAX_NEXT_STEP_SLOTS);

    // One more valid-sized prepend would exceed the bound: sync is lost
    // explicitly, memory is cleared, and stale presentation updates stop.
    seq += 1;
    sdk.translate(&event(
        seq,
        "agent/inbox/spliced",
        json!({"target": "next-step", "start": 0,
                "inserted": insert_batch(1, 77777)}),
    ))
    .unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [Update::SteerSyncLost(
            "The next-step inbox exceeded the tracked bound".into()
        )]
    );
    assert!(sdk.steers.entries.is_empty());
    assert!(sdk.steers.claimed.is_empty());
    assert!(sdk.steers.sync_lost);
    // A subsequent claim cannot emit stale presentation updates.
    seq += 1;
    sdk.translate(&event(
        seq,
        "agent/inbox/spliced",
        next_step_claim(MAX_NEXT_STEP_SLOTS),
    ))
    .unwrap();
    assert!(sdk.pending.is_empty());
}

/// Insertion, identity-free claim, and durable user/message produce
/// one claimed state and one final authoritative transcript echo, never two.
#[test]
fn replayed_next_step_claim_confirms_once_from_durable_user_message() {
    let mut sdk = session();
    let updates = replay_events(
        &mut sdk,
        vec![
            json!({"seq": 1, "type": "agent/inbox/spliced",
                    "data": next_step_insert(vec![steer_user("m1", "please")])}),
            json!({"seq": 2, "type": "agent/inbox/spliced", "data": next_step_claim(1)}),
            json!({"seq": 3, "type": "user/message", "surfaceOp": "append",
                    "data": {"id": "m1", "source": {"kind": "user"},
                        "content": [{"type": "text", "text": "please"}]}}),
        ],
    );
    assert_eq!(
        updates,
        [
            Update::HistoryStart,
            Update::SteerInserted {
                key: 1,
                id: Some("m1".into()),
                text: "please".into(),
                before: None,
            },
            Update::SteerClaimed { key: 1 },
            Update::SteerConfirmed {
                key: 1,
                text: "please".into(),
            },
            Update::HistoricalInput("please".into()),
            Update::HistoryEnd {
                complete: true,
                oldest_seq: Some(1),
            },
            Update::Ready,
        ]
    );
}

/// When replay ends after a claim splice whose durable user/message
/// arrives live, that confirmation owns the single authoritative copy.
#[test]
fn live_user_message_after_replayed_claim_confirms_once_with_authoritative_text() {
    let mut sdk = session();
    let updates = replay_events(
        &mut sdk,
        vec![
            json!({"seq": 1, "type": "agent/inbox/spliced",
                    "data": next_step_insert(vec![steer_user("m1", "late echo")])}),
            json!({"seq": 2, "type": "agent/inbox/spliced", "data": next_step_claim(1)}),
        ],
    );
    assert_eq!(
        updates,
        [
            Update::HistoryStart,
            Update::SteerInserted {
                key: 1,
                id: Some("m1".into()),
                text: "late echo".into(),
                before: None,
            },
            Update::SteerClaimed { key: 1 },
            Update::HistoryEnd {
                complete: true,
                oldest_seq: Some(1),
            },
            Update::Ready,
        ]
    );
    sdk.pending.clear();
    sdk.translate(&event(
        3,
        "user/message",
        json!({"id": "m1", "source": {"kind": "user"},
                "content": [{"type": "text", "text": "late echo"}]}),
    ))
    .unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [Update::SteerConfirmed {
            key: 1,
            text: "late echo".into(),
        }]
    );
}

/// A pre-step rejection in replay has no false transcript copy; the
/// claimed entry retires as unconfirmed beside the durable turn/end.
#[test]
fn replayed_pre_step_rejection_is_unconfirmed_without_echo() {
    let mut sdk = session();
    let updates = replay_events(
        &mut sdk,
        vec![
            json!({"seq": 1, "type": "agent/inbox/spliced",
                    "data": next_step_insert(vec![steer_user("m1", "blocked")])}),
            json!({"seq": 2, "type": "agent/inbox/spliced", "data": next_step_claim(1)}),
            json!({"seq": 3, "type": "turn/end",
                    "data": {"turn": 1, "reason": {"kind": "blocked"}}}),
        ],
    );
    assert_eq!(
        updates,
        [
            Update::HistoryStart,
            Update::SteerInserted {
                key: 1,
                id: Some("m1".into()),
                text: "blocked".into(),
                before: None,
            },
            Update::SteerClaimed { key: 1 },
            Update::SteerUnconfirmed {
                key: 1,
                reason: STEER_REJECTED_REASON.into(),
            },
            Update::TurnEnded {
                problem: Some("Turn blocked by Harness policy.".into()),
            },
            Update::HistoryEnd {
                complete: true,
                oldest_seq: Some(1),
            },
            Update::Ready,
        ]
    );
}

/// `/queue clear` goes only to the bridge, carries the session and never
/// a count or index, and reports exactly what Harness confirmed.
#[test]
fn queue_clear_reports_only_what_harness_confirms() {
    // No bridge: nothing is sent and the reason says why.
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    sdk.control(Operation::ClearQueue).unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::QueueCleared(QueueClear::Unsent(reason)))
            if reason.contains("needs the Harness bridge")
    ));
    assert!(sdk.bridge_calls.is_empty());

    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    let reply = |sdk: &mut SdkSession, peer: &mut _, result: Value| {
        let request = next_bridge_request(peer);
        assert_eq!(request["method"], "session/queue/clear");
        assert_eq!(request["params"], json!({"sessionId": "s"}));
        let mut frame = result;
        frame["id"] = request["id"].clone();
        send_bridge_frame(peer, frame);
        let mut updates = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while pending_kinds(sdk).contains(&"clear-queue") {
            assert!(Instant::now() < deadline, "no clear reply");
            updates.extend(drain_poll(sdk));
            thread::sleep(Duration::from_millis(1));
        }
        updates
    };
    let before = sdk.sdk.next_id;
    sdk.control(Operation::ClearQueue).unwrap();
    // A second clear while one is in flight is refused, not sent.
    sdk.control(Operation::ClearQueue).unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::QueueCleared(QueueClear::Unsent(reason))) if reason.contains("in progress")
    ));
    assert_eq!(
        reply(
            &mut sdk,
            &mut peer,
            json!({"result": {"cleared": 2, "missing": 1}})
        ),
        [Update::QueueCleared(QueueClear::Done {
            cleared: 2,
            missing: 1
        })]
    );
    assert_eq!(sdk.sdk.next_id, before, "nothing goes to the SDK");
    for (result, expected) in [
        (
            json!({"result": {"cleared": 1, "missing": 0, "error": "append failed"}}),
            QueueClear::Partial {
                cleared: 1,
                error: "append failed".into(),
                cleanup: false,
            },
        ),
        (
            json!({"result": {"cleared": 1, "missing": 0, "error": "cleanup failed",
                    "cleanup": true}}),
            QueueClear::Partial {
                cleared: 1,
                error: "cleanup failed".into(),
                cleanup: true,
            },
        ),
        (
            json!({"error": {"code": -32000, "message": "no live session \"s\" in this runtime"}}),
            QueueClear::Rejected("no live session \"s\" in this runtime".into()),
        ),
        (
            json!({"result": {"accepted": true}}),
            QueueClear::Unknown("Harness sent an unreadable queue reply".into()),
        ),
    ] {
        sdk.control(Operation::ClearQueue).unwrap();
        assert_eq!(
            reply(&mut sdk, &mut peer, result),
            [Update::QueueCleared(expected)]
        );
    }

    // A written clear with no reply is unknown, not retried.
    sdk.control(Operation::ClearQueue).unwrap();
    next_bridge_request(&mut peer);
    sdk.expire_bridge_calls(Instant::now() + Duration::from_secs(60));
    let cleared: Vec<_> = sdk
        .pending
        .drain(..)
        .filter(|update| matches!(update, Update::QueueCleared(_)))
        .collect();
    assert!(
        matches!(cleared.as_slice(), [Update::QueueCleared(QueueClear::Unknown(reason))]
                if reason.contains("Timed out")),
        "{cleared:?}"
    );
    assert!(!pending_kinds(&sdk).contains(&"clear-queue"));

    // An unconfirmed submission may be in the queue or not: fail closed.
    sdk.admission = Some(pending(9));
    sdk.control(Operation::ClearQueue).unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::QueueCleared(QueueClear::Unsent(reason))) if reason.contains("unconfirmed")
    ));
    assert!(!pending_kinds(&sdk).contains(&"clear-queue"));
    sdk.admission = None;

    // A session switch retires the clear; its late reply is ignored and
    // the successor session is never targeted.
    sdk.control(Operation::ClearQueue).unwrap();
    let request = next_bridge_request(&mut peer);
    sdk.new_session().unwrap();
    assert!(!pending_kinds(&sdk).contains(&"clear-queue"));
    sdk.pending.clear();
    send_bridge_frame(
        &mut peer,
        json!({"id": request["id"], "result": {"cleared": 3, "missing": 0}}),
    );
    thread::sleep(Duration::from_millis(50));
    assert!(
        !drain_poll(&mut sdk)
            .iter()
            .any(|update| matches!(update, Update::QueueCleared(_)))
    );
}

#[test]
fn compaction_cancel_failures_are_reported_never_retried() {
    // No bridge: nothing is sent, and the reason says why.
    let mut sdk = session();
    sdk.pending.clear();
    sdk.control(Operation::CancelCompaction { id: "m".into() })
        .unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::Failed(reason)) if reason.contains("needs the Harness bridge")
    ));
    assert!(sdk.bridge_calls.is_empty());

    // A refusal names the bridge's reason; a nothing-to-cancel reply is silent.
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    for (reply, expected) in [
        (
            json!({"error": {"code": -32000, "message": "no live session \"s\" in this runtime"}}),
            Some("Could not cancel compaction: no live session \"s\" in this runtime"),
        ),
        (
            json!({"result": {"compactionId": "m", "cancelled": false}}),
            None,
        ),
    ] {
        sdk.control(Operation::CancelCompaction { id: "m".into() })
            .unwrap();
        let request = next_bridge_request(&mut peer);
        let mut frame = reply;
        frame["id"] = request["id"].clone();
        send_bridge_frame(&mut peer, frame);
        let mut updates = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while pending_kinds(&sdk).contains(&"cancel-compaction") {
            assert!(Instant::now() < deadline, "no cancel reply");
            updates.extend(drain_poll(&mut sdk));
            thread::sleep(Duration::from_millis(1));
        }
        match expected {
            Some(message) => assert_eq!(updates, [Update::Failed(message.into())]),
            None => assert!(updates.is_empty(), "{updates:?}"),
        }
    }

    // A written cancel with no reply is unconfirmed, not retried.
    sdk.control(Operation::CancelCompaction { id: "m".into() })
        .unwrap();
    next_bridge_request(&mut peer);
    sdk.expire_bridge_calls(Instant::now() + Duration::from_secs(60));
    let failed: Vec<_> = sdk
        .pending
        .drain(..)
        .filter(|update| matches!(update, Update::Failed(_)))
        .collect();
    assert!(
        matches!(failed.as_slice(), [Update::Failed(reason)]
                if reason.starts_with("Cancel not confirmed")
                    && reason.ends_with("It may already have been applied.")),
        "{failed:?}"
    );
    assert!(!pending_kinds(&sdk).contains(&"cancel-compaction"));

    // A new attachment retires an outstanding cancel; its late reply is ignored.
    sdk.control(Operation::CancelCompaction { id: "m".into() })
        .unwrap();
    let request = next_bridge_request(&mut peer);
    sdk.new_session().unwrap();
    assert!(!pending_kinds(&sdk).contains(&"cancel-compaction"));
    sdk.pending.clear();
    send_bridge_frame(
        &mut peer,
        json!({"id": request["id"], "error": {"code": -32000, "message": "late"}}),
    );
    thread::sleep(Duration::from_millis(50));
    let late = drain_poll(&mut sdk);
    assert!(
        !late
            .iter()
            .any(|update| matches!(update, Update::Failed(_))),
        "{late:?}"
    );
}

#[test]
fn own_compact_command_reports_its_attempt_once() {
    let mut sdk = session();
    sdk.admission_native = true;
    let manual = json!({"compactionId": "m", "turn": null, "sourceCommandId": "c1"});
    sdk.translate(&event(1, "compaction/start", manual.clone()))
        .unwrap();
    sdk.translate(&event(
        2,
        "compaction/summary",
        json!({"compactionId": "m"}),
    ))
    .unwrap();
    sdk.translate(&event(3, "compaction/end", manual)).unwrap();
    sdk.translate(
        &json!({"id": 7, "result": {"kind": "command", "execution": {
            "commandId": "c1",
            "result": {"kind": "success", "text": "Compacted 4 history items (~900 tokens)."}}}}),
    )
    .unwrap();
    assert_eq!(
        compaction_updates(&mut sdk),
        [
            Update::Compaction(Compaction::Started {
                id: "m".into(),
                turn: None
            }),
            ended("m", CompactionOutcome::Reported),
            Update::Accepted,
            Update::CommandDone {
                text: "Compacted 4 history items (~900 tokens).".into(),
                error: false
            },
        ]
    );

    // Another client's attempt ends while this client's command is out;
    // a reply for a different command releases that attempt's own end.
    sdk.admission = Some(pending(8));
    sdk.admission_native = true;
    let other = json!({"compactionId": "o", "turn": null, "sourceCommandId": "c2"});
    sdk.translate(&event(4, "compaction/start", other)).unwrap();
    sdk.translate(&event(
        5,
        "compaction/end",
        json!({"compactionId": "o", "turn": null, "error": "history changed"}),
    ))
    .unwrap();
    sdk.translate(
        &json!({"id": 8, "result": {"kind": "command", "execution": {
            "commandId": "c3", "result": {"kind": "error", "text": "Compaction is unavailable"}}}}),
    )
    .unwrap();
    assert_eq!(
        compaction_updates(&mut sdk),
        [
            Update::Compaction(Compaction::Started {
                id: "o".into(),
                turn: None
            }),
            ended("o", CompactionOutcome::Reported),
            ended("o", CompactionOutcome::Failed("history changed".into())),
            Update::Accepted,
            Update::CommandDone {
                text: "Compaction is unavailable".into(),
                error: true
            },
        ]
    );
}

#[test]
fn replayed_compaction_reports_history_without_live_status() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.history = Some(History {
        deadline: Instant::now() + REPLAY_TIMEOUT,
        request: Some(50),
        held: vec![
            // The live end of the attempt the replayed log left open.
            event(
                6,
                "compaction/end",
                json!({"compactionId": "open", "turn": null, "error": "aborted"}),
            )["params"]["event"]
                .clone(),
        ],
    });
    sdk.bridge_calls.insert(50, BridgeCall::History.into());
    let replayed =
        |seq: u64, kind: &str, data: Value| json!({"seq": seq, "type": kind, "data": data});
    sdk.bridge_frame(&json!({"id": 50, "result": {"events": [
        replayed(1, "compaction/start", json!({"compactionId": "a", "turn": 1})),
        replayed(2, "compaction/summary", json!({"compactionId": "a"})),
        replayed(3, "compaction/end", json!({"compactionId": "a", "turn": 1})),
        // An end without its start (cut by the page) is not reported.
        replayed(4, "compaction/end", json!({"compactionId": "cut", "turn": null})),
        replayed(5, "compaction/start", json!({"compactionId": "open", "turn": null})),
    ]}}))
    .unwrap();
    assert_eq!(
        compaction_updates(&mut sdk),
        [
            Update::HistoryStart,
            ended("a", CompactionOutcome::Succeeded),
            Update::HistoryEnd {
                complete: true,
                oldest_seq: Some(1)
            },
            ended("open", CompactionOutcome::Failed("aborted".into())),
        ]
    );
}

#[test]
fn bridge_model_selection_event_updates_effort() {
    let mut sdk = session();
    sdk.translate(&json!({"method": "session.event", "params": {
            "sessionId": "s",
            "event": {"type": "model/selection", "seq": 9, "time": 0,
                "data": {"provider": "fixture", "model": "fixture", "reasoningEffort": "low"}}}}))
        .unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::Model("fixture/fixture".into()),
            Update::Effort(Some("low".into())),
        ]
    );
}

/// `/new` starts a fresh session and reapplies the retained `/model`
/// choice. Harness records that as a live `model/selection` event, but it
/// is the new session's starting route, not a user switch: it must be
/// adopted silently so the "New Harness session" notice stays in the
/// footer instead of being replaced by a Model/Reasoning change toast.
#[test]
fn new_session_reapply_is_adopted_without_announcing_a_change() {
    for (route, effort) in [
        ("fixture/fixture", Some("high")),
        ("fixture/other", Some("high")),
        ("fixture/other", None),
    ] {
        let (provider, model) = route.split_once('/').unwrap();
        for event_first in [true, false] {
            let mut sdk = session();
            sdk.admission = None;
            let mut peer = mock_provider_bridge(&mut sdk);
            sdk.route = Some((route.into(), effort.map(str::to_owned)));
            sdk.pending.clear();

            let fresh = sdk.new_session().unwrap().unwrap();
            let mut app = crate::app::App::new(crate::transcript::Info {
                model: "fixture/fixture".into(),
                cwd: "~".into(),
                session: "launch".into(),
            });
            app.apply(Update::Ready);
            app.session_started(fresh.clone());
            let mut updates: Vec<Update> = sdk.pending.drain(..).collect();
            assert_eq!(
                updates,
                [Update::ModelChange(ModelChange::Pending)],
                "{route} {effort:?} event_first={event_first}"
            );

            let touch = *sdk.controls.keys().next().unwrap();
            sdk.translate(&json!({"id": touch, "result": {"cwd": "/fresh"}}))
                .unwrap();
            let request = next_bridge_request(&mut peer);
            assert_eq!(request["method"], "session/model");
            let mut selection = json!({"provider": provider, "model": model});
            if let Some(effort) = effort {
                assert_eq!(request["params"]["reasoningEffort"], effort);
                selection["reasoningEffort"] = json!(effort);
            } else {
                assert!(request["params"].get("reasoningEffort").is_none());
            }
            let event = json!({"method": "session.event", "params": {
                "sessionId": fresh,
                "event": {"type": "model/selection", "seq": 1, "time": 0, "data": selection},
            }});
            let reply = json!({"id": request["id"], "result": {"current": selection}});
            if event_first {
                sdk.translate(&event).unwrap();
                sdk.bridge_frame(&reply).unwrap();
            } else {
                sdk.bridge_frame(&reply).unwrap();
                sdk.translate(&event).unwrap();
            }
            updates.extend(sdk.pending.drain(..));
            let transcript = format!("{updates:?}");
            for update in updates.drain(..) {
                app.apply(update);
            }
            assert_eq!(app.info.model, route, "{transcript}");
            assert_eq!(app.effort.as_deref(), effort, "{transcript}");
            assert_eq!(
                app.toast.as_ref().map(|(text, ..)| text.as_str()),
                Some("New Harness session"),
                "{route} {effort:?} event_first={event_first}: {transcript}"
            );
        }
    }
}

#[test]
fn failed_reapply_does_not_swallow_a_later_live_selection() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.route = Some(("fixture/fixture".into(), Some("high".into())));
    sdk.pending.clear();
    let fresh = sdk.new_session().unwrap().unwrap();
    sdk.pending.clear();
    let touch = *sdk.controls.keys().next().unwrap();
    sdk.translate(&json!({"id": touch, "result": {"cwd": "/fresh"}}))
        .unwrap();
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "session/model");
    sdk.bridge_frame(&json!({"id": request["id"], "error": {"message": "unsupported"}}))
        .unwrap();
    let failed: Vec<_> = sdk.pending.drain(..).collect();
    assert!(
        matches!(
            failed.as_slice(),
            [
                Update::ModelChange(ModelChange::Unconfirmed),
                Update::Failed(_)
            ]
        ),
        "{failed:?}"
    );
    // A later live selection is not mistaken for the failed reapply.
    sdk.translate(&json!({"method": "session.event", "params": {
            "sessionId": fresh,
            "event": {"type": "model/selection", "seq": 1, "time": 0,
                "data": {"provider": "fixture", "model": "fixture", "reasoningEffort": "high"}}}}))
        .unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::Model("fixture/fixture".into()),
            Update::Effort(Some("high".into())),
        ]
    );
}

#[test]
fn harness_requests_become_tickets() {
    let mut sdk = session();
    sdk.translate(&json!({"method":"subagent.started", "params": {"parentSessionId":"s", "childSessionId":"child"}})).unwrap();
    sdk.translate(&json!({"jsonrpc": "2.0", "id": 41, "method": "approval/request",
            "params": {"sessionId": "child", "toolName": "fixture-write", "reason": "write marker"}}))
            .unwrap();
    sdk.translate(&json!({"jsonrpc": "2.0", "id": "q", "method": "user-question/ask",
            "params": {"requestId": "r1", "sessionId": "s", "questions": [{"id": "plan-review",
                "header": "Plan review", "question": "Approve?", "detail": "1. do it",
                "intent": {"kind": "plan-review", "approve": "Approve"},
                "options": [{"label": "Approve"}, {"label": "Keep planning", "description": "more"}]}]}}))
            .unwrap();
    sdk.translate(
        &json!({"jsonrpc": "2.0", "method": "user-question.cancelled",
            "params": {"requestId": "r1", "sessionId": "s"}}),
    )
    .unwrap();
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    assert_eq!(
        updates[0],
        Update::Approval(Approval {
            ticket: 1,
            tool: "fixture-write".into(),
            call: None,
            reason: Some("write marker".into()),
            child_session: Some("child".into()),
            arguments: None,
        })
    );
    let Update::Questions(questions) = &updates[1] else {
        panic!("{updates:?}")
    };
    assert_eq!(questions.ticket, 2);
    assert!(questions.items[0].plan_review);
    assert_eq!(
        questions.items[0].options[1],
        ("Keep planning".into(), Some("more".into()))
    );
    assert_eq!(
        updates[2],
        Update::QuestionsWithdrawn {
            request: "r1".into()
        }
    );
    assert_eq!(sdk.tickets[&1].id, json!(41));
    sdk.respond(1, Reply::Approval(Outcome::AllowOnce)).unwrap();
    sdk.respond(1, Reply::Dismissed).unwrap();
    assert!(sdk.tickets.is_empty());
}

#[test]
fn approval_settlement_retires_only_the_matching_live_ticket() {
    let mut sdk = session();
    sdk.translate(&json!({"method":"subagent.started", "params":{"parentSessionId":"s", "childSessionId":"child"}})).unwrap();
    let event = |session, seq, kind: &str, data: Value| {
        json!({"method": "session.event", "params": {"sessionId": session,
                "event": {"seq": seq, "type": kind, "data": data}}})
    };
    let ask = |session, seq, audit, call| {
        event(
            session,
            seq,
            "approval/asked",
            json!({"id": audit, "callId": call, "toolName":"write"}),
        )
    };
    let request = |session: &str, id, call| {
        json!({"method":"approval/request", "id":id,
                "params":{"sessionId":session, "callId":call, "toolName":"write"}})
    };
    sdk.translate(&ask("s", 1, "root-approval", "same-call"))
        .unwrap();
    sdk.translate(&request("s", 10, "same-call")).unwrap();
    sdk.translate(&ask("child", 1, "child-approval", "same-call"))
        .unwrap();
    sdk.translate(&request("child", 11, "same-call")).unwrap();
    sdk.pending.clear();

    let settled = |session, seq, id| {
        event(
            session,
            seq,
            "approval/decided",
            json!({"id":id,"outcome":"cancelled"}),
        )
    };
    sdk.translate(&settled("s", 2, "child-approval")).unwrap();
    assert!(sdk.tickets.contains_key(&2));
    sdk.translate(&settled("child", 2, "child-approval"))
        .unwrap();
    assert!(sdk.pending.contains(&Update::ApprovalSettled { ticket: 2 }));
    assert!(!sdk.tickets.contains_key(&2));
    assert!(sdk.tickets.contains_key(&1));
    sdk.respond(2, Reply::Approval(Outcome::AllowOnce)).unwrap();

    // The pinned callback has no audit ID; equal, outstanding audit
    // metadata cannot be matched reliably. Do not retire on guessed IDs.
    sdk.translate(&ask("s", 3, "ambiguous-a", "other-call"))
        .unwrap();
    sdk.translate(&ask("s", 4, "ambiguous-b", "other-call"))
        .unwrap();
    sdk.translate(&request("s", 12, "other-call")).unwrap();
    sdk.translate(&settled("s", 5, "ambiguous-a")).unwrap();
    assert!(sdk.tickets.contains_key(&3));
    sdk.translate(&event("s", 6, "turn/end", json!({})))
        .unwrap();
    assert!(sdk.pending.contains(&Update::ApprovalSettled { ticket: 3 }));
    assert!(sdk.tickets.is_empty());
}

#[test]
fn subagent_approvals_carry_the_child_calls_full_arguments() {
    let mut sdk = session();
    sdk.translate(&json!({"method":"subagent.started",
            "params":{"parentSessionId":"s","childSessionId":"child"}}))
        .unwrap();
    let arguments = json!({"command":"printf '%s\\n' one\ntwo\nthree"}).to_string();
    sdk.translate(&event_in(
        "child",
        1,
        "tool/call",
        json!({"callId":"c1","name":"bash","arguments":arguments}),
    ))
    .unwrap();
    sdk.translate(&approval_request(json!("child-ask"), "child", "c1"))
        .unwrap();
    let approval = next_approval(&mut sdk);
    assert_eq!(approval.child_session.as_deref(), Some("child"));
    assert_eq!(approval.call.as_deref(), Some("c1"));
    assert_eq!(approval.arguments.as_deref(), Some(arguments.as_str()));

    // A child call without arguments has no details to carry.
    sdk.translate(&event_in(
        "child",
        2,
        "tool/call",
        json!({"callId":"c2","name":"bash"}),
    ))
    .unwrap();
    sdk.translate(&approval_request(json!("missing-ask"), "child", "c2"))
        .unwrap();
    assert_eq!(next_approval(&mut sdk).arguments, None);
}

#[test]
fn root_and_child_calls_with_the_same_id_keep_their_own_arguments() {
    let mut sdk = session();
    sdk.translate(&json!({"method":"subagent.started",
            "params":{"parentSessionId":"s","childSessionId":"child"}}))
        .unwrap();
    let root_arguments = json!({"command":"echo root"}).to_string();
    let child_arguments = json!({"command":"echo child"}).to_string();
    sdk.translate(&event_in(
        "s",
        1,
        "tool/call",
        json!({"callId":"same","name":"bash","arguments":root_arguments}),
    ))
    .unwrap();
    sdk.translate(&event_in(
        "child",
        1,
        "tool/call",
        json!({"callId":"same","name":"bash","arguments":child_arguments}),
    ))
    .unwrap();
    sdk.translate(&approval_request(json!(1), "s", "same"))
        .unwrap();
    assert_eq!(next_approval(&mut sdk).arguments, None);
    sdk.translate(&approval_request(json!(2), "child", "same"))
        .unwrap();
    assert_eq!(
        next_approval(&mut sdk).arguments.as_deref(),
        Some(child_arguments.as_str())
    );
}

#[test]
fn nested_subagent_approvals_receive_grandchild_arguments() {
    let mut sdk = session();
    sdk.translate(&json!({"method":"subagent.started",
            "params":{"parentSessionId":"s","childSessionId":"child"}}))
        .unwrap();
    sdk.translate(&json!({"method":"subagent.started",
            "params":{"parentSessionId":"child","childSessionId":"grandchild"}}))
        .unwrap();
    let arguments = json!({"command":"echo grandchild"}).to_string();
    sdk.translate(&event_in(
        "grandchild",
        1,
        "tool/call",
        json!({"callId":"g1","name":"bash","arguments":arguments}),
    ))
    .unwrap();
    sdk.translate(&approval_request(json!("grand-ask"), "grandchild", "g1"))
        .unwrap();
    let approval = next_approval(&mut sdk);
    assert_eq!(approval.child_session.as_deref(), Some("grandchild"));
    assert_eq!(approval.arguments.as_deref(), Some(arguments.as_str()));

    // A descendant's own catalog event also establishes its children.
    sdk.translate(&event_in(
        "child",
        1,
        "subagent/catalog",
        json!({"childId":"catalog-grand","name":"agent-2"}),
    ))
    .unwrap();
    let arguments = json!({"command":"echo catalog grandchild"}).to_string();
    sdk.translate(&event_in(
        "catalog-grand",
        1,
        "tool/call",
        json!({"callId":"g2","name":"bash","arguments":arguments}),
    ))
    .unwrap();
    sdk.translate(&approval_request(
        json!("catalog-ask"),
        "catalog-grand",
        "g2",
    ))
    .unwrap();
    let approval = next_approval(&mut sdk);
    assert_eq!(approval.child_session.as_deref(), Some("catalog-grand"));
    assert_eq!(approval.arguments.as_deref(), Some(arguments.as_str()));
}

/// A call that says nothing usable must not be shown as the one before it.
#[test]
fn a_descendant_call_without_arguments_drops_those_of_the_same_id() {
    let mut sdk = session();
    sdk.translate(&json!({"method":"subagent.started",
            "params":{"parentSessionId":"s","childSessionId":"child"}}))
        .unwrap();
    let first = json!({"command": "ls"}).to_string();
    for (index, data) in [
        json!({"callId": "c", "name": "bash", "arguments": first}),
        json!({"callId": "c", "name": "bash", "arguments": {"command": "rm"}}),
    ]
    .into_iter()
    .enumerate()
    {
        sdk.translate(&event_in("child", index as u64 + 1, "tool/call", data))
            .unwrap();
    }
    sdk.translate(&approval_request(json!("a"), "child", "c"))
        .unwrap();
    assert_eq!(next_approval(&mut sdk).arguments, None);
}

#[test]
fn descendant_arguments_are_bounded_and_missing_details_stay_missing() {
    let mut sdk = session();
    sdk.translate(&json!({"method":"subagent.started",
            "params":{"parentSessionId":"s","childSessionId":"child"}}))
        .unwrap();
    // Never tracked.
    sdk.translate(&approval_request(json!("missing"), "child", "unknown"))
        .unwrap();
    assert_eq!(next_approval(&mut sdk).arguments, None);

    // The count bound evicts whole oldest entries.
    let arguments = |index: usize| json!({"command": format!("echo {index}")}).to_string();
    for index in 0..=MAX_DESCENDANT_CALLS {
        let call = format!("count-{index}");
        let args = arguments(index);
        sdk.translate(&event_in(
            "child",
            index as u64 + 1,
            "tool/call",
            json!({"callId": call, "name": "bash", "arguments": args}),
        ))
        .unwrap();
    }
    sdk.translate(&approval_request(json!("oldest"), "child", "count-0"))
        .unwrap();
    assert_eq!(next_approval(&mut sdk).arguments, None);
    let newest = format!("count-{MAX_DESCENDANT_CALLS}");
    sdk.translate(&approval_request(json!("newest"), "child", &newest))
        .unwrap();
    let expected = arguments(MAX_DESCENDANT_CALLS);
    assert_eq!(
        next_approval(&mut sdk).arguments.as_deref(),
        Some(expected.as_str())
    );

    // The byte bound evicts whole oldest entries as well.
    sdk.descendant_calls.clear();
    let half = MAX_DESCENDANT_CALL_BYTES / 2 + 1;
    let first = "a".repeat(half);
    let second = "b".repeat(half);
    sdk.translate(&event_in(
        "child",
        1000,
        "tool/call",
        json!({"callId":"bytes-1","name":"bash","arguments":first}),
    ))
    .unwrap();
    sdk.translate(&event_in(
        "child",
        1001,
        "tool/call",
        json!({"callId":"bytes-2","name":"bash","arguments":second}),
    ))
    .unwrap();
    sdk.translate(&approval_request(json!("evicted"), "child", "bytes-1"))
        .unwrap();
    assert_eq!(next_approval(&mut sdk).arguments, None);
    sdk.translate(&approval_request(json!("kept"), "child", "bytes-2"))
        .unwrap();
    assert_eq!(
        next_approval(&mut sdk).arguments.as_deref(),
        Some(second.as_str())
    );

    // One call larger than the whole byte bound is never stored truncated.
    let huge = "c".repeat(MAX_DESCENDANT_CALL_BYTES + 1);
    sdk.translate(&event_in(
        "child",
        1002,
        "tool/call",
        json!({"callId":"huge","name":"bash","arguments":huge}),
    ))
    .unwrap();
    sdk.translate(&approval_request(json!("huge"), "child", "huge"))
        .unwrap();
    assert_eq!(next_approval(&mut sdk).arguments, None);
    // The oversized call did not disturb an already stored complete call.
    sdk.translate(&approval_request(json!("still-kept"), "child", "bytes-2"))
        .unwrap();
    assert_eq!(
        next_approval(&mut sdk).arguments.as_deref(),
        Some(second.as_str())
    );
}

#[test]
fn child_call_entries_leave_on_result_turn_end_and_session_change() {
    let mut sdk = session();
    let started = |sdk: &mut SdkSession, parent: &str, child: &str| {
        sdk.translate(&json!({"method":"subagent.started",
                "params":{"parentSessionId":parent,"childSessionId":child}}))
            .unwrap();
    };
    let call = |sdk: &mut SdkSession, session: &str, seq: u64, id: &str, command: &str| {
        let arguments = json!({"command": command}).to_string();
        sdk.translate(&event_in(
            session,
            seq,
            "tool/call",
            json!({"callId": id, "name": "bash", "arguments": arguments}),
        ))
        .unwrap();
    };
    started(&mut sdk, "s", "child");
    call(&mut sdk, "child", 1, "result-call", "echo result");
    sdk.translate(&event_in(
        "child",
        2,
        "tool/result",
        json!({"message": {"toolCallId": "result-call", "content": []}}),
    ))
    .unwrap();
    sdk.translate(&approval_request(
        json!("after-result"),
        "child",
        "result-call",
    ))
    .unwrap();
    assert_eq!(next_approval(&mut sdk).arguments, None);

    // turn/end clears only that session; a grandchild's pending call stays.
    call(&mut sdk, "child", 3, "child-turn", "echo child turn");
    started(&mut sdk, "child", "grandchild");
    call(&mut sdk, "grandchild", 1, "grand-turn", "echo grand turn");
    sdk.translate(&event_in(
        "child",
        4,
        "turn/end",
        json!({"reason":{"kind":"completed"}}),
    ))
    .unwrap();
    sdk.translate(&approval_request(
        json!("child-after-turn"),
        "child",
        "child-turn",
    ))
    .unwrap();
    assert_eq!(next_approval(&mut sdk).arguments, None);
    sdk.translate(&approval_request(
        json!("grand-after-child-turn"),
        "grandchild",
        "grand-turn",
    ))
    .unwrap();
    let grand = json!({"command": "echo grand turn"}).to_string();
    assert_eq!(
        next_approval(&mut sdk).arguments.as_deref(),
        Some(grand.as_str())
    );
    sdk.translate(&event_in(
        "grandchild",
        2,
        "turn/end",
        json!({"reason":{"kind":"completed"}}),
    ))
    .unwrap();
    sdk.translate(&approval_request(
        json!("grand-after-turn"),
        "grandchild",
        "grand-turn",
    ))
    .unwrap();
    assert_eq!(next_approval(&mut sdk).arguments, None);

    // A root turn/end leaves a child's pending call alone.
    call(&mut sdk, "child", 5, "fresh-child", "echo fresh");
    sdk.translate(&event_in(
        "s",
        10,
        "turn/end",
        json!({"reason":{"kind":"completed"}}),
    ))
    .unwrap();
    sdk.translate(&approval_request(
        json!("child-after-root-turn"),
        "child",
        "fresh-child",
    ))
    .unwrap();
    let fresh = json!({"command": "echo fresh"}).to_string();
    assert_eq!(
        next_approval(&mut sdk).arguments.as_deref(),
        Some(fresh.as_str())
    );

    // Changing session clears every entry, even when the old child is later
    // announced as a descendant of the new session.
    sdk.attach("next".into(), false).unwrap();
    started(&mut sdk, "next", "child");
    sdk.translate(&approval_request(
        json!("after-attach"),
        "child",
        "fresh-child",
    ))
    .unwrap();
    assert_eq!(next_approval(&mut sdk).arguments, None);
    call(&mut sdk, "child", 6, "new-call", "echo new");
    sdk.translate(&approval_request(
        json!("new-after-attach"),
        "child",
        "new-call",
    ))
    .unwrap();
    let new = json!({"command": "echo new"}).to_string();
    assert_eq!(
        next_approval(&mut sdk).arguments.as_deref(),
        Some(new.as_str())
    );
}

#[test]
fn approval_answers_keep_each_outstanding_requests_id_and_outcome() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.translate(&json!({"method":"subagent.started",
            "params":{"parentSessionId":"s","childSessionId":"child"}}))
        .unwrap();
    sdk.request_from_harness(
        "approval/request",
        json!(901),
        &json!({"sessionId":"s", "callId":"root-call", "toolName":"bash"}),
    )
    .unwrap();
    sdk.request_from_harness(
        "approval/request",
        json!(902),
        &json!({"sessionId":"child", "callId":"child-call", "toolName":"bash"}),
    )
    .unwrap();
    let approvals: Vec<Approval> = sdk
        .pending
        .drain(..)
        .filter_map(|update| match update {
            Update::Approval(approval) => Some(approval),
            _ => None,
        })
        .collect();
    assert_eq!(approvals.len(), 2);
    assert_eq!(approvals[0].child_session, None);
    assert_eq!(approvals[1].child_session.as_deref(), Some("child"));

    // Answer the child first: each response carries its own request id and
    // outcome.
    sdk.respond(approvals[1].ticket, Reply::Approval(Outcome::Reject))
        .unwrap();
    let response = sdk.sdk.output.recv_timeout(TOUCH_TIMEOUT).unwrap().unwrap();
    assert_eq!(
        response,
        json!({"jsonrpc":"2.0", "id": 902, "result": {"outcome": "rejected"}})
    );
    sdk.respond(approvals[0].ticket, Reply::Approval(Outcome::AllowOnce))
        .unwrap();
    let response = sdk.sdk.output.recv_timeout(TOUCH_TIMEOUT).unwrap().unwrap();
    assert_eq!(
        response,
        json!({"jsonrpc":"2.0", "id": 901, "result": {"outcome": "allowed-once"}})
    );
    assert!(sdk.tickets.is_empty());
}

#[test]
fn writer_conflict_is_typed_and_retry_is_explicit() {
    for startup in [false, true] {
        let mut sdk = session();
        sdk.needs_session = startup;
        sdk.resume("old").unwrap();
        assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
        let id = sdk.resume.as_ref().unwrap().request.id;
        let message = "session \"old\" is already owned by an active write handle";
        sdk.translate(&json!({"id": id, "error": {"code": -32603, "message": message}}))
            .unwrap();
        assert_eq!(
            sdk.pending.pop_front(),
            Some(Update::ResumeConflict {
                session: "old".into(),
                message: message.into(),
                startup
            })
        );
        assert!(sdk.resume.is_none());
        assert_eq!(sdk.session, "s");
        assert_eq!(sdk.needs_session, startup);
        assert!(sdk.pending.is_empty());
        sdk.resume("old").unwrap();
        assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
        let retry = sdk.resume.as_ref().unwrap().request.id;
        assert_ne!(id, retry);
        sdk.translate(&json!({"id": retry, "result": {}})).unwrap();
        assert_eq!(sdk.session, "old");
    }
}

#[test]
fn unrelated_errors_are_not_writer_conflicts() {
    for (code, message) in [
        (
            -32603,
            "session \"other\" is already owned by an active write handle",
        ),
        (
            -32602,
            "session \"old\" is already owned by an active write handle",
        ),
        (
            -32603,
            "session \"old\" is already owned by an active write handle extra",
        ),
    ] {
        let mut sdk = session();
        sdk.resume("old").unwrap();
        sdk.pending.clear();
        let id = sdk.resume.as_ref().unwrap().request.id;
        sdk.translate(&json!({"id": id, "error": {"code": code, "message": message}}))
            .unwrap();
        assert!(matches!(
            sdk.pending.pop_front(),
            Some(Update::ResumeFailed(_))
        ));
        assert!(sdk.pending.is_empty());
    }
}

#[test]
fn resume_and_cwd_requests_report_outcomes() {
    let mut sdk = session();
    sdk.resume("old").unwrap();
    assert_eq!(sdk.session, "s");
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    let id = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": id, "error": {"message": "session already open"}}))
        .unwrap();
    assert_eq!(sdk.session, "s");
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::ResumeFailed(
            "Could not resume old: session already open".into()
        ))
    );
    sdk.resume("old").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    let id = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(
        &json!({"id": id, "error": {"message": "SDK session is already open or opening: old"}}),
    )
    .unwrap();
    assert!(sdk.pending.is_empty());
    assert_eq!(sdk.controls.len(), 1);
    let restored = *sdk.controls.keys().next().unwrap();
    sdk.translate(&json!({"id":restored,"result":{"cwd":"/saved"}}))
        .unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::SessionChanged {
            session: "old".into(),
            resumed: true
        })
    );
    assert_eq!(sdk.pending.pop_front(), Some(Update::Cwd("/saved".into())));
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Failed(_))));
    assert_eq!(sdk.pending.pop_front(), Some(Update::Ready));
    sdk.set_cwd("sub").unwrap();
    let id = sdk.cwd_change.as_ref().unwrap().id;
    sdk.translate(&json!({"id": id, "result": {"cwd": "/work/sub"}}))
        .unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::Cwd("/work/sub".into()))
    );
}

#[test]
fn detach_retires_both_file_staging_phases_without_affecting_a_new_attach() {
    let mut sdk = session();
    let attach = || Operation::AttachFile {
        path: "é notes.bin".into(),
    };
    sdk.admission = None;
    sdk.set_cwd("sub").unwrap();
    let unrelated = sdk.cwd_change.as_ref().unwrap().id;
    sdk.control(attach()).unwrap();
    let late_touch = sdk.sdk.next_id;
    sdk.control(attach()).unwrap();
    let failed_touch = sdk.sdk.next_id;
    sdk.bridge_calls.insert(41, BridgeCall::Attach.into());
    sdk.bridge_calls.insert(42, BridgeCall::Attach.into());
    sdk.bridge_calls.insert(43, BridgeCall::Models.into());

    sdk.control(Operation::DetachFiles).unwrap();
    sdk.control(attach()).unwrap();
    let new_touch = sdk.sdk.next_id;
    sdk.bridge_calls.insert(44, BridgeCall::Attach.into());
    let result = json!({"name":"é notes.bin", "bytes":3,
            "attachment":{"attachmentId":"sha256:x", "name":"é notes.bin", "bytes":3}});
    let failure = json!({"message":"late failure"});
    sdk.translate(&json!({"id":late_touch,"result":{"cwd":"/old"}}))
        .unwrap();
    sdk.translate(&json!({"id":failed_touch,"error":failure}))
        .unwrap();
    sdk.bridge_frame(&json!({"id":41,"result":result})).unwrap();
    sdk.bridge_frame(&json!({"id":42,"error":failure})).unwrap();
    assert!(sdk.pending.is_empty());
    assert!(matches!(
        sdk.controls.get(&new_touch).map(|pending| &pending.call),
        Some(Control::AttachAfterTouch { .. })
    ));
    assert_eq!(
        sdk.cwd_change.as_ref().map(|request| request.id),
        Some(unrelated)
    );
    assert!(matches!(
        sdk.bridge_calls.get(&43).map(|pending| &pending.call),
        Some(BridgeCall::Models)
    ));
    sdk.bridge_frame(&json!({"id":44,"result":result})).unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::Attached(Image {
            name: "é notes.bin".into(),
            mime: "",
            bytes: 3,
            data: Default::default(),
            file: Some(result["attachment"].to_string()),
        }))
    );
    assert!(sdk.pending.is_empty());
}

#[test]
fn cwd_serializes_against_admission_status_and_settlement() {
    let mut sdk = session();
    sdk.set_cwd("first").unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::CwdFailed(_))
    ));
    assert!(sdk.cwd_change.is_none() && sdk.admission.is_some());
    sdk.admission = None;
    sdk.translate(
        &json!({"method":"session.status", "params":{"sessionId":"s", "status":"running"}}),
    )
    .unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Running(true)));
    sdk.set_cwd("first").unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::CwdFailed(_))
    ));
    assert!(sdk.cwd_change.is_none());
    sdk.translate(&json!({"method":"session.status", "params":{"sessionId":"s", "status":"idle"}}))
        .unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Running(false)));
    sdk.settlement = Some(PendingWait { id: 7, _send: None });
    sdk.set_cwd("first").unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::CwdFailed(_))
    ));
    assert!(sdk.cwd_change.is_none());
    sdk.translate(&json!({"id":7,"result":{}})).unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::Settled { error: None })
    );
    sdk.set_cwd("first").unwrap();
    let change = sdk.cwd_change.as_ref().unwrap().id;
    sdk.set_cwd("second").unwrap();
    assert_eq!(
        sdk.cwd_change.as_ref().map(|request| request.id),
        Some(change)
    );
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Failed(_))));
    sdk.submit("not yet", &[]).unwrap();
    assert!(sdk.admission.is_none());
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Rejected(_))));
    sdk.translate(&json!({"id":change,"error":{"message":"missing path"}}))
        .unwrap();
    assert!(
        matches!(sdk.pending.pop_front(), Some(Update::CwdFailed(message)) if message.contains("missing path"))
    );
    assert!(sdk.cwd_change.is_none());
    sdk.set_cwd("third").unwrap();
    let change = sdk.cwd_change.as_ref().unwrap().id;
    sdk.translate(&json!({"id":change,"result":{"cwd":"/third"}}))
        .unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Cwd("/third".into())));
    sdk.submit("now", &[]).unwrap();
    assert!(sdk.admission.is_some());
}

#[test]
fn cwd_unconfirmed_success_closes_prompt_admission() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.set_cwd("first").unwrap();
    let change = sdk.cwd_change.as_ref().unwrap().id;
    sdk.translate(&json!({"id":change,"result":{}})).unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::Disconnected(_))
    ));
    sdk.submit("must not send", &[]).unwrap();
    assert!(sdk.admission.is_none());
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Rejected(_))));
}

#[test]
fn late_session_reads_and_foreign_callbacks_cannot_land_in_successor() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.last_seq = Some(9);
    sdk.history = Some(History {
        deadline: Instant::now() + REPLAY_TIMEOUT,
        request: Some(40),
        held: vec![event(10, "session/title", json!({"title":"old"}))["params"]["event"].clone()],
    });
    sdk.bridge_calls.insert(40, BridgeCall::History.into());
    sdk.bridge_calls.insert(41, BridgeCall::Attach.into());
    sdk.bridge_calls.insert(42, BridgeCall::Models.into());
    sdk.bridge_calls
        .insert(44, BridgeCall::ApplyPermission.into());
    sdk.bridge_calls
        .insert(45, BridgeCall::SessionInfo { request_id: 99 }.into());
    sdk.controls.insert(43, pending_control(Control::Cwd));
    sdk.control(Operation::AttachFile {
        path: "later.txt".into(),
    })
    .unwrap();
    let old_touch = sdk.sdk.next_id;
    sdk.translate(&json!({"method":"approval/request", "id":"old-approval",
            "params":{"sessionId":"s", "toolName":"fixture"}}))
        .unwrap();
    let old_ticket = sdk.next_ticket;
    let successor = sdk.new_session().unwrap().unwrap();
    assert!(sdk.history.is_none() && sdk.tickets.is_empty());
    assert!(sdk.controls.is_empty());
    assert!(sdk.bridge_calls.contains_key(&42)); // profile-wide operation
    sdk.bridge_frame(&json!({"id":40,"result":{"events":[{"seq":999,"type":"session/title","data":{"title":"stale"}}]}})).unwrap();
    sdk.bridge_frame(&json!({"id":41,"result":{"name":"old-file"}}))
        .unwrap();
    sdk.bridge_frame(&json!({"id":44,"result":{"execution":{"commandId":"old", "result":{"kind":"success","text":"preset danger-full-access"}}}})).unwrap();
    sdk.bridge_frame(
        &json!({"id":45,"result":{"permissions":{"currentValue":"danger-full-access"}}}),
    )
    .unwrap();
    sdk.translate(&json!({"id":43,"result":{"cwd":"/old"}}))
        .unwrap();
    sdk.translate(&json!({"id":old_touch,"result":{"cwd":"/old"}}))
        .unwrap();
    sdk.translate(&json!({"method":"approval/request", "id":"late-approval",
            "params":{"sessionId":"s", "toolName":"fixture"}}))
        .unwrap();
    sdk.respond(old_ticket, Reply::Approval(Outcome::AllowOnce))
        .unwrap();
    assert!(sdk.pending.is_empty());
    sdk.translate(
        &json!({"method":"session.event", "params":{"sessionId":successor,
            "event":{"seq":1,"type":"session/title","data":{"title":"new"}}}}),
    )
    .unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Title("new".into())));
}

#[test]
fn failed_startup_resume_does_not_admit_without_explicit_new() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.initialize = Some(pending(90));
    sdk.resume_on_ready = Some("missing".into());
    sdk.translate(&json!({"id":90,"result":{}})).unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    sdk.submit("blocked while resuming", &[]).unwrap();
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Rejected(_))));
    let id = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id":id,"error":{"message":"not found"}}))
        .unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::StartupResumeFailed(
            "Could not resume missing: not found".into()
        ))
    );
    sdk.submit("still blocked", &[]).unwrap();
    assert!(sdk.admission.is_none());
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Rejected(_))));
    assert!(sdk.pending.is_empty());
    sdk.new_session().unwrap().unwrap();
    sdk.submit("allowed", &[]).unwrap();
    assert!(sdk.admission.is_some());
}

#[test]
fn replay_uses_durable_prompts_and_only_then_enables_input() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.history = Some(History {
        deadline: Instant::now() + REPLAY_TIMEOUT,
        request: Some(50),
        held: Vec::new(),
    });
    sdk.bridge_calls.insert(50, BridgeCall::History.into());
    sdk.bridge_frame(&json!({"id":50, "result":{"hasMore":true,"events":[
        {"seq":10,"type":"user/message","surfaceOp":"append","data":{
            "source":{"kind":"user"},"content":[{"type":"text","text":"durable prompt"}]}}
    ]}}))
    .unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::HistoryStart,
            Update::Echo("durable prompt".into()),
            Update::HistoricalInput("durable prompt".into()),
            Update::HistoryEnd {
                complete: false,
                oldest_seq: Some(10)
            },
            Update::Ready,
        ]
    );
}

#[test]
fn the_event_loop_deadline_tracks_replay_and_both_model_stages() {
    let mut sdk = session();
    sdk.admission = None;
    assert_eq!(sdk.deadline(), None);
    let now = Instant::now();
    let replay = now + REPLAY_TIMEOUT;
    sdk.history = Some(History {
        deadline: replay,
        request: None,
        held: Vec::new(),
    });
    assert_eq!(sdk.deadline(), Some(replay));

    let request = stale_request(&sdk.session);
    let touch = now + Duration::from_secs(1);
    sdk.controls.insert(
        98,
        PendingControl {
            call: Control::SelectAfterTouch(request),
            send: None,
            deadline: touch,
        },
    );
    assert_eq!(sdk.deadline(), Some(touch));

    let Some(PendingControl {
        call: Control::SelectAfterTouch(request),
        ..
    }) = sdk.controls.remove(&98)
    else {
        panic!("missing model touch request");
    };
    let validation = replay + Duration::from_secs(1);
    sdk.bridge_calls.insert(
        99,
        PendingCall {
            call: BridgeCall::SelectModel(request),
            deadline: Some(validation),
            send: None,
        },
    );
    assert_eq!(sdk.deadline(), Some(replay));
    sdk.history = None;
    assert_eq!(sdk.deadline(), Some(validation));
}

#[test]
fn sdk_deadlines_cover_every_bounded_request() {
    let mut sdk = session();
    sdk.admission = None;
    assert_eq!(sdk.deadline(), None);
    let now = Instant::now();

    sdk.initialize = Some(PendingRequest {
        id: 1,
        send: None,
        deadline: now + Duration::from_secs(1),
    });
    assert_eq!(sdk.deadline(), Some(now + Duration::from_secs(1)));
    sdk.initialize = None;

    sdk.admission = Some(PendingRequest {
        id: 2,
        send: None,
        deadline: now + Duration::from_secs(2),
    });
    assert_eq!(sdk.deadline(), Some(now + Duration::from_secs(2)));
    sdk.admission_abandoned = true;
    assert_eq!(sdk.deadline(), None);
    sdk.admission_abandoned = false;
    sdk.admission = None;

    sdk.resume = Some(Resume {
        request: PendingRequest {
            id: 3,
            send: None,
            deadline: now + Duration::from_secs(3),
        },
        session: "old".into(),
        restore: None,
    });
    assert_eq!(sdk.deadline(), Some(now + Duration::from_secs(3)));
    sdk.resume = None;

    sdk.resume_lookup = Some(ResumeLookup {
        session: "old".into(),
        deadline: now + Duration::from_secs(6),
    });
    assert_eq!(sdk.deadline(), Some(now + Duration::from_secs(6)));
    sdk.resume_lookup = None;

    sdk.cwd_change = Some(PendingRequest {
        id: 4,
        send: None,
        deadline: now + Duration::from_secs(4),
    });
    assert_eq!(sdk.deadline(), Some(now + Duration::from_secs(4)));
    sdk.cwd_change = None;

    sdk.controls.insert(
        5,
        PendingControl {
            call: Control::Cwd,
            send: None,
            deadline: now + Duration::from_secs(5),
        },
    );
    assert_eq!(sdk.deadline(), Some(now + Duration::from_secs(5)));
    sdk.controls.clear();

    sdk.settlement = Some(PendingWait { id: 6, _send: None });
    assert_eq!(
        sdk.deadline(),
        None,
        "session/wait must not contribute a deadline"
    );
}

#[test]
fn initialize_timeout_disconnects_and_late_reply_cannot_ready() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.initialize = Some(expired_request(90));
    let updates = drain_poll(&mut sdk);
    assert!(
        matches!(updates.as_slice(), [Update::Disconnected(reason)]
                if reason.contains("initialize")),
        "{updates:?}"
    );
    assert!(sdk.closed);
    assert!(sdk.initialize.is_none());
    assert_eq!(sdk.deadline(), None);
    sdk.translate(&json!({"id": 90, "result": {}})).unwrap();
    assert!(sdk.pending.is_empty());
}

#[test]
fn query_rejects_excess_image_bytes_before_sending_and_preserves_wire_blocks() {
    let mut session = session();
    session.admission = None;
    let image = Image {
        name: "shot.png".into(),
        mime: "image/png",
        bytes: crate::attachments::MAX_BYTES,
        data: String::from("AQID").into(),
        file: None,
    };
    let mut images = vec![image.clone(); 5];
    session.submit("draft", &images).unwrap();
    assert!(matches!(
        session.pending.pop_front(),
        Some(Update::Rejected(_))
    ));
    assert!(session.admission.is_none());

    images.pop();
    images.push(Image {
        name: "notes.txt".into(),
        mime: "text/plain",
        bytes: u64::MAX,
        data: Default::default(),
        file: Some(r#"{"id":"stored"}"#.into()),
    });
    session.submit("draft", &images).unwrap();
    let frame = session
        .sdk
        .output
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    assert_eq!(frame["method"], "session/query");
    let blocks = frame["params"]["contentBlocks"].as_array().unwrap();
    assert_eq!(blocks.len(), 6);
    assert_eq!(blocks[0], json!({"type":"text", "text":"draft"}));
    assert!(blocks[1..5].iter().all(|block| *block
        == json!({
            "type":"image", "data":"AQID", "mimeType":"image/png", "name":"shot.png"
        })));
    assert_eq!(
        blocks[5],
        json!({"type":"file", "attachment":{"id":"stored"}})
    );
}

#[test]
fn prompt_admission_timeout_latches_and_never_starts_settlement() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.submit("hello", &[]).unwrap();
    let id = sdk.admission.as_ref().unwrap().id;
    observe_sdk_request(&sdk, "session/query");
    sdk.admission.as_mut().unwrap().deadline = Instant::now() - Duration::from_secs(1);
    let updates = drain_poll(&mut sdk);
    assert!(
        matches!(updates.as_slice(), [Update::AdmissionUncertain(reason)]
                if reason.contains("prompt")),
        "{updates:?}"
    );
    assert!(sdk.admission.is_some());
    assert!(sdk.admission_abandoned);
    assert!(sdk.settlement.is_none());
    assert_eq!(
        sdk.deadline(),
        None,
        "an abandoned admission must not keep waking the loop"
    );

    let before = sdk.sdk.next_id;
    sdk.set_cwd("other").unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::CwdFailed(reason)) if reason.contains("unconfirmed")
    ));
    sdk.submit("again", &[]).unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::SubmissionUncertain(reason)) if reason.contains("unconfirmed")
    ));
    assert_eq!(sdk.sdk.next_id, before, "no request may be retried");
    sdk.touch_then_select("fixture/new".into(), None, false);
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::ModelChange(ModelChange::Stable))
    );
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::Failed(reason)) if reason.contains("unconfirmed")
    ));
    assert!(sdk.controls.is_empty(), "no model mutation may start");
    sdk.expire_sdk_requests(Instant::now() + Duration::from_secs(3600));
    assert!(sdk.pending.is_empty(), "the latch timeout must not re-fire");
    assert!(sdk.settlement.is_none());

    sdk.translate(&json!({"id": id, "result": {"kind": "prompt", "messageId": "m"}}))
        .unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::Notice(
            "Harness confirmed the earlier submission after the deadline.".into()
        ))
    );
    assert_eq!(sdk.pending.pop_front(), Some(Update::Accepted));
    assert!(sdk.admission.is_none() && !sdk.admission_abandoned);
    assert!(
        sdk.settlement.is_some(),
        "a late receipt still starts a wait"
    );
    assert!(
        !sdk.pending
            .iter()
            .any(|update| matches!(update, Update::Settled { .. })),
        "settlement may only follow the wait reply"
    );
    let wait = sdk.settlement.as_ref().unwrap().id;
    sdk.translate(&json!({"id": wait, "result": {}})).unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::Settled { error: None })
    );
}

#[test]
fn command_admission_timeout_latches_with_command_wording() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.submit("/goal test", &[]).unwrap();
    observe_sdk_request(&sdk, "session/query");
    sdk.admission.as_mut().unwrap().deadline = Instant::now() - Duration::from_secs(1);
    let updates = drain_poll(&mut sdk);
    assert!(
        matches!(updates.as_slice(), [Update::AdmissionUncertain(reason)]
                if reason.contains("command")),
        "{updates:?}"
    );
    assert!(sdk.admission_native);
    assert!(sdk.admission.is_some() && sdk.admission_abandoned);
    assert!(sdk.settlement.is_none());
    sdk.set_cwd("other").unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::CwdFailed(reason)) if reason.contains("unconfirmed")
    ));
}

#[test]
fn abandoned_admission_error_clears_the_latch() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.submit("hello", &[]).unwrap();
    let id = sdk.admission.as_ref().unwrap().id;
    observe_sdk_request(&sdk, "session/query");
    sdk.admission.as_mut().unwrap().deadline = Instant::now() - Duration::from_secs(1);
    assert_eq!(drain_poll(&mut sdk).len(), 1);
    sdk.translate(&json!({"id": id, "error": {"message": "refused"}}))
        .unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::Rejected("refused".into()))
    );
    assert!(sdk.admission.is_none() && !sdk.admission_abandoned);
    assert!(sdk.settlement.is_none());
}

#[test]
fn attach_clears_an_abandoned_admission_and_ignores_its_late_reply() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.submit("hello", &[]).unwrap();
    let old = sdk.admission.as_ref().unwrap().id;
    observe_sdk_request(&sdk, "session/query");
    sdk.admission.as_mut().unwrap().deadline = Instant::now() - Duration::from_secs(1);
    assert_eq!(drain_poll(&mut sdk).len(), 1);
    let successor = sdk.new_session().unwrap().unwrap();
    assert_ne!(successor, "s");
    assert!(sdk.admission.is_none() && !sdk.admission_abandoned);
    sdk.translate(&json!({"id": old, "result": {"kind": "prompt", "messageId": "m"}}))
        .unwrap();
    assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);
}

#[test]
fn abandoned_admission_blocks_steering_and_model_changes() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.submit("hello", &[]).unwrap();
    observe_sdk_request(&sdk, "session/query");
    sdk.admission.as_mut().unwrap().deadline = Instant::now() - Duration::from_secs(1);
    assert!(matches!(
        drain_poll(&mut sdk).as_slice(),
        [Update::AdmissionUncertain(_)]
    ));
    let before = sdk.sdk.next_id;
    sdk.control(Operation::Steer {
        text: "join now".into(),
    })
    .unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::SubmissionUncertain(reason)) if reason.contains("unconfirmed")
    ));
    assert_eq!(sdk.sdk.next_id, before, "steer must not be written");
    assert!(sdk.bridge_calls.is_empty());
    sdk.touch_then_select("fixture/new".into(), None, false);
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::ModelChange(ModelChange::Stable))
    );
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::Failed(reason)) if reason.contains("unconfirmed")
    ));
    assert!(sdk.controls.is_empty(), "model selection must not start");
    assert_eq!(sdk.sdk.next_id, before);
}

#[test]
fn resume_readiness_fences_overlapping_transitions_and_stale_replies() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.resume("old").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    let id = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(
        &json!({"id": id, "error": {"message": "SDK session is already open or opening: old"}}),
    )
    .unwrap();
    assert!(sdk.pending.is_empty());
    assert_eq!(sdk.controls.len(), 1);
    let stale = *sdk.controls.keys().next().unwrap();
    let before = sdk.sdk.next_id;

    sdk.resume("other").unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::ResumeRejected(_))
    ));
    assert_eq!(sdk.sdk.next_id, before, "overlapping resume must not write");
    sdk.set_cwd(".").unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::CwdFailed(_))
    ));
    sdk.submit("too early", &[]).unwrap();
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Rejected(_))));
    assert!(sdk.admission.is_none());
    sdk.control(Operation::Steer {
        text: "too early".into(),
    })
    .unwrap();
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Rejected(_))));
    sdk.control(Operation::ApplyPermission(
        crate::transport::PermissionSelection {
            revision: "r1".into(),
            value: "read-only".into(),
            sandbox: "read-only".into(),
            approval: "never".into(),
        },
    ))
    .unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::PermissionRejected(_))
    ));
    sdk.touch_then_select("fixture/new".into(), None, false);
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::ModelChange(ModelChange::Stable))
    );
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::Failed(reason)) if reason.contains("opening")
    ));
    assert!(sdk.controls.len() == 1, "only the readiness waiter remains");
    assert_eq!(sdk.sdk.next_id, before);
    assert_eq!(sdk.session, "s");

    // Detaching is safe: it clears the readiness waiter, so the old
    // session's readiness reply cannot attach later.
    let successor = sdk.new_session().unwrap().unwrap();
    assert_ne!(successor, "s");
    assert!(sdk.controls.is_empty());
    sdk.translate(&json!({"id": stale, "result": {"cwd": "/stale"}}))
        .unwrap();
    assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);
    assert_eq!(sdk.session, successor);
}

fn permission_wire_id(peer: &mut BufReader<std::os::unix::net::UnixStream>) -> u64 {
    loop {
        let mut line = String::new();
        peer.read_line(&mut line).unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        if request["method"] == "work/watch" {
            continue;
        }
        assert_eq!(request["method"], "permissions/apply", "{request}");
        return request["id"].as_u64().unwrap();
    }
}

#[test]
fn permission_apply_is_allowed_during_a_running_turn() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.running = true;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.control(Operation::ApplyPermission(
        crate::transport::PermissionSelection {
            revision: "r1".into(),
            value: "read-only".into(),
            sandbox: "read-only".into(),
            approval: "ask".into(),
        },
    ))
    .unwrap();
    let id = permission_wire_id(&mut peer);
    send_bridge_frame(
        &mut peer,
        json!({"id": id, "result": {"execution": {
            "commandId": "permission-1",
            "result": {"kind": "success", "text": "preset read-only"}
        }}}),
    );
    assert_eq!(wait_for_update(&mut sdk), Update::PermissionApplied);
    assert!(sdk.running, "the running turn must keep running");
}

#[test]
fn resume_is_ready_once_both_history_and_cwd_resolve() {
    for (history_first, cwd_timeout) in [(true, false), (false, false), (true, true)] {
        let mut sdk = session();
        sdk.admission = None;
        let mut peer = mock_provider_bridge(&mut sdk);
        sdk.resume("old").unwrap();
        reply_resume_route(&mut sdk, &mut peer, None);
        let id = sdk.resume.as_ref().unwrap().request.id;
        sdk.translate(&json!({"id": id, "result": {}})).unwrap();
        sdk.pending.clear();
        let read = *sdk.controls.keys().next().unwrap();
        if history_first {
            sdk.finish_history(None);
            assert!(sdk.pending.is_empty(), "history outran the cwd read");
        }
        if cwd_timeout {
            sdk.expire_sdk_requests(sdk.controls[&read].deadline);
            assert!(matches!(sdk.pending.pop_front(), Some(Update::Failed(_))));
        } else {
            sdk.translate(&json!({"id": read, "result": {"cwd": "/resumed"}}))
                .unwrap();
            assert_eq!(
                sdk.pending.pop_front(),
                Some(Update::Cwd("/resumed".into()))
            );
        }
        if !history_first {
            assert!(sdk.pending.is_empty(), "cwd read outran history");
            sdk.finish_history(None);
        }
        assert_eq!(sdk.pending.pop_front(), Some(Update::Ready));
        assert!(sdk.pending.is_empty());
        sdk.submit("after resume", &[]).unwrap();
        assert!(
            sdk.admission.is_some(),
            "Ready must allow submission immediately"
        );
    }
}

#[test]
fn post_resume_cwd_read_rejects_relative_or_missing_paths() {
    for cwd in [json!("relative/path"), Value::Null] {
        let mut sdk = session();
        sdk.admission = None;
        sdk.resume("old").unwrap();
        assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
        let id = sdk.resume.as_ref().unwrap().request.id;
        sdk.translate(&json!({"id": id, "result": {}})).unwrap();
        assert!(matches!(
            sdk.pending.pop_front(),
            Some(Update::SessionChanged { .. })
        ));
        assert!(matches!(sdk.pending.pop_front(), Some(Update::Failed(_))));
        assert!(sdk.pending.is_empty(), "cwd read is still pending");
        let read = *sdk.controls.keys().next().unwrap();
        sdk.translate(&json!({"id": read, "result": {"cwd": cwd}}))
            .unwrap();
        assert!(
            matches!(sdk.pending.pop_front(), Some(Update::Failed(reason))
                    if reason.contains("session directory")),
            "{cwd}"
        );
        assert_eq!(sdk.pending.pop_front(), Some(Update::Ready));
        assert_eq!(sdk.deadline(), None);
    }
}

#[test]
fn post_resume_cwd_read_fences_another_attach_and_drops_stale_replies() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.resume("old").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    let id = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": id, "result": {}})).unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::SessionChanged { .. })
    ));
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Failed(_))));
    assert!(sdk.pending.is_empty(), "cwd read is still pending");
    assert_eq!(sdk.controls.len(), 1);
    let stale = *sdk.controls.keys().next().unwrap();
    let before = sdk.sdk.next_id;

    sdk.resume("other").unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::ResumeRejected(_))
    ));
    sdk.set_cwd(".").unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::CwdFailed(_))
    ));
    sdk.submit("too early", &[]).unwrap();
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Rejected(_))));
    sdk.control(Operation::Steer {
        text: "too early".into(),
    })
    .unwrap();
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Rejected(_))));
    sdk.control(Operation::ApplyPermission(
        crate::transport::PermissionSelection {
            revision: "r1".into(),
            value: "read-only".into(),
            sandbox: "read-only".into(),
            approval: "never".into(),
        },
    ))
    .unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::PermissionRejected(_))
    ));
    sdk.touch_then_select("fixture/new".into(), None, false);
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::ModelChange(ModelChange::Stable))
    );
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::Failed(reason)) if reason.contains("opening")
    ));
    assert_eq!(sdk.sdk.next_id, before, "no transition may write");

    let successor = sdk.new_session().unwrap().unwrap();
    assert_ne!(successor, "old");
    sdk.translate(&json!({"id": stale, "result": {"cwd": "/stale"}}))
        .unwrap();
    assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);
    assert_eq!(sdk.session, successor);
}

#[test]
fn resume_prequeue_rejections_are_typed_without_writing() {
    fn rejected_resume(setup: impl FnOnce(&mut SdkSession), target: &str) -> (SdkSession, Update) {
        let mut sdk = session();
        sdk.admission = None;
        setup(&mut sdk);
        let before = sdk.sdk.next_id;
        sdk.resume(target).unwrap();
        let update = sdk.pending.pop_front().expect("resume rejection");
        assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);
        assert_eq!(sdk.sdk.next_id, before, "rejected resume must not write");
        assert!(sdk.resume.is_none());
        assert_eq!(sdk.session, "s");
        (sdk, update)
    }
    let control = |call| PendingControl {
        call,
        send: None,
        deadline: Instant::now(),
    };

    let (_, update) = rejected_resume(
        |sdk| {
            sdk.controls.insert(
                98,
                PendingControl {
                    call: Control::SelectAfterTouch(stale_request("s")),
                    send: None,
                    deadline: Instant::now(),
                },
            );
        },
        "old",
    );
    assert!(
        matches!(&update, Update::ResumeRejected(reason)
            if reason.contains("model selection")),
        "{update:?}"
    );

    let (_, update) = rejected_resume(|sdk| sdk.cwd_change = Some(pending(3)), "old");
    assert!(
        matches!(&update, Update::ResumeRejected(reason)
            if reason.contains("/cd")),
        "{update:?}"
    );

    let (_, update) = rejected_resume(
        |sdk| {
            sdk.controls.insert(
                98,
                control(Control::ResumeAfterTouch {
                    session: "old".into(),
                }),
            );
        },
        "old",
    );
    assert!(
        matches!(&update, Update::ResumeRejected(reason)
            if reason.contains("finish opening")),
        "{update:?}"
    );

    // A pending cwd read after attaching the current session is still
    // fenced before a second resume can be queued.
    let (_, update) = rejected_resume(
        |sdk| {
            sdk.controls.insert(98, control(Control::Cwd));
        },
        "old",
    );
    assert!(
        matches!(&update, Update::ResumeRejected(reason)
            if reason.contains("finish opening")),
        "{update:?}"
    );

    let (_, update) = rejected_resume(|_| {}, "s");
    assert!(
        matches!(&update, Update::ResumeRejected(reason)
            if reason.contains("already attached")),
        "{update:?}"
    );

    // Startup has no previous attachment to restore: its rejection stays a
    // startup failure so the app remains Unattached.
    let mut sdk = session();
    sdk.admission = None;
    sdk.needs_session = true;
    sdk.controls
        .insert(98, control(Control::SelectAfterTouch(stale_request("s"))));
    let before = sdk.sdk.next_id;
    sdk.resume("old").unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::StartupResumeFailed(reason)) if reason.contains("model selection")
    ));
    assert_eq!(sdk.sdk.next_id, before);
    assert!(sdk.resume.is_none());
}

#[test]
fn new_session_prequeue_rejections_are_typed_without_writing() {
    fn rejected_new(setup: impl FnOnce(&mut SdkSession)) -> Update {
        let mut sdk = session();
        sdk.admission = None;
        setup(&mut sdk);
        let before = sdk.sdk.next_id;
        assert_eq!(sdk.new_session().unwrap(), None);
        let update = sdk.pending.pop_front().expect("new-session rejection");
        assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);
        assert_eq!(sdk.sdk.next_id, before, "rejected /new must not write");
        assert_eq!(sdk.session, "s");
        update
    }
    fn rejected(setup: impl FnOnce(&mut SdkSession), expected: &str) {
        let update = rejected_new(setup);
        assert!(
            matches!(&update, Update::NewSessionRejected(reason) if reason.contains(expected)),
            "{update:?}"
        );
    }

    rejected(|sdk| sdk.closed = true, "disconnected");
    rejected(|sdk| sdk.initialize = Some(pending(90)), "in progress");
    rejected(|sdk| sdk.cwd_change = Some(pending(3)), "in progress");
    rejected(
        |sdk| {
            sdk.resume = Some(Resume {
                request: pending(4),
                session: "old".into(),
                restore: None,
            });
        },
        "in progress",
    );
    rejected(
        |sdk| {
            sdk.controls.insert(
                98,
                PendingControl {
                    call: Control::SelectAfterTouch(stale_request("s")),
                    send: None,
                    deadline: Instant::now(),
                },
            );
        },
        "in progress",
    );
}

#[test]
fn unrelated_model_failure_does_not_cancel_a_queued_resume() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.resume("old").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    let before = sdk.sdk.next_id;
    sdk.touch_then_select("fixture/new".into(), None, false);
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    assert!(
        matches!(updates.as_slice(), [
                Update::ModelChange(ModelChange::Stable),
                Update::Failed(reason),
            ] if reason.contains("opening")),
        "{updates:?}"
    );
    assert_eq!(sdk.sdk.next_id, before);
    assert!(
        sdk.resume.is_some(),
        "an unrelated failure must not cancel the queued resume"
    );
    let id = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": id, "result": {}})).unwrap();
    assert!(sdk.pending.drain(..).any(|update| matches!(
        update,
        Update::SessionChanged { session, resumed: true } if session == "old"
    )));
}

#[test]
fn resume_timeout_reports_failure_and_allows_a_new_request() {
    for startup in [false, true] {
        let mut sdk = session();
        sdk.admission = None;
        sdk.needs_session = startup;
        sdk.resume("old").unwrap();
        assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
        let old = sdk.resume.as_ref().unwrap().request.id;
        sdk.resume.as_mut().unwrap().request.deadline = Instant::now() - Duration::from_secs(1);
        let updates = drain_poll(&mut sdk);
        assert!(
            matches!(updates.as_slice(), [Update::StartupResumeFailed(_)] if startup)
                || matches!(updates.as_slice(), [Update::ResumeFailed(_)] if !startup),
            "{updates:?}"
        );
        assert!(sdk.resume.is_none());
        assert_eq!(sdk.session, "s");
        assert_eq!(sdk.deadline(), None);
        sdk.resume("old").unwrap();
        assert_ne!(sdk.resume.as_ref().unwrap().request.id, old);
        assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    }
}

/// A resume that reached Harness and then expired is reported as
/// uncertain. Its late reply cannot attach the session behind the user's
/// back; an explicit retry takes the "already open" readiness path.
#[test]
fn started_resume_expiry_is_uncertain_and_ignores_its_late_reply() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.resume("old").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    observe_sdk_request(&sdk, "session/resume");
    let id = sdk.resume.as_ref().unwrap().request.id;
    sdk.resume.as_mut().unwrap().request.deadline = Instant::now() - Duration::from_secs(1);
    let updates = drain_poll(&mut sdk);
    assert!(
        matches!(updates.as_slice(), [Update::ResumeFailed(reason)]
                if reason.contains("may still open")),
        "{updates:?}"
    );
    assert_eq!(sdk.deadline(), None);
    let before = sdk.sdk.next_id;

    sdk.translate(&json!({"id": id, "result": {}})).unwrap();
    assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);
    assert_eq!(sdk.session, "s", "a late reply must not switch sessions");
    assert!(sdk.history.is_none() && sdk.controls.is_empty());
    assert_eq!(sdk.sdk.next_id, before, "nothing may be retried");

    sdk.resume("old").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    assert_ne!(sdk.resume.as_ref().unwrap().request.id, id);
}

#[test]
fn resume_readiness_timeout_reports_failure_and_keeps_the_previous_session() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.resume("old").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    let id = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(
        &json!({"id": id, "error": {"message": "SDK session is already open or opening: old"}}),
    )
    .unwrap();
    assert!(sdk.pending.is_empty());
    sdk.controls.values_mut().next().unwrap().deadline = Instant::now() - Duration::from_secs(1);
    let updates = drain_poll(&mut sdk);
    assert!(
        matches!(updates.as_slice(), [Update::ResumeFailed(reason)]
                if reason.contains("ready")),
        "{updates:?}"
    );
    assert_eq!(sdk.session, "s");
    assert!(sdk.controls.is_empty());
    assert_eq!(sdk.deadline(), None);
    sdk.resume("old").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
}

#[test]
fn cwd_timeout_disconnects_with_an_unconfirmed_directory() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.set_cwd("other").unwrap();
    observe_sdk_request(&sdk, "session/working-directory/set");
    sdk.cwd_change.as_mut().unwrap().deadline = Instant::now() - Duration::from_secs(1);
    let updates = drain_poll(&mut sdk);
    assert!(
        matches!(updates.as_slice(), [Update::Disconnected(reason)]
                if reason.contains("directory")),
        "{updates:?}"
    );
    assert!(sdk.closed);
    assert!(sdk.cwd_change.is_none());
    assert_eq!(sdk.deadline(), None);
    sdk.submit("must not send", &[]).unwrap();
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Rejected(_))));
    sdk.translate(&json!({"id": 1, "result": {"cwd": "/late"}}))
        .unwrap();
    assert!(sdk.pending.is_empty());
}

#[test]
fn touch_control_timeouts_fail_only_the_waiting_action() {
    let mut sdk = session();
    sdk.admission = None;
    for (id, call) in [
        (
            2,
            Control::ResumeAfterTouch {
                session: "old".into(),
            },
        ),
        (
            3,
            Control::InfoAfterTouch {
                request_id: 101,
                include_model: true,
            },
        ),
        (4, Control::PermissionsAfterTouch { request_id: 102 }),
        (5, Control::SkillsAfterTouch),
        (
            6,
            Control::AttachAfterTouch {
                path: "notes.txt".into(),
            },
        ),
        (7, Control::SelectAfterTouch(stale_request(&sdk.session))),
    ] {
        sdk.controls.insert(id, expired_control(call));
    }
    let updates = drain_poll(&mut sdk);
    assert_eq!(updates.len(), 7, "{updates:?}");
    assert!(matches!(&updates[0], Update::ResumeFailed(message)
            if message.contains("ready")));
    assert!(matches!(&updates[1], Update::SessionInfo {
            request_id: 101,
            result: Err(message),
        } if message.contains("metadata")));
    assert!(matches!(&updates[2], Update::Permissions {
            request_id: 102,
            result: Err(message),
        } if message.contains("metadata")));
    assert!(matches!(&updates[3], Update::Failed(message)
            if message.contains("skills")));
    assert!(matches!(&updates[4], Update::Failed(message)
            if message.contains("attach") && message.contains("notes.txt")));
    assert!(matches!(
        &updates[5],
        Update::ModelChange(ModelChange::Stable)
    ));
    assert!(matches!(&updates[6], Update::Failed(message)
            if message.contains("switch model")));
    assert!(sdk.controls.is_empty());
    assert_eq!(sdk.deadline(), None);
}

#[test]
fn late_touch_replies_cannot_revive_expired_controls() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.controls.insert(
        42,
        expired_control(Control::InfoAfterTouch {
            request_id: 101,
            include_model: true,
        }),
    );
    assert_eq!(drain_poll(&mut sdk).len(), 1);
    sdk.translate(&json!({"id": 42, "result": {"cwd": "/late"}}))
        .unwrap();
    assert!(sdk.pending.is_empty());
    assert!(sdk.controls.is_empty());
    assert!(sdk.bridge_calls.is_empty());
}

#[test]
fn settlement_is_unbounded_and_detach_recovers_a_lost_reply() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.settlement = Some(PendingWait { id: 7, _send: None });
    assert_eq!(sdk.deadline(), None, "a wait is not a transport deadline");
    sdk.expire_sdk_requests(Instant::now() + Duration::from_secs(24 * 3600));
    assert!(sdk.pending.is_empty());
    assert_eq!(sdk.settlement.as_ref().map(|wait| wait.id), Some(7));

    sdk.set_cwd("other").unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::CwdFailed(reason)) if reason.contains("settled")
    ));
    let successor = sdk.new_session().unwrap().unwrap();
    assert_ne!(successor, "s");
    assert!(sdk.settlement.is_none());
    sdk.translate(&json!({"id": 7, "result": {}})).unwrap();
    assert!(sdk.pending.is_empty());
    sdk.set_cwd("other").unwrap();
    assert!(sdk.cwd_change.is_some(), "detach must allow /cd again");
}

#[test]
fn closed_session_has_no_deadline_and_expires_once() {
    let mut sdk = session();
    sdk.initialize = Some(expired_request(1));
    sdk.admission = Some(expired_request(7));
    sdk.admission_abandoned = true;
    sdk.resume = Some(Resume {
        request: expired_request(2),
        session: "old".into(),
        restore: None,
    });
    sdk.cwd_change = Some(expired_request(3));
    sdk.controls.insert(
        4,
        expired_control(Control::InfoAfterTouch {
            request_id: 101,
            include_model: false,
        }),
    );
    sdk.settlement = Some(PendingWait { id: 5, _send: None });
    sdk.close(io::Error::other("test close"));
    let updates = drain_poll(&mut sdk);
    assert!(
        matches!(
            updates.as_slice(),
            [
                Update::SubmissionUncertain(_),
                Update::ResumeFailed(_),
                Update::CwdFailed(_),
                Update::SessionInfo {
                    request_id: 101,
                    result: Err(_)
                },
                Update::Disconnected(_)
            ]
        ),
        "{updates:?}"
    );
    assert!(sdk.initialize.is_none());
    assert!(sdk.admission.is_none() && !sdk.admission_abandoned);
    assert!(sdk.resume.is_none());
    assert!(sdk.cwd_change.is_none());
    assert!(sdk.settlement.is_none());
    assert!(sdk.controls.is_empty());
    assert_eq!(sdk.deadline(), None);
    assert!(drain_poll(&mut sdk).is_empty());
}

#[test]
fn replay_timeout_releases_live_events_and_forgets_the_late_reply() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.history = Some(History {
        deadline: Instant::now(),
        request: Some(50),
        held: vec![event(1, "session/title", json!({"title":"live"}))["params"]["event"].clone()],
    });
    sdk.bridge_calls.insert(50, BridgeCall::History.into());
    sdk.submit("/plan", &[]).unwrap();
    assert!(sdk.admission.is_none());
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Rejected(_))));
    assert!(matches!(
        sdk.poll_update().unwrap(),
        Some(Update::Failed(_))
    ));
    assert_eq!(sdk.pending.pop_front(), Some(Update::Title("live".into())));
    assert_eq!(sdk.pending.pop_front(), Some(Update::Ready));
    sdk.bridge_frame(&json!({"id":50,"result":{"events":[]}}))
        .unwrap();
    assert!(sdk.pending.is_empty() && sdk.history.is_none());
    assert_eq!(sdk.last_seq, Some(1));
}

#[test]
fn successful_replay_drains_held_events_in_order_without_duplicates() {
    let mut sdk = session();
    sdk.admission = None;
    // One held event duplicates the replayed log (seq <= cut), one is
    // live activity past the cut.
    sdk.history = Some(History {
        deadline: Instant::now() + REPLAY_TIMEOUT,
        request: Some(50),
        held: vec![
            event(3, "session/title", json!({"title": "from-replay-cut"}))["params"]["event"]
                .clone(),
            event(7, "session/title", json!({"title": "live-during-replay"}))["params"]["event"]
                .clone(),
        ],
    });
    sdk.bridge_calls.insert(50, BridgeCall::History.into());
    sdk.bridge_frame(&json!({"id": 50, "result": {"events": [
        {"seq": 3, "type": "session/title", "data": {"title": "from-replay-cut"}},
        {"seq": 6, "type": "session/title", "data": {"title": "replayed"}}
    ]}}))
    .unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::HistoryStart,
            Update::Title("from-replay-cut".into()),
            Update::Title("replayed".into()),
            Update::HistoryEnd {
                complete: true,
                oldest_seq: Some(3)
            },
            // Held live activity replays in order after the snapshot; the
            // duplicate seq 3 is suppressed by the sequence guard.
            Update::Title("live-during-replay".into()),
            Update::Ready,
        ]
    );
    assert_eq!(sdk.last_seq, Some(7));
    assert!(sdk.history.is_none() && sdk.bridge_calls.is_empty());
}

#[test]
fn too_much_live_activity_during_replay_gives_up_cleanly() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.history = Some(History {
        deadline: Instant::now() + REPLAY_TIMEOUT,
        request: Some(50),
        held: (1..=MAX_HELD_EVENTS as u64)
            .map(|n| {
                event(n, "session/title", json!({"title": (n - 1).to_string()}))["params"]["event"]
                    .clone()
            })
            .collect(),
    });
    sdk.bridge_calls.insert(50, BridgeCall::History.into());
    // One more live event overflows the hold: replay is abandoned with a
    // visible failure, everything held is drained, and the trigger event
    // is then processed as ordinary live input.
    sdk.translate(
        &json!({"method": "session.event", "params": {"sessionId": "s",
            "event": {"seq": 600, "type": "session/title", "data": {"title": "overflow"}}}}),
    )
    .unwrap();
    let updates = sdk.pending.drain(..).collect::<Vec<_>>();
    assert!(matches!(updates.first(), Some(Update::Failed(_))));
    assert!(updates.contains(&Update::Ready));
    // The overflow event itself is then processed as ordinary live input.
    assert_eq!(updates.last(), Some(&Update::Title("overflow".into())));
    assert_eq!(updates.iter().filter(|u| **u == Update::Ready).count(), 1);
    assert!(sdk.history.is_none() && sdk.bridge_calls.is_empty());
}

#[test]
fn resume_without_bridge_reports_unavailable_and_returns_to_ready() {
    let mut sdk = session();
    sdk.admission = None;
    assert!(sdk.bridge.is_none());
    sdk.begin_history();
    assert!(sdk.history.is_none());
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::Failed(
                "Earlier messages are unavailable: the Harness bridge is not connected.".into()
            ),
            Update::Ready,
        ]
    );
}

/// Drives an accepted resume of `target` to Ready: the history and cwd
/// prerequisites both resolve.
fn resume_to_ready(
    sdk: &mut SdkSession,
    peer: &mut BufReader<std::os::unix::net::UnixStream>,
    target: &str,
) {
    sdk.resume(target).unwrap();
    reply_resume_route(sdk, peer, None);
    let id = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": id, "result": {}})).unwrap();
    sdk.finish_history(None);
    let read = sdk
        .controls
        .iter()
        .find_map(|(id, pending)| matches!(pending.call, Control::Cwd).then_some(*id))
        .unwrap();
    sdk.translate(&json!({"id": read, "result": {"cwd": "/resumed"}}))
        .unwrap();
}

fn route_read_id(sdk: &SdkSession) -> Option<u64> {
    sdk.bridge_calls
        .iter()
        .find_map(|(id, pending)| match &pending.call {
            BridgeCall::RouteRead { .. } => Some(*id),
            _ => None,
        })
}

fn route_reply(route: (&str, &str), effort: &str) -> Value {
    json!({
        "title": "t",
        "current": {"provider": route.0, "model": route.1, "reasoningEffort": effort},
        "model": {"contextWindow": 1_000_000, "efforts": [{"id": effort}]},
    })
}

/// A reopened session that recorded no `model/selection` in its
/// replayed window still shows Harness's route, read once it is ready.
#[test]
fn resume_reads_the_restored_route_only_after_readiness() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.resume("old").unwrap();
    reply_resume_route(&mut sdk, &mut peer, None);
    let id = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": id, "result": {}})).unwrap();
    assert_eq!(route_read_id(&sdk), None, "history and cwd are pending");
    sdk.finish_history(None);
    assert_eq!(route_read_id(&sdk), None, "the cwd read is pending");
    let read = sdk
        .controls
        .iter()
        .find_map(|(id, pending)| matches!(pending.call, Control::Cwd).then_some(*id))
        .unwrap();
    sdk.translate(&json!({"id": read, "result": {"cwd": "/resumed"}}))
        .unwrap();
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    assert_eq!(updates.last(), Some(&Update::Ready), "{updates:?}");
    let call = route_read_id(&sdk).expect("route read after Ready");
    let frames = read_until(&mut peer, "session/info");
    assert_eq!(
        frames.last().unwrap()["params"],
        json!({"sessionId": "old", "includeModel": false})
    );
    let before = sdk.sdk.next_id;
    sdk.bridge_frame(&json!({"id": call, "result": route_reply(("deepseek", "v4"), "high")}))
        .unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [Update::RouteCorrected {
            route: "deepseek/v4".into(),
            effort: Some("high".into()),
        }]
    );
    assert_eq!(sdk.sdk.next_id, before, "a read selects nothing");
    assert!(
        sdk.bridge_calls
            .values()
            .all(|pending| !matches!(pending.call, BridgeCall::SelectModel(_)))
    );
    assert_eq!(sdk.route, None, "resume is not an explicit /model choice");
}

#[test]
fn resume_waits_for_a_late_bridge_and_reads_the_route_once() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_unready_bridge(&mut sdk);
    // The bridge connects after the history attempt gave up.
    sdk.resume("old").unwrap();
    assert!(sdk.resume.is_none(), "resume waits for the saved route");
    send_bridge_frame(
        &mut peer,
        json!({"method": "bridge/ready", "params": {"version": 6}}),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while sdk
        .bridge_calls
        .values()
        .all(|pending| !matches!(pending.call, BridgeCall::ResumeRoute { .. }))
    {
        assert!(Instant::now() < deadline, "no saved-route read");
        drain_poll(&mut sdk);
        thread::sleep(Duration::from_millis(1));
    }
    reply_resume_route(&mut sdk, &mut peer, None);
    let id = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": id, "result": {}})).unwrap();
    sdk.finish_history(Some("Earlier messages are unavailable"));
    let read = *sdk.controls.keys().next().unwrap();
    sdk.translate(&json!({"id": read, "result": {"cwd": "/resumed"}}))
        .unwrap();
    let call = route_read_id(&sdk).expect("route read after Ready");
    sdk.bridge_frame(&json!({"id": call, "result": {"current": null}}))
        .unwrap();
    assert!(
        !sdk.pending
            .iter()
            .any(|update| matches!(update, Update::RouteCorrected { .. })),
        "a reply without a route corrects nothing"
    );
    sdk.request_route_read();
    assert_eq!(route_read_id(&sdk), None, "read once per attachment");
}

#[test]
fn route_read_ignores_superseded_attachments_and_selections() {
    // A newer resume retires the read; its late reply is ignored.
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    resume_to_ready(&mut sdk, &mut peer, "old");
    let stale = route_read_id(&sdk).unwrap();
    resume_to_ready(&mut sdk, &mut peer, "other");
    assert_ne!(route_read_id(&sdk), Some(stale));
    sdk.pending.clear();
    sdk.bridge_frame(&json!({"id": stale, "result": route_reply(("old", "m"), "low")}))
        .unwrap();
    assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);

    // A reply scoped to another session is not this one's route.
    sdk.bridge_calls.insert(
        900,
        BridgeCall::RouteRead {
            session: "old".into(),
        }
        .into(),
    );
    sdk.bridge_frame(&json!({"id": 900, "result": route_reply(("old", "m"), "low")}))
        .unwrap();
    assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);

    // A live selection is newer than the read and wins.
    let call = route_read_id(&sdk).unwrap();
    sdk.translate(
        &json!({"method": "session.event", "params": {"sessionId": "other",
            "event": {"type": "model/selection", "seq": 1, "data":
                {"provider": "live", "model": "m", "reasoningEffort": "high"}}}}),
    )
    .unwrap();
    assert_eq!(sdk.pending.front(), Some(&Update::Model("live/m".into())));
    assert_eq!(route_read_id(&sdk), None);
    sdk.pending.clear();
    sdk.bridge_frame(&json!({"id": call, "result": route_reply(("old", "m"), "low")}))
        .unwrap();
    assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);

    // A fresh session has no restored route to read.
    sdk.new_session().unwrap();
    assert_eq!(route_read_id(&sdk), None);
    assert!(!sdk.route_read_due);
}

/// Review: a replayed `model/selection` is older than the route read and
/// must not cancel it; the read still runs after readiness and wins.
#[test]
fn replayed_selection_does_not_cancel_the_route_read() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.resume("old").unwrap();
    reply_resume_route(&mut sdk, &mut peer, None);
    let id = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": id, "result": {}})).unwrap();
    let history = sdk.history.as_ref().unwrap().request.unwrap();
    sdk.bridge_frame(&json!({"id": history, "result": {"events": [
        {"seq": 3, "type": "model/selection", "data":
            {"provider": "replayed", "model": "m", "reasoningEffort": "low"}}
    ]}}))
    .unwrap();
    let read = *sdk.controls.keys().next().unwrap();
    sdk.translate(&json!({"id": read, "result": {"cwd": "/resumed"}}))
        .unwrap();
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    assert!(updates.contains(&Update::Model("replayed/m".into())));
    assert_eq!(updates.last(), Some(&Update::Ready), "{updates:?}");
    let call = route_read_id(&sdk).expect("the replayed selection cancelled the read");
    sdk.bridge_frame(&json!({"id": call, "result": route_reply(("deepseek", "v4"), "high")}))
        .unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [Update::RouteCorrected {
            route: "deepseek/v4".into(),
            effort: Some("high".into()),
        }]
    );
}

#[test]
fn startup_reopen_reads_the_restored_route() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.initialize = Some(pending(90));
    sdk.resume_on_ready = Some("old".into());
    sdk.translate(&json!({"id": 90, "result": {}})).unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    assert_eq!(route_read_id(&sdk), None);
    reply_resume_route(&mut sdk, &mut peer, None);
    let id = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": id, "result": {}})).unwrap();
    sdk.finish_history(None);
    let read = *sdk.controls.keys().next().unwrap();
    sdk.translate(&json!({"id": read, "result": {"cwd": "/resumed"}}))
        .unwrap();
    assert_eq!(sdk.pending.back(), Some(&Update::Ready));
    let call = route_read_id(&sdk).expect("startup reopen reads the route");
    sdk.pending.clear();
    sdk.bridge_frame(&json!({"id": call, "result": route_reply(("deepseek", "v4"), "high")}))
        .unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::RouteCorrected { route, .. }) if route == "deepseek/v4"
    ));
}

#[test]
fn route_reads_from_a_b_a_reattachment_are_fenced() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    resume_to_ready(&mut sdk, &mut peer, "a");
    let first_a = route_read_id(&sdk).unwrap();
    resume_to_ready(&mut sdk, &mut peer, "b");
    let b = route_read_id(&sdk).unwrap();
    resume_to_ready(&mut sdk, &mut peer, "a");
    let second_a = route_read_id(&sdk).unwrap();
    assert!(first_a != second_a && b != second_a);
    sdk.pending.clear();
    // Same session id, but an earlier attachment's request: ignored.
    for stale in [first_a, b] {
        sdk.bridge_frame(&json!({"id": stale, "result": route_reply(("stale", "m"), "low")}))
            .unwrap();
    }
    assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);
    sdk.bridge_frame(&json!({"id": second_a, "result": route_reply(("fresh", "m"), "high")}))
        .unwrap();
    assert!(matches!(
        sdk.pending.drain(..).collect::<Vec<_>>().as_slice(),
        [Update::RouteCorrected { route, .. }] if route == "fresh/m"
    ));
}

#[test]
fn a_failed_route_read_is_retried_once() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    resume_to_ready(&mut sdk, &mut peer, "old");
    let first = route_read_id(&sdk).unwrap();
    sdk.pending.clear();
    sdk.bridge_frame(&json!({"id": first, "error": {"message": "busy"}}))
        .unwrap();
    assert!(sdk.pending.is_empty(), "a failed read is silent");
    let retry = route_read_id(&sdk).expect("one retry");
    assert_ne!(retry, first);
    sdk.bridge_frame(&json!({"id": retry, "error": {"message": "busy"}}))
        .unwrap();
    assert_eq!(route_read_id(&sdk), None, "only one retry");
    assert!(sdk.pending.is_empty());

    // An expired read is retried too, and the retry can still win.
    resume_to_ready(&mut sdk, &mut peer, "other");
    let call = route_read_id(&sdk).unwrap();
    let pending = sdk.bridge_calls.remove(&call).unwrap();
    sdk.bridge_calls.insert(call, expired(pending.call));
    sdk.pending.clear();
    drain_poll(&mut sdk);
    let retry = route_read_id(&sdk).expect("retry after a timeout");
    sdk.bridge_frame(&json!({"id": retry, "result": route_reply(("deepseek", "v4"), "high")}))
        .unwrap();
    assert!(
        sdk.pending
            .iter()
            .any(|update| matches!(update, Update::RouteCorrected { .. }))
    );

    // A failure for a superseded session is not retried.
    sdk.route_read_failed("old");
    assert_eq!(route_read_id(&sdk), None);
    // A live selection cancels the retry; its late reply is ignored.
    resume_to_ready(&mut sdk, &mut peer, "third");
    let call = route_read_id(&sdk).unwrap();
    sdk.bridge_frame(&json!({"id": call, "error": {"message": "busy"}}))
        .unwrap();
    let retry = route_read_id(&sdk).unwrap();
    sdk.retire_route_read();
    assert_eq!(route_read_id(&sdk), None);
    assert!(!sdk.route_read_due);
    sdk.pending.clear();
    sdk.bridge_frame(&json!({"id": retry, "result": route_reply(("late", "m"), "low")}))
        .unwrap();
    assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);
}

#[test]
fn resume_requests_the_saved_route_before_the_sdk_resume() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.resume("old").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    assert!(
        sdk.resume.is_none(),
        "the SDK resume must wait for the saved route"
    );
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "session/route");
    assert_eq!(request["params"], json!({"sessionId": "old"}));
}

#[test]
fn resume_restores_saved_model_and_effort_before_attaching() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.route = Some(("retained/m".into(), Some("low".into())));
    sdk.model_fence = true;
    sdk.resume("old").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "session/route");
    sdk.bridge_frame(&json!({"id": request["id"], "result": {"current": {
        "provider": "fixture", "model": "parent", "reasoningEffort": "high"
    }}}))
    .unwrap();
    let resume = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": resume, "result": {}})).unwrap();
    assert_eq!(sdk.session, "s", "attach waits for the saved selection");
    assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);
    let restore = next_bridge_request(&mut peer);
    assert_eq!(restore["method"], "session/model");
    assert_eq!(
        restore["params"],
        json!({"sessionId": "old", "provider": "fixture", "model": "parent", "reasoningEffort": "high"})
    );
    sdk.submit("blocked while restoring", &[]).unwrap();
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Rejected(_))));
    sdk.bridge_frame(&json!({"id": restore["id"], "result": {"current": {
        "provider": "fixture", "model": "parent", "reasoningEffort": "high"
    }}}))
    .unwrap();
    assert_eq!(sdk.session, "old");
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::SessionChanged {
            session: "old".into(),
            resumed: true,
        })
    );
    assert_eq!(
        sdk.route,
        Some(("retained/m".into(), Some("low".into()))),
        "restoring a session is not a retained /model choice"
    );
    assert!(
        sdk.model_fence,
        "restoring a session does not lift a model fence"
    );
    let history = next_bridge_request(&mut peer);
    assert_eq!(history["method"], "session/history");
}

#[test]
fn resume_restores_saved_selection_without_effort_when_none_was_recorded() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.resume("old").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "session/route");
    sdk.bridge_frame(&json!({"id": request["id"], "result": {"current": {
        "provider": "fixture", "model": "parent"
    }}}))
    .unwrap();
    let resume = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": resume, "result": {}})).unwrap();
    let restore = next_bridge_request(&mut peer);
    assert_eq!(restore["method"], "session/model");
    assert_eq!(
        restore["params"],
        json!({"sessionId": "old", "provider": "fixture", "model": "parent"})
    );
}

#[test]
fn restored_selection_is_adopted_silently_when_its_live_event_arrives() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.resume("old").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "session/route");
    sdk.bridge_frame(&json!({"id": request["id"], "result": {"current": {
        "provider": "fixture", "model": "parent", "reasoningEffort": "high"
    }}}))
    .unwrap();
    let resume = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": resume, "result": {}})).unwrap();
    let restore = next_bridge_request(&mut peer);
    assert_eq!(restore["method"], "session/model");
    sdk.bridge_frame(&json!({"id": restore["id"], "result": {"current": {
        "provider": "fixture", "model": "parent", "reasoningEffort": "high"
    }}}))
    .unwrap();
    sdk.finish_history(None);
    sdk.pending.clear();
    sdk.translate(
        &json!({"method": "session.event", "params": {"sessionId": "old",
        "event": {"seq": 10, "type": "model/selection",
            "data": {"provider": "fixture", "model": "parent", "reasoningEffort": "high"}}}}),
    )
    .unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::RouteCorrected {
            route: "fixture/parent".into(),
            effort: Some("high".into()),
        }),
        "the confirming selection is a silent correction"
    );
    assert!(sdk.pending.is_empty());

    // A later real selection is announced normally again.
    sdk.translate(
        &json!({"method": "session.event", "params": {"sessionId": "old",
        "event": {"seq": 11, "type": "model/selection",
            "data": {"provider": "fixture", "model": "launch"}}}}),
    )
    .unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::Model("fixture/launch".into()))
    );
    assert_eq!(sdk.pending.pop_front(), Some(Update::Effort(None)));
}

#[test]
fn restored_selection_is_adopted_silently_when_replayed() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.resume("old").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "session/route");
    sdk.bridge_frame(&json!({"id": request["id"], "result": {"current": {
        "provider": "fixture", "model": "parent", "reasoningEffort": "high"
    }}}))
    .unwrap();
    let resume = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": resume, "result": {}})).unwrap();
    let restore = next_bridge_request(&mut peer);
    assert_eq!(restore["method"], "session/model");
    sdk.bridge_frame(&json!({"id": restore["id"], "result": {"current": {
        "provider": "fixture", "model": "parent", "reasoningEffort": "high"
    }}}))
    .unwrap();
    sdk.pending.clear();
    let history = next_bridge_request(&mut peer);
    assert_eq!(history["method"], "session/history");
    sdk.bridge_frame(
        &json!({"id": history["id"], "result": {"hasMore": false, "events": [
            {"seq": 1, "type": "model/selection",
                "data": {"provider": "fixture", "model": "launch"}},
            {"seq": 2, "type": "model/selection",
                "data": {"provider": "fixture", "model": "parent", "reasoningEffort": "high"}},
        ]}}),
    )
    .unwrap();
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    assert!(
        updates.iter().any(|update| matches!(
            update,
            Update::RouteCorrected { route, effort } if route == "fixture/parent" && effort.as_deref() == Some("high")
        )),
        "{updates:?}"
    );
    assert!(
        !updates.iter().any(|update| matches!(
            update,
            Update::Model(route) if route == "fixture/parent"
        )),
        "{updates:?}"
    );
    assert!(sdk.restored_selection.is_none());
}

#[test]
fn resume_skips_restoring_when_saved_route_matches_the_launch_route() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.resume("old").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "session/route");
    sdk.bridge_frame(&json!({"id": request["id"], "result": {"current": {
        "provider": "fixture", "model": "launch", "reasoningEffort": "high"
    }}}))
    .unwrap();
    let resume = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": resume, "result": {}})).unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::SessionChanged {
            session: "old".into(),
            resumed: true,
        })
    );
    let next = next_bridge_request(&mut peer);
    assert_eq!(
        next["method"], "session/history",
        "no selection was reapplied"
    );
}

#[test]
fn failed_saved_route_lookup_still_resumes_without_restoring() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.resume("missing").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "session/route");
    sdk.bridge_frame(&json!({"id": request["id"], "error": {"message": "session not found"}}))
        .unwrap();
    let resume = sdk.resume.as_ref().expect("resume still sent").request.id;
    sdk.translate(&json!({"id": resume, "error": {"code": -32603, "message": "not found"}}))
        .unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::ResumeFailed(
            "Could not resume missing: not found".into()
        ))
    );
    assert!(sdk.bridge_calls.values().all(|pending| !matches!(
        pending.call,
        BridgeCall::ResumeRoute { .. }
            | BridgeCall::RestoreModel { .. }
            | BridgeCall::SelectModel(_)
    )));
    assert!(sdk.resume_lookup.is_none() && sdk.resume_restore.is_none());
}

#[test]
fn expired_saved_route_lookup_falls_back_to_the_sdk_resume() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.resume("old").unwrap();
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "session/route");
    let now = Instant::now();
    sdk.resume_lookup.as_mut().unwrap().deadline = now - Duration::from_secs(1);
    sdk.expire_sdk_requests(now);
    assert!(sdk.resume_lookup.is_none());
    assert!(
        sdk.bridge_calls
            .values()
            .all(|pending| !matches!(pending.call, BridgeCall::ResumeRoute { .. }))
    );
    assert!(
        sdk.resume.is_some(),
        "an expired lookup falls back to resume"
    );
}

#[test]
fn failed_model_restore_warns_and_still_attaches() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.resume("old").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "session/route");
    sdk.bridge_frame(&json!({"id": request["id"], "result": {"current": {
        "provider": "fixture", "model": "parent", "reasoningEffort": "high"
    }}}))
    .unwrap();
    let resume = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": resume, "result": {}})).unwrap();
    let restore = next_bridge_request(&mut peer);
    assert_eq!(restore["method"], "session/model");
    sdk.bridge_frame(
        &json!({"id": restore["id"], "error": {"message": "Model fixture/parent is unavailable"}}),
    )
    .unwrap();
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    assert!(
        matches!(updates.as_slice(), [Update::Failed(reason), Update::SessionChanged { session, .. }, ..]
            if reason.contains("Could not restore the resumed session's model fixture/parent")
                && reason.contains("Model fixture/parent is unavailable")
                && session == "old"),
        "{updates:?}"
    );
    assert!(!sdk.model_unconfirmed && !sdk.model_fence);
    assert_eq!(sdk.session, "old");
}

#[test]
fn timed_out_model_restore_warns_and_still_attaches() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.resume("old").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "session/route");
    sdk.bridge_frame(&json!({"id": request["id"], "result": {"current": {
        "provider": "fixture", "model": "parent"
    }}}))
    .unwrap();
    let resume = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": resume, "result": {}})).unwrap();
    let restore = next_bridge_request(&mut peer);
    assert_eq!(restore["method"], "session/model");
    let id = restore["id"].as_u64().unwrap();
    let mut pending = sdk.bridge_calls.remove(&id).unwrap();
    pending.deadline = Some(Instant::now() - Duration::from_secs(1));
    sdk.bridge_calls.insert(id, pending);
    sdk.expire_bridge_calls(Instant::now());
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    assert!(
        matches!(updates.as_slice(), [Update::Failed(reason), Update::SessionChanged { session, .. }, ..]
            if reason.contains("Could not restore the resumed session's model fixture/parent")
                && session == "old"),
        "{updates:?}"
    );
    assert_eq!(sdk.session, "old");
}

#[test]
fn bridge_loss_during_saved_route_lookup_still_resumes_without_restoring() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.resume("old").unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Resuming));
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "session/route");
    sdk.retire_bridge(
        "The Harness bridge disconnected",
        "Earlier messages are unavailable: the Harness bridge disconnected.",
    );
    assert!(sdk.resume_lookup.is_none());
    assert!(sdk.resume.is_some(), "the SDK resume still proceeds");
    assert!(
        sdk.pending
            .iter()
            .any(|update| matches!(update, Update::Bridge(false)))
    );
}

#[test]
fn already_open_resume_discards_the_saved_route_and_does_not_select() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.resume("old").unwrap();
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "session/route");
    sdk.bridge_frame(&json!({"id": request["id"], "result": {"current": {
        "provider": "fixture", "model": "parent", "reasoningEffort": "high"
    }}}))
    .unwrap();
    let resume = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": resume, "error": {
        "message": "SDK session is already open or opening: old"
    }}))
    .unwrap();
    assert!(sdk.resume.is_none());
    assert!(
        sdk.controls
            .values()
            .any(|pending| matches!(pending.call, Control::ResumeAfterTouch { .. }))
    );
    assert!(
        sdk.bridge_calls
            .values()
            .all(|pending| !matches!(pending.call, BridgeCall::RestoreModel { .. }))
    );
}

#[test]
fn closing_during_saved_route_lookup_or_restore_reports_the_resume_failure() {
    for restore in [false, true] {
        let mut sdk = session();
        sdk.admission = None;
        let mut peer = mock_provider_bridge(&mut sdk);
        sdk.pending.clear();
        sdk.resume("old").unwrap();
        let request = next_bridge_request(&mut peer);
        assert_eq!(request["method"], "session/route");
        if restore {
            sdk.bridge_frame(&json!({"id": request["id"], "result": {"current": {
                "provider": "fixture", "model": "parent"
            }}}))
            .unwrap();
            let resume = sdk.resume.as_ref().unwrap().request.id;
            sdk.translate(&json!({"id": resume, "result": {}})).unwrap();
            let restore = next_bridge_request(&mut peer);
            assert_eq!(restore["method"], "session/model");
        }
        sdk.close(io::Error::other("lost"));
        let updates: Vec<_> = sdk.pending.drain(..).collect();
        assert!(
            updates.iter().any(|update| matches!(
                update,
                Update::ResumeFailed(reason) if reason.contains("Harness disconnected")
            )),
            "{updates:?}"
        );
        assert!(
            updates
                .iter()
                .any(|update| matches!(update, Update::Disconnected(_)))
        );
        assert!(sdk.resume_lookup.is_none() && sdk.resume_restore.is_none());
    }
}

#[test]
fn resume_without_bridge_reads_no_route() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.resume("old").unwrap();
    let id = sdk.resume.as_ref().unwrap().request.id;
    sdk.translate(&json!({"id": id, "result": {}})).unwrap();
    let read = *sdk.controls.keys().next().unwrap();
    sdk.translate(&json!({"id": read, "result": {"cwd": "/resumed"}}))
        .unwrap();
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    assert_eq!(updates.last(), Some(&Update::Ready), "{updates:?}");
    assert!(sdk.bridge_calls.is_empty());
    assert!(
        !updates
            .iter()
            .any(|update| matches!(update, Update::RouteCorrected { .. }))
    );
}

#[test]
fn stalled_session_info_lookup_times_out_visibly_and_ignores_late_replies() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.bridge_calls
        .insert(60, expired(BridgeCall::SessionInfo { request_id: 101 }));
    assert!(sdk.deadline().is_some(), "the loop wakes for the deadline");
    let update = sdk.poll_update().unwrap();
    assert!(
        matches!(&update, Some(Update::SessionInfo { result: Err(error), .. })
                if error.contains("Timed out")),
        "{update:?}"
    );
    assert!(sdk.bridge_calls.is_empty());
    // A late reply is ignored rather than landing on a stale request.
    sdk.bridge_frame(&json!({"id": 60, "result": {"title": "late"}}))
        .unwrap();
    assert!(sdk.pending.is_empty());
}

#[test]
fn session_catalog_carries_bridge_totals_and_falls_back_to_shown() {
    let with_totals = session_catalog(&json!({
        "sessions": [
            {"id": "r", "openedAt": 7, "delegated": false},
            {"id": "c", "createdAt": 9, "delegated": true},
        ],
        "rootTotal": 205,
        "delegatedTotal": 251,
    }));
    assert_eq!(with_totals.entries.len(), 2);
    assert_eq!(with_totals.entries[0].opened_ms, 7);
    // Older bridges without openedAt still decode createdAt.
    assert_eq!(with_totals.entries[1].opened_ms, 9);
    assert_eq!(with_totals.root_total, 205);
    assert_eq!(with_totals.delegated_total, 251);
    assert!(with_totals.roots_truncated() && with_totals.delegated_truncated());
    assert!(!with_totals.entries[0].title_loaded);
    assert!(!with_totals.entries[1].title_loaded);

    // A reply without totals reports what is shown, never less.
    let without = session_catalog(&json!({
        "sessions": [
            {"id": "r", "createdAt": 7, "delegated": false},
            {"id": "c", "createdAt": 9, "delegated": true},
        ],
    }));
    assert_eq!(without.root_total, 1);
    assert_eq!(without.delegated_total, 1);
    assert!(!without.roots_truncated() && !without.delegated_truncated());

    let titled = session_catalog(&json!({
        "sessions": [
            {"id": "with-title", "title": "Named"},
            {"id": "unavailable", "titleUnavailable": true},
        ],
    }));
    assert!(titled.entries.iter().all(|entry| entry.title_loaded));
    assert_eq!(titled.entries[0].title.as_deref(), Some("Named"));
    assert!(titled.entries[1].title_unavailable);
}

#[test]
fn stalled_model_catalog_times_out_visibly() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.bridge_calls.insert(61, expired(BridgeCall::Models));
    assert!(sdk.deadline().is_some(), "the loop wakes for the deadline");
    assert_eq!(
        sdk.poll_update().unwrap(),
        Some(Update::Models(Catalog::Failed(
            "Timed out waiting for the model catalog.".into()
        )))
    );
    assert!(sdk.bridge_calls.is_empty());
}

#[test]
fn subagents_and_injected_context_are_not_user_prompts() {
    let mut sdk = session();
    for frame in [
        event(
            1,
            "agent/inbox/spliced",
            json!({"target": "next-turn", "start": 0, "inserted": [
                {"content": [{"type": "text", "text": "plan mode"}], "source": {"kind": "system"}}]}),
        ),
        event(
            2,
            "subagent/catalog",
            json!({"childId": "c2", "name": "agent-1", "label": "echo probe"}),
        ),
        event(
            3,
            "subagent/catalog",
            json!({"childId": "c2", "name": "agent-1", "label": "echo probe"}),
        ),
        event(
            4,
            "agent/inbox/spliced",
            json!({"target": "next-step", "start": 0, "inserted": [
                {"content": [], "source": {"kind": "subagent-settled", "summary": "agent-1 finished."}}]}),
        ),
    ] {
        sdk.translate(&frame).unwrap();
    }
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::Inbox {
                start: 0,
                removed: 0,
                inserted: vec![Queued {
                    text: "plan mode".into(),
                    user: false
                }],
                canceled: false,
            },
            Update::SubagentStarted {
                child: "c2".into(),
                model: None,
                title: "echo probe".into()
            },
            Update::SubagentSettled {
                summary: "agent-1 finished.".into(),
                outcome: SubagentOutcome::Unknown
            },
        ]
    );
}

/// A child seen in replayed history is not announced again when the live
/// catalog repeats it; a label equal to the name is dropped.
#[test]
fn replayed_subagents_are_announced_once() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.history = Some(History {
        deadline: Instant::now() + REPLAY_TIMEOUT,
        request: Some(50),
        held: Vec::new(),
    });
    sdk.bridge_calls.insert(50, BridgeCall::History.into());
    let replayed =
        |seq: u64, kind: &str, data: Value| json!({"seq": seq, "type": kind, "data": data});
    let settled = json!({"target": "next-step", "start": 0, "inserted": [
            {"content": [], "source": {"kind": "subagent-settled", "summary": "agent-1 finished.",
                "stopReason": "completed", "senderSessionId": "c1"}}]});
    sdk.bridge_frame(&json!({"id": 50, "result": {"events": [
            replayed(1, "subagent/catalog", json!({"childId": "c1", "name": "agent-1", "label": " agent-1\n"})),
            replayed(2, "agent/inbox/spliced", settled.clone()),
        ]}}))
        .unwrap();
    // The live stream repeats both durable events the replay covered.
    sdk.translate(&event(
        1,
        "subagent/catalog",
        json!({"childId": "c1", "name": "agent-1", "label": "agent-1"}),
    ))
    .unwrap();
    sdk.translate(&event(2, "agent/inbox/spliced", settled))
        .unwrap();
    let subagent_updates: Vec<_> = sdk
        .pending
        .drain(..)
        .filter(|update| {
            matches!(
                update,
                Update::SubagentStarted { .. } | Update::SubagentSettled { .. } | Update::Notice(_)
            )
        })
        .collect();
    assert_eq!(
        subagent_updates,
        [
            Update::SubagentStarted {
                child: "c1".into(),
                model: None,
                title: "agent-1".into()
            },
            Update::SubagentSettled {
                summary: "agent-1 finished.".into(),
                outcome: SubagentOutcome::Completed
            },
        ]
    );
}

#[test]
fn a_settlement_names_the_subagent_as_the_list_does() {
    let mut sdk = session();
    let catalog = json!({"childId": "c1", "name": "agent-1", "label": "check the docs"});
    sdk.translate(&event(1, "subagent/catalog", catalog))
        .unwrap();
    sdk.pending.clear();
    let own = "agent-1 did it.";
    for (seq, (child, reason, summary, shown)) in [
        (
            "c1",
            "completed",
            "Background subagent agent-1 finished and will do no further work unless you send it more.",
            "check the docs finished",
        ),
        (
            "c1",
            "max-tokens",
            "Background subagent agent-1 ran out of room before it finished.",
            "check the docs ran out of room before it finished.",
        ),
        // Worded in another way, or from one that was not announced.
        (
            "c1",
            "completed",
            "Background subagent agent-1 finished, but left a warning.",
            "Background subagent agent-1 finished, but left a warning.",
        ),
        ("c1", "completed", own, own),
        (
            "c1",
            "completed",
            "Background subagent agent-12 finished.",
            "Background subagent agent-12 finished.",
        ),
        (
            "c2",
            "completed",
            "Background subagent agent-1 finished.",
            "Background subagent agent-1 finished.",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let splice = json!({"target": "next-step", "start": 0, "inserted": [{"content": [],
            "source": {"kind": "subagent-settled", "summary": summary, "stopReason": reason,
                "senderSessionId": child}}]});
        sdk.translate(&event(seq as u64 + 2, "agent/inbox/spliced", splice)).unwrap();
        let outcome = SubagentOutcome::from_stop_reason(Some(reason));
        let expected = Update::SubagentSettled { summary: shown.into(), outcome };
        assert_eq!(sdk.pending.drain(..).collect::<Vec<_>>(), [expected]);
    }
}

/// A settlement to a running parent arrives as `next-step`; to an idle one
/// it arrives as `next-turn`. The next-turn splice keeps its one inbox
/// update and also emits the settlement, with duplicate seqs ignored.
#[test]
fn next_turn_subagent_settlement_emits_with_one_inbox_update_live() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    let settled = json!({"id": "settled", "role": "user", "content": [],
            "source": {"kind": "subagent-settled", "summary": "agent-1 finished.",
                "stopReason": "completed", "senderSessionId": "c1"}});
    let frame = event(
        1,
        "agent/inbox/spliced",
        json!({"target": "next-turn", "start": 0,
                "inserted": [steer_user("m1", "next prompt"), settled]}),
    );
    sdk.translate(&frame).unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::Inbox {
                start: 0,
                removed: 0,
                inserted: vec![
                    Queued {
                        text: "next prompt".into(),
                        user: true,
                    },
                    Queued {
                        text: String::new(),
                        user: false,
                    },
                ],
                canceled: false,
            },
            Update::SubagentSettled {
                summary: "agent-1 finished.".into(),
                outcome: SubagentOutcome::Completed,
            },
        ]
    );
    // A replay/live duplicate of the same durable event is ignored.
    sdk.translate(&frame).unwrap();
    assert!(sdk.pending.is_empty());
}

/// Replayed next-turn settlements appear in log order, a next-step
/// settlement keeps its existing translation, and held live duplicates are
/// dropped while newer live settlements arrive after HistoryEnd.
#[test]
fn replayed_next_turn_subagent_settlements_keep_order_and_drop_duplicates() {
    let mut sdk = session();
    sdk.admission = None;
    let next_turn = |summary: &str| {
        json!({"target": "next-turn", "start": 0, "inserted": [
                {"content": [], "source": {"kind": "subagent-settled", "summary": summary,
                    "stopReason": "completed", "senderSessionId": "c1"}}]})
    };
    let next_step = json!({"target": "next-step", "start": 0, "inserted": [
            {"content": [], "source": {"kind": "subagent-settled", "summary": "agent-2 finished.",
                "stopReason": "completed", "senderSessionId": "c2"}}]});
    let held_duplicate = next_turn("agent-1 finished.");
    let held_new = next_turn("agent-3 finished.");
    sdk.history = Some(History {
        deadline: Instant::now() + REPLAY_TIMEOUT,
        request: Some(50),
        held: vec![
            event(1, "agent/inbox/spliced", held_duplicate)["params"]["event"].clone(),
            event(3, "agent/inbox/spliced", held_new)["params"]["event"].clone(),
        ],
    });
    sdk.bridge_calls.insert(50, BridgeCall::History.into());
    sdk.bridge_frame(&json!({"id": 50, "result": {"events": [
        {"seq": 1, "type": "agent/inbox/spliced", "data": next_turn("agent-1 finished.")},
        {"seq": 2, "type": "agent/inbox/spliced", "data": next_step},
    ]}}))
    .unwrap();
    let inbox = || Update::Inbox {
        start: 0,
        removed: 0,
        inserted: vec![Queued {
            text: String::new(),
            user: false,
        }],
        canceled: false,
    };
    let settled = |summary: &str| Update::SubagentSettled {
        summary: summary.into(),
        outcome: SubagentOutcome::Completed,
    };
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::HistoryStart,
            inbox(),
            settled("agent-1 finished."),
            settled("agent-2 finished."),
            Update::HistoryEnd {
                complete: true,
                oldest_seq: Some(1),
            },
            inbox(),
            settled("agent-3 finished."),
            Update::Ready,
        ]
    );
    assert_eq!(sdk.last_seq, Some(3));
}

#[test]
fn subagent_labels_fold_whitespace_and_outcomes_follow_stop_reasons() {
    let mut sdk = session();
    for (seq, child, label) in [
        (1, "c1", "agent-1\n"),
        (2, "c2", " agent-1 "),
        (3, "c3", "echo\n probe "),
    ] {
        sdk.translate(&event(
            seq,
            "subagent/catalog",
            json!({"childId": child, "name": " agent-1", "label": label}),
        ))
        .unwrap();
    }
    let labels: Vec<_> = sdk
        .pending
        .drain(..)
        .filter_map(|update| match update {
            Update::SubagentStarted { title, .. } => Some(title),
            _ => None,
        })
        .collect();
    assert_eq!(labels, ["agent-1", "agent-1", "echo probe",]);
    for (seq, (reason, outcome)) in [
        (json!("completed"), SubagentOutcome::Completed),
        (json!("error"), SubagentOutcome::Failed),
        (json!("aborted"), SubagentOutcome::Stopped),
        (json!("max-tokens"), SubagentOutcome::Stopped),
        (json!("refusal"), SubagentOutcome::Stopped),
        (json!("backend-specific"), SubagentOutcome::Unknown),
        (Value::Null, SubagentOutcome::Unknown),
    ]
    .into_iter()
    .enumerate()
    {
        sdk.translate(&event(
            seq as u64 + 10,
            "agent/inbox/spliced",
            json!({"target": "next-step", "start": 0, "inserted": [
                    {"content": [], "source": {"kind": "subagent-settled", "summary": "s",
                        "stopReason": reason}}]}),
        ))
        .unwrap();
        assert_eq!(
            sdk.pending.drain(..).collect::<Vec<_>>(),
            [Update::SubagentSettled {
                summary: "s".into(),
                outcome
            }],
            "{reason}"
        );
    }
}

fn stale_request(session: &str) -> ModelRequest {
    ModelRequest {
        session: session.into(),
        route: "fixture/new".into(),
        effort: None,
        reapply: false,
    }
}

#[test]
fn model_selection_without_bridge_fails_before_touching() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.touch_then_select("fixture/new".into(), None, false);
    assert!(sdk.controls.is_empty(), "no touch without a bridge");
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::ModelChange(ModelChange::Stable),
            Update::Failed("Could not switch model: Harness bridge is not connected".into()),
        ]
    );
    assert!(sdk.route.is_none());
    // A failed reapply after /new leaves the route unconfirmed until fixed.
    sdk.touch_then_select("fixture/new".into(), None, true);
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::ModelChange(ModelChange::Unconfirmed))
    );
    sdk.pending.clear();
    sdk.submit("hello", &[]).unwrap();
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Rejected(_))));
    // A new session starts on a known route again.
    sdk.new_session().unwrap().unwrap();
    assert!(!sdk.model_unconfirmed);
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::ModelChange(ModelChange::Stable))
    );
}

#[test]
fn model_selection_touch_does_not_cross_sessions() {
    let mut sdk = session();
    sdk.controls.insert(
        99,
        pending_control(Control::SelectAfterTouch(stale_request("retired"))),
    );
    sdk.translate(&json!({"id": 99, "result": {}})).unwrap();
    assert!(
        sdk.pending.is_empty(),
        "the retired request reached the bridge"
    );
    assert!(sdk.route.is_none());
}

#[test]
fn transitions_wait_for_a_pending_model_selection() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.initialize = None;
    let current = sdk.session.clone();
    let request = stale_request(&current);
    sdk.controls.insert(
        98,
        PendingControl {
            call: Control::SelectAfterTouch(request),
            send: None,
            deadline: Instant::now(),
        },
    );
    assert_eq!(sdk.new_session().unwrap(), None);
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::NewSessionRejected(_))
    ));
    assert_eq!(sdk.session, current);
    sdk.submit("hello", &[]).unwrap();
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Rejected(_))));
    // Polling at the deadline releases the transition without a reply.
    assert_eq!(
        sdk.poll_update().unwrap(),
        Some(Update::ModelChange(ModelChange::Stable))
    );
    assert!(!sdk.model_pending());
    assert_eq!(sdk.deadline(), None);
}

#[test]
fn a_model_fence_holds_across_sessions_until_an_explicit_selection_confirms() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.control(Operation::FenceModel { armed: true }).unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::ModelChange(ModelChange::Unconfirmed))
    );
    sdk.submit("hello", &[]).unwrap();
    assert!(
        matches!(sdk.pending.pop_front(), Some(Update::Rejected(text)) if text.contains("/model"))
    );
    // A session change does not lift it.
    sdk.model_unconfirmed = true;
    let other = format!("{}-other", sdk.session);
    sdk.attach(other.clone(), true).unwrap();
    assert!(sdk.model_fence);
    assert!(
        !sdk.pending
            .iter()
            .any(|update| *update == Update::ModelChange(ModelChange::Stable))
    );
    // Nor does a reapplied route that exists again.
    let confirm = |sdk: &mut SdkSession, id: u64, reapply: bool| {
        sdk.bridge_calls.insert(
            id,
            PendingCall {
                call: BridgeCall::SelectModel(ModelRequest {
                    session: other.clone(),
                    route: "fixture/new".into(),
                    effort: None,
                    reapply,
                }),
                deadline: None,
                send: None,
            },
        );
        sdk.bridge_frame(&json!({"id": id,
                "result": {"current": {"provider": "fixture", "model": "new"}}}))
            .unwrap();
    };
    sdk.pending.clear();
    confirm(&mut sdk, 90, true);
    assert!(sdk.model_fence);
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::ModelChange(ModelChange::Unconfirmed))
    );
    confirm(&mut sdk, 91, false);
    assert!(!sdk.model_fence);
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::ModelChange(ModelChange::Stable))
    );
    // The frontend lifts a fence whose write did not happen.
    sdk.control(Operation::FenceModel { armed: true }).unwrap();
    sdk.control(Operation::FenceModel { armed: false }).unwrap();
    assert!(!sdk.model_fence);
    assert_eq!(
        sdk.pending.drain(..).next_back(),
        Some(Update::ModelChange(ModelChange::Stable))
    );
}

#[test]
fn validation_timeout_does_not_trust_the_route_or_a_late_reply() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.bridge_calls.insert(
        99,
        PendingCall {
            call: BridgeCall::SelectModel(stale_request(&sdk.session)),
            deadline: Some(Instant::now()),
            send: None,
        },
    );
    assert_eq!(
        sdk.poll_update().unwrap(),
        Some(Update::ModelChange(ModelChange::Unconfirmed))
    );
    assert!(matches!(
        sdk.poll_update().unwrap(),
        Some(Update::Failed(_))
    ));
    assert!(!sdk.model_pending());
    assert_eq!(sdk.deadline(), None);
    sdk.bridge_frame(&json!({"id": 99, "result": {"text": "late confirmation"}}))
        .unwrap();
    assert!(sdk.pending.is_empty());
    assert!(sdk.route.is_none());
    assert!(sdk.model_unconfirmed);
}

#[test]
fn steering_requires_transport_acknowledgment_and_retires_late_replies() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.control(Operation::Steer {
        text: "unsent".into(),
    })
    .unwrap();
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Rejected(_))));
    let pending = || BridgeCall::Steer;
    sdk.bridge_calls.insert(51, pending().into());
    sdk.bridge_frame(&json!({"id":51,"result":{"accepted":true}}))
        .unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Accepted));
    sdk.bridge_calls.insert(52, pending().into());
    sdk.bridge_frame(&json!({"id":52,"error":{"message":"refused"}}))
        .unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::Rejected("refused".into()))
    );
    sdk.bridge_calls.insert(53, pending().into());
    sdk.bridge_frame(&json!({"id":53,"result":{}})).unwrap();
    assert!(matches!(
        sdk.pending.pop_front(),
        Some(Update::SubmissionUncertain(_))
    ));
    sdk.bridge_calls.insert(54, expired(BridgeCall::Steer));
    assert!(matches!(
        sdk.poll_update().unwrap(),
        Some(Update::SubmissionUncertain(_))
    ));
    sdk.bridge_frame(&json!({"id":54,"result":{"accepted":true}}))
        .unwrap();
    assert!(
        sdk.pending.is_empty(),
        "a retired acknowledgment must not consume another draft"
    );
}

#[test]
fn stalled_work_calls_expire_with_failures_and_no_accumulation() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    // `bridge/ready` raises the footer's roster watch.
    assert_eq!(work_call_count(&sdk), 1);
    for call in [
        work::WorkCall::Snapshot {
            request_id: 11,
            since: None,
            costs: false,
            whole_workflows: Vec::new(),
        },
        work::WorkCall::Detail {
            request_id: 12,
            run_id: "run-1".into(),
        },
        work::WorkCall::JobOutput {
            job_id: "job-1".into(),
            active: true,
        },
        work::WorkCall::Interrupt {
            request_id: 13,
            run_id: "run-1".into(),
        },
        work::WorkCall::StopJob {
            request_id: 14,
            job_id: "job-1".into(),
        },
    ] {
        sdk.control(Operation::Work(call)).unwrap();
    }
    assert_eq!(work_call_count(&sdk), 6);
    assert!(
        sdk.deadline()
            .is_some_and(|deadline| deadline <= Instant::now() + WORK_CALL_TIMEOUT),
        "Work calls must be visible to the transport deadline"
    );

    // One that expires before it was written is reported as not sent instead.
    read_until(&mut peer, "work/stop-job");
    let updates = expire_work_calls(&mut sdk);
    assert_eq!(updates.len(), 6, "{updates:?}");
    assert!(
        updates.iter().any(|update| matches!(
            update,
            Update::Work(work::WorkEvent::Failed(message))
                if message.contains("Work bridge unavailable") && message.contains("Timed out")
        )),
        "{updates:?}"
    );
    assert!(
        updates.iter().any(|update| matches!(
            update,
            Update::Work(work::WorkEvent::Snapshot {
                request_id: 11,
                result: Err(message),
                ..
            }) if message.contains("Timed out")
        )),
        "{updates:?}"
    );
    assert!(
        updates.iter().any(|update| matches!(
            update,
            Update::Work(work::WorkEvent::Detail {
                request_id: 12,
                result: Err(message),
                ..
            }) if message.contains("Timed out")
        )),
        "{updates:?}"
    );
    assert!(
        updates.iter().any(|update| matches!(
            update,
            Update::Work(work::WorkEvent::Failed(message))
                if message.contains("Could not observe job output")
                    && message.contains("Timed out")
        )),
        "{updates:?}"
    );
    for request_id in [13, 14] {
        assert!(
            updates.iter().any(|update| matches!(
                update,
                Update::Work(work::WorkEvent::Action {
                    request_id: id,
                    status: work::ActionStatus::Uncertain,
                    message,
                    ..
                }) if *id == request_id && message.contains("Timed out")
            )),
            "{updates:?}"
        );
    }

    assert!(sdk.bridge_calls.is_empty(), "expired calls must be removed");
    assert!(sdk.work_watch.is_none(), "an expired watch is retryable");
    assert_eq!(sdk.deadline(), None);
    // A late reply must not reach the dashboard after retirement.
    sdk.bridge_frame(&json!({"id": 11, "result": {}})).unwrap();
    assert!(sdk.pending.is_empty());
}

#[test]
fn repeated_dashboard_openings_leave_no_work_calls() {
    let mut sdk = session();
    let _peer = mock_provider_bridge(&mut sdk);
    // Retire the readiness footer watch so each opening is observable.
    let _ = expire_work_calls(&mut sdk);
    assert!(sdk.bridge_calls.is_empty() && sdk.work_watch.is_none());

    for round in 0..4 {
        sdk.control(Operation::Work(work::WorkCall::Watch { active: true }))
            .unwrap();
        assert_eq!(work_call_count(&sdk), 1, "open {round}");
        let updates = expire_work_calls(&mut sdk);
        assert!(
            updates.iter().any(|update| matches!(
                update,
                Update::Work(work::WorkEvent::Failed(message))
                    if message.contains("Timed out")
            )),
            "open {round}: {updates:?}"
        );
        assert_eq!(work_call_count(&sdk), 0, "open {round} must expire");
        assert!(sdk.work_watch.is_none(), "open {round}");

        sdk.control(Operation::Work(work::WorkCall::Watch { active: false }))
            .unwrap();
        assert_eq!(work_call_count(&sdk), 1, "close {round}");
        let _ = expire_work_calls(&mut sdk);
        assert_eq!(work_call_count(&sdk), 0, "close {round} must expire");
        assert!(
            sdk.bridge_calls.is_empty(),
            "round {round} left {} calls",
            sdk.bridge_calls.len()
        );
    }
}

#[test]
fn rejected_bridge_protocol_is_retired_and_unavailable() {
    for (params, expected) in [
        (json!({"version": 1}), "protocol 1"),
        (json!({}), "omitted its protocol version"),
    ] {
        let mut sdk = session();
        let mut peer = mock_unready_bridge(&mut sdk);
        send_bridge_frame(
            &mut peer,
            json!({"method": "bridge/ready", "params": params}),
        );
        let updates = std::iter::once(wait_for_update(&mut sdk))
            .chain(drain_poll(&mut sdk))
            .collect::<Vec<_>>();
        assert_eq!(updates.len(), 2, "{params}: {updates:?}");
        assert!(
            matches!(&updates[0], Update::Failed(message) if message.contains(expected)),
            "{params}: {updates:?}"
        );
        assert_eq!(updates[1], Update::Bridge(false));
        assert!(sdk.bridge.is_none(), "rejected connection must be retired");
        assert!(sdk.work_watch.is_none());
        assert!(sdk.bridge_calls.is_empty());
        assert!(sdk.history.is_none());

        sdk.control(Operation::Providers { request_id: 21 })
            .unwrap();
        assert_eq!(
            drain_poll(&mut sdk),
            [Update::Providers {
                request_id: 21,
                result: Err(ProviderReadError::BridgeUnavailable),
            }]
        );

        sdk.control(Operation::Work(work::WorkCall::Snapshot {
            request_id: 22,
            since: None,
            costs: false,
            whole_workflows: Vec::new(),
        }))
        .unwrap();
        let updates = drain_poll(&mut sdk);
        assert!(
            matches!(&updates[..], [Update::Work(work::WorkEvent::Snapshot {
                    request_id: 22,
                    result: Err(message),
                    ..
                })] if message.contains("not connected")),
            "{updates:?}"
        );

        // Controls and history must not fall back to the rejected socket.
        sdk.control(Operation::Work(work::WorkCall::Watch { active: true }))
            .unwrap();
        assert_eq!(work_call_count(&sdk), 0);
        assert!(sdk.work_watch.is_none());
        sdk.begin_history();
        let updates = drain_poll(&mut sdk);
        assert!(
            matches!(&updates[..], [Update::Failed(message), Update::Ready]
                    if message.contains("not connected")),
            "{updates:?}"
        );

        let mut buf = [0u8; 64];
        match std::io::Read::read(peer.get_mut(), &mut buf) {
            Ok(0) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            other => panic!("unexpected bridge traffic after rejection: {other:?}"),
        }
    }
}

#[test]
fn session_info_correlates_sdk_touch_and_bridge_wire_replies() {
    use std::os::unix::net::UnixStream;

    let mut sdk = session();
    let mut bridge = Bridge::prepare(crate::wake::Waker::detached()).unwrap();
    let mut peer = UnixStream::connect(
        bridge
            .patch()
            .unwrap()
            .with_file_name(crate::bridge::SOCKET_FILE),
    )
    .unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    writeln!(peer, "{{}}").unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while bridge.next().unwrap().is_none() {
        assert!(Instant::now() < deadline, "bridge did not connect");
        std::thread::yield_now();
    }
    sdk.bridge = Some(bridge);
    let mut reader = BufReader::new(peer);
    let mut request = || {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let frame: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(frame["method"], "session/info");
        assert_eq!(frame["params"]["sessionId"], "s");
        (
            frame["id"].as_u64().unwrap(),
            frame["params"]["includeModel"].as_bool().unwrap(),
        )
    };
    let touch = |sdk: &mut SdkSession, request_id, include_model| {
        sdk.control(Operation::SessionInfo {
            request_id,
            include_model,
        })
        .unwrap();
        sdk.controls
            .iter()
            .find_map(|(&id, pending)| match &pending.call {
                Control::InfoAfterTouch {
                    request_id: touched,
                    ..
                } if *touched == request_id => Some(id),
                _ => None,
            })
            .unwrap()
    };

    let first = touch(&mut sdk, 101, true);
    let second = touch(&mut sdk, 102, false);
    let failed = touch(&mut sdk, 103, true);
    sdk.translate(&json!({"id": second, "result": {}})).unwrap();
    let (second_bridge, model) = request();
    assert!(!model);
    sdk.translate(&json!({"id": first, "result": {}})).unwrap();
    let (first_bridge, model) = request();
    assert!(model);
    sdk.translate(&json!({"id": failed, "error": {"message": "touch failed"}}))
        .unwrap();
    sdk.bridge_frame(&json!({"id": first_bridge, "error": {"message": "bridge failed"}}))
        .unwrap();
    sdk.bridge_frame(&json!({"id": second_bridge, "result": {}}))
        .unwrap();
    sdk.bridge_frame(&json!({"id": second_bridge, "result": {}}))
        .unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::SessionInfo {
                request_id: 103,
                result: Err("touch failed".into())
            },
            Update::SessionInfo {
                request_id: 101,
                result: Err("bridge failed".into())
            },
            Update::SessionInfo {
                request_id: 102,
                result: Ok(Box::default())
            },
        ]
    );

    let retired_touch = touch(&mut sdk, 104, true);
    let sent = touch(&mut sdk, 105, true);
    sdk.translate(&json!({"id": sent, "result": {}})).unwrap();
    let (retired_bridge, _) = request();
    sdk.new_session().unwrap().unwrap();
    sdk.translate(&json!({"id": retired_touch, "result": {}}))
        .unwrap();
    sdk.bridge_frame(&json!({"id": retired_bridge, "error": {"message": "stale"}}))
        .unwrap();
    // The replacement attachment raises its own footer Work watch; it is
    // not a stale session-info call.
    sdk.bridge_calls
        .retain(|_, pending| !matches!(pending.call, BridgeCall::Work { .. }));
    assert!(sdk.controls.is_empty() && sdk.bridge_calls.is_empty() && sdk.pending.is_empty());
}

#[test]
fn session_info_keeps_usage_availability_and_two_capacity_sources() {
    let mut sdk = session();
    sdk.bridge_calls
        .insert(31, BridgeCall::SessionInfo { request_id: 101 }.into());
    sdk.bridge_frame(&json!({"id":31,"result":{
            "model":{"contextWindow":2000},
            "contextPressure":{"contextWindow":1000,"pressureTokens":50,"projectedTokens":70},
            "tokenUsage":{"uncachedInputTokens":0,"outputTokens":0,"cacheReadTokens":0,"cacheWriteTokens":0}
        }})).unwrap();
    let Some(Update::SessionInfo {
        request_id: 101,
        result: Ok(info),
    }) = sdk.pending.pop_front()
    else {
        panic!("missing info")
    };
    assert_eq!(info.usage, Some(SessionUsage::default()));
    assert_eq!(
        (info.context_window, info.model_window),
        (Some(1000), Some(2000))
    );
    assert_eq!((info.measured, info.projected), (Some(50), Some(70)));
    sdk.bridge_calls
        .insert(32, BridgeCall::SessionInfo { request_id: 102 }.into());
    sdk.bridge_frame(&json!({"id":32,"result":{"contextPressure":{"contextWindow":0}}}))
        .unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::SessionInfo {
            request_id: 102,
            result: Ok(Box::default())
        })
    );
}

#[test]
fn session_info_todos_distinguishes_missing_empty_and_populated_snapshots() {
    let mut sdk = session();
    let rows = json!([
        {"content": "Start", "status": "pending"},
        {"content": "Continue", "status": "in_progress"},
        {"content": "Finish", "status": "completed"}
    ]);
    let todos = vec![
        Todo {
            text: "Start".into(),
            status: TodoStatus::Pending,
        },
        Todo {
            text: "Continue".into(),
            status: TodoStatus::Active,
        },
        Todo {
            text: "Finish".into(),
            status: TodoStatus::Done,
        },
    ];
    for (result, expected) in [
        (json!({}), None),
        (json!({"todos": null}), Some(Vec::new())),
        (json!({"todos": []}), Some(Vec::new())),
        (json!({"todos": rows}), Some(todos.clone())),
        (json!({"todos": false}), None),
    ] {
        sdk.bridge_calls
            .insert(31, BridgeCall::SessionInfo { request_id: 101 }.into());
        sdk.bridge_frame(&json!({"id": 31, "result": result}))
            .unwrap();
        assert_eq!(
            sdk.pending.pop_front(),
            Some(Update::SessionInfo {
                request_id: 101,
                result: Ok(Box::new(SessionInfo {
                    todos: expected,
                    ..SessionInfo::default()
                })),
            })
        );
    }
    sdk.translate(&event(1, "todo/write", json!({"todos": rows})))
        .unwrap();
    sdk.translate(&event(2, "todo/write", json!({"todos": []})))
        .unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [Update::Todos(todos), Update::Todos(Vec::new())]
    );
}

#[test]
fn native_command_prompt_receipt_is_not_acknowledged_as_command() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.submit("/goal test", &[]).unwrap();
    let id = sdk.admission.as_ref().unwrap().id;
    assert!(sdk.admission_native);
    sdk.translate(&json!({"id": id, "result": {"kind": "prompt", "messageId": "m"}}))
        .unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::Rejected(
            "Harness treated the native command as a prompt; it may already have been delivered"
                .into()
        ))
    );
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::InterruptFailed(
            "Interrupt needs the Harness bridge, which is not connected.".into()
        ))
    );
    assert!(sdk.settlement.is_some());
    sdk.submit("/unknown hello", &[]).unwrap();
    assert!(!sdk.admission_native);
    let id = sdk.admission.as_ref().unwrap().id;
    sdk.translate(&json!({"id": id, "result": {"kind": "prompt", "messageId": "m2"}}))
        .unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Accepted));
}

#[test]
fn native_command_acknowledgements_require_a_settled_execution() {
    let mut sdk = session();
    sdk.translate(
        &json!({"id": 7, "result": {"kind": "command", "execution": {
            "commandId": "c1", "result": {"kind": "success"}
        }}}),
    )
    .unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::Accepted,
            Update::CommandDone {
                text: String::new(),
                error: false
            },
        ]
    );
    assert!(sdk.settlement.is_some(), "commands may start session work");

    observe_sdk_request(&sdk, "session/wait");
    sdk.settlement = None;
    sdk.admission = Some(pending(8));
    sdk.translate(
        &json!({"id": 8, "result": {"kind": "command", "execution": {
            "commandId": "c2", "result": {"kind": "unknown"}
        }}}),
    )
    .unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::Rejected(
            "Harness sent an invalid command acknowledgement; the command may already have run"
                .into()
        ))
    );
    assert!(
        sdk.settlement.is_some(),
        "malformed command responses still require a wait"
    );
}

#[test]
fn command_results_and_errors() {
    let mut sdk = session();
    sdk.translate(
        &json!({"id": 7, "result": {"kind": "command", "execution": {
            "commandId": "x", "result": {"kind": "error", "text": "unknown preset"}}}}),
    )
    .unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::Accepted,
            Update::CommandDone {
                text: "unknown preset".into(),
                error: true
            }
        ]
    );
    sdk.admission = Some(pending(8));
    sdk.translate(
        &json!({"id": 8, "error": {"code": -32603, "message": "SDK server is not initialized"}}),
    )
    .unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::Rejected("SDK server is not initialized".into()))
    );
    sdk.translate(&event(
        1,
        "turn/end",
        json!({"reason": {"kind": "error",
            "error": {"message": "rate limited"}}}),
    ))
    .unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::TurnEnded {
            problem: Some("Turn failed: rate limited".into())
        })
    );
}

/// Names one pending call kind, so tests can assert which calls remain.
fn pending_kinds(sdk: &SdkSession) -> Vec<&'static str> {
    let mut kinds: Vec<_> = sdk
        .bridge_calls
        .values()
        .map(|pending| match pending.call {
            BridgeCall::Interrupt => "interrupt",
            BridgeCall::SelectModel(_) => "model",
            BridgeCall::History => "history",
            BridgeCall::Review(_) => "review",
            BridgeCall::Providers { .. } => "providers",
            BridgeCall::Models => "models",
            BridgeCall::Action => "action",
            BridgeCall::Auth { .. } => "auth",
            BridgeCall::SessionInfo { .. } => "info",
            BridgeCall::RouteRead { .. } => "route",
            BridgeCall::ResumeRoute { .. } => "resume-route",
            BridgeCall::RestoreModel { .. } => "restore-model",
            BridgeCall::Permissions { .. } => "permissions",
            BridgeCall::ApplyPermission => "apply-permission",
            BridgeCall::Sessions { .. } => "sessions",
            BridgeCall::SessionTitles { .. } => "session-titles",
            BridgeCall::Skills => "skills",
            BridgeCall::CompleteSkills => "complete-skills",
            BridgeCall::CompleteFiles(_) => "complete-files",
            BridgeCall::RecallQueue => "recall-queue",
            BridgeCall::Attach => "attach",
            BridgeCall::Steer => "steer",
            BridgeCall::CancelCompaction => "cancel-compaction",
            BridgeCall::ClearQueue => "clear-queue",
            BridgeCall::Command => "command",
            BridgeCall::StopCommand => "stop-command",
            BridgeCall::Shell { .. } => "shell",
            BridgeCall::StopShell => "stop-shell",
            BridgeCall::Work { .. } => "work",
            BridgeCall::Custom { .. } => "custom",
            BridgeCall::Settings { .. } => "settings",
        })
        .collect();
    kinds.sort_unstable();
    kinds
}

/// Closes the mock bridge's socket itself. Dropping the fd is not enough
/// while a concurrent test's fork may still hold a copy of it.
fn hang_up(peer: BufReader<std::os::unix::net::UnixStream>) {
    peer.get_ref().shutdown(std::net::Shutdown::Both).unwrap();
}

/// Bridge calls that each fail differently, sent through `control`.
fn mixed_bridge_calls(sdk: &mut SdkSession) {
    for operation in [
        Operation::Models,
        Operation::Sessions,
        Operation::SetKey {
            provider: "acme".into(),
            key: Secret::new("secret".into()),
            shared_with: vec![],
        },
        Operation::Turns {
            request_id: 4,
            before_turn: None,
        },
        Operation::Answer {
            attempt: 5,
            prompt: 6,
            value: "code".into(),
        },
    ] {
        sdk.control(operation)
            .expect("an optional bridge failure must not end the TUI");
    }
    sdk.interrupt()
        .expect("an optional bridge failure must not end the TUI");
}

/// Polls until `done` holds for everything collected so far.
fn poll_until(sdk: &mut SdkSession, what: &str, done: impl Fn(&[Update]) -> bool) -> Vec<Update> {
    // A hang guard, not a performance threshold.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut updates: Vec<Update> = sdk.pending.drain(..).collect();
    while !done(&updates) {
        assert!(Instant::now() < deadline, "{what}: {updates:?}");
        updates.extend(drain_poll(sdk));
        thread::sleep(Duration::from_millis(1));
    }
    updates.extend(drain_poll(sdk));
    updates
}

fn count(updates: &[Update], found: impl Fn(&Update) -> bool) -> usize {
    updates.iter().filter(|update| found(update)).count()
}

/// Blocks the writer mid-frame for good while the plugin reads nothing:
/// with a 4 KiB send buffer a 64 KiB frame can never be written in full.
/// Later requests queue behind it, with room for small ones. The handle
/// keeps the blocking frame from being withdrawn.
fn stall_writer(sdk: &mut SdkSession) -> SendHandle {
    let bridge = sdk.bridge.as_mut().unwrap();
    bridge.shrink_send_buffer();
    let (_, handle) = bridge
        .request("test/fill", json!({"pad": "x".repeat(64 * 1024)}), None)
        .unwrap();
    handle
}

/// A stalled writer behind which the queue is full by frame count.
fn saturate(sdk: &mut SdkSession) -> Vec<SendHandle> {
    let mut handles = vec![stall_writer(sdk)];
    let bridge = sdk.bridge.as_mut().unwrap();
    loop {
        assert!(handles.len() < 1_000, "the queue never filled");
        match bridge.request("test/fill", json!({}), None) {
            Ok((_, handle)) => handles.push(handle),
            Err(Refused::Busy) => return handles,
            Err(refused) => panic!("{refused}"),
        }
    }
}

/// Reads frames the plugin received, in order, until one with `method`.
fn read_until(peer: &mut BufReader<std::os::unix::net::UnixStream>, method: &str) -> Vec<Value> {
    let mut frames = Vec::new();
    loop {
        let mut line = String::new();
        assert!(
            peer.read_line(&mut line).unwrap() > 0,
            "no {method} before EOF"
        );
        let frame: Value = serde_json::from_str(&line).unwrap();
        let done = frame["method"] == method;
        frames.push(frame);
        if done {
            return frames;
        }
    }
}

fn methods(frames: &[Value]) -> Vec<&str> {
    frames
        .iter()
        .filter_map(|frame| frame["method"].as_str())
        .filter(|method| *method != "test/fill")
        .collect()
}

/// Queuing a request never blocks the event loop, however long
/// the plugin has stopped reading. Written inline, the first frame larger
/// than the socket buffer (8 KiB on macOS) blocked `bridge_call` here.
#[test]
fn bridge_calls_never_block_when_the_plugin_stops_reading() {
    let (done, finished) = std::sync::mpsc::channel();
    let worker = thread::spawn(move || {
        let mut sdk = session();
        sdk.admission = None;
        let peer = mock_provider_bridge(&mut sdk);
        sdk.pending.clear();
        // A 64 KiB steer at a time, far past any
        // socket buffer, then the queue's own bounds take over.
        for _ in 0..100 {
            sdk.control(Operation::Steer {
                text: "x".repeat(crate::composer::LIMIT),
            })
            .unwrap();
            sdk.interrupt().unwrap();
        }
        done.send(()).unwrap();
        (sdk, peer)
    });
    finished
        .recv_timeout(Duration::from_secs(10))
        .expect("a bridge write blocked the event loop");
    let (mut sdk, _peer) = worker.join().unwrap();
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    assert!(
            updates.iter().any(|update| matches!(update,
                Update::InterruptFailed(message) if message.starts_with("Interrupt not sent: The Harness bridge is not accepting requests"))),
            "a full queue refuses later calls unsent: {updates:?}"
        );
    assert!(
        sdk.bridge.is_some(),
        "a stall alone does not retire the bridge"
    );
}

/// A failed write retires the bridge. The call being written
/// is uncertain, calls already written end as disconnected, all exactly
/// once and before the single `Bridge(false)`, and a later call is
/// refused as never sent.
#[test]
fn bridge_write_failure_retires_the_bridge_once() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.control(Operation::Models).unwrap();
    sdk.control(Operation::Turns {
        request_id: 4,
        before_turn: None,
    })
    .unwrap();
    read_until(&mut peer, "session/turns");
    sdk.bridge.as_ref().unwrap().break_writes();
    sdk.control(Operation::SetKey {
        provider: "acme".into(),
        key: Secret::new("secret".into()),
        shared_with: vec![],
    })
    .unwrap();
    let updates = poll_until(&mut sdk, "write failure", |updates| {
        updates.contains(&Update::Bridge(false))
    });
    sdk.interrupt().unwrap();
    let updates: Vec<_> = updates.into_iter().chain(sdk.pending.drain(..)).collect();
    drop(peer);

    let position = |label: &str, found: &dyn Fn(&Update) -> bool| {
        let matches: Vec<_> = updates
            .iter()
            .enumerate()
            .filter(|(_, update)| found(update))
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            matches.len(),
            1,
            "{label} settles exactly once: {updates:?}"
        );
        matches[0]
    };
    let failed = "The Harness bridge connection failed";
    let action = position("the failed write", &|update| {
        matches!(update, Update::Failed(message)
                if message.starts_with(failed) && message.contains("may not have been applied"))
    });
    let models = position(
        "models",
        &|update| matches!(update, Update::Models(Catalog::Failed(message)) if message == failed),
    );
    let turns = position("turns", &|update| {
        matches!(update, Update::Turns { request_id: 4, result: Err(message), .. }
                if message == failed)
    });
    let watch = position("work watch", &|update| {
        matches!(update, Update::Work(work::WorkEvent::Failed(_)))
    });
    let lost = position("bridge loss", &|update| *update == Update::Bridge(false));
    let interrupt = position("interrupt", &|update| {
        matches!(update, Update::InterruptFailed(message)
                if message == "Interrupt needs the Harness bridge, which is not connected.")
    });
    assert!(action < lost && models < lost && turns < lost && watch < lost);
    assert!(lost < interrupt, "a later call is refused, never written");
    assert!(sdk.bridge.is_none() && sdk.work_watch.is_none());
    assert!(sdk.bridge_calls.is_empty(), "{:?}", pending_kinds(&sdk));
    assert_eq!(sdk.deadline(), None);
}

/// An oversized line from the plugin is reported as a protocol
/// violation and retires the bridge once through the same path as a lost
/// connection: calls already written settle exactly once, the plugin sees
/// the socket close, and a later call is refused unsent.
#[test]
fn an_oversized_bridge_line_retires_the_bridge_once() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.control(Operation::Models).unwrap();
    read_until(&mut peer, "models/list");
    peer.get_mut()
        .write_all(&vec![b'x'; crate::bridge::MAX_LINE + 1])
        .unwrap();
    let updates = poll_until(&mut sdk, "protocol violation", |updates| {
        updates.contains(&Update::Bridge(false))
    });
    sdk.interrupt().unwrap();
    let updates: Vec<_> = updates.into_iter().chain(sdk.pending.drain(..)).collect();
    let violation = "The Harness bridge sent a frame larger than its protocol allows";
    assert_eq!(
        count(
            &updates,
            |update| matches!(update, Update::Failed(message) if message == violation)
        ),
        1,
        "{updates:?}"
    );
    assert_eq!(
        count(
            &updates,
            |update| matches!(update, Update::Models(Catalog::Failed(message)) if message == violation)
        ),
        1,
        "{updates:?}"
    );
    assert_eq!(
        count(&updates, |update| *update == Update::Bridge(false)),
        1
    );
    assert!(
        updates
            .iter()
            .any(|update| matches!(update, Update::InterruptFailed(message)
            if message == "Interrupt needs the Harness bridge, which is not connected."))
    );
    let mut rest = Vec::new();
    assert!(
        std::io::Read::read_to_end(&mut peer, &mut rest).is_ok(),
        "the plugin sees the socket close"
    );
    assert!(sdk.bridge.is_none() && sdk.bridge_calls.is_empty());
    assert_eq!(sdk.deadline(), None);
}

/// A write failing just as the plugin hangs up, with the reader's
/// `Closed` and the writer's failure both published, is one loss.
#[test]
fn reader_and_writer_failures_together_are_one_loss() {
    let mut sdk = session();
    sdk.admission = None;
    let peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    let _fill = stall_writer(&mut sdk);
    sdk.control(Operation::Models).unwrap();
    // The writer is blocked mid-frame: closing the plugin fails its write
    // and ends the reader at the same time.
    drop(peer);
    let updates = poll_until(&mut sdk, "bridge loss", |updates| {
        updates.contains(&Update::Bridge(false))
    });
    assert_eq!(
        count(&updates, |update| *update == Update::Bridge(false)),
        1
    );
    assert_eq!(
        count(
            &updates,
            |update| matches!(update, Update::Models(Catalog::Failed(message))
                if message.ends_with("before the request was sent"))
        ),
        1,
        "the queued read was never begun: {updates:?}"
    );
    assert!(sdk.bridge_calls.is_empty(), "{:?}", pending_kinds(&sdk));
}

/// Retirement withdraws queued calls unsent, so a queued mutation
/// is reported as not applied, while a call already written stays
/// uncertain.
#[test]
fn retirement_separates_unsent_from_possibly_sent_calls() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.interrupt().unwrap();
    read_until(&mut peer, "session/interrupt");
    let _fill = stall_writer(&mut sdk);
    sdk.control(Operation::SetKey {
        provider: "acme".into(),
        key: Secret::new("secret".into()),
        shared_with: vec![],
    })
    .unwrap();
    assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);
    // Close, not half-close: macOS discards data written to a peer that
    // only shut down reading, letting the writer claim the queued call.
    drop(peer);
    let updates = poll_until(&mut sdk, "bridge loss", |updates| {
        updates.contains(&Update::Bridge(false))
    });
    assert_eq!(
        count(
            &updates,
            |update| matches!(update, Update::InterruptFailed(message)
                if message.starts_with("Interrupt not confirmed")
                    && message.ends_with("It may already have been applied."))
        ),
        1,
        "a written interrupt stays uncertain: {updates:?}"
    );
    assert_eq!(
        count(&updates, |update| matches!(update, Update::Failed(message)
                if message.ends_with("before the request was sent"))),
        1,
        "a queued mutation is reported unsent, not uncertain: {updates:?}"
    );
    assert!(
        !updates.iter().any(|update| matches!(update,
                Update::Failed(message) if message.contains("may not have been applied"))),
        "{updates:?}"
    );
}

/// A frame cut short by the plugin closing is uncertain, and the
/// calls queued behind it are not sent.
#[test]
fn partial_frame_is_uncertain_and_calls_behind_it_are_unsent() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    read_until(&mut peer, "work/watch");
    sdk.pending.clear();
    // Larger than the (shrunk) send buffer: the frame is cut short.
    sdk.bridge.as_ref().unwrap().shrink_send_buffer();
    sdk.control(Operation::SetKey {
        provider: "acme".into(),
        key: Secret::new("k".repeat(64 * 1024)),
        shared_with: vec![],
    })
    .unwrap();
    sdk.interrupt().unwrap();
    let mut head = [0; 1024];
    std::io::Read::read_exact(peer.get_mut(), &mut head).unwrap();
    drop(peer);
    let updates = poll_until(&mut sdk, "bridge loss", |updates| {
        updates.contains(&Update::Bridge(false))
    });
    assert_eq!(
        count(&updates, |update| matches!(update, Update::Failed(message)
                if message.contains("may not have been applied"))),
        1,
        "{updates:?}"
    );
    assert_eq!(
        count(
            &updates,
            |update| matches!(update, Update::InterruptFailed(message)
                if message.starts_with("Interrupt not sent:"))
        ),
        1,
        "{updates:?}"
    );
}

/// A call that expires while still queued is withdrawn and
/// reported as not sent; the plugin never receives it.
#[test]
fn expired_queued_call_is_never_written() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    let _fill = stall_writer(&mut sdk); // keep the blocked frame
    sdk.interrupt().unwrap();
    let (&id, _) = sdk
        .bridge_calls
        .iter()
        .find(|(_, pending)| matches!(pending.call, BridgeCall::Interrupt))
        .expect("the interrupt was queued");
    sdk.bridge_calls.get_mut(&id).unwrap().deadline = Some(Instant::now());
    let updates = drain_poll(&mut sdk);
    assert_eq!(
        updates,
        [Update::InterruptFailed(
            "Interrupt not sent: Timed out before the Harness bridge accepted the request.".into()
        )]
    );
    sdk.control(Operation::Models).unwrap();
    let frames = read_until(&mut peer, "models/list");
    assert!(
        !frames.iter().any(|frame| frame["id"] == id),
        "{:?}",
        methods(&frames)
    );
}

/// After a session change, queued calls of the old session are
/// withdrawn before they begin, while profile-wide calls still go out.
#[test]
fn session_change_withdraws_queued_session_calls() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    let _fill = stall_writer(&mut sdk);
    sdk.control(Operation::Steer {
        text: "old session".into(),
    })
    .unwrap();
    sdk.interrupt().unwrap();
    sdk.control(Operation::SetKey {
        provider: "acme".into(),
        key: Secret::new("secret".into()),
        shared_with: vec![],
    })
    .unwrap();
    assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);
    let old = sdk.session.clone();
    let new = sdk.new_session().unwrap().unwrap();
    assert_ne!(old, new);
    let frames = read_until(&mut peer, "providers/set-key");
    let seen = methods(&frames);
    assert!(
        !seen.contains(&"session/steer") && !seen.contains(&"session/interrupt"),
        "old-session calls began after the change: {seen:?}"
    );
    assert!(
        !frames
            .iter()
            .any(|frame| frame["params"]["sessionId"] == old.as_str()
                && frame["method"] != "work/watch"),
        "{seen:?}"
    );
}

/// The session boundary in `attach` comes first. Even when the
/// switch then fails part-way (a ticket's cancellation cannot be written
/// to Harness), the old session's queued calls are already withdrawn and
/// never begin, while profile-wide calls still go out.
#[test]
fn session_boundary_precedes_every_other_step_of_a_switch() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    let _fill = stall_writer(&mut sdk);
    sdk.interrupt().unwrap();
    sdk.control(Operation::Models).unwrap();
    sdk.tickets.insert(
        1,
        Ticket {
            id: json!(9),
            kind: TicketKind::Question("s".into()),
        },
    );
    sdk.sdk.writer.force();
    assert!(
        sdk.new_session().is_err(),
        "the ticket reply cannot be written"
    );
    assert!(
        !sdk.bridge_calls
            .values()
            .any(|pending| pending.call.session_scoped()),
        "{:?}",
        pending_kinds(&sdk)
    );
    let frames = read_until(&mut peer, "models/list");
    assert!(
        !methods(&frames).contains(&"session/interrupt"),
        "{:?}",
        methods(&frames)
    );
}

/// Closing the SDK withdraws the session's queued bridge calls
/// before `Disconnected`, reports them as not sent, and none is written
/// afterwards; a profile-wide call is unaffected.
#[test]
fn sdk_close_withdraws_queued_session_calls_before_reporting() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    let _fill = stall_writer(&mut sdk);
    sdk.control(Operation::Steer {
        text: "queued steer".into(),
    })
    .unwrap();
    sdk.interrupt().unwrap();
    sdk.control(Operation::ApplyPermission(
        crate::transport::PermissionSelection {
            revision: "r1".into(),
            value: "read-only".into(),
            sandbox: "read-only".into(),
            approval: "never".into(),
        },
    ))
    .unwrap();
    sdk.control(Operation::SetKey {
        provider: "acme".into(),
        key: Secret::new("secret".into()),
        shared_with: vec![],
    })
    .unwrap();
    assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);
    sdk.close(io::Error::other("gone"));
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    let unsent = "Harness disconnected before the request was sent";
    assert!(
        matches!(updates.as_slice(), [
                Update::Rejected(steer),
                Update::InterruptFailed(interrupt),
                Update::PermissionRejected(permission),
                Update::Disconnected(_),
            ] if steer == unsent
                && interrupt == &format!("Interrupt not sent: {unsent}.")
                && permission == unsent),
        "{updates:?}"
    );
    // Left pending: the profile-wide call, and the Work watch written at
    // the handshake, before the stall (begun, so it settles as before).
    assert_eq!(pending_kinds(&sdk), ["action", "work"]);
    let frames = read_until(&mut peer, "providers/set-key");
    let seen = methods(&frames);
    assert!(
        !seen.iter().any(|method| matches!(
            *method,
            "session/steer" | "session/interrupt" | "permissions/apply"
        )),
        "{seen:?}"
    );
}

/// A provider read superseded while queued never goes out.
#[test]
fn superseded_queued_provider_read_is_never_written() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    let _fill = stall_writer(&mut sdk);
    sdk.control(Operation::Providers { request_id: 1 }).unwrap();
    sdk.control(Operation::Providers { request_id: 2 }).unwrap();
    sdk.control(Operation::Models).unwrap();
    let frames = read_until(&mut peer, "models/list");
    assert_eq!(
        methods(&frames)
            .iter()
            .filter(|method| **method == "providers/list")
            .count(),
        1,
        "{:?}",
        methods(&frames)
    );
}

/// With the queue full, every caller is refused before anything is
/// sent and is left with nothing pending: history releases its held
/// events, the Work watch stays unrecorded so it is asked again, and
/// interrupt, permission and steer report a definite non-delivery.
#[test]
fn full_queue_refuses_each_path_cleanly() {
    let mut sdk = session();
    sdk.admission = None;
    let _peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    let _fill = saturate(&mut sdk);
    let calls = sdk.bridge_calls.len();

    sdk.history = Some(History {
        deadline: Instant::now() + REPLAY_TIMEOUT,
        request: None,
        held: vec![event(1, "session/title", json!({"title": "held"}))["params"]["event"].clone()],
    });
    sdk.request_history();
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    assert!(sdk.history.is_none());
    let [Update::Failed(warning), Update::Title(title), Update::Ready] = updates.as_slice() else {
        panic!("{updates:?}");
    };
    assert!(warning.contains("not accepting requests"), "{warning}");
    assert_eq!(title, "held");

    sdk.control(Operation::Work(work::WorkCall::Watch { active: true }))
        .unwrap();
    assert!(sdk.work_watch.is_none(), "a refused watch is not recorded");
    assert!(
        matches!(sdk.pending.drain(..).collect::<Vec<_>>().as_slice(),
            [Update::Work(work::WorkEvent::Failed(message))] if message.contains("not accepting requests"))
    );

    sdk.interrupt().unwrap();
    sdk.control(Operation::ApplyPermission(
        crate::transport::PermissionSelection {
            revision: "r1".into(),
            value: "read-only".into(),
            sandbox: "read-only".into(),
            approval: "never".into(),
        },
    ))
    .unwrap();
    sdk.control(Operation::Steer {
        text: "steer".into(),
    })
    .unwrap();
    let updates: Vec<_> = sdk.pending.drain(..).collect();
    assert!(
        matches!(updates.as_slice(), [
            Update::InterruptFailed(interrupt),
            Update::PermissionRejected(permission),
            Update::Rejected(steer),
        ] if interrupt.starts_with("Interrupt not sent:")
            && [permission, steer].iter().all(|message| message.contains("not accepting requests"))),
        "{updates:?}"
    );
    assert_eq!(
        sdk.bridge_calls.len(),
        calls,
        "nothing refused is left pending"
    );
    assert!(sdk.bridge.is_some());
}

/// A failed history write retires the bridge and still releases
/// the live events held behind it, in order and exactly once.
#[test]
fn failed_history_write_retires_and_releases_held_events() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    read_until(&mut peer, "work/watch");
    sdk.pending.clear();
    sdk.bridge.as_ref().unwrap().break_writes();
    let held = |seq, title: &str| {
        event(seq, "session/title", json!({"title": title}))["params"]["event"].clone()
    };
    sdk.history = Some(History {
        deadline: Instant::now() + REPLAY_TIMEOUT,
        request: None,
        held: vec![held(1, "held-1"), held(2, "held-2")],
    });
    sdk.request_history();
    assert!(sdk.pending.is_empty(), "queued, not yet failed");
    let mut updates = poll_until(&mut sdk, "history release", |updates| {
        updates.contains(&Update::Ready)
    });
    // Nothing is released a second time later, by polling or expiry.
    updates.extend(drain_poll(&mut sdk));
    drop(peer);
    assert!(sdk.bridge.is_none() && sdk.history.is_none());
    assert!(sdk.bridge_calls.is_empty(), "{:?}", pending_kinds(&sdk));
    assert_eq!(sdk.deadline(), None);
    assert_eq!(sdk.last_seq, Some(2));
    let [
        Update::Work(work::WorkEvent::Failed(_)),
        Update::Bridge(false),
        Update::Failed(warning),
        Update::Title(first),
        Update::Title(second),
        Update::Ready,
    ] = updates.as_slice()
    else {
        panic!("{updates:?}");
    };
    assert_eq!(
        warning,
        "Earlier messages are unavailable: the Harness bridge connection failed."
    );
    assert_eq!((first.as_str(), second.as_str()), ("held-1", "held-2"));
}

/// A Work watch whose write fails leaves no watch recorded, so a
/// later bridge-backed open cannot think it is live.
#[test]
fn failed_work_watch_write_retires_without_stale_watch() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    read_until(&mut peer, "work/watch");
    sdk.pending.clear();
    sdk.bridge.as_ref().unwrap().break_writes();
    sdk.control(Operation::Work(work::WorkCall::Watch { active: true }))
        .unwrap();
    assert!(sdk.work_watch.is_some(), "queued");
    let updates = poll_until(&mut sdk, "bridge loss", |updates| {
        updates.contains(&Update::Bridge(false))
    });
    drop(peer);
    assert!(sdk.bridge.is_none() && sdk.work_watch.is_none());
    assert!(sdk.bridge_calls.is_empty(), "{:?}", pending_kinds(&sdk));
    assert_eq!(
        count(&updates, |update| *update == Update::Bridge(false)),
        1
    );
}

/// A rejected Work watch clears the recorded watch so the next open
/// sends a fresh `work/watch` instead of assuming the failed one is live.
#[test]
fn failed_work_watch_error_reply_clears_watch_for_a_fresh_request() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    let frames = read_until(&mut peer, "work/watch");
    let first = frames.last().expect("initial work watch").clone();
    assert_eq!(
        first["params"],
        json!({"sessionId": "s", "active": false}),
        "{first}"
    );
    assert_eq!(sdk.work_watch, Some(("s".into(), false)));
    sdk.pending.clear();

    send_bridge_frame(
        &mut peer,
        json!({"id": first["id"], "error": {"message": "watch rejected"}}),
    );
    let update = wait_for_update(&mut sdk);
    assert!(
        matches!(&update, Update::Work(work::WorkEvent::Failed(message))
                if message == "Work bridge unavailable: watch rejected"),
        "{update:?}"
    );
    assert!(sdk.work_watch.is_none(), "a failed watch must be retryable");

    sdk.control(Operation::Work(work::WorkCall::Watch { active: true }))
        .unwrap();
    let frames = read_until(&mut peer, "work/watch");
    let second = frames.last().expect("fresh work watch").clone();
    assert_ne!(second["id"], first["id"]);
    assert_eq!(
        second["params"],
        json!({"sessionId": "s", "active": true}),
        "{second}"
    );
    assert_eq!(sdk.work_watch, Some(("s".into(), true)));
    assert_eq!(work_call_count(&sdk), 1);
}

/// Dropping the session while the writer is blocked never waits
/// for it, and the plugin still sees the connection close.
#[test]
fn dropping_a_session_with_a_stalled_writer_closes_the_connection() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    // Held until after the drop: withdrawing the blocking frame before the
    // writer claims it would let the interrupt through, correctly.
    let _fill = stall_writer(&mut sdk);
    sdk.interrupt().unwrap();
    drop(sdk);
    loop {
        let mut line = String::new();
        match peer.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => assert!(
                !line.contains("session/interrupt"),
                "a withdrawn call was sent"
            ),
            Err(error) => panic!("the plugin never saw the socket close: {error}"),
        }
    }
}

/// Retiring a bridge closes the socket for the plugin too, whether
/// it was rejected or the session is dropped; dropping our handle alone
/// would leave the reader's clone holding the connection open.
#[test]
fn retirement_and_drop_close_the_plugin_connection() {
    let eof = |peer: &mut BufReader<std::os::unix::net::UnixStream>| loop {
        let mut line = String::new();
        match peer.read_line(&mut line) {
            Ok(0) => return,
            Ok(_) => continue, // e.g. the work watch raised on readiness
            Err(error) => panic!("the plugin never saw the socket close: {error}"),
        }
    };

    let mut sdk = session();
    let mut peer = mock_unready_bridge(&mut sdk);
    peer.get_ref()
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    send_bridge_frame(
        &mut peer,
        json!({"method": "bridge/ready", "params": {"version": 1}}),
    );
    wait_for_update(&mut sdk);
    drain_poll(&mut sdk);
    assert!(sdk.bridge.is_none());
    eof(&mut peer);

    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    drop(sdk);
    eof(&mut peer);
}

/// A lost bridge fails every pending call, not only some kinds.
#[test]
fn bridge_disconnect_fails_every_pending_call() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    mixed_bridge_calls(&mut sdk);
    assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);
    // Every call was written (the interrupt is last): each is uncertain.
    read_until(&mut peer, "session/interrupt");
    hang_up(peer);
    let updates = {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut updates = Vec::new();
        while !updates.contains(&Update::Bridge(false)) {
            assert!(Instant::now() < deadline, "bridge loss was not observed");
            updates.extend(drain_poll(&mut sdk));
            thread::sleep(Duration::from_millis(1));
        }
        updates.extend(drain_poll(&mut sdk));
        updates
    };
    assert!(sdk.bridge_calls.is_empty(), "{:?}", pending_kinds(&sdk));
    for (label, failed) in [
        (
            "models",
            updates
                .iter()
                .any(|update| matches!(update, Update::Models(Catalog::Failed(_)))),
        ),
        (
            "sessions",
            updates
                .iter()
                .any(|update| matches!(update, Update::Sessions(Err(_)))),
        ),
        (
            "action",
            updates.iter().any(|update| {
                matches!(update,
                    Update::Failed(message) if message.contains("may not have been applied"))
            }),
        ),
        (
            "interrupt",
            updates.iter().any(|update| {
                matches!(update,
                    Update::InterruptFailed(message) if message.starts_with("Interrupt not confirmed")
                    && message.ends_with("It may already have been applied."))
            }),
        ),
        (
            "review",
            updates.iter().any(|update| {
                matches!(
                    update,
                    Update::Turns {
                        request_id: 4,
                        result: Err(_),
                        ..
                    }
                )
            }),
        ),
    ] {
        assert!(failed, "{label} was dropped silently: {updates:?}");
    }
    // A sign-in's outcome is unknown after a lost bridge; the frontend
    // says so for the whole attempt when it sees `Bridge(false)`, rather
    // than reporting the attempt as failed.
    assert!(
        !updates.iter().any(|update| matches!(
            update,
            Update::SignInControlFailed { .. } | Update::SignInDone { .. }
        )),
        "{updates:?}"
    );
    assert_eq!(updates.last(), Some(&Update::Bridge(false)));
}

/// Sends `sessions/list`, answers with an empty catalog, and returns the
/// wire request so tests can inspect its params and completion.
fn complete_session_listing(
    sdk: &mut SdkSession,
    peer: &mut BufReader<std::os::unix::net::UnixStream>,
) -> Value {
    sdk.control(Operation::Sessions).unwrap();
    let request = next_bridge_request(peer);
    assert_eq!(request["method"], "sessions/list");
    send_bridge_frame(
        peer,
        json!({"id": request["id"], "result": {
            "sessions": [], "rootTotal": 0, "delegatedTotal": 0
        }}),
    );
    // Attaching many sessions can fill the mock socket, so an unrelated work
    // watch may report its failure before the listing.
    let listed = loop {
        match wait_for_update(sdk) {
            Update::Work(_) => {}
            update => break update,
        }
    };
    assert!(matches!(listed, Update::Sessions(Ok(_))), "{listed:?}");
    request
}

#[test]
fn session_titles_request_decodes_rows_and_rejects_malformed_replies() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.control(Operation::SessionTitles {
        request_id: 9,
        ids: vec!["a".into(), "b".into()],
    })
    .unwrap();
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "sessions/titles");
    assert_eq!(request["params"], json!({"ids": ["a", "b"]}));
    sdk.bridge_frame(&json!({"id": request["id"], "result": {"sessions": [
        {"id": "a", "title": "Named"},
        {"id": "b", "titleUnavailable": true},
    ]}}))
    .unwrap();
    assert_eq!(
        drain_poll(&mut sdk),
        [Update::SessionTitles {
            request_id: 9,
            result: Ok(vec![
                SessionTitle {
                    id: "a".into(),
                    title: Some("Named".into()),
                    unavailable: false,
                },
                SessionTitle {
                    id: "b".into(),
                    title: None,
                    unavailable: true,
                },
            ]),
        }]
    );

    sdk.control(Operation::SessionTitles {
        request_id: 10,
        ids: vec!["c".into()],
    })
    .unwrap();
    let request = next_bridge_request(&mut peer);
    sdk.bridge_frame(&json!({"id": request["id"], "result": {"bad": true}}))
        .unwrap();
    assert_eq!(
        drain_poll(&mut sdk),
        [Update::SessionTitles {
            request_id: 10,
            result: Err("Harness sent an unreadable session titles reply".into()),
        }]
    );
}

#[test]
fn session_titles_end_at_their_deadline_or_an_attachment_change() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.control(Operation::SessionTitles {
        request_id: 1,
        ids: vec!["a".into()],
    })
    .unwrap();
    assert!(
        sdk.deadline().is_some(),
        "a pending title read has its own deadline"
    );
    // A lost title reply fails at its deadline with the request id intact.
    let request = next_bridge_request(&mut peer);
    let id = request["id"].as_u64().unwrap();
    sdk.bridge_calls.get_mut(&id).unwrap().deadline = Some(Instant::now());
    assert_eq!(
        drain_poll(&mut sdk),
        [Update::SessionTitles {
            request_id: 1,
            result: Err("Timed out waiting for session titles.".into()),
        }]
    );

    // An attachment change drops the batch and ignores its late reply.
    sdk.control(Operation::SessionTitles {
        request_id: 2,
        ids: vec!["b".into()],
    })
    .unwrap();
    let id = next_bridge_request(&mut peer)["id"].clone();
    sdk.attach("other".into(), false).unwrap();
    assert!(!pending_kinds(&sdk).contains(&"session-titles"));
    sdk.bridge_frame(&json!({"id": id, "result": {"sessions": [{"id": "b", "title": "Late"}]}}))
        .unwrap();
    assert!(
        !drain_poll(&mut sdk)
            .iter()
            .any(|update| matches!(update, Update::SessionTitles { .. }))
    );
}

#[test]
fn session_listing_sends_latest_attachment_open_times_across_a_b_a() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.attach("a".into(), false).unwrap();
    let first = complete_session_listing(&mut sdk, &mut peer);
    let a1 = first["params"]["opened"]["a"].as_u64().unwrap();
    sdk.attach("b".into(), false).unwrap();
    let second = complete_session_listing(&mut sdk, &mut peer);
    let b1 = second["params"]["opened"]["b"].as_u64().unwrap();
    assert!(b1 > a1, "{second}");
    assert_eq!(second["params"]["opened"]["a"].as_u64(), Some(a1));
    sdk.attach("a".into(), false).unwrap();
    let third = complete_session_listing(&mut sdk, &mut peer);
    let a2 = third["params"]["opened"]["a"].as_u64().unwrap();
    assert!(a2 > b1, "{third}");
    assert_eq!(third["params"]["opened"]["b"].as_u64(), Some(b1));
}

#[test]
fn session_listing_evicts_oldest_open_timestamps_past_the_retention_limit() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    for index in 0..=OPENED_SESSION_LIMIT {
        sdk.attach(format!("s-{index}"), false).unwrap();
    }
    let listed = complete_session_listing(&mut sdk, &mut peer);
    let opened = listed["params"]["opened"].as_object().unwrap();
    assert_eq!(opened.len(), OPENED_SESSION_LIMIT);
    assert!(!opened.contains_key("s-0"), "oldest open was not evicted");
    assert!(opened.contains_key("s-1"));
    assert!(opened.contains_key(&format!("s-{OPENED_SESSION_LIMIT}")));
    // Reopening the evicted id retains it again and evicts the next oldest.
    sdk.attach("s-0".into(), false).unwrap();
    let reopened = complete_session_listing(&mut sdk, &mut peer);
    let reopened = reopened["params"]["opened"].as_object().unwrap();
    assert_eq!(reopened.len(), OPENED_SESSION_LIMIT);
    assert!(reopened.contains_key("s-0"));
    assert!(!reopened.contains_key("s-1"));
}

/// A lost `sessions/list` reply fails visibly at its deadline, and
/// the next `/sessions` sends a fresh request instead of being absorbed by
/// the obsolete one.
#[test]
fn lost_session_list_reply_times_out_and_allows_a_retry() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    let next_request = |peer: &mut BufReader<std::os::unix::net::UnixStream>| loop {
        let mut line = String::new();
        peer.read_line(&mut line).unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        if request["method"] != "work/watch" {
            return request;
        }
    };
    sdk.control(Operation::Sessions).unwrap();
    let lost = next_request(&mut peer);
    assert_eq!(lost["method"], "sessions/list");
    let lost = lost["id"].as_u64().unwrap();
    sdk.bridge_calls.get_mut(&lost).unwrap().deadline = Some(Instant::now());
    assert_eq!(
        drain_poll(&mut sdk),
        [Update::Sessions(Err(
            "Timed out waiting for the session list.".into()
        ))]
    );
    sdk.control(Operation::Sessions).unwrap();
    let retry = next_request(&mut peer);
    assert_eq!(retry["method"], "sessions/list");
    assert_ne!(retry["id"].as_u64(), Some(lost));
    // The late reply to the lost request lands nowhere.
    sdk.bridge_frame(&json!({"id": lost, "result": {"sessions": []}}))
        .unwrap();
    assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);
}

fn session_listing_ids(sdk: &SdkSession) -> Vec<u64> {
    sdk.bridge_calls
        .iter()
        .filter(|(_, pending)| matches!(pending.call, BridgeCall::Sessions { .. }))
        .map(|(&id, _)| id)
        .collect()
}

fn start_session_listing(
    sdk: &mut SdkSession,
    peer: &mut BufReader<std::os::unix::net::UnixStream>,
) -> u64 {
    sdk.control(Operation::Sessions).unwrap();
    let request = next_bridge_request(peer);
    assert_eq!(request["method"], "sessions/list");
    request["id"].as_u64().unwrap()
}

/// The problem ordering: `/sessions` starts a profile-wide listing, `/new`
/// or a resume changes the attachment, and `/sessions` reopens. The fresh
/// request must be sent rather than dropped behind the old one; the old
/// listing's Ready and failure must never reach the app, which
/// would clear its newer refresh guard with a stale catalog.
#[test]
fn attachment_switch_suppresses_obsolete_session_listing_and_sends_fresh_one() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    let old_id = start_session_listing(&mut sdk, &mut peer);
    assert_eq!(session_listing_ids(&sdk), [old_id]);

    // `/new` changes the attachment; the pending listing belongs to the
    // previous one and is withdrawn.
    let fresh = sdk.new_session().unwrap().unwrap();
    assert_ne!(fresh, "s");
    assert!(session_listing_ids(&sdk).is_empty());
    sdk.pending.clear();

    // Reopening `/sessions` requests a fresh listing for the new attachment.
    let current_id = start_session_listing(&mut sdk, &mut peer);
    assert_ne!(current_id, old_id);
    assert_eq!(session_listing_ids(&sdk), [current_id]);

    // Late Ready and failure for the old generation are ignored.
    sdk.bridge_frame(&json!({"id": old_id, "result": {
        "sessions": [{"id": "stale"}], "rootTotal": 1, "delegatedTotal": 0
    }}))
    .unwrap();
    sdk.bridge_frame(&json!({"id": old_id, "error": {"message": "late listing failed"}}))
        .unwrap();
    assert!(drain_poll(&mut sdk).is_empty());

    // The fresh reply is the one that delivers Ready, and only once.
    sdk.bridge_frame(&json!({"id": current_id, "result": {
        "sessions": [{"id": fresh, "openedAt": 2}], "rootTotal": 1, "delegatedTotal": 0
    }}))
    .unwrap();
    let updates = drain_poll(&mut sdk);
    assert_eq!(updates.len(), 1, "{updates:?}");
    let Update::Sessions(Ok(catalog)) = &updates[0] else {
        panic!("expected Ready: {updates:?}");
    };
    assert_eq!(catalog.entries.len(), 1);
    assert_eq!(catalog.entries[0].id, fresh);
    assert!(session_listing_ids(&sdk).is_empty());
}

/// The resume-by-ID path also goes through `attach()`: a listing failure
/// for the previous attachment is suppressed while the fresh request's
/// terminal failure is delivered once.
#[test]
fn attachment_switch_suppresses_obsolete_listing_failure() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    let old_id = start_session_listing(&mut sdk, &mut peer);
    sdk.attach("resumed".into(), false).unwrap();
    assert!(session_listing_ids(&sdk).is_empty());
    sdk.pending.clear();

    let current_id = start_session_listing(&mut sdk, &mut peer);
    assert_ne!(current_id, old_id);

    sdk.bridge_frame(&json!({"id": old_id, "error": {"message": "old failed"}}))
        .unwrap();
    assert!(drain_poll(&mut sdk).is_empty());

    sdk.bridge_frame(&json!({"id": current_id, "error": {"message": "new failed"}}))
        .unwrap();
    assert_eq!(
        drain_poll(&mut sdk),
        [Update::Sessions(Err("new failed".into()))]
    );
    // No duplicate terminal update arrives afterwards.
    assert!(drain_poll(&mut sdk).is_empty());
}

/// Repeated `/sessions` while a listing is pending coalesces onto that
/// request: one bridge request and one Ready. Once answered, a later request
/// starts fresh.
#[test]
fn repeated_session_listing_while_pending_coalesces_to_one_request_and_ready() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    let first_id = start_session_listing(&mut sdk, &mut peer);

    sdk.control(Operation::Sessions).unwrap();
    assert_eq!(session_listing_ids(&sdk), [first_id]);
    sdk.control(Operation::Sessions).unwrap();
    assert_eq!(session_listing_ids(&sdk), [first_id]);

    sdk.bridge_frame(&json!({"id": first_id, "result": {
        "sessions": [{"id": "fresh", "openedAt": 2}], "rootTotal": 1, "delegatedTotal": 0
    }}))
    .unwrap();
    let updates = drain_poll(&mut sdk);
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert!(
        matches!(&updates[0], Update::Sessions(Ok(catalog))
                if catalog.entries.len() == 1 && catalog.entries[0].id == "fresh"),
        "{updates:?}"
    );
    assert!(session_listing_ids(&sdk).is_empty());

    let next_id = start_session_listing(&mut sdk, &mut peer);
    assert_ne!(next_id, first_id);
}

/// A coalesced listing request keeps the current generation and its pending
/// title batch intact.
#[test]
fn coalesced_session_listing_keeps_pending_title_batch() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    let listing_id = start_session_listing(&mut sdk, &mut peer);
    sdk.control(Operation::SessionTitles {
        request_id: 7,
        ids: vec!["a".into()],
    })
    .unwrap();
    let title_request = next_bridge_request(&mut peer);
    assert_eq!(title_request["method"], "sessions/titles");

    sdk.control(Operation::Sessions).unwrap();
    assert_eq!(session_listing_ids(&sdk), [listing_id]);
    assert!(
        pending_kinds(&sdk).contains(&"session-titles"),
        "a coalesced listing must not retire its title batch: {:?}",
        pending_kinds(&sdk)
    );
    sdk.bridge_frame(&json!({"id": title_request["id"], "result": {
        "sessions": [{"id": "a", "title": "Named"}]
    }}))
    .unwrap();
    assert_eq!(
        drain_poll(&mut sdk),
        [Update::SessionTitles {
            request_id: 7,
            result: Ok(vec![SessionTitle {
                id: "a".into(),
                title: Some("Named".into()),
                unavailable: false,
            }]),
        }]
    );
    assert_eq!(session_listing_ids(&sdk), [listing_id]);
}

/// A new listing leaves the title batch alone, sent or already answered: the
/// frontend may still wait for it, and would never ask for those rows again.
#[test]
fn a_new_session_listing_keeps_the_title_batch() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    let listing_id = start_session_listing(&mut sdk, &mut peer);
    sdk.control(Operation::SessionTitles {
        request_id: 7,
        ids: vec!["a".into()],
    })
    .unwrap();
    let titles_id = next_bridge_request(&mut peer)["id"].clone();
    // Answered, but not applied when the picker is opened again.
    sdk.bridge_frame(&json!({"id": listing_id, "result": {"sessions": [{"id": "a"}]}}))
        .unwrap();
    start_session_listing(&mut sdk, &mut peer);
    sdk.bridge_frame(&json!({"id": titles_id, "result": {
        "sessions": [{"id": "a", "title": "Named"}]
    }}))
    .unwrap();
    // Nor may another listing withdraw the queued titles.
    sdk.invalidate_sessions_listing();
    let updates = drain_poll(&mut sdk);
    assert!(
        matches!(
            updates.as_slice(),
            [Update::SessionTitles { request_id: 7, result: Ok(rows) }] if rows.len() == 1
        ),
        "{updates:?}"
    );
}

/// A bridge error reply removes the pending listing, so the next `/sessions`
/// sends a fresh request.
#[test]
fn failed_session_listing_reply_allows_retry() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    let first_id = start_session_listing(&mut sdk, &mut peer);
    sdk.bridge_frame(&json!({"id": first_id, "error": {"message": "listing failed"}}))
        .unwrap();
    assert_eq!(
        drain_poll(&mut sdk),
        [Update::Sessions(Err("listing failed".into()))]
    );
    assert!(session_listing_ids(&sdk).is_empty());

    let second_id = start_session_listing(&mut sdk, &mut peer);
    assert_ne!(second_id, first_id);
    assert_eq!(session_listing_ids(&sdk), [second_id]);
}

/// A failure already queued for an older generation must be retired when
/// a newer listing supersedes it, before the frontend consumes it.
#[test]
fn superseding_session_listing_retires_queued_obsolete_session_updates() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    let old_id = start_session_listing(&mut sdk, &mut peer);
    let stale_generation = match sdk.bridge_calls.remove(&old_id).unwrap().call {
        BridgeCall::Sessions { generation } => generation,
        _ => panic!("first listing should be pending"),
    };
    sdk.fail_call(
        BridgeCall::Sessions {
            generation: stale_generation,
        },
        CallFailure::TimedOut { sent: true },
    );
    assert!(matches!(
        sdk.pending.front(),
        Some(Update::Sessions(Err(_)))
    ));

    let current_id = start_session_listing(&mut sdk, &mut peer);
    assert!(
        sdk.pending.is_empty(),
        "obsolete queued session update survived invalidation: {:?}",
        sdk.pending
    );
    sdk.bridge_frame(&json!({"id": current_id, "result": {
        "sessions": [{"id": "fresh", "openedAt": 2}], "rootTotal": 1, "delegatedTotal": 0
    }}))
    .unwrap();
    let updates = drain_poll(&mut sdk);
    assert_eq!(updates.len(), 1, "{updates:?}");
    assert!(
        matches!(&updates[0], Update::Sessions(Ok(catalog))
                if catalog.entries.len() == 1 && catalog.entries[0].id == "fresh"),
        "{updates:?}"
    );
}

/// Obsolete terminal paths are suppressed: a stale generation cannot emit
/// a timeout failure, and the latest listing resolves once on timeout.
#[test]
fn obsolete_session_listing_timeout_is_suppressed_and_latest_fails_once() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    let first_id = start_session_listing(&mut sdk, &mut peer);
    let stale_generation = match sdk.bridge_calls.get(&first_id).map(|pending| &pending.call) {
        Some(BridgeCall::Sessions { generation }) => *generation,
        _ => panic!("first listing should be pending"),
    };
    // Changing the attachment obsoletes the first listing's generation.
    sdk.attach("resumed".into(), false).unwrap();
    assert!(session_listing_ids(&sdk).is_empty());
    sdk.pending.clear();
    let current_id = start_session_listing(&mut sdk, &mut peer);
    assert_ne!(current_id, first_id);

    // Even an explicit terminal failure for the obsolete generation is
    // suppressed rather than reported for the newer refresh.
    sdk.fail_call(
        BridgeCall::Sessions {
            generation: stale_generation,
        },
        CallFailure::TimedOut { sent: true },
    );
    assert!(drain_poll(&mut sdk).is_empty());

    // Expiring the latest listing emits one terminal failure.
    sdk.bridge_calls.get_mut(&current_id).unwrap().deadline = Some(Instant::now());
    assert_eq!(
        drain_poll(&mut sdk),
        [Update::Sessions(Err(
            "Timed out waiting for the session list.".into()
        ))]
    );
    // A late reply to the expired latest request is ignored, and an
    // obsolete timeout arriving later adds nothing.
    sdk.bridge_frame(&json!({"id": current_id, "result": {"sessions": []}}))
        .unwrap();
    sdk.fail_call(
        BridgeCall::Sessions {
            generation: stale_generation,
        },
        CallFailure::TimedOut { sent: true },
    );
    assert!(drain_poll(&mut sdk).is_empty());
    assert!(session_listing_ids(&sdk).is_empty());
}

/// A dead bridge resolves only the latest listing with an error
/// (not the superseded one) and emits no duplicate terminal update.
#[test]
fn bridge_loss_fails_only_latest_session_listing_once() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    let old_id = start_session_listing(&mut sdk, &mut peer);
    sdk.attach("resumed".into(), false).unwrap();
    assert!(session_listing_ids(&sdk).is_empty());
    sdk.pending.clear();
    let current_id = start_session_listing(&mut sdk, &mut peer);
    assert_ne!(current_id, old_id);
    hang_up(peer);
    let updates = poll_until(&mut sdk, "bridge loss", |updates| {
        updates.contains(&Update::Bridge(false))
    });
    assert_eq!(
        count(&updates, |update| matches!(
            update,
            Update::Sessions(Err(_))
        )),
        1,
        "{updates:?}"
    );
    assert!(
        updates.iter().any(|update| matches!(update,
                Update::Sessions(Err(message))
                    if message.contains("Harness bridge"))),
        "{updates:?}"
    );
    assert!(session_listing_ids(&sdk).is_empty());
    assert!(drain_poll(&mut sdk).is_empty());
}

/// An unavailable bridge immediately terminates the latest refresh rather
/// than leaving the app's refresh guard spinning.
#[test]
fn unavailable_bridge_fails_session_listing_terminal() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.control(Operation::Sessions).unwrap();
    assert_eq!(
        drain_poll(&mut sdk),
        [Update::Sessions(Err(
            "Harness bridge is not connected".into()
        ))]
    );
    assert!(session_listing_ids(&sdk).is_empty());
}

/// An interactive sign-in waits for the user; only its prompt
/// answers and cancellation are bounded.
#[test]
fn interactive_sign_in_is_not_timed_out() {
    assert_eq!(
        BridgeCall::Auth {
            attempt: 1,
            operation: AuthCall::SignIn,
        }
        .timeout(),
        None
    );
    for operation in [AuthCall::Answer { prompt: 1 }, AuthCall::Cancel] {
        assert_eq!(
            BridgeCall::Auth {
                attempt: 1,
                operation,
            }
            .timeout(),
            Some(BRIDGE_CALL_TIMEOUT)
        );
    }
}

/// A timed-out mutation is reported as uncertain, never retried.
#[test]
fn timed_out_mutations_are_uncertain_and_not_retried() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.bridge_calls.insert(70, expired(BridgeCall::Action));
    sdk.bridge_calls.insert(71, expired(BridgeCall::Interrupt));
    sdk.bridge_calls.insert(72, expired(BridgeCall::Steer));
    assert_eq!(
        drain_poll(&mut sdk),
        [
            Update::Failed(
                "Timed out waiting for the Harness bridge · the change may not have \
                     been applied; reopen /providers to check"
                    .into()
            ),
            Update::InterruptFailed(
                "Interrupt not confirmed: Timed out waiting for the Harness bridge. \
                     It may already have been applied."
                    .into()
            ),
            Update::SubmissionUncertain("Timed out waiting for the steer receipt".into()),
        ]
    );
    assert!(sdk.bridge_calls.is_empty());
}

/// A destructive Work control that timed out says it may have run.
#[test]
fn unconfirmed_work_controls_may_already_have_applied() {
    let mut sdk = session();
    sdk.admission = None;
    for (id, call) in [
        (
            90,
            work::WorkCall::Interrupt {
                request_id: 1,
                run_id: "run-1".into(),
            },
        ),
        (
            91,
            work::WorkCall::StopJob {
                request_id: 2,
                job_id: "job-1".into(),
            },
        ),
    ] {
        sdk.bridge_calls
            .insert(id, expired(BridgeCall::Work { call }));
    }
    let updates = drain_poll(&mut sdk);
    // The transport is the dashboard's only Work deadline: one
    // outcome per control, and nothing resent or left waiting.
    assert_eq!(updates.len(), 2, "{updates:?}");
    assert!(sdk.bridge_calls.is_empty());
    assert_eq!(sdk.deadline(), None);
    for (request, applied) in [(1, "The interrupt"), (2, "The stop")] {
        assert!(
                updates.iter().any(|update| matches!(update,
                    Update::Work(work::WorkEvent::Action { request_id, message, .. })
                        if *request_id == request
                            && message.contains(&format!("{applied} may already have been applied")))),
                "{updates:?}"
            );
    }
    // A read that timed out claims nothing about side effects.
    sdk.bridge_calls.insert(
        92,
        expired(BridgeCall::Work {
            call: work::WorkCall::Snapshot {
                request_id: 3,
                since: None,
                costs: false,
                whole_workflows: Vec::new(),
            },
        }),
    );
    let updates = drain_poll(&mut sdk);
    assert!(
        !format!("{updates:?}").contains("may already have been applied"),
        "{updates:?}"
    );
}

/// Once a call failed (timeout or session switch), its late reply
/// is dropped: it cannot complete a newer request, refresh providers or
/// send anything again.
#[test]
fn late_replies_cannot_revive_failed_calls() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.bridge_calls.insert(80, expired(BridgeCall::Action));
    sdk.bridge_calls.insert(81, expired(BridgeCall::Interrupt));
    sdk.bridge_calls.insert(82, expired(BridgeCall::Steer));
    sdk.bridge_calls.insert(
        83,
        expired(BridgeCall::Work {
            call: work::WorkCall::StopJob {
                request_id: 4,
                job_id: "job-1".into(),
            },
        }),
    );
    assert_eq!(drain_poll(&mut sdk).len(), 4);
    // A session switch retires session-scoped calls without a reply.
    sdk.bridge_calls.insert(
        84,
        BridgeCall::Work {
            call: work::WorkCall::StopJob {
                request_id: 5,
                job_id: "job-2".into(),
            },
        }
        .into(),
    );
    sdk.attach("successor".into(), true).unwrap();
    sdk.pending.clear();
    for id in 80..=84 {
        sdk.bridge_frame(&json!({"id": id, "result": {
            "message": "done", "accepted": true, "status": "requested", "sessionId": "successor"
        }}))
        .unwrap();
    }
    assert!(sdk.pending.is_empty(), "{:?}", sdk.pending);
    assert!(sdk.bridge_calls.is_empty());
    assert!(sdk.controls.is_empty());
}

/// Every bounded bridge call takes part in the loop's wakeup.
#[test]
fn bridge_deadlines_wake_the_event_loop() {
    let mut sdk = session();
    sdk.admission = None;
    let _peer = mock_provider_bridge(&mut sdk);
    // The footer's Work watch has its own (shorter) deadline.
    sdk.bridge_calls
        .retain(|_, pending| !matches!(pending.call, BridgeCall::Work { .. }));
    assert_eq!(sdk.deadline(), None);
    sdk.control(Operation::Providers { request_id: 1 }).unwrap();
    assert!(
        sdk.deadline().is_some(),
        "an idle loop never wakes to time out a provider read"
    );
    sdk.bridge_calls.clear();
    sdk.control(Operation::Steer { text: "go".into() }).unwrap();
    assert!(
        sdk.deadline().is_some(),
        "steer receipt timeout is not woken"
    );
    sdk.bridge_calls.clear();
    sdk.control(Operation::Sessions).unwrap();
    assert!(
        sdk.deadline().is_some(),
        "a lost sessions/list reply pins /sessions until the bridge reconnects"
    );
}

/// A session whose SDK stdout replays `output` once, then closes.
fn scripted_session(output: &str) -> SdkSession {
    let log = std::env::temp_dir().join(format!(
        "dshrs-test-{}-{}.log",
        std::process::id(),
        session_id().unwrap()
    ));
    let mut command = Command::new("printf");
    command.arg("%s").arg(output);
    let mut sdk = session();
    sdk.sdk = Sdk::spawn(command, &log, Waker::detached()).unwrap();
    sdk.log = log;
    sdk
}

/// Polls until the session reports the SDK gone.
fn until_disconnected(sdk: &mut SdkSession) -> Vec<Update> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut updates = Vec::new();
    while !matches!(updates.last(), Some(Update::Disconnected(_))) {
        assert!(Instant::now() < deadline, "no disconnect: {updates:?}");
        match sdk.poll_update() {
            Ok(Some(update)) => updates.push(update),
            Ok(None) => thread::sleep(Duration::from_millis(1)),
            Err(error) => panic!("a transport error must not end the TUI: {error}"),
        }
    }
    updates
}

/// Stdout lines that cannot be JSON-RPC frames (a plugin's
/// `console.log`, a JSON log record) are skipped, not a disconnect.
#[test]
fn stdout_noise_is_skipped_without_closing_the_session() {
    let mut sdk = scripted_session(concat!(
        "hello from a plugin\n",
        "{ level: 'info' }\n",
        "{\"level\":\"info\",\"msg\":\"ready\"}\n",
        "[1,2]\n",
        "{\"id\":\"req-9\",\"msg\":\"plugin record\"}\n",
        "\n",
        "{\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"kind\":\"prompt\",\"messageId\":\"m\"}}\n",
    ));
    let updates = until_disconnected(&mut sdk);
    // The reply after the noise is still correlated. The scripted child
    // then exits, so the session ends on its closed pipes, not the noise.
    assert_eq!(updates.first(), Some(&Update::Accepted), "{updates:?}");
    assert!(
        matches!(updates.last(), Some(Update::Disconnected(reason))
                if !reason.contains("malformed") && !reason.contains("expected value")),
        "{updates:?}"
    );
    let log = std::fs::read_to_string(&sdk.log).unwrap();
    assert_eq!(
        log.lines()
            .filter(|line| line.starts_with("dshrs: ignored ")
                && line.ends_with(" bytes of non-protocol SDK stdout"))
            .count(),
        5,
        "each non-blank noise line is recorded by size: {log}"
    );
    for private in ["hello", "level", "ready", "plugin record"] {
        assert!(
            !log.contains(private),
            "stdout content reached the log: {log}"
        );
    }
    let _ = std::fs::remove_file(&sdk.log);
}

/// A line that claims to be JSON-RPC but cannot be decoded may have
/// been a reply. It closes the session visibly, failing what was pending.
#[test]
fn malformed_protocol_frame_closes_the_session_visibly() {
    let mut sdk = scripted_session(concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"kind\":\n",
        "{\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"kind\":\"prompt\",\"messageId\":\"m\"}}\n",
    ));
    let updates = until_disconnected(&mut sdk);
    assert!(
        matches!(updates.as_slice(), [Update::SubmissionUncertain(_), Update::Disconnected(reason)]
                if reason.contains("malformed protocol frame")),
        "{updates:?}"
    );
}

/// A write that fails while answering Harness (its stdin is gone)
/// closes the session through the disconnect path, not `Err`.
#[test]
fn sdk_write_failure_while_translating_disconnects() {
    let mut sdk = scripted_session(
        "{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"approval/request\",\"params\":{\"sessionId\":\"elsewhere\"}}\n",
    );
    sdk.admission = None;
    sdk.sdk.writer.force();
    let updates = until_disconnected(&mut sdk);
    assert!(sdk.closed);
    assert!(
        matches!(updates.as_slice(), [Update::Disconnected(reason)]
                if reason.contains("response not sent")),
        "{updates:?}"
    );
}

/// A refused transition is reported, not returned as `Err`.
#[test]
fn refused_new_session_is_feedback_not_an_error() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.cwd_change = Some(pending(3));
    let before = sdk.session.clone();
    assert_eq!(sdk.new_session().unwrap(), None);
    assert_eq!(sdk.session, before);
    assert!(
        matches!(sdk.pending.pop_front(), Some(Update::NewSessionRejected(reason))
                if reason.contains("in progress")),
        "{:?}",
        sdk.pending
    );
}

/// Protocol-shaped lines that cannot be matched to a request are
/// malformed, not noise, so no reply can be lost without notice. Errors
/// name a position, never the content.
#[test]
fn stdout_lines_classify_protocol_noise_and_malformed() {
    let kind = |line: &str| match stdout_line(line.as_bytes()) {
        StdoutLine::Frame(_) => "frame".to_owned(),
        StdoutLine::Noise => "noise".to_owned(),
        StdoutLine::Malformed(error) => {
            assert!(!error.contains("SECRET"), "{error}");
            "malformed".to_owned()
        }
    };
    for line in [
        r#"{"jsonrpc":"2.0","method":"session.event","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"approval/request","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":7,"result":{"kind":"prompt"}}"#,
        r#"{"jsonrpc":"2.0","id":7,"result":null}"#,
        r#"{"jsonrpc":"2.0","id":7,"error":{"code":-1,"message":"no"}}"#,
    ] {
        assert_eq!(kind(line), "frame", "{line}");
    }
    for line in [
        "hello from a plugin",
        "{ level: 'info', token: 'SECRET' }",
        r#"{"level":"info","msg":"SECRET"}"#,
        r#"{"id":"req-9","msg":"SECRET"}"#,
        "[1,2]",
        "42",
        r#""jsonrpc""#,
        "",
        "\u{fffd} binary",
    ] {
        assert_eq!(kind(line), "noise", "{line}");
    }
    assert_eq!(
        stdout_line(b"\xff\xfe not utf-8").kind_for_test(),
        "noise",
        "undecodable bytes without protocol keys are noise"
    );
    for line in [
        // Decodable, but not a matchable JSON-RPC 2.0 message.
        r#"{"id":7,"result":{"token":"SECRET"}}"#,
        r#"{"id":7,"error":{"message":"SECRET"}}"#,
        r#"{"jsonrpc":"1.0","id":7,"result":{}}"#,
        r#"{"jsonrpc":"2.0","result":{"token":"SECRET"}}"#,
        r#"{"jsonrpc":"2.0","id":7}"#,
        r#"{"jsonrpc":"2.0","id":7,"result":1,"error":{"message":"x"}}"#,
        r#"[{"jsonrpc":"2.0","id":7,"result":{}}]"#,
        // Cut short or corrupted.
        r#"{"jsonrpc":"2.0","id":7,"result":{"token":"SECR"#,
        r#"{"id":7,"result":{"token":"SECRET"#,
        r#"log: {"jsonrpc":"2.0","id":7,"result":{}}"#,
    ] {
        assert_eq!(kind(line), "malformed", "{line}");
    }
}

impl StdoutLine {
    fn kind_for_test(&self) -> &'static str {
        match self {
            StdoutLine::Frame(_) => "frame",
            StdoutLine::Noise => "noise",
            StdoutLine::Malformed(_) => "malformed",
        }
    }
}

/// A reply cut short before both its `"jsonrpc"` and `"id"` keys
/// cannot be told apart from plugin output, so the classifier skips it as
/// noise and Harness stays connected. The request it answered is then
/// released only by its own deadline, reported as uncertain.
#[test]
fn reply_truncated_past_its_protocol_keys_is_bounded_by_the_deadline() {
    let tail = r#""result":{"kind":"prompt","messageId":"SECRET"}}"#;
    assert_eq!(stdout_line(tail.as_bytes()).kind_for_test(), "noise");
    let log = std::env::temp_dir().join(format!(
        "dshrs-test-{}-{}.log",
        std::process::id(),
        session_id().unwrap()
    ));
    // Print the fragment, then keep stdout open (fd 3) without answering
    // until stdin closes.
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(r#"printf '%s\n' "$1"; exec cat 3>&1 >/dev/null"#)
        .arg("sh")
        .arg(tail);
    let mut sdk = session();
    sdk.sdk = Sdk::spawn(command, &log, Waker::detached()).unwrap();
    sdk.log = log;
    let skipped = Instant::now() + Duration::from_secs(2);
    while !std::fs::read_to_string(&sdk.log)
        .unwrap()
        .contains("non-protocol SDK stdout")
    {
        assert!(Instant::now() < skipped, "the fragment was never read");
        thread::sleep(Duration::from_millis(1));
    }
    let updates = drain_poll(&mut sdk);
    assert!(updates.is_empty(), "{updates:?}");
    assert!(!sdk.closed, "noise must not disconnect");
    let deadline = sdk.admission.as_ref().unwrap().deadline;
    assert_eq!(sdk.deadline(), Some(deadline), "the loop must wake for it");

    sdk.admission.as_mut().unwrap().deadline = Instant::now() - Duration::from_secs(1);
    let updates = drain_poll(&mut sdk);
    assert!(
        matches!(updates.as_slice(), [Update::AdmissionUncertain(reason)]
                if reason.contains("may have been queued")),
        "{updates:?}"
    );
    assert_eq!(sdk.deadline(), None);
    let log = std::fs::read_to_string(&sdk.log).unwrap();
    assert!(!log.contains("SECRET"), "{log}");
    let _ = std::fs::remove_file(&sdk.log);
}

/// A decodable reply without `jsonrpc` closes the session visibly
/// (it may have answered the submission) and logs none of its content.
#[test]
fn protocol_shaped_reply_without_jsonrpc_is_not_noise() {
    let mut sdk =
        scripted_session("{\"id\":7,\"result\":{\"kind\":\"prompt\",\"messageId\":\"SECRET\"}}\n");
    let updates = until_disconnected(&mut sdk);
    assert!(
        matches!(updates.as_slice(), [Update::SubmissionUncertain(_), Update::Disconnected(reason)]
                if reason.contains("malformed protocol frame") && !reason.contains("SECRET")),
        "{updates:?}"
    );
    let log = std::fs::read_to_string(&sdk.log).unwrap();
    assert!(!log.contains("SECRET"), "{log}");
    let _ = std::fs::remove_file(&sdk.log);
}

/// When Harness closes its stdin but keeps stdout open, no EOF will
/// arrive. The first failed write reports a disconnect, and nothing else
/// is written afterwards.
#[test]
fn closed_harness_input_with_open_output_disconnects() {
    let log = std::env::temp_dir().join(format!(
        "dshrs-test-{}-{}.log",
        std::process::id(),
        session_id().unwrap()
    ));
    let mut command = Command::new("sh");
    command.args([
        "-c",
        r#"exec 0<&-; printf '%s\n' '{"jsonrpc":"2.0","method":"test/closed"}'; exec sleep 30"#,
    ]);
    let mut sdk = session();
    sdk.admission = None;
    sdk.sdk = Sdk::spawn(command, &log, Waker::detached()).unwrap();
    sdk.log = log;
    assert_eq!(
        sdk.sdk.output.recv_timeout(TOUCH_TIMEOUT).unwrap().unwrap()["method"],
        "test/closed"
    );
    // Notify the UI through writer loss; EOF cannot come from this child.
    let _request = sdk.sdk.request("noop", Value::Null, TOUCH_TIMEOUT);
    let updates = until_disconnected(&mut sdk);
    assert!(
        matches!(updates.as_slice(), [Update::Disconnected(reason)]
                if reason.starts_with("Could not write to Harness")),
        "{updates:?}"
    );
    assert!(sdk.closed);
    // A closed session refuses rather than writing again.
    sdk.submit("hello", &[]).unwrap();
    assert!(matches!(sdk.pending.pop_front(), Some(Update::Rejected(_))));
    assert!(
        drain_poll(&mut sdk).is_empty(),
        "the disconnect is reported once"
    );
    let _ = std::fs::remove_file(&sdk.log);
}

#[test]
fn a_missing_or_unloadable_node_is_named() {
    let log = std::env::temp_dir().join(format!("dshrs-node-{}.log", std::process::id()));
    for (text, named) in [
        ("env: node: No such file or directory\n", true),
        (
            "dyld[1]: Library not loaded: /opt/x.dylib\n  Referenced from: /opt/bin/node\n",
            true,
        ),
        ("Error: something else\n", false),
    ] {
        std::fs::write(&log, text).unwrap();
        assert_eq!(!node_failure(&log).is_empty(), named, "{text}");
    }
    std::fs::remove_file(&log).unwrap();
    assert_eq!(node_failure(&log), "");
}

/// The bridge names a child's model on its own channel, before or after the
/// SDK announces the child, and never for another session's child.
#[test]
fn subagent_models_join_their_start_in_either_order() {
    let mut sdk = session();
    let named = |session: &str, child: &str, model: &str| {
        json!({"method": "subagent/model",
            "params": {"sessionId": session, "childId": child, "model": model}})
    };
    let session = sdk.session.clone();
    let started = |seq, child: &str| {
        event(
            seq,
            "subagent/catalog",
            json!({"childId": child, "name": child}),
        )
    };
    sdk.pending.clear();
    sdk.bridge_frame(&named("elsewhere", "c1", "Wrong"))
        .unwrap();
    sdk.bridge_frame(&named(&session, "c1", "Luna")).unwrap();
    assert!(sdk.pending.is_empty());
    sdk.translate(&started(1, "c1")).unwrap();
    sdk.translate(&started(2, "c2")).unwrap();
    sdk.bridge_frame(&named(&session, "c2", "Neon")).unwrap();
    let start = |child: &str, model: Option<&str>| Update::SubagentStarted {
        child: child.into(),
        title: child.into(),
        model: model.map(str::to_owned),
    };
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            start("c1", Some("Luna")),
            start("c2", None),
            Update::SubagentModel {
                child: "c2".into(),
                model: "Neon".into()
            },
        ]
    );
}

/// The same events give the same times live and replayed.
#[test]
fn harness_times_give_thoughts_and_calls_their_duration() {
    let event = |seq: u64, time: u64, kind: &str, data: serde_json::Value| json!({"seq": seq, "time": time, "type": kind, "data": data});
    let reasoning = |index: u64, time0: u64, dt: &[u64]| {
        json!({"type": "reasoning-chunks", "index": index, "time0": time0, "dt": dt,
               "texts": vec!["x"; dt.len() + 1]})
    };
    let events = [
        event(1, 0, "turn/start", json!({"turn": 1})),
        event(
            2,
            9_000,
            "assistant/message",
            json!({
                "message": {"content": [
                    {"type": "reasoning", "text": "first"},
                    {"type": "text", "text": "reply"},
                    {"type": "reasoning", "text": "second"},
                ]},
                "stream": [
                    reasoning(0, 1_000, &[500, 1_500]),
                    {"type": "text-chunks", "index": 1, "time0": 4_000, "dt": [], "texts": ["reply"]},
                    reasoning(2, 5_000, &[]),
                    reasoning(2, 5_200, &[800]),
                ],
            }),
        ),
        event(
            3,
            10_000,
            "tool/call",
            json!({"callId": "a", "name": "bash", "arguments": "{}"}),
        ),
        event(
            4,
            11_000,
            "tool/call",
            json!({"callId": "b", "name": "bash", "arguments": "{}"}),
        ),
        event(
            5,
            12_000,
            "approval/asked",
            json!({"id": "p", "callId": "a", "toolName": "bash"}),
        ),
        event(
            6,
            42_000,
            "approval/decided",
            json!({"id": "p", "outcome": "allowed-once"}),
        ),
        event(
            7,
            45_000,
            "tool/result",
            json!({"message": {"toolCallId": "a", "content": []}}),
        ),
        event(
            8,
            46_000,
            "tool/result",
            json!({"message": {"toolCallId": "b", "content": []}}),
        ),
    ];
    let mut times = crate::conversation::CallTimes::default();
    let took: Vec<_> = events
        .iter()
        .filter_map(|event| times.event(event))
        .collect();
    assert_eq!(
        took,
        [
            ("a".to_owned(), Duration::from_secs(5)),
            ("b".to_owned(), Duration::from_secs(35)),
        ]
    );
    // Live and replayed, the session reports them with each thought and call.
    let timed = |updates: Vec<Update>| -> Vec<_> {
        updates
            .into_iter()
            .filter(|update| matches!(update, Update::Reasoning(_) | Update::ToolTook { .. }))
            .collect()
    };
    let mut sdk = session();
    for event in &events {
        sdk.event(event);
    }
    let live = timed(sdk.pending.drain(..).collect());
    let thought = |text: &str, secs| {
        Update::Reasoning(crate::transport::Thought {
            text: text.into(),
            elapsed: Some(Duration::from_secs(secs)),
        })
    };
    let ran = |id: &str, secs| Update::ToolTook {
        id: id.into(),
        elapsed: Duration::from_secs(secs),
    };
    assert_eq!(
        live,
        [
            thought("first", 2),
            thought("second", 1),
            ran("a", 5),
            ran("b", 35)
        ]
    );
    assert_eq!(timed(replay_events(&mut session(), events.to_vec())), live);
    let thoughts = |data: &serde_json::Value| -> Vec<_> {
        crate::conversation::entries("assistant/message", data)
            .into_iter()
            .filter_map(|entry| match entry {
                crate::conversation::Entry::Reasoning(thought) => Some(thought.elapsed),
                _ => None,
            })
            .collect()
    };
    let mut data = events[1]["data"].clone();
    assert_eq!(
        thoughts(&data),
        [Some(Duration::from_secs(2)), Some(Duration::from_secs(1))]
    );
    // A stream that does not match the message says nothing about it.
    data["stream"].as_array_mut().unwrap().pop();
    data["stream"].as_array_mut().unwrap().pop();
    assert_eq!(thoughts(&data), [None, None]);
}

#[test]
fn a_call_left_running_in_another_session_times_nothing_here() {
    let mut sdk = session();
    let call = json!({"callId": "a", "name": "bash", "arguments": "{}"});
    sdk.event(&json!({"seq": 1, "time": 1_000, "type": "tool/call", "data": call}));
    sdk.attach("other".into(), false).unwrap();
    // A bounded history can begin after the call its result is for.
    let result = json!({"message": {"toolCallId": "a", "content": []}});
    let updates = replay_events(
        &mut sdk,
        vec![json!({"seq": 9, "time": 90_000, "type": "tool/result", "data": result})],
    );
    assert!(
        !updates
            .iter()
            .any(|update| matches!(update, Update::ToolTook { .. })),
        "{updates:?}"
    );
}

#[test]
fn a_shell_command_waits_for_its_session_and_is_shown_once() {
    use crate::shell::{End, Finished, State};
    let done = |output: &str| {
        State::Done(Finished {
            output: output.into(),
            end: End::Exited(0),
            cut: None,
            took: None,
            unrecorded: false,
        })
    };
    let mut sdk = session();
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.control(Operation::RunShell {
        run: 7,
        command: "ls".into(),
    })
    .unwrap();
    let (&touch, _) = sdk.controls.iter().next().unwrap();
    sdk.translate(&json!({"id": touch, "result": {}})).unwrap();
    let request = next_bridge_request(&mut peer);
    assert_eq!(request["method"], "session/shell/run");
    assert_eq!(
        request["params"],
        json!({"sessionId": "s", "run": 7, "command": "ls"})
    );
    // It may take as long as it likes.
    assert_eq!(BridgeCall::Shell { run: 7 }.timeout(), None);
    for (session, text) in [("other", "no"), ("s", "a")] {
        sdk.bridge_frame(&json!({"method": "session/shell-output",
            "params": {"sessionId": session, "run": 7, "text": text}}))
            .unwrap();
    }
    sdk.bridge_frame(&json!({"id": request["id"], "result": {"output": "a\nb\n",
        "exitCode": 0, "signal": null, "stopped": false, "truncated": false}}))
        .unwrap();
    // The log repeats what is on screen, and has one from another window.
    let entry = |run: u64| {
        json!({"id": format!("m{run}"), "content": [{"text": ""}, {"text": "out"}, {"text": ""}],
            "source": {"kind": "user-shell", "run": run, "command": "pwd", "exitCode": 0,
                "signal": null, "stopped": false, "truncated": false}})
    };
    let splice = json!({"target": "next-step", "start": 0, "removedCount": 0,
        "inserted": [entry(7), entry(8)]});
    sdk.translate(&event(1, "agent/inbox/spliced", splice))
        .unwrap();
    sdk.translate(&event(2, "user/message", entry(8))).unwrap();
    assert_eq!(
        sdk.pending.drain(..).collect::<Vec<_>>(),
        [
            Update::Shell {
                run: 7,
                state: State::Running("a".into())
            },
            Update::Shell {
                run: 7,
                state: done("a\nb\n")
            },
            Update::ShellRecorded {
                run: 8,
                command: "pwd".into(),
                state: done("out")
            },
        ]
    );
}

#[test]
fn stopping_a_shell_command_before_it_is_sent_never_runs_it() {
    let mut sdk = session();
    let _peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.control(Operation::RunShell {
        run: 7,
        command: "ls".into(),
    })
    .unwrap();
    let (&touch, _) = sdk.controls.iter().next().unwrap();
    sdk.control(Operation::StopShell { run: 7 }).unwrap();
    let _ = sdk.translate(&json!({"id": touch, "result": {}}));
    assert_eq!(pending_kinds(&sdk), ["work"]);
    assert!(matches!(
        sdk.pending.drain(..).collect::<Vec<_>>()[..],
        [Update::Shell {
            run: 7,
            state: crate::shell::State::Failed(_)
        }]
    ));
}

#[test]
fn a_plugin_command_waits_for_its_session_and_is_answered_like_a_submission() {
    let mut sdk = session();
    sdk.admission = None;
    let mut peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.bridge_frame(&json!({"method": "commands/changed", "params": {"commands": [
        {"name": "a", "description": "Does it", "hint": "on|off"}, {"name": "b", "description": "B"}]}}))
        .unwrap();
    let rows = [("a", "Does it · on|off"), ("b", "B")].map(|(a, b)| (a.to_owned(), b.to_owned()));
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::PluginCommands(rows.into()))
    );
    assert_eq!(BridgeCall::Command.timeout(), None);
    let done = |error| Update::CommandDone {
        text: "x".into(),
        error,
    };
    for (reply, expected) in [
        (
            json!({"result": {"kind": "success", "text": "x"}}),
            vec![Update::Accepted, done(false)],
        ),
        (
            json!({"result": {"kind": "error", "text": "x"}}),
            vec![Update::Accepted, done(true)],
        ),
        (
            json!({"error": {"message": "gone"}}),
            vec![Update::Rejected("gone".into())],
        ),
    ] {
        let line = "/a on".to_owned();
        sdk.control(Operation::RunCommand { line }).unwrap();
        let (&touch, _) = sdk.controls.iter().next().unwrap();
        sdk.translate(&json!({"id": touch, "result": {}})).unwrap();
        let request = next_bridge_request(&mut peer);
        assert_eq!(request["method"], "session/command/run");
        assert_eq!(
            request["params"],
            json!({"sessionId": "s", "line": "/a on"})
        );
        let mut reply = reply;
        reply["id"] = request["id"].clone();
        sdk.bridge_frame(&reply).unwrap();
        assert_eq!(sdk.pending.drain(..).collect::<Vec<_>>(), expected);
    }

    // Stopped before the writer began it, it is withdrawn; later it is signalled.
    for sent in [false, true] {
        let (state, send) = crate::send::SendState::queued();
        let mut pending = PendingCall::from(BridgeCall::Command);
        pending.send = Some(send);
        sdk.bridge_calls.insert(9_999, pending);
        if sent {
            assert!(state.claim(None));
        }
        sdk.control(Operation::StopCommand).unwrap();
        assert_eq!(sdk.bridge_calls.remove(&9_999).is_some(), sent);
        if sent {
            assert_eq!(
                next_bridge_request(&mut peer)["method"],
                "session/command/stop"
            );
        } else {
            assert_eq!(sdk.pending.pop_front(), Some(Update::CommandWithdrawn));
        }
    }

    // Stopped while it waits for its session, it never runs.
    let line = "/a".to_owned();
    sdk.control(Operation::RunCommand { line }).unwrap();
    sdk.control(Operation::StopCommand).unwrap();
    assert!(sdk.controls.is_empty());
    assert_eq!(sdk.pending.pop_front(), Some(Update::CommandWithdrawn));
}

#[test]
fn the_first_commands_are_known_before_the_bridge_counts_as_connected() {
    let mut sdk = session();
    let _peer = mock_provider_bridge(&mut sdk);
    sdk.pending.clear();
    sdk.bridge_frame(&json!({"method": "bridge/ready", "params": {
        "version": crate::bridge::PROTOCOL_VERSION, "commands": [{"name": "a", "description": "A"}]}}))
        .unwrap();
    assert_eq!(
        sdk.pending.pop_front(),
        Some(Update::PluginCommands(vec![("a".into(), "A".into())]))
    );
    assert_eq!(sdk.pending.pop_front(), Some(Update::Bridge(true)));
}

#[test]
fn a_prepared_bridge_that_never_connects_does_not_hold_the_launch() {
    let mut sdk = session();
    sdk.admission = None;
    sdk.pending.clear();
    sdk.bridge = Some(Bridge::prepare(crate::wake::Waker::detached()).unwrap());
    sdk.bridge_due = Some(Instant::now() + Duration::from_secs(60));
    sdk.initialize = Some(pending(3));
    sdk.translate(&json!({"id": 3, "result": {}})).unwrap();
    assert_eq!(sdk.pending.pop_front(), Some(Update::Ready));
    let due = sdk.bridge_due.unwrap();
    assert!(due <= Instant::now() + BRIDGE_GRACE);
    assert_eq!(sdk.deadline(), Some(due));
    sdk.bridge_due = Some(Instant::now());
    assert_eq!(wait_for_update(&mut sdk), Update::NoBridge);
    assert_eq!((sdk.bridge_due, sdk.deadline()), (None, None));
    // A late one still counts, and one in time ends the wait.
    sdk.bridge_due = Some(Instant::now() + BRIDGE_GRACE);
    let _peer = mock_provider_bridge(&mut sdk);
    assert_eq!(sdk.bridge_due, None);
}

#[test]
fn a_stop_without_an_answer_leaves_the_command_running() {
    for failure in [
        CallFailure::TimedOut { sent: true },
        CallFailure::Disconnected {
            error: "gone",
            sent: true,
        },
    ] {
        let mut sdk = session();
        sdk.pending.clear();
        sdk.fail_call(BridgeCall::StopCommand, failure);
        let Some(Update::CommandNotStopped(message)) = sdk.pending.pop_front() else {
            panic!("the stop did not fail");
        };
        assert!(message.starts_with("Could not confirm that the command stopped"));
    }
}

#[test]
fn the_model_listing_outlasts_the_time_the_bridge_gives_a_provider() {
    let bridge = include_str!("../bridge/dshrs-bridge.mjs");
    let (_, after) = bridge.split_once("model listing timed out')), ").unwrap();
    let limit: u64 = after.split(')').next().unwrap().parse().unwrap();
    let ours = BridgeCall::Models.timeout().unwrap();
    assert!(ours > Duration::from_millis(limit) + Duration::from_secs(1));
}
