#!/usr/bin/env python3
"""End-to-end check of a subagent's conversation in /work, on the pinned Harness.

Requires DSHRS_PINNED_RUNTIME (an isolated install of the pinned
@deepseek-ai/dsh), pexpect and pyte. A loopback model streams reasoning and is
held in the middle of it. Each run uses fresh HOME/DSH_HOME/XDG/TMPDIR.
"""
import http.server
import json
import os
from pathlib import Path
import re
import sys
import tempfile
import threading
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

ENTER, ESC, DOWN = "\r", "\x1b", "\x1b[B"


class Model(http.server.BaseHTTPRequestHandler):
    """Replies by the last ROLE:<name> in the prompts."""

    release = {"scout": threading.Event(), "critic": threading.Event()}

    def log_message(self, *_):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        text = lambda m: m["content"] if isinstance(m["content"], str) else \
            "".join(part.get("text", "") for part in m["content"] or [])
        messages = body["messages"]
        marked = [i for i, m in enumerate(messages) if m["role"] == "user" and "ROLE:" in text(m)]
        role = re.findall(r"ROLE:(\w+)", text(messages[marked[-1]]))[-1] if marked else ""
        answered = any(m["role"] == "tool" for m in messages[marked[-1] if marked else 0:])
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()

        def send(delta, finish=None):
            chunk = {"id": "x", "object": "chat.completion.chunk", "model": "mock/alpha",
                     "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}
            self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
            self.wfile.flush()

        def call(index, name, arguments):
            send({"tool_calls": [{"index": index, "id": f"{role}-{index}", "type": "function",
                                  "function": {"name": name, "arguments": json.dumps(arguments)}}]})

        send({"role": "assistant"})
        if role == "root" and not answered:
            call(0, "subagent", {"description": "scout", "prompt": "ROLE:scout Find every caller."})
            call(1, "subagent", {"description": "critic", "prompt": "ROLE:critic Review the plan."})
        elif role == "scout" and not answered:
            send({"reasoning_content": "The callers may be in the middleware."})
            call(0, "bash", {"command": "echo found-in-middleware", "description": "Search"})
        elif role in self.release:
            send({"reasoning_content": f"{role} weighs the first half"})
            self.release[role].wait(30)
            send({"reasoning_content": " and then the second half."})
            send({"content": f"{role} is done."})
        else:
            send({"content": "All right."})
        send({}, "tool_calls" if role in ("root", "scout") and not answered else "stop")
        self.wfile.write(b"data: [DONE]\n\n")


class Terminal:
    def __init__(self, child, columns, rows):
        self.child, self.screen = child, pyte.Screen(columns, rows)
        self.stream = pyte.ByteStream(self.screen)

    def text(self):
        return "\n".join(line.rstrip() for line in self.screen.display)

    def shows(self, *wanted, absent=()):
        # Time, not reads: an animation can fill any number of them.
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            text = self.text()
            if all(part in text for part in wanted) and not any(part in text for part in absent):
                return text
            try:
                self.stream.feed(self.child.read_nonblocking(65536, timeout=0.1))
            except pexpect.TIMEOUT:
                pass
        raise AssertionError(f"waiting for {wanted} without {absent}:\n{self.text()}")

    def send(self, keys):
        self.child.send(keys)


def snap(tui, name):
    """Keep a screen for a look at the design: DSHRS_SNAPSHOTS=<directory>."""
    if directory := os.environ.get("DSHRS_SNAPSHOTS"):
        Path(directory, f"{name}.txt").write_text(tui.text())


def run(binary):
    runtime = os.environ.get("DSHRS_PINNED_RUNTIME")
    if not runtime or not Path(runtime, "node_modules/.bin/dsh").is_file():
        raise SystemExit("set DSHRS_PINNED_RUNTIME to an isolated pinned dsh install")
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory(prefix="subagent-view-", dir="/tmp") as scratch:
        root = Path(scratch)
        for name in ("home", "work", "run", "tmp", "dsh/profiles/sdk"):
            (root / name).mkdir(parents=True)
        (root / "dsh/profiles/sdk/cordis.patch.yml").write_text(json.dumps([
            {"id": "llm-pi-ai", "config": {"providers": {"mock-gw": {
                "api": "openai-completions", "baseURL": f"http://127.0.0.1:{server.server_port}/v1",
                "apiKeyEnv": "MOCK_KEY",
                "models": [{"id": "mock/alpha", "contextWindow": 200000, "maxTokens": 4096}],
            }}}}]))
        env = {
            "PATH": os.environ["PATH"], "TERM": "xterm-kitty", "LC_ALL": "C.UTF-8",
            "HOME": str(root / "home"), "DSH_HOME": str(root / "dsh"),
            "XDG_CONFIG_HOME": str(root / "home/config"), "XDG_DATA_HOME": str(root / "home/data"),
            "XDG_CACHE_HOME": str(root / "home/cache"), "XDG_STATE_HOME": str(root / "home/state"),
            "XDG_RUNTIME_DIR": str(root / "run"), "TMPDIR": str(root / "tmp"),
            "MOCK_KEY": "synthetic", "DSHRS_WARM_START": "off",
        }
        child = pexpect.spawn(
            str(Path(binary).resolve()),
            ["--dsh", str(Path(runtime, "node_modules/.bin/dsh").resolve()), "--profile", "sdk",
             "--home", str(root / "dsh"), "--model", "mock-gw/mock/alpha"],
            cwd=root / "work", env=env, dimensions=(32, 100), timeout=15)
        child.delaybeforesend = None
        tui = Terminal(child, 100, 32)
        try:
            tui.shows("● ready", "Type a message")
            tui.send("ROLE:root go" + ENTER)
            tui.shows("Subagent", "scout", "critic")
            # The list under the prompt: Down enters it, Enter opens one.
            listed = tui.shows("  scout   ", "  critic  ", "↓ 2 subagents").splitlines()
            prompt = next(i for i, line in enumerate(listed) if "╰" in line)
            assert any("  scout " in line for line in listed[prompt + 1:]), "\n".join(listed)
            footer = next(i for i, line in enumerate(listed) if "● ready" in line or "↓ 2 subagents" in line)
            assert footer == prompt + 1, "\n".join(listed)
            snap(tui, "list")
            tui.send(DOWN)
            tui.shows("Enter open", "Esc prompt")
            assert re.search("› (scout|critic)", tui.text()), tui.text()
            snap(tui, "list-focused")
            tui.send(ENTER)
            tui.shows("of 2 · ", "● running", "esc back")
            tui.send(ESC)
            tui.shows("↑↓ select", absent=("SUBAGENTS",))
            tui.send(ESC)
            tui.shows("↓ 2 subagents", absent=("› scout", "› critic"))
            tui.send("/work" + ENTER)
            tui.shows("Toggle subagents", "Dashboard")
            tui.send(DOWN + ENTER)
            tui.shows("SUBAGENTS", "scout", "critic")
            tui.send(ENTER)
            if "· critic" in tui.shows("of 2 · "):
                tui.send("n")
            tui.shows("of 2 · scout", "● running", "Find every caller.",
                      "The callers may be in the middleware.", "found-in-middleware",
                      "scout weighs the first half", absent=("second half",))
            snap(tui, "live")
            tui.send("n")
            tui.shows("of 2 · critic", "critic weighs the first half", absent=("scout weighs",))
            tui.send("p")
            tui.shows("scout weighs the first half")
            Model.release["scout"].set()
            tui.shows("scout weighs the first half and then the second half.", "scout is done.", "finished")
            snap(tui, "finished")
            assert tui.text().count("second half") == 1, tui.text()
            tui.send(ESC)
            tui.shows("OTHER SUBAGENTS", "scout · finished", "critic")
            snap(tui, "overview")
            # Esc interrupted neither the other subagent nor the session.
            tui.send(ESC)
            Model.release["critic"].set()
            tui.shows("● ready", "All right.")
            tui.send("/work" + ENTER)
            tui.shows("Toggle subagents", "Dashboard")
            tui.send(DOWN + ENTER)
            tui.shows("OTHER SUBAGENTS", "critic · finished")
            tui.send(ENTER)
            tui.shows("of 2 · ", "is done.")
            if "critic is done." not in tui.text():  # parallel spawns register in either order
                tui.send("n")
            tui.shows("critic weighs the first half and then the second half.", "critic is done.")
            tui.send(ESC)
            tui.shows("OTHER SUBAGENTS")
            tui.send(ESC)
            tui.shows("Type a message")
        finally:
            for gate in Model.release.values():
                gate.set()
            child.close(force=True)
            server.shutdown()


if __name__ == "__main__":
    run(sys.argv[1] if len(sys.argv) > 1 else "target/debug/dshrs")
    print("subagent view: ok")
