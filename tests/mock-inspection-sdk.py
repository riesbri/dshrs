#!/usr/bin/env python3
"""Scripted SDK/bridge fixture for the docked inspection panel PTY check.

Bridge-backed `session/info` requests are held until the PTY creates
`HOME/info-release-N`; its JSON contents become the bridge result (an
`{"error": ...}` object becomes a bridge error). Every request is recorded in
`HOME/info-requests.jsonl`, and the bridge connection marker is
`HOME/inspection-bridge`. Without the bridge the fixture emits one live
`todo/write` snapshot and a reply for the `seed-todo` prompt.
"""
import json
import os
from pathlib import Path
import socket
import sys
import threading

from sdk_script import Session, requests

HOME = Path(os.environ["HOME"])
sdk = Session()
send_lock = threading.Lock()
bridge = None
request_count = 0


def record(name, data):
    with (HOME / f"{name}.jsonl").open("a") as log:
        print(json.dumps(data), file=log)


def send_bridge(frame):
    with send_lock:
        bridge.sendall((json.dumps({"jsonrpc": "2.0", **frame}) + "\n").encode())


def wait_for(path):
    deadline = __import__("time").monotonic() + 20
    while not path.exists():
        if __import__("time").monotonic() >= deadline:
            raise AssertionError(f"PTY never created {path.name}")
        __import__("time").sleep(0.01)


def serve_info(ident, params):
    global request_count
    request_count += 1
    count = request_count
    record("info-requests", {"count": count, "params": params})
    (HOME / f"info-request-{count}").touch()
    release = HOME / f"info-release-{count}"
    wait_for(release)
    payload = json.loads(release.read_text())
    if isinstance(payload, dict) and "error" in payload:
        send_bridge({"id": ident, "error": {"code": -32000, "message": str(payload["error"])}})
    else:
        send_bridge({"id": ident, "result": payload})
    (HOME / f"info-responded-{count}").touch()


def bridge_loop():
    with bridge.makefile("rb") as messages:
        for line in messages:
            request = json.loads(line)
            method, ident, params = request["method"], request["id"], request.get("params") or {}
            record("bridge-methods", {"method": method})
            if method == "work/watch":
                (HOME / "inspection-bridge").touch()
                send_bridge({"id": ident, "result": {
                    "sessionId": params["sessionId"], "available": True,
                    "revision": 0, "counts": {}}})
            elif method == "session/history":
                send_bridge({"id": ident, "result": {"events": [], "hasMore": False}})
            elif method == "session/info":
                threading.Thread(target=serve_info, args=(ident, params), daemon=True).start()
            else:
                send_bridge({"id": ident, "error": {
                    "code": -32601, "message": f"{method} is not scripted in this fixture"}})


# Keep the bridge optional so the same fixture tests the no-bridge fallback.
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
        text = params["contentBlocks"][0]["text"]
        assert text == "seed-todo", text
        sdk.admit(params["sessionId"], text)
        result = {"kind": "prompt", "messageId": "inspection-receipt"}
    elif method == "session/wait":
        session = params["sessionId"]
        sdk.event(session, "todo/write", {"todos": [
            {"content": "observed one", "status": "completed"},
            {"content": "observed two", "status": "in_progress"},
        ]})
        sdk.reply(session, [{"type": "text", "text": "todo-reply"}])
        sdk.finish(session)
    elif method == "shutdown":
        result = {}
    else:
        raise AssertionError(method)
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        break
