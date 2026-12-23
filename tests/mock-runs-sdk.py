#!/usr/bin/env python3
"""Scripted SDK fixture for the keyboard run-inspector PTY check.

The single `inspect` turn emits two completed runs, then a third run with one
failed call and one pending call. It advertises `HOME/late-started` and waits
for `HOME/release-late` before delivering that call's result and ending the
turn, so the PTY can act while a result arrives under an open inspector.
"""
import json
import os
from pathlib import Path
import sys
import time

from sdk_script import Session, requests

HOME = Path(os.environ["HOME"])
sdk = Session()


def tool(session, label, *, error=False, pending=False):
    sdk.event(session, "tool/call", {
        "callId": label,
        "name": "read_file",
        "arguments": json.dumps({"path": f"{label}.txt"}),
    })
    if pending:
        return
    sdk.event(session, "tool/result", {"message": {
        "toolCallId": label,
        "isError": error,
        "content": [{"type": "text", "text": "\n".join(
            f"{label}-line-{n}" for n in range(1, 3))}],
    }})


def wait_for(path):
    deadline = time.monotonic() + 30
    while not path.exists():
        if time.monotonic() >= deadline:
            raise AssertionError(f"PTY never created {path.name}")
        time.sleep(0.01)


with (HOME / "queries.jsonl").open("w"):
    pass

for method, ident, params in requests():
    result = {}
    if method == "initialize":
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/working-directory/get":
        result = {"cwd": os.getcwd()}
    elif method == "session/query":
        text = params["contentBlocks"][0]["text"]
        with (HOME / "queries.jsonl").open("a") as log:
            log.write(json.dumps(text) + "\n")
        assert text == "inspect", text
        sdk.admit(params["sessionId"], text)
        result = {"kind": "prompt", "messageId": "runs-receipt"}
    elif method == "session/wait":
        session = params["sessionId"]
        # Run 1.
        tool(session, "alpha")
        tool(session, "beta")
        sdk.reply(session, [{"type": "text", "text": "between one"}])
        # Run 2.
        tool(session, "gamma")
        tool(session, "delta")
        sdk.reply(session, [{"type": "text", "text": "between two"}])
        # Run 3: a failed call plus a call whose result arrives while the
        # inspector is focused.
        tool(session, "epsilon", error=True)
        tool(session, "late", pending=True)
        (HOME / "late-started").touch()
        wait_for(HOME / "release-late")
        tool(session, "late")
        sdk.reply(session, [{"type": "text", "text": "final-reply"}])
        sdk.finish(session)
        (HOME / "late-delivered").touch()
    elif method == "shutdown":
        result = {}
    else:
        raise AssertionError(method)
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        break
