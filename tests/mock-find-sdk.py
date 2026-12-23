#!/usr/bin/env python3
"""Scripted SDK for local find: a folded shell run whose output contains E0425
on line 30, a later reply mentioning E0425, and a second turn that only
answers when the preserved draft is continued and sent."""
from sdk_script import Session, requests

sdk = Session()
turn = 0
for method, ident, params in requests():
    result = {}
    if method == "initialize":
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/query":
        text = params["contentBlocks"][0]["text"]
        expected = "seed transcript" if turn == 0 else "draft keep-tail"
        assert text == expected, (text, expected)
        turn += 1
        sdk.admit(params["sessionId"], text)
        result = {"kind": "prompt", "messageId": f"find-receipt-{turn}"}
    elif method == "session/wait":
        session = params["sessionId"]
        if turn == 1:
            sdk.event(session, "tool/call", {
                "callId": "check-1", "name": "bash",
                "arguments": '{"command":"cargo check"}'})
            lines = [f"line {n:02d}: ok" for n in range(1, 501)]
            lines[449] = "line 450: compiler-error-marker E0425 cannot find value"
            sdk.event(session, "tool/result", {"message": {
                "toolCallId": "check-1", "isError": False, "content": [
                    {"type": "text", "text": "\n".join(lines)}]}})
            table = ["| row | note |", "|---|---|"]
            table += [f"| {n} | ok row {n} |" for n in range(1, 40)]
            table.append("| 40 | table-error E0425 tail |")
            reply = "Later note: reply-error E0425 is resolved.\n\n" + "\n".join(table) + "\n"
            sdk.reply(session, [{"type": "text", "text": reply}])
            sdk.finish(session)
        elif turn == 2:
            sdk.reply(session, [{"type": "text", "text": "draft-continued"}])
            sdk.finish(session)
    elif method != "shutdown":
        raise AssertionError(method)
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        assert turn == 2, turn
        break
