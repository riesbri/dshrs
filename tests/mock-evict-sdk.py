#!/usr/bin/env python3
"""Scripted SDK for the eviction PTY test (tests/pty-evict.py).

`cells A B D` replies with A numbered assistant messages ("cell 0001" ...),
waits D seconds with the turn still running, then sends B more and ends the
turn: Harness output arriving while the user reads history.
"""
import time

from sdk_script import Session, requests

sdk = Session()
pending = None
for method, ident, params in requests():
    result = {}
    if method == "initialize":
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/query":
        text = params["contentBlocks"][0]["text"]
        pending = [int(value) for value in text.split()[1:]]
        sdk.admit(params["sessionId"], text)
        result = {"kind": "prompt", "messageId": "evict-1"}
    elif method == "session/wait" and pending:
        session = params["sessionId"]
        first, more, pause = pending
        pending = None
        for n in range(1, first + 1):
            sdk.reply(session, [{"type": "text", "text": f"cell {n:04}"}])
        time.sleep(pause)
        for n in range(first + 1, first + more + 1):
            sdk.reply(session, [{"type": "text", "text": f"cell {n:04}"}])
        sdk.finish(session)
    elif method == "shutdown":
        sdk.send({"id": ident, "result": result})
        break
    sdk.send({"id": ident, "result": result})
