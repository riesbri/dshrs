#!/usr/bin/env python3
"""End-to-end check of subagents in the chat and in /work, on the pinned Harness.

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

ENTER, ESC, DOWN, UP = "\r", "\x1b", "\x1b[B", "\x1b[A"
SHIFT_TAB = "\x1b[Z"


class Model(http.server.BaseHTTPRequestHandler):
    """Replies by the last ROLE:<name> in the prompts."""

    asked = []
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
        self.asked.append((role, body["model"]))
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
        elif role == "again":
            send({"content": "The lexer is fine too."})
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

    def settle(self, seconds=0.3):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            try:
                self.stream.feed(self.child.read_nonblocking(65536, timeout=0.05))
            except pexpect.TIMEOUT:
                pass

    def send(self, keys):
        self.child.send(keys)


def select(tui, name):
    """Moves the cursor of the list on screen to `name`."""
    selected = re.compile(rf"› (│ |  )*([├└] )?(. )?{name}")
    for key in [None] + [UP] * 4 + [DOWN] * 4:
        if key:
            tui.send(key)
            tui.settle()
        if selected.search(tui.text()):
            return
    raise AssertionError(f"{name} cannot be selected:\n{tui.text()}")


def open_listed(tui, name):
    select(tui, name)
    tui.send(ENTER)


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
                "models": [{"id": name, "contextWindow": 200000, "maxTokens": 4096,
                            "reasoningEfforts": {"low": "low", "high": "high"}}
                           for name in ("mock/alpha", "mock/beta")],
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
            tui.shows("Ran 2 agents", "scout · critic")
            # The list under the prompt: Down enters it, Enter opens one.
            listed = tui.shows("  main", "● scout   ", "● critic  ", "↓ 2 subagents").splitlines()
            prompt = next(i for i, line in enumerate(listed) if "╰" in line)
            assert any("● scout " in line for line in listed[prompt + 1:]), "\n".join(listed)
            footer = next(i for i, line in enumerate(listed) if "↓ 2 subagents" in line)
            assert footer == prompt + 1, "\n".join(listed)
            snap(tui, "list")
            tui.send("main draft" + DOWN)
            tui.shows("Enter open", "x stop", "Esc prompt")
            open_listed(tui, "scout")
            tui.shows("main › scout", "● scout", "Esc main agent", "Find every caller.",
                      "The callers may be in the middleware.", "Ran 1 shell command",
                      "scout weighs the first half", absent=("second half", "main draft", "ROLE:root"))
            # Shift+Tab, the title and the footer are about it, not about main.
            tui.shows("mock-gw/mock/alpha ╮", "ctx ~")
            tui.send(SHIFT_TAB)
            tui.shows("mock/alpha · low", "Reasoning: low")
            tui.send(SHIFT_TAB)
            tui.shows("mock/alpha · high")
            tui.send("/usage" + ENTER)
            tui.shows("Usage this session", "output ")
            tui.send(ESC)
            tui.shows("main › scout", absent=("Usage this session",))
            tui.send("/model" + ENTER)
            tui.shows("mock-gw/mock/beta", "current")
            tui.send("beta" + ENTER)
            tui.shows("Model: mock-gw/mock/beta", "main › scout")
            tui.send(SHIFT_TAB)
            tui.shows("mock/beta · ")
            snap(tui, "live")
            # Another one from the list, and back to the main agent.
            tui.send(DOWN)
            open_listed(tui, "critic")
            tui.shows("main › critic", "critic weighs the first half", absent=("scout weighs",))
            tui.shows("Subagent critic", "From main", "│ ROLE:critic Review the plan.")
            # Esc in the list goes back as well, to the main agent's prompt.
            tui.send(DOWN)
            tui.shows("x stop", "Esc main agent")
            tui.send(ESC)
            tui.shows("main draft", "ROLE:root go", "● scout", "Enter send", "mock/alpha",
                      absent=("main › critic", "mock/beta", "alpha · "))
            # /work has the same two, and opens them in the chat.
            tui.send("\x15/work" + ENTER)
            tui.shows("Running", "2 running", "scout", "critic", "x stop")
            snap(tui, "work")
            select(tui, "scout")
            tui.send(ENTER)
            tui.shows("main › scout", "scout weighs the first half", absent=("Running",))
            Model.release["scout"].set()
            # Finished steps fold as they do in the main conversation.
            # The other one may still think, and says so in the list.
            tui.shows("● scout is done.", "Finished •", "main › scout", absent=("Thinking •", "✻ Thinking"))
            # A message goes to it, and it answers in the same conversation.
            # A change goes on after its conversation is left.
            tui.send(SHIFT_TAB)
            tui.shows("mock/beta · high")
            tui.send("/reasoning low" + ENTER + ESC)
            tui.shows("ROLE:root go", "scout: Reasoning: low", absent=("main › scout",))
            tui.send("/work" + ENTER)
            tui.shows("Running", "scout")
            select(tui, "scout")
            tui.send(ENTER)
            tui.shows("main › scout", "mock/beta · low")
            # Sent in one go with Shift+Tab, it waits for the new effort.
            tui.shows("mock/beta · low")
            tui.send(SHIFT_TAB + "ROLE:again And the lexer?" + ENTER)
            tui.shows("mock/beta · high", "│ › ROLE:again And the lexer?")
            assert all(role != "again" for role, _ in Model.asked), Model.asked
            tui.send(ENTER)
            tui.shows("› ROLE:again And the lexer?", "The lexer is fine too.", "main › scout")
            assert tui.text().count("And the lexer?") == 1, tui.text()
            # Its next turn ran on the model chosen for it.
            tui.shows("mock/beta")
            assert any(model == "mock/beta" and role == "again" for role, model in Model.asked), Model.asked
            assert all(model == "mock/alpha" for role, model in Model.asked if role in ("root", "critic", "")), Model.asked
            snap(tui, "messaged")
            tui.send(ESC)
            tui.shows("● critic", absent=("The lexer is fine", "main › scout"))
            # x twice stops only the selected one, and it stays listed a while.
            tui.send(DOWN)
            select(tui, "critic")
            tui.send("x")
            tui.shows("Press x again to stop critic")
            time.sleep(1.1)
            tui.send("x")
            tui.shows("critic", "Stopped")
            snap(tui, "stopped")
            tui.send(ESC)
            tui.shows("? shortcuts")
            tui.send("/work" + ENTER)
            tui.shows("Finished", "✓ scout", "⊘ critic", "stopped", absent=("Running",))
            select(tui, "scout")
            tui.shows("Task", "Result", "The lexer is fine too.")
            snap(tui, "work-finished")
            tui.send(ESC)
            tui.shows("Type a message", absent=("Finished",))
        finally:
            for gate in Model.release.values():
                gate.set()
            child.close(force=True)
            server.shutdown()


if __name__ == "__main__":
    run(sys.argv[1] if len(sys.argv) > 1 else "target/debug/dshrs")
    print("subagent view: ok")
