#!/usr/bin/env python3
"""Scripted Harness permission bridge and raw SDK events; never runs a tool."""
import json
import os
from pathlib import Path
import socket
import sys
import threading
import time

from sdk_script import Session, requests

HOME = Path(os.environ["HOME"])
SCENARIO = os.environ.get("PTY_PERMISSION_SCENARIO", "")
sdk = Session()
OPTIONS = [
    {"value": value, "name": name, "description": description,
     "sandbox": sandbox_mode, "approval": approval_policy}
    for value, name, description, sandbox_mode, approval_policy in (
        ("read-only", "Read-only", "No writes.", "read-only", "ask"),
        ("workspace-write", "Workspace write", "Writes stay in the workspace.", "workspace-write", "ask"),
        ("danger-full-access", "Full access", "No filesystem sandbox.", "danger-full-access", "ask"),
        ("audit", "Audit profile", "Read-only with a custom name.", "read-only", "ask"),
        ("custom-open", "Custom open", "Full access with approval.", "danger-full-access", "ask"),
        ("unattended", "Unattended", "Full access without asking.", "danger-full-access", "never"),
        ("rejected", "Rejected", "Harness refuses this preset at admission.", "read-only", "ask"),
    )
]


def send_bridge(frame):
    bridge.sendall((json.dumps({"jsonrpc": "2.0", **frame}) + "\n").encode())


def bridge_error(ident, message):
    send_bridge({"id": ident, "error": {"code": -32000, "message": message}})


def record(name, data):
    with (HOME / f"{name}.jsonl").open("a") as log:
        print(json.dumps(data), file=log)


def wait_for_marker(path):
    deadline = time.monotonic() + 15
    while not path.exists():
        if time.monotonic() >= deadline:
            raise AssertionError(f"test never created {path.name}")
        time.sleep(0.01)


def live_catalog():
    wide_audit = (HOME / "widen-audit").exists()
    options = [{**option, "sandbox": "danger-full-access", "approval": "never"}
               if wide_audit and option["value"] == "audit" else option for option in OPTIONS]
    return ("fixture-wide" if wide_audit else "fixture-ordinary"), options


def raw_intent(session, option, barrier):
    sdk.event(session, "permission/preset", {"preset": option["value"]})
    sdk.event(session, "sandbox/mode", {"mode": option["sandbox"]})
    sdk.event(session, "approval/policy", {"policy": option["approval"]})
    # The visible model update on the same SDK stream is an ordering barrier.
    sdk.event(session, "model/selection", {"provider": "fixture", "model": barrier})


def post_status_intent(session, option):
    # Keep serving status reads while the PTY waits for settlement. A raw event
    # can invalidate an in-flight read and cause another authoritative lookup.
    wait_for_marker(HOME / "send-post-status-intent")
    raw_intent(session, option, "post-status-intent")


