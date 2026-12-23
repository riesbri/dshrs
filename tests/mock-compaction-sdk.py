#!/usr/bin/env python3
"""Scripted SDK for the compaction PTY check (pinned compaction event shapes).

- `/compact`: a manual attempt between turns. Its lifecycle events carry the
  command id; the command reply reports the outcome in Harness's words.
- `auto-ok`: an automatic attempt inside the turn, then the turn's reply.
- `auto-fail`: an automatic attempt that ends with an error (and a duplicate
  end that must be ignored), then the turn's reply.

Each attempt stays open long enough for the frontend to show it as live.

With MOCK_COMPACTION_BRIDGE=1 the fixture also connects the bridge, and a
second `/compact` stays open until the frontend sends
`session/compaction/cancel` for exactly that attempt; it then ends the way
pinned Harness does (an error end, then the command's own "Compaction
cancelled." result).
"""
import os
import sys
import threading
import time

from sdk_script import Bridge, Session, requests

HOLD = 1.5
sdk = Session()
prompts = []
commands = []
cancels = []
cancelled = threading.Event()
bridged = os.environ.get("MOCK_COMPACTION_BRIDGE") == "1"


def cancel(params):
    cancels.append(params)
    open_attempt = len(commands) == 2 and not cancelled.is_set()
    hit = open_attempt and params.get("compactionId") == "manual-2"
    if hit:
        cancelled.set()
    return {"compactionId": params.get("compactionId"), "cancelled": hit}


if bridged:
    Bridge(sys.argv, {"session/compaction/cancel": cancel})


def attempt(session, ident, turn, command=None, error=None):
    lifecycle = {"compactionId": ident, "turn": turn}
    if command:
        lifecycle["sourceCommandId"] = command
    sdk.event(session, "compaction/start", lifecycle)
    time.sleep(HOLD)
    if error is None:
        sdk.event(session, "compaction/summary", {
            **lifecycle, "summary": [{"type": "text", "text": "summary"}],
            "shadowedRange": {"start": 1, "end": 4}, "shadowedSeqs": [1, 2, 3, 4],
            "shadowedTokenCount": 900, "provider": "fixture", "model": "fixture"})
        sdk.event(session, "compaction/end", lifecycle)
    else:
        sdk.event(session, "compaction/end", {**lifecycle, "error": error})
        sdk.event(session, "compaction/end", {**lifecycle, "error": error})


for method, ident, params in requests():
    result = {}
    if method == "initialize":
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/working-directory/get":
        # With the bridge, the context meter probes the session directory.
        result = {"cwd": os.path.expanduser("~")}
    elif method == "session/query":
        session = params["sessionId"]
        text = params["contentBlocks"][0]["text"]
        if text == "/compact":
            commands.append(text)
            command = f"cmd-fixture-{len(commands)}"
            sdk.event(session, "command/run", {
                "commandId": command, "name": "compact", "args": "", "source": {"kind": "user"}})
            if len(commands) == 1:
                attempt(session, "manual-1", None, command=command)
                kind, done = "success", "Compacted 4 history items (~900 tokens)."
            else:
                assert bridged, "a second /compact is only scripted with the bridge"
                lifecycle = {"compactionId": "manual-2", "turn": None, "sourceCommandId": command}
                sdk.event(session, "compaction/start", lifecycle)
                assert cancelled.wait(20), f"no cancel for the open attempt: {cancels}"
                sdk.event(session, "compaction/end", {**lifecycle, "error": "Request aborted"})
                kind, done = "error", "Compaction cancelled."
            sdk.event(session, "command/done", {"commandId": command, "kind": kind, "text": done})
            result = {"kind": "command", "execution": {
                "commandId": command, "result": {"kind": kind, "text": done}}}
        else:
            assert text in ("auto-ok", "auto-fail"), text
            prompts.append(text)
            sdk.admit(session, text)
            result = {"kind": "prompt", "messageId": f"receipt-{len(prompts)}"}
    elif method == "session/wait":
        session = params["sessionId"]
        if prompts:
            last = prompts[-1]
            if last == "auto-ok":
                attempt(session, "auto-1", 1)
            else:
                attempt(session, "auto-2", 1, error="summarizer: timeout")
            sdk.reply(session, [{"type": "text", "text": f"{last}-reply"}])
            sdk.finish(session)
    elif method != "shutdown":
        raise AssertionError(method)
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        assert commands == ["/compact"] * (2 if bridged else 1), commands
        if bridged:
            # One Esc, one cancel, naming the open attempt.
            assert [c["compactionId"] for c in cancels] == ["manual-2"], cancels
            assert all(c["sessionId"] == cancels[0]["sessionId"] for c in cancels), cancels
        else:
            assert cancels == [], cancels
        assert prompts == ([] if bridged else ["auto-ok", "auto-fail"]), prompts
        # Tell the PTY check every assertion above held.
        with open(os.environ["MOCK_COMPACTION_DONE"], "w") as done:
            done.write("ok\n")
        break
