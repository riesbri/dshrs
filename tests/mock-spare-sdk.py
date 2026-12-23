#!/usr/bin/env python3
"""Scripted Harness for tests/pty-spare.py: records who booted it and what it saw.

`boots` gets one PID per process and `sessions` one row per `initialize`.
SPARE_REFUSE makes it decline to wait, as Harness does with reminders;
SPARE_STUBBORN makes it ignore shutdown and a closed input. A file `hang-up` in
its log directory makes it drop its pipes when claimed, yet keep running.
"""
import json
import os
import signal
import sys
import threading
import time
from pathlib import Path

from sdk_script import Bridge, Session, requests

LOG = Path(os.environ["SPARE_LOG"])


def record(name, row):
    with (LOG / name).open("a") as log:
        log.write(json.dumps(row) + "\n")


def prepare(params):
    assert params == {"provider": "fixture", "model": "fixture"}, params
    if "SPARE_REFUSE" in os.environ:
        return {"refused": "reminders are scheduled"}
    return {"accepted": True}


hung_up = threading.Event()


def hang_up(*_):
    # In the main thread, whose blocked read would keep the pipe open.
    null = os.open(os.devnull, os.O_RDWR)
    os.dup2(null, 0)
    os.dup2(null, 1)
    hung_up.set()
    while True:
        time.sleep(1)


def adopt(params):
    if (LOG / "hang-up").exists():
        (LOG / "hang-up").unlink()
        signal.pthread_kill(threading.main_thread().ident, signal.SIGUSR1)
        assert hung_up.wait(5)
    for name, value in params["env"].items():
        os.environ.pop(name, None) if value is None else os.environ.__setitem__(name, value)
    return {"accepted": True}


signal.signal(signal.SIGUSR1, hang_up)
record("boots", os.getpid())
stubborn = "SPARE_STUBBORN" in os.environ
if stubborn:
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
bridge = Bridge(sys.argv, {"spare/prepare": prepare, "spare/adopt": adopt})
sdk = Session()
for method, ident, params in requests():
    result = {}
    if method == "initialize":
        # The directory it was told and the one it is really in, which tools see.
        record("sessions", {"pid": os.getpid(), "cwd": params["cwd"], "actual": os.getcwd(), "pane": os.environ.get("HERDR_PANE_ID"),
                            "gone": os.environ.get("TERM_SESSION_ID"), "home": os.environ.get("DSH_HOME")})
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/query":
        text = params["contentBlocks"][0]["text"]
        sdk.admit(params["sessionId"], text)
        result = {"kind": "prompt", "messageId": "receipt"}
    elif method == "session/wait":
        sdk.reply(params["sessionId"], [{"type": "text", "text": f"reply from {os.getpid()}"}])
        sdk.finish(params["sessionId"])
    elif method == "shutdown" and stubborn:
        continue
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        break
while stubborn:
    time.sleep(1)