def bridge_loop():
    last_hold = None
    session = None
    current, sandbox, approval = "workspace-write", "workspace-write", "ask"
    refresh_after = None
    count = 0
    running = False
    with bridge.makefile("rb") as messages:
        for line in messages:
            request = json.loads(line)
            method, ident, params = request["method"], request["id"], request["params"]
            late_intent = None
            if method == "work/watch":
                result = {"sessionId": params["sessionId"], "available": False}
            elif method == "skills/list":
                result = {"skills": []}
            elif method == "session/history":
                result = {"events": [], "hasMore": False}
            elif method == "session/info":
                result = {"workingDirectory": os.getcwd()}
                if refresh_after is not None:
                    value, hold_refresh = refresh_after
                    refresh_after = None
                    assert params == {"sessionId": session, "includeModel": False}, params
                    record("refreshes", value)
                    if SCENARIO in {"partial-known", "partial-unavailable", "success-unknown"}:
                        late_intent = next(row for row in OPTIONS if row["value"] == value)
                        raw_intent(session, late_intent, "late-intent")
                        wait_for_marker(HOME / "release-status")
                    elif hold_refresh:
                        (HOME / "read-only-status-started").touch()
                        wait_for_marker(HOME / "release-status")
                if current is not None:
                    result["permissions"] = {"currentValue": current}
                if current is None and SCENARIO == "partial-unavailable":
                    bridge_error(ident, "fixture effective permission status unavailable")
                else:
                    send_bridge({"id": ident, "result": result})
                if late_intent is not None:
                    threading.Thread(target=post_status_intent, args=(session, late_intent), daemon=True).start()
                continue
            elif method == "permissions/list":
                assert set(params) == {"sessionId"} and params["sessionId"], params
                assert session is None or session == params["sessionId"], params
                session = params["sessionId"]
                if SCENARIO == "running" and not running:
                    sdk.status(session, "running")
                    sdk.event(session, "turn/start", {"turn": 1})
                    running = True
                if os.environ.get("PTY_PERMISSION_PROFILE") == "unsupported":
                    bridge_error(ident, "Permission presets are unavailable in this Harness profile")
                    continue
                hold_file = HOME / "hold-next-list"
                hold = hold_file.read_text() if hold_file.exists() else None
                if hold is not None and hold != last_hold:
                    last_hold = hold
                    (HOME / f"list-{hold}-started").touch()
                    wait_for_marker(HOME / f"list-{hold}-release")
                revision, options = live_catalog()
                result = {"current": current, "revision": revision, "options": options}
            elif method == "permissions/apply":
                # Record every attempt, independently of whether the pinned native
                # command would have been dispatched. Reject against the *live* list.
                record("applications", params)
                assert set(params) == {"sessionId", "revision", "value", "sandbox", "approval"}, params
                assert session is not None and params["sessionId"] == session, params
                assert refresh_after is None, "applied another preset without verifying status"
                value = params["value"]
                revision, options = live_catalog()
                option = next((row for row in options if row["value"] == value), None)
                matches_live = (params["revision"] == revision and option is not None
                                and params["sandbox"] == option["sandbox"]
                                and params["approval"] == option["approval"])
                if not matches_live:
                    refresh_after = (value, False)
                    result = {"rejected": "fixture permission metadata changed; request not dispatched"}
                else:
                    count += 1
                    record("mutations", value)
                    hold_refresh = value == "read-only" and count == 1 and SCENARIO == "status-hold"
                    refresh_after = (value, hold_refresh)
                    if SCENARIO.startswith("partial-"):
                        # Changed one component without successfully applying the
                        # named preset. The bridge error is not a non-dispatch receipt.
                        sandbox = option["sandbox"]
                        sdk.event(session, "sandbox/mode", {"mode": sandbox})
                        current = "read-only" if SCENARIO == "partial-known" else None
                        bridge_error(ident, "fixture native mutation failed after changing sandbox")
                        continue
                    if value == "rejected":
                        outcome = {"kind": "error", "text": "fixture refused the advertised preset"}
                    else:
                        sdk.event(session, "permission/preset", {"preset": value})
                        if hold_refresh:
                            sdk.event(session, "model/selection", {"provider": "fixture", "model": "intent-barrier"})
                            wait_for_marker(HOME / "release-read-only")
                            sdk.event(session, "model/selection", {"provider": "fixture", "model": "fixture"})
                        current = None if SCENARIO == "success-unknown" else value
                        if sandbox != option["sandbox"]:
                            sandbox = option["sandbox"]
                            sdk.event(session, "sandbox/mode", {"mode": sandbox})
                        if approval != option["approval"]:
                            approval = option["approval"]
                            sdk.event(session, "approval/policy", {"policy": approval})
                        outcome = {"kind": "success", "text": f"preset {value}"}
                    result = {"execution": {"commandId": f"perm-{count}", "result": outcome}}
            else:
                raise AssertionError(method)
            send_bridge({"id": ident, "result": result})


# Keep this optional so the same fixture tests the deliberately disabled bridge.
# Other embedded patches (the native frontend overlay) may also be present.
patch = next((Path(a) for flag, a in zip(sys.argv, sys.argv[1:])
              if flag == "--patch" and Path(a).name == "bridge.yml"), None)
if patch is not None:
    bridge = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    bridge.connect(str(patch.with_name("bridge.sock")))
    send_bridge({"method": "bridge/ready", "params": {"version": 6, "commands": []}})
    threading.Thread(target=bridge_loop, daemon=True).start()

for method, ident, params in requests():
    result = {}
    if method == "initialize":
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/working-directory/get":
        result = {"cwd": os.getcwd()}
    elif method == "session/query":
        record("queries", params)
        raise AssertionError("permission must not use an SDK query")
    elif method not in {"session/wait", "shutdown"}:
        raise AssertionError(method)
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        (HOME / "clean-shutdown").touch()
        break
