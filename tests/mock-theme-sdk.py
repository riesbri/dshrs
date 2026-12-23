#!/usr/bin/env python3
"""Isolated SDK fixture; the PTY driver releases the question after preview."""
import json
import os
import sys
import threading

from sdk_script import Session

sdk = Session()
question_answered = False


def ask(session):
    with open(os.environ["THEME_QUESTION_FIFO"], "rb") as trigger:
        assert trigger.read(1) == b"?"
    sdk.send({"id": "theme-question", "method": "user-question/ask", "params": {
        "sessionId": session, "requestId": "theme-question", "questions": [{
            "id": "theme-question", "question": "Interrupted theme preview?",
            "options": [{"label": "Yes"}],
        }],
    }})


for line in sys.stdin:
    request = json.loads(line)
    method, ident, params = request.get("method"), request["id"], request.get("params") or {}
    result = {}
    if method is None:
        assert ident == "theme-question" and request["result"] == {"cancelled": True}, request
        question_answered = True
        continue
    if method == "initialize":
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/query":
        text = params["contentBlocks"][0]["text"]
        assert text == "palette-marker", text
        sdk.admit(params["sessionId"], text)
        result = {"kind": "prompt", "messageId": "palette-receipt"}
    elif method == "session/wait":
        session = params["sessionId"]
        sdk.reply(session, [{"type": "text", "text": "palette-ready"}])
        sdk.finish(session)
        threading.Thread(target=ask, args=(session,), daemon=True).start()
    elif method == "shutdown":
        assert question_answered, "the frontend did not dismiss the mock question"
    else:
        raise AssertionError(method)
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        break
