#!/usr/bin/env python3
"""Scripted SDK for the transcript view PTY check: a run of tool calls with a
failure, then a turn whose last reply arrives while the user reads history,
then an edit whose result carries Harness's applied-diff `meta`."""
import threading
import time

from sdk_script import Session, requests

sdk = Session()
turn = 0


def tool(session, label, lines, error=False):
    sdk.event(session, "tool/call", {
        "callId": label, "name": "read_file", "arguments": f'{{"path":"{label}.txt"}}'})
    sdk.event(session, "tool/result", {"message": {
        "toolCallId": label, "isError": error, "content": [
            {"type": "text", "text": "\n".join(f"{label}-line-{n}" for n in range(1, lines + 1))}]}})


def edit(session):
    sdk.event(session, "tool/call", {
        "callId": "edit", "name": "edit", "arguments": '{"file_path":"src/lib.rs"}'})
    sdk.event(session, "tool/result", {
        "message": {"toolCallId": "edit", "isError": False,
                    "content": [{"type": "text", "text": "Edited src/lib.rs"}]},
        "meta": {"operation": "update", "diffs": [{
            "path": "src/lib.rs",
            "oldText": "ctx-a\nold-line\nctx-b",
            "newText": "ctx-a\nnew-line\nctx-b"}]}})


def late_reply(session):
    # Long enough for the test to scroll away from the tail first.
    time.sleep(2.0)
    sdk.reply(session, [{"type": "text", "text": "late-reply-arrived"}])
    sdk.finish(session)


for method, ident, params in requests():
    result = {}
    if method == "initialize":
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/query":
        text = params["contentBlocks"][0]["text"]
        assert text == f"transcript-{turn + 1}", text
        turn += 1
        sdk.admit(params["sessionId"], text)
        result = {"kind": "prompt", "messageId": f"transcript-receipt-{turn}"}
    elif method == "session/wait":
        session = params["sessionId"]
        if turn == 1:
            for label in ("alpha", "beta", "gamma"):
                tool(session, label, 9)
            tool(session, "delta", 3, error=True)
            sdk.reply(session, [{"type": "text", "text": "run-reply"}])
            sdk.finish(session)
        elif turn == 2:
            sdk.reply(session, [{"type": "text", "text": "\n".join(
                f"filler-{n:03}" for n in range(1, 61))}])
            threading.Thread(target=late_reply, args=(session,), daemon=True).start()
        elif turn == 3:
            edit(session)
            sdk.reply(session, [{"type": "text", "text": "edit-reply"}])
            sdk.finish(session)
    elif method != "shutdown":
        raise AssertionError(method)
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        assert turn == 3, turn
        break
