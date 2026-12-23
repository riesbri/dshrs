#!/usr/bin/env python3
"""Scripted SDK + bridge for tests/pty-steer-pending.py.

Scenarios are selected with STEER_SCENARIO:
- confirm: one held turn, committed/live old stream, insertion, receipt,
  claim, old-stream deltas/commit, then the durable authoritative user/message.
- rewrite: the durable user/message carries a different identity/content;
  only the rewritten content may appear in the transcript.
- reject: a claim splice is followed by durable turn/end blocked with no
  user/message; the frontend must not show a false transcript copy and must
  restore the hidden draft.
- order: a local steer and external prepend/middle insertions exercise Harness
  next-step order through claim and confirmation.

Only the expected outbound messages are accepted.
"""
import json
import os
from pathlib import Path
import sys
import threading
import time

from sdk_script import Bridge, Session, requests

HOME = Path(os.environ["DSH_HOME"])
SCENARIO = os.environ.get("STEER_SCENARIO", "confirm")
LOCAL_TEXT = {
    "confirm": "PLEASE-STEER",
    "rewrite": "ORIGINAL-STEER",
    "reject": "REJECT-ME",
    "order": "FIRST-ORDER",
}[SCENARIO]
STEER_ID = "pty-steer-message-id"
LOCK = threading.Lock()
STATE = {
    "queries": 0,
    "steers": 0,
    "durable_steers": 0,
    "steer_params": None,
}
sdk = Session()
session_id = None
started = False


def write_outbound():
    with LOCK:
        data = dict(STATE)
    (HOME / "steer-outbound.json").write_text(json.dumps(data))


def gate(name):
    path = HOME / f"steer-{name}"
    deadline = time.monotonic() + 20
    while not path.exists():
        if time.monotonic() >= deadline:
            raise AssertionError(f"steer fixture waiting for {name}")
        time.sleep(0.01)


def steer_message(message_id, text):
    return {
        "id": message_id,
        "role": "user",
        "source": {"kind": "user"},
        "content": [{"type": "text", "text": text}],
    }


def user_message(message_id, text):
    return sdk.event(
        session_id,
        "user/message",
        {
            "id": message_id,
            "source": {"kind": "user"},
            "content": [{"type": "text", "text": text}],
        },
    )


def claim(removed):
    sdk.event(
        session_id,
        "agent/inbox/spliced",
        {"target": "next-step", "start": 0, "removedCount": removed, "inserted": []},
    )


def finish_confirm_flow():
    gate("deltas")
    bridge.stream(
        session_id,
        "text",
        text="\n\nOLD-STREAM-DELTA-1\n\nOLD-STREAM-DELTA-2",
    )
    gate("commit")
    committed = "COMMITTED-STREAM-ONE\n\nCOMMITTED-STREAM-TWO"
    sdk.reply(session_id, [{"type": "text", "text": committed}])
    bridge.stream(session_id, "end", seq=sdk.seq)
    gate("claim")
    claim(1)
    with LOCK:
        STATE["durable_steers"] += 1
    write_outbound()
    gate("confirm")
    user_message(STEER_ID, LOCAL_TEXT)


def finish_rewrite_flow():
    gate("claim")
    claim(1)
    with LOCK:
        STATE["durable_steers"] += 1
    write_outbound()
    gate("confirm")
    # Hook rewrote both identity and content. Only REWRITTEN-STEER is durable.
    user_message("rewritten-identity", "REWRITTEN-STEER")


def finish_reject_flow():
    gate("claim")
    claim(1)
    gate("reject")
    sdk.event(
        session_id,
        "turn/end",
        {"turn": 1, "reason": {"kind": "blocked"}},
    )
    sdk.status(session_id, "idle")


