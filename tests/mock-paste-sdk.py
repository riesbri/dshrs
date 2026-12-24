#!/usr/bin/env python3
"""Strict SDK fixture for the isolated bracketed-paste PTY regression."""
from sdk_script import Session, requests

sdk = Session()
turn = 0
paste = "alpha\nbeta\ngamma\ndelta\nepsilon\nzeta\neta\ntheta\niota\nkappa"
for method, ident, params in requests():
    result = {}
    if method == "initialize":
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/query":
        text = params["contentBlocks"][0]["text"]
        expected = [
            "before" + paste + "after",
            "left right",
            "see zero\n\ttab\r\n" + paste + "from-editor ok",
            paste,
            "r1\nr2\nr3\nr4",
        ][turn]
        assert text == expected, (repr(text), repr(expected))
        turn += 1
        sdk.admit(params["sessionId"], text)
        result = {"kind": "prompt", "messageId": f"receipt-{turn}"}
    elif method == "session/wait":
        sdk.reply(params["sessionId"], [{"type": "text", "text": f"paste-ok-{turn}"}])
        sdk.finish(params["sessionId"])
    elif method != "shutdown":
        raise AssertionError(method)
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        assert turn == 5, turn
        break
