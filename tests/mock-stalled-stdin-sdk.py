#!/usr/bin/env python3
"""Scripted SDK for the SDK stdin backpressure regression.

A "stall" prompt completes normally. After acknowledging its session/wait,
write a marker, observe (but do not consume) the next request's first byte,
and stop reading until the test opens the gate. The fixture keeps stdout open.
"""
import json
import os
import subprocess
import sys
import time
from pathlib import Path

from sdk_script import Session


home = Path.home()
sdk = Session()
stall = False


def marker(name, value=""):
    path = home / name
    temp = path.with_suffix(".tmp")
    temp.write_text(str(value))
    temp.replace(path)


def await_gate(name):
    while not (home / name).exists():
        time.sleep(0.01)


if (home / "retain-stdin").exists():
    # Hold the same read descriptor without reading or retaining Harness stdout.
    # The test releases the descendant after the frontend has exited.
    code = """
from pathlib import Path
import time
end = time.monotonic() + 20
while not Path('descendant-release').exists() and time.monotonic() < end:
    time.sleep(0.01)
Path('descendant-done').touch()
"""
    descendant = subprocess.Popen([sys.executable, "-c", code], stdin=0,
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                  start_new_session=True, cwd=home)
    marker("descendant-pid", descendant.pid)
marker("sdk-pid", os.getpid())
for line in sys.stdin.buffer:
    frame = json.loads(line)
    method, ident, params = frame["method"], frame["id"], frame.get("params") or {}
    result = {}
    if method == "initialize":
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/working-directory/get":
        result = {"cwd": str(home)}
    elif method == "session/query":
        session = params["sessionId"]
        blocks = params["contentBlocks"]
        text = next((block["text"] for block in blocks if block.get("type") == "text"), "")
        images = sum(1 for block in blocks if block.get("type") == "image")
        if text in {"stall", "after stall", "successor"}:
            with (home / "sdk-queries").open("a") as log:
                print(json.dumps({"session": session, "text": text, "images": images}), file=log)
        sdk.admit(session, text)
        sdk.send({"id": ident, "result": {"kind": "prompt", "messageId": f"stdin-{ident}"}})
        sdk.reply(session, [{"type": "text", "text": f"received {text} with {images} image(s)"}])
        sdk.finish(session)
        stall = text == "stall"
        continue
    elif method == "session/wait":
        sdk.send({"id": ident, "result": result})
        if stall:
            stall = False
            marker("stall-armed")
            # The frontend does not type the stalled request until stall-armed.
            # peek may buffer some bytes, but 256 KiB of base64 still cannot
            # fit in that buffer and the pipe after we stop consuming.
            if sys.stdin.buffer.peek(1):
                marker("stall-started")
                await_gate("stall-release")
        continue
    elif method == "shutdown":
        sdk.send({"id": ident, "result": result})
        break
    sdk.send({"id": ident, "result": result})