def finish_order_flow():
    gate("prepend")
    sdk.event(
        session_id,
        "agent/inbox/spliced",
        {
            "target": "next-step",
            "start": 0,
            "inserted": [steer_message("ext-prepend", "PREPEND-STEER")],
        },
    )
    gate("middle")
    # Inbox is now [PREPEND-STEER, FIRST-ORDER]; insert before FIRST-ORDER.
    sdk.event(
        session_id,
        "agent/inbox/spliced",
        {
            "target": "next-step",
            "start": 1,
            "inserted": [steer_message("ext-middle", "MIDDLE-STEER")],
        },
    )
    gate("claim")
    claim(3)
    with LOCK:
        STATE["durable_steers"] += 3
    write_outbound()
    gate("confirm")
    for message_id, text in [
        ("ext-prepend", "PREPEND-STEER"),
        ("ext-middle", "MIDDLE-STEER"),
        (STEER_ID, LOCAL_TEXT),
    ]:
        user_message(message_id, text)


def history(_params):
    return {"events": [], "hasMore": False, "cursor": None}


def session_info(_params):
    return {
        "current": {"provider": "fixture", "model": "fixture"},
        "model": {"contextWindow": 128000, "efforts": [], "defaultEffort": "low"},
        "title": "steer pending fixture",
        "workingDirectory": str(HOME),
        "permissions": {"currentValue": "ask"},
    }


def steer(params):
    with LOCK:
        if STATE["steers"] != 0:
            raise AssertionError(f"duplicate session/steer: {params}")
        if params.get("text") != LOCAL_TEXT or not params.get("sessionId"):
            raise AssertionError(f"unexpected session/steer: {params}")
        STATE["steers"] += 1
        STATE["steer_params"] = params
    write_outbound()
    if SCENARIO == "order":
        # Insert the local steer immediately (append, start 0 on an empty inbox)
        # so Python can layer the external prepend and middle insert around it.
        sdk.event(
            session_id,
            "agent/inbox/spliced",
            {
                "target": "next-step",
                "start": 0,
                "inserted": [steer_message(STEER_ID, LOCAL_TEXT)],
            },
        )
        threading.Thread(target=finish_order_flow, daemon=True).start()
        return {"accepted": True}
    gate("insert")
    local_id = "old-identity" if SCENARIO == "rewrite" else STEER_ID
    sdk.event(
        session_id,
        "agent/inbox/spliced",
        {
            "target": "next-step",
            "start": 0,
            "inserted": [steer_message(local_id, LOCAL_TEXT)],
        },
    )
    gate("receipt")
    flow = {
        "confirm": finish_confirm_flow,
        "rewrite": finish_rewrite_flow,
        "reject": finish_reject_flow,
    }[SCENARIO]
    threading.Thread(target=flow, daemon=True).start()
    return {"accepted": True}


bridge = Bridge(
    sys.argv,
    handlers={
        "session/history": history,
        "session/info": session_info,
        "session/steer": steer,
    },
)


def begin_turn(session):
    if SCENARIO == "confirm":
        sdk.reply(session, [{"type": "text", "text": "FIRST-REPLY"}])
        offset = sdk.seq + 1
        bridge.stream(session, "start", seq=offset)
        bridge.stream(
            session,
            "text",
            text="LIVE-PARAGRAPH-ONE\n\nLIVE-PARAGRAPH-TWO\n\nLIVE-PARAGRAPH-THREE",
        )
    else:
        sdk.reply(session, [{"type": "text", "text": "FIRST-REPLY"}])


for method, ident, params in requests():
    result = {}
    if method == "initialize":
        result = {
            "serverInfo": {
                "name": "deepseek-harness-sdk-runtime",
                "version": "0.0.1",
            }
        }
    elif method == "session/working-directory/get":
        result = {"cwd": str(HOME)}
    elif method == "session/query":
        text = params["contentBlocks"][0]["text"]
        with LOCK:
            if STATE["queries"] != 0:
                raise AssertionError(f"duplicate session/query: {text}")
            if text != "PTY_STEER_HOLD":
                raise AssertionError(f"unexpected session/query: {text}")
            STATE["queries"] += 1
        session_id = params["sessionId"]
        sdk.admit(session_id, text)
        write_outbound()
        result = {"kind": "prompt", "messageId": "pty-steer-prompt-receipt"}
    elif method == "session/wait":
        if not started:
            started = True
            begin_turn(params["sessionId"])
        continue  # keep the turn running
    elif method == "shutdown":
        pass
    else:
        raise AssertionError(method)
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        write_outbound()
        break

bridge.socket.close()
