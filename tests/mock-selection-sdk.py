#!/usr/bin/env python3
"""Deterministic transcript fixture for native selection/copy PTY tests."""
import json
from pathlib import Path
import socket
import sys
import time

from sdk_script import Session, requests

PAGE_LINES = "\n".join(f"page-line-{index:03}" for index in range(60))
FIXTURE = f"""Selection fixture start.

```sh
printf 'alpha|beta' | sed 's/a/b/'
echo 'alpha   beta   gamma   delta   epsilon   zeta   eta   theta   iota   kappa'
    indented   code   with   repeated   spaces   across   the   wrap   boundary   and   more
  --path=/Users/example/a/very/long/path/that/wraps/on/narrow/terminals/end-of-path
```

Unicode: 漢字 🧠 e\u0301 done.

```text
{PAGE_LINES}
```
"""

LIVE = "Stream anchor: alpha beta\n\nStream endpoint: original ending\n\nStream tail: still live"
APPEND = " and growing\n\n" + "\n\n".join(f"new stream row {n:02}" for n in range(30))
# Make the final source differ inside the selected range, not just at the tail.
COMMITTED = (LIVE + APPEND).replace("original ending", "rewritten ending") + "\n\nStream commit visible."


def gate(name):
    # Advance only after the test has established the mouse and screen state.
    path = Path.home() / f"selection-{name}"
    deadline = time.monotonic() + 20
    while not path.exists():
        if time.monotonic() >= deadline:
            raise AssertionError(f"selection fixture waiting for {name}")
        time.sleep(0.01)


def send_bridge(frame):
    bridge.sendall((json.dumps({"jsonrpc": "2.0", **frame}) + "\n").encode())


def stream(session, kind, **data):
    params = {"sessionId": session, "attemptId": f"{session}:selection", "kind": kind, **data}
    send_bridge({"method": "session/stream", "params": params})


# Rust passes its generated bridge patch to Harness as the final --patch.
patch = Path(sys.argv[-1])
assert patch.name == "bridge.yml" and sys.argv[-2] == "--patch", sys.argv[1:]
bridge = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
bridge.settimeout(10)
bridge.connect(str(patch.with_name("bridge.sock")))
send_bridge({"method": "bridge/ready", "params": {"version": 6, "commands": []}})
with bridge.makefile("rb") as messages:
    watch = json.loads(messages.readline())
assert watch["method"] == "work/watch", watch
send_bridge({"id": watch["id"], "result": {"sessionId": watch["params"]["sessionId"],
                                          "available": True, "revision": 0, "counts": {}}})

sdk = Session()
prompt = None
for method, ident, params in requests():
    result = {}
    if method == "initialize":
        result = {"serverInfo": {"name": "deepseek-harness-sdk-runtime", "version": "0.0.1"}}
    elif method == "session/working-directory/get":
        # Background context-meter refresh probes the session directory first.
        result = {"cwd": str(Path.home())}
    elif method == "session/query":
        prompt = params["contentBlocks"][0]["text"]
        assert prompt in ("selection-fixture", "selection-stream"), prompt
        sdk.admit(params["sessionId"], prompt)
        result = {"kind": "prompt", "messageId": f"{prompt}-receipt"}
    elif method == "session/wait":
        session = params["sessionId"]
        if prompt == "selection-fixture":
            sdk.reply(session, [{"type": "text", "text": FIXTURE}])
            sdk.finish(session)
        else:
            assert prompt == "selection-stream", prompt
            stream(session, "start", startOffset=sdk.seq + 1)
            stream(session, "text", text=LIVE)
            gate("append")
            stream(session, "text", text=APPEND)
            # The footer marker follows the delta on the same socket, so seeing
            # it proves the app processed the append without relying on sleeps.
            send_bridge({"method": "work/changed", "params": {"sessionId": session,
                         "available": True, "revision": 1, "counts": {"jobs": 1}}})
            gate("commit")
            sdk.reply(session, [{"type": "text", "text": COMMITTED}])
            stream(session, "end", outcome={
                "kind": "committed", "eventType": "assistant/message", "seq": sdk.seq})
            sdk.finish(session)
    elif method == "shutdown":
        pass
    else:
        raise AssertionError(method)
    sdk.send({"id": ident, "result": result})
    if method == "shutdown":
        break
bridge.close()
