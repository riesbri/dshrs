#!/usr/bin/env python3
"""Scripted SDK fixture for input-safety PTY checks.

`initialize` is held until the PTY creates `HOME/release-ready`, so input sent
while connecting can be tested deterministically. Every admitted prompt is
recorded in `HOME/queries.jsonl`. `ready-prompt` gets one reply with numbered
lines for selection/copy checks; `incoming-prompt` holds its reply until the
PTY creates `HOME/deliver-incoming`, then appends a distinct numbered reply
while the mouse gesture is still held. Creating `HOME/request-approval` asks
for a fixture approval request; the PTY's decision responses are appended to
`HOME/responses.jsonl`.
"""
import json
import os
from pathlib import Path
import sys
import threading
import time

from sdk_script import Session

HOME = Path(os.environ["HOME"])
sdk = Session()
queries = HOME / "queries.jsonl"
queries.write_text("")
responses = HOME / "responses.jsonl"
responses.write_text("")
session_ready = threading.Event()
session_id = None
prompt = None


def wait_for(path):
    deadline = time.monotonic() + 20
    while not path.exists():
        if time.monotonic() >= deadline:
            raise AssertionError(f"PTY never created {path.name}")
        time.sleep(0.01)


def watch_approval():
    assert session_ready.wait(timeout=20), "PTY never started a session"
    wait_for(HOME / "request-approval")
    sdk.send({"method": "approval/request", "id": "safety-approval", "params": {
        "sessionId": session_id, "callId": "safety-call", "toolName": "fixture-write"}})


LINES = "safety-reply\n\n" + "\n".join(f"line-{index:03d}" for index in range(1, 31))
INCOMING = "incoming-reply\n\n" + "\n".join(f"incoming-{index:03d}" for index in range(1, 31))

threading.Thread(target=watch_approval, daemon=True).start()

for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    ident = request.get("id")
    params = request.get("params") or {}
    if method is None:
        # Responses to fixture-initiated requests (the approval decision).
        with responses.open("a") as log:
            log.write(json.dumps({"id": ident, "result": request.get("result")}) + "\n")
        continue
    result = {}
    if method == "initialize":
        wait_for(HOME / "release-ready")
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/working-directory/get":
        result = {"cwd": os.getcwd()}
    elif method == "session/query":
        text = params["contentBlocks"][0]["text"]
        with queries.open("a") as log:
            log.write(json.dumps(text) + "\n")
        session_id = params["sessionId"]
        session_ready.set()
        prompt = text
        sdk.admit(session_id, text)
        result = {"kind": "prompt", "messageId": f"safety-{time.monotonic_ns()}"}
    elif method == "session/wait":
        session = params["sessionId"]
        if prompt == "ready-prompt":
            sdk.reply(session, [{"type": "text", "text": LINES}])
            sdk.finish(session)
        elif prompt == "incoming-prompt":
            wait_for(HOME / "deliver-incoming")
            sdk.reply(session, [{"type": "text", "text": INCOMING}])
            sdk.finish(session)
        else:
            raise AssertionError(prompt)
    elif method == "shutdown":
        result = {}
    else:
        raise AssertionError(method)
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        break
