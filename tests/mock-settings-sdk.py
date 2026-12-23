#!/usr/bin/env python3
"""Scripted settings bridge + SDK fixture for tests/pty-settings.py.

Only bridge settings/describe and settings/update are authoritative; any SDK
session/query is recorded and rejected so /settings can never drift into a
prompt. Scenarios are chosen with PTY_SETTINGS_SCENARIO.
"""
import json
import os
import sys
import threading
import time
from pathlib import Path

from sdk_script import Bridge, Session, requests

HOME = Path(os.environ["HOME"])
SCENARIO = os.environ.get("PTY_SETTINGS_SCENARIO", "")
API = "deepseek-official.modelsTimeoutMs"
ACCOUNT = "deepseek-account.modelsTimeoutMs"
LOCK = threading.Lock()
STATE = {
    API: {"value": 5000.0, "base": 5000.0, "baseSource": "default", "source": "default", "revision": 0},
    ACCOUNT: {"value": 1234.5, "base": 5000.0, "baseSource": "default", "source": "user", "revision": 2},
}


def record(name, data):
    with (HOME / f"{name}.jsonl").open("a") as log:
        print(json.dumps(data), file=log)


def view(setting):
    row = STATE[setting]
    source = "external" if SCENARIO == "readonly" and setting == API else row["source"]
    entry = {
        "id": setting, "value": row["value"], "baseValue": row["base"],
        "baseSource": row["baseSource"], "source": source,
        "revision": row["revision"], "editable": source != "external",
    }
    if source == "external":
        entry["reason"] = "Overridden by a home patch or command-line overlay"
    return entry


def describe(_params):
    record("settings", {"method": "settings/describe"})
    if SCENARIO == "loading":
        time.sleep(0.9)
    if SCENARIO == "unavailable":
        return {"capable": False, "reason": "This Harness profile mounts no settings service", "settings": []}
    with LOCK:
        return {"capable": True, "settings": [view(API), view(ACCOUNT)]}


def update(params):
    record("settings", {"method": "settings/update", **params})
    setting = params.get("id")
    if setting not in STATE or params.get("action") not in {"set", "reset"}:
        raise AssertionError(params)
    with LOCK:
        row = STATE[setting]
        if SCENARIO == "readonly" and setting == API:
            return {
                "outcome": "read-only", "id": setting,
                "reason": "Overridden by a home patch or command-line overlay",
                "setting": view(setting),
            }
        if SCENARIO == "conflict" and setting == API and params["action"] == "set":
            row.update(value=750.0, source="user", revision=5)
            return {"outcome": "conflict", "id": setting, "revision": 5, "setting": view(setting)}
        if params.get("revision") != row["revision"]:
            return {"outcome": "conflict", "id": setting, "revision": row["revision"], "setting": view(setting)}
        if params["action"] == "reset":
            if row["source"] != "user":
                return {"outcome": "unchanged", "id": setting, "setting": view(setting)}
            row.update(value=row["base"], source="default", revision=row["revision"] + 1)
        else:
            if row["value"] == params.get("value"):
                return {"outcome": "unchanged", "id": setting, "setting": view(setting)}
            row.update(value=params["value"], source="user", revision=row["revision"] + 1)
        return {"outcome": "updated", "id": setting, "setting": view(setting)}


bridge = Bridge(sys.argv, handlers={
    "settings/describe": describe,
    "settings/update": update,
    "session/info": lambda params: {
        "sessionId": params.get("sessionId"), "workingDirectory": os.getcwd(),
    },
})
sdk = Session()
for method, ident, params in requests():
    result = {}
    if method == "initialize":
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/working-directory/get":
        result = {"cwd": os.getcwd()}
    elif method == "session/query":
        record("queries", params)
        raise AssertionError("settings must not use the SDK query route")
    elif method in {"session/wait", "shutdown"}:
        pass
    else:
        raise AssertionError(method)
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        (HOME / "clean-shutdown").touch()
        break
