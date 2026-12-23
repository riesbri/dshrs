#!/usr/bin/env python3
"""Strict scripted SDK for the PTY smoke: expects prompt-1..3, replies twice (duplicated), then not at all."""
from sdk_script import Session, requests

sdk = Session()
turn = 0
commands = []
for method, ident, params in requests():
    result = {}
    if method == "initialize":
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/query":
        text = params["contentBlocks"][0]["text"]
        if text == "/compact":
            assert not commands, commands
            commands.append(text)
            result = {"kind": "command", "execution": {
                "commandId": "compact-1", "result": {
                    "kind": "success", "text": "Compacted fixture items"}}}
        else:
            assert text == f"prompt-{turn + 1}", text
            turn += 1
            sdk.admit(params["sessionId"], text)
            result = {"kind": "prompt", "messageId": f"receipt-{turn}"}
    elif method == "session/wait":
        session = params["sessionId"]
        if turn == 1:
            for label in ("first", "second"):
                sdk.event(session, "tool/call", {
                    "callId": label, "name": "read_file", "arguments": f'{{"path":"{label}.txt"}}'})
                sdk.event(session, "tool/result", {"message": {
                    "toolCallId": label, "content": [
                        {"type": "text", "text": "\n".join(f"{label}-{n}" for n in range(1, 9))}]}})
        if 0 < turn < 3:
            sdk.reply(session, [{"type": "text", "text": f"fixture-reply-{turn}"}])
            sdk.seq -= 1
            sdk.reply(session, [{"type": "text", "text": f"fixture-reply-{turn}"}])
        if turn:
            sdk.finish(session)
    elif method != "shutdown":
        raise AssertionError(method)
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        assert turn == 3, turn
        assert commands == ["/compact"], commands
        break
