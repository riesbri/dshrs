#!/usr/bin/env python3
"""Scripted SDK for tests/pty-subagent-approval.py.

An admitted prompt starts a root turn and a child subagent. The fixture emits
the child's `tool/call` arguments with a two-line command and asks for the
child's approval (`child-approval-1`). After that answer it asks for a second
child approval (`child-approval-2`) whose `tool/call` details never arrived.
Every prompt and received approval answer is appended to $HOME/sdk.log as JSON;
shutdown touches $HOME/clean-shutdown.
"""
import json
import os
from pathlib import Path
import sys

from sdk_script import Session

HOME = Path(os.environ["HOME"])
LOG = HOME / "sdk.log"
CHILD = "child-subagent"
COMMAND = "\n".join([
    "echo CHILD-APPROVAL-FIRST-LINE",
    "echo CHILD-APPROVAL-SECOND-LINE-MARKER-7f3a",
])
sdk = Session()
root = None
first_sent = False
LOG.write_text("")
(HOME / "mock.pid").write_text(str(os.getpid()))


def log(entry):
    with LOG.open("a") as out:
        out.write(json.dumps(entry) + "\n")


def ask(ident, call_id, tool):
    sdk.send({"method": "approval/request", "id": ident,
              "params": {"sessionId": CHILD, "callId": call_id, "toolName": tool}})


def first_approval():
    sdk.send({"method": "subagent.started",
              "params": {"parentSessionId": root, "childSessionId": CHILD}})
    sdk.event(CHILD, "tool/call", {
        "callId": "child-call-1", "name": "bash",
        "arguments": json.dumps({"command": COMMAND}),
    })
    ask("child-approval-1", "child-call-1", "bash")


for line in sys.stdin:
    request = json.loads(line)
    method, ident, params = request.get("method"), request.get("id"), request.get("params") or {}
    if method is None:
        # Responses to fixture-initiated approval requests.
        log({"answer": {"id": ident, "result": request.get("result")}})
        if ident == "child-approval-1":
            ask("child-approval-2", "child-call-missing", "edit")
        elif ident == "child-approval-2":
            sdk.finish(root)
        continue
    result = {}
    emit = None
    if method == "initialize":
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/working-directory/get":
        result = {"cwd": os.getcwd()}
    elif method == "session/query":
        text = params["contentBlocks"][0]["text"]
        root = params["sessionId"]
        log({"prompt": text})
        sdk.admit(root, text)
        result = {"kind": "prompt", "messageId": "subagent-approval-prompt"}
    elif method == "session/wait":
        if not first_sent:
            first_sent = True
            emit = first_approval
    elif method == "shutdown":
        (HOME / "clean-shutdown").touch()
    else:
        raise AssertionError(method)
    sdk.send({"id": ident, "result": result})
    if emit is not None:
        emit()
    if method == "shutdown":
        break
