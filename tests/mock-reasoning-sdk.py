#!/usr/bin/env python3
"""Isolated SDK/bridge fixture for Shift+Tab reasoning effort cycling."""
import json
import os
from pathlib import Path
import socket
import sys
import threading
import time

from sdk_script import Session

sdk = Session()
HOME = Path.home()
BRIDGE_REQUESTS = 0
REJECT_AT = 5
LOCK = threading.Lock()
SELECTED = None

EFFORTS = [
    {"id": "off", "name": "Off", "description": "No reasoning."},
    {"id": "low", "name": "Low", "description": "Fast."},
    {"id": "high", "name": "High", "description": "Deep."},
]


def send_bridge(frame):
    bridge.sendall((json.dumps({"jsonrpc": "2.0", **frame}) + "\n").encode())


def wait_for_confirm(count):
    path = HOME / f"reasoning-confirm-{count}"
    deadline = time.monotonic() + 20
    while not path.exists():
        if time.monotonic() >= deadline:
            raise AssertionError(f"reasoning fixture waiting for confirm {count}")
        time.sleep(0.01)


def bridge_loop():
    global BRIDGE_REQUESTS, SELECTED
    with bridge.makefile("rb") as messages:
        for line in messages:
            request = json.loads(line)
            method = request.get("method")
            ident = request["id"]
            params = request.get("params") or {}
            if method == "work/watch":
                # The app has processed bridge/ready and can serve controls.
                (HOME / "reasoning-bridge").touch()
                result = {
                    "sessionId": params["sessionId"],
                    "available": True,
                    "revision": 0,
                    "counts": {},
                }
            elif method == "session/history":
                result = {"events": [], "hasMore": False}
            elif method == "session/info":
                result = {
                    "current": {
                        "provider": "fixture",
                        "model": "fixture",
                        **({"reasoningEffort": SELECTED} if SELECTED else {}),
                    },
                    "model": {
                        "contextWindow": 128000,
                        "efforts": EFFORTS,
                        "defaultEffort": "low",
                    },
                    "title": "reasoning fixture",
                    "workingDirectory": str(HOME),
                    "permissions": {"currentValue": "ask"},
                }
            elif method == "session/model":
                with LOCK:
                    BRIDGE_REQUESTS += 1
                    count = BRIDGE_REQUESTS
                (HOME / f"reasoning-request-{count}").touch()
                wait_for_confirm(count)
                if count == REJECT_AT:
                    send_bridge({
                        "id": ident,
                        "error": {"message": "unsupported reasoning effort"},
                    })
                    continue
                SELECTED = params.get("reasoningEffort")
                send_bridge({
                    "id": ident,
                    "result": {
                        "current": {
                            "provider": params["provider"],
                            "model": params["model"],
                            **({"reasoningEffort": SELECTED} if SELECTED else {}),
                        }
                    },
                })
                sdk.event(params["sessionId"], "model/selection", {
                    "provider": params["provider"],
                    "model": params["model"],
                    **({"reasoningEffort": SELECTED} if SELECTED else {}),
                })
                continue
            else:
                raise AssertionError(method)
            send_bridge({"id": ident, "result": result})


# Rust passes its generated bridge patch as the final --patch.
patch = Path(sys.argv[-1])
assert patch.name == "bridge.yml" and sys.argv[-2] == "--patch", sys.argv[1:]
bridge = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
bridge.settimeout(10)
bridge.connect(str(patch.with_name("bridge.sock")))
send_bridge({"method": "bridge/ready", "params": {"version": 6, "commands": []}})
threading.Thread(target=bridge_loop, daemon=True).start()

for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    ident = request["id"]
    params = request.get("params") or {}
    assert method is not None, request
    result = {}
    if method == "initialize":
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/working-directory/get":
        result = {"cwd": str(HOME)}
    elif method == "shutdown":
        pass
    else:
        raise AssertionError(method)
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        break
