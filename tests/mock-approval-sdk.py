#!/usr/bin/env python3
"""Mock SDK for tests/pty-claude-keys.py: every prompt asks for one approval.

A prompt containing "edit" proposes a file edit, any other a long command.
Each approval answer and prompt is appended to $HOME/sdk.log as JSON.
"""
import json
import os
import sys
import threading
import time
from pathlib import Path

from sdk_script import Session

sdk = Session()
LOG = Path(os.environ["HOME"]) / "sdk.log"
COMMAND = "\n".join(f"echo step-{number:02}" for number in range(1, 41)) + "\nrm -rf important"
EDIT = {"file_path": "src/main.rs", "old_string": "let a = 1;", "new_string": "let a = 2;"}


def log(entry):
    with LOG.open("a") as out:
        out.write(json.dumps(entry) + "\n")


def turn(session, text):
    name, arguments = ("edit", EDIT) if "edit" in text else ("bash", {"command": COMMAND})
    arguments = json.dumps(arguments)
    sdk.reply(session, [{"type": "tool-call", "id": "c1", "name": name, "arguments": arguments}])
    sdk.event(session, "tool/call", {"callId": "c1", "name": name, "arguments": arguments})
    time.sleep(0.1)
    sdk.send({"method": "approval/request", "id": "ap1",
              "params": {"sessionId": session, "callId": "c1", "toolName": name}})


for line in sys.stdin:
    request = json.loads(line)
    method, ident, params = request.get("method"), request.get("id"), request.get("params") or {}
    if method is None:
        log({"answer": request.get("result")})
        continue
    result = {}
    if method == "initialize":
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/working-directory/get":
        result = {"cwd": os.getcwd()}
    elif method == "session/query":
        text = params["contentBlocks"][0]["text"]
        log({"prompt": text})
        sdk.admit(params["sessionId"], text)
        result = {"kind": "prompt", "messageId": "m1"}
        threading.Thread(target=turn, args=(params["sessionId"], text), daemon=True).start()
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        break
