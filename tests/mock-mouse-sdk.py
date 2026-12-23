#!/usr/bin/env python3
"""Long transcript fixture dedicated to PTY mouse scrolling tests."""
from sdk_script import Session, requests

sdk = Session()
turn = 0
for method, ident, params in requests():
    result = {}
    if method == "initialize":
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/query":
        text = params["contentBlocks"][0]["text"]
        assert text == f"mouse-fixture-{turn + 1}", text
        turn += 1
        session = params["sessionId"]
        sdk.admit(session, text)
        result = {"kind": "prompt", "messageId": f"mouse-receipt-{turn}"}
    elif method == "session/wait":
        session = params["sessionId"]
        if turn:
            sdk.reply(session, [{"type": "text", "text": "\n".join(f"mouse-output-{n:03}" for n in range(1, 81))}])
            sdk.finish(session)
    elif method == "shutdown":
        assert turn >= 1, turn
    else:
        raise AssertionError(method)
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        break
