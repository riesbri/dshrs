#!/usr/bin/env python3
"""Scripted SDK for visual checks: reasoning, a tool call, todos, a rich Markdown
reply, `/compact`, and Harness-side queueing of prompts sent while a turn runs.

DEMO_DELAY (seconds) paces each step so the busy state can be seen.
"""
import os
import queue
import threading
import time

from sdk_script import Session, requests

REPLY = """Here is a quick overview of the **project layout**:

## Modules

- `app.rs` keeps presentation state
- `view.rs` draws the screen
  1. transcript
  2. composer

| file | lines | role |
|------|------:|------|
| app.rs | 420 | state |
| view.rs | 260 | drawing |

```rust
fn main() {
    println!("hello");
}
```

> Harness owns the session; Rust owns the terminal.

See [the docs](https://example.com/docs) for more."""

delay = float(os.environ.get("DEMO_DELAY", "0"))
sdk = Session()
inbox = []
turns = queue.Queue()
idle = threading.Event()
idle.set()
lock = threading.Lock()


def turn(session, first):
    sdk.event(session, "turn/start", {"turn": 1})
    with lock:
        consumed = len(inbox)
        inbox.clear()
    sdk.event(session, "agent/inbox/spliced", {"target": "next-turn", "start": 0, "removedCount": consumed, "inserted": []})
    if not first:
        time.sleep(delay)
        sdk.reply(session, [{"type": "text", "text": "Next, wire **approvals** and *attachments*."}], {"inputTokens": 300, "outputTokens": 20})
        sdk.event(session, "turn/end", {"turn": 2, "reason": {"kind": "completed"}})
        return
    sdk.event(session, "session/title", {"title": "Explain the layout"})
    sdk.reply(session, [{"type": "reasoning", "text": "The user wants an overview.\nI should list the files first."},
                        {"type": "tool-call", "id": "c1", "name": "bash", "arguments": "{}"}],
              {"inputTokens": 1200, "outputTokens": 80, "cacheReadTokens": 9000})
    sdk.event(session, "tool/call", {"callId": "c1", "name": "bash", "arguments": "{\"command\": \"wc -l src/*.rs\"}"})
    time.sleep(delay)
    sdk.event(session, "tool/result", {"message": {"toolCallId": "c1", "isError": False, "content": [{"type": "text", "text": "\n".join(f"  {n * 40} src/file{n}.rs" for n in range(1, 10))}]}})
    sdk.event(session, "todo/write", {"todos": [{"content": "Read the modules", "status": "completed"},
                                                 {"content": "Summarize the layout", "status": "in_progress"},
                                                 {"content": "Suggest next steps", "status": "pending"}]})
    time.sleep(delay)
    sdk.reply(session, [{"type": "text", "text": REPLY}], {"inputTokens": 1500, "outputTokens": 420})
    sdk.event(session, "turn/end", {"turn": 1, "reason": {"kind": "completed"}})


def worker():
    first = True
    while True:
        session = turns.get()
        turn(session, first)
        first = False
        with lock:
            more = bool(inbox)
        if more:
            turns.put(session)
        else:
            sdk.status(session, "idle")
            idle.set()


threading.Thread(target=worker, daemon=True).start()
waits = []
for method, ident, params in requests():
    result = {}
    session = params.get("sessionId")
    if method == "session/query":
        text = params["contentBlocks"][0]["text"]
        if text.startswith("/compact"):
            result = {"kind": "command", "execution": {"commandId": "c1", "result": {"kind": "success", "text": "Compacted 4 history items (~4115 tokens)."}}}
        else:
            with lock:
                start = len(inbox)
                inbox.append(text)
            sdk.event(session, "agent/inbox/spliced", {"target": "next-turn", "start": start, "inserted": [{"content": [{"type": "text", "text": text}]}]})
            if idle.is_set():
                idle.clear()
                sdk.status(session, "running")
                turns.put(session)
            result = {"kind": "prompt", "messageId": f"m{ident}"}
    elif method == "session/wait":
        def answer(ident=ident):
            idle.wait()
            sdk.send({"id": ident, "result": {}})
        threading.Thread(target=answer, daemon=True).start()
        continue
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        break
