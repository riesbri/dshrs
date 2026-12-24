#!/usr/bin/env python3
"""End-to-end check of shell mode (docs/adr/0026), on the pinned Harness.

Requires DSHRS_PINNED_RUNTIME, pexpect and pyte, like pty-subagent-view.py. A
loopback model counts its requests: a shell command must cause none.
"""
import http.server
import importlib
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

view = importlib.import_module("pty-subagent-view")
ENTER, ESC, UP = view.ENTER, view.ESC, "\x1b[A"
requests = []
hold = threading.Event()


class Model(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        text = json.dumps(json.loads(self.rfile.read(int(self.headers["content-length"])))["messages"])
        requests.append(text)
        if "HOLD-THIS-TURN" in text and "after the turn" not in text:
            hold.wait(20)
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()
        for delta, finish in (({"role": "assistant", "content": f"Answer {len(requests)}."}, None), ({}, "stop")):
            chunk = {"id": "x", "object": "chat.completion.chunk", "model": "mock/alpha",
                     "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}
            self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
        self.wfile.write(b"data: [DONE]\n\n")


def alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


def run(binary):
    runtime = os.environ.get("DSHRS_PINNED_RUNTIME")
    if not runtime or not Path(runtime, "node_modules/.bin/dsh").is_file():
        raise SystemExit("set DSHRS_PINNED_RUNTIME to an isolated pinned dsh install")
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory(prefix="shell-", dir="/tmp") as scratch:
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

        def launch(*extra):
            child = pexpect.spawn(
                str(Path(binary).resolve()),
                ["--dsh", str(Path(runtime, "node_modules/.bin/dsh").resolve()), "--profile", "sdk",
                 "--home", str(root / "dsh"), "--model", "mock-gw/mock/alpha", *extra],
                cwd=root / "work", env=env, dimensions=(40, 100), timeout=15)
            child.delaybeforesend = None
            return child, view.Terminal(child, 100, 40)

        def running_pid(tui, seen=None):
            deadline = time.monotonic() + 15
            while not (found := [int(p) for p in re.findall(r"⎿ pid=(\d+)", tui.text()) if int(p) != seen]):
                assert time.monotonic() < deadline, tui.text()
                try:
                    tui.stream.feed(child.read_nonblocking(65536, timeout=0.1))
                except pexpect.TIMEOUT:
                    pass
            return found[-1]

        child, tui = launch()
        try:
            # Before the first prompt, and with a failure.
            tui.shows("● ready", "Type a message")
            tui.send("!")
            tui.shows("Shell", "Enter run")
            tui.send("echo first-$((40+2)); exit 3" + ENTER)
            tui.shows("! echo first-", "⎿ first-42", "exit code 3", "Type a message", absent=("Esc stop",))
            view.snap(tui, "failed")
            # Esc ends a running command and everything it started.
            tui.send("!sleep 300 & echo pid=$!; wait" + ENTER)
            pid = running_pid(tui)
            view.snap(tui, "running")
            assert alive(pid)
            tui.send(ESC)
            tui.shows("stopped", "● ready", absent=("Esc stop",))
            assert not alive(pid)
            time.sleep(1.5)
            assert requests == [], "a shell command reached the model"

            # The next prompt carries both; one typed during a turn waits for it.
            tui.send("HOLD-THIS-TURN" + ENTER)
            tui.shows("Esc interrupt")
            tui.send("!echo after the turn" + ENTER)
            tui.shows("queued  !echo after the turn")
            deadline = time.monotonic() + 10
            while not requests:
                assert time.monotonic() < deadline, "the prompt made no model request"
                time.sleep(0.05)
            assert len(requests) == 1, requests
            for part in ("first-42", "[exit code: 3]", "[stopped by the user]", "HOLD-THIS-TURN"):
                assert part in requests[0], (part, requests[0])
            hold.set()
            tui.shows("Answer 1.", "⎿ after the turn", "● ready", absent=("queued",))
            time.sleep(1.5)
            assert len(requests) == 1, "the waiting command caused a model request"
            view.snap(tui, "after-turn")

            # A prompt waits for the command, then sends itself with its output;
            # a command entered after it waits for the turn.
            before = len(requests)
            tui.send("!sleep 1.5; echo built-$((40+3))" + ENTER)
            tui.shows("Esc stop")
            tui.send("WAITED-PROMPT" + ENTER)
            tui.shows("queued  WAITED-PROMPT", "Enter queue  ? shortcuts")
            tui.send("!echo last-$((40+4))" + ENTER + "next draft")
            tui.shows("queued  !echo last-")
            assert len(requests) == before, "the prompt did not wait"
            view.snap(tui, "waiting")
            tui.shows("⎿ built-43", "Answer 2.", "⎿ last-44", "next draft", absent=("queued", "Esc stop"))
            assert len(requests) == before + 1, "expected one model request"
            assert "built-43" in requests[-1] and "WAITED-PROMPT" in requests[-1]
            assert "last-44" not in requests[-1]
            text = tui.text()
            assert text.index("⎿ built-43") < text.index("› WAITED-PROMPT") < text.index("Answer 2.") \
                < text.index("⎿ last-44"), text
            tui.send("\x15")

            # Long output shows its start and end, how long it took, and where
            # all of it is.
            tui.send("!seq 1 90000; sleep 2.1; echo summary-$((40+5))" + ENTER)
            tui.shows("lines · click to expand", "summary-45", "took 2s", "all of it:", "● ready", absent=("Esc stop",))
            view.snap(tui, "long")
            spill = re.search(r"all of it:\s*\n((?:     \S+\n)+)", tui.text()).group(1)
            assert Path("".join(spill.split())).read_text().startswith("1\n2\n"), spill

            # Tab completes paths; Ctrl+F finds text in an output.
            (root / "work/notes dir").mkdir()
            (root / "work/notes dir/alpha.txt").write_text("needle-here\n")
            (root / "work/notes dir/beta.txt").write_text("other\n")
            tui.send("!cat ./no\t")
            tui.shows(r"› !cat ./notes\ dir/", "alpha.txt", "beta.txt", "Enter insert")
            view.snap(tui, "paths")
            tui.send("al" + ENTER)
            tui.shows(r"› !cat ./notes\ dir/alpha.txt", absent=("beta.txt",))
            tui.send(ENTER)
            tui.shows("⎿ needle-here", absent=("Esc stop",))
            tui.send("\x06needle")
            tui.shows("1/1")
            view.snap(tui, "find")
            tui.send(ESC)
            tui.shows("Type a message")

            # Quitting leaves nothing running.
            tui.send("!sleep 300 & echo pid=$!; wait" + ENTER)
            tui.shows("! sleep 300", "Esc stop")
            pid = running_pid(tui, seen=pid)
            tui.send("/quit" + ENTER)
            child.expect(pexpect.EOF)
            child.close()
            assert not alive(pid)

            # Reopening shows them again, and Up recalls the command.
            child, tui = launch("-c")
            tui.shows("took 2s", "⎿ needle-here", "History restored")
            tui.send(UP)
            tui.shows("Shell")
            time.sleep(1)
            assert len(requests) == before + 1, "reopening caused a model request"
        finally:
            child.close(force=True)
            server.shutdown()


if __name__ == "__main__":
    run(sys.argv[1] if len(sys.argv) > 1 else "target/debug/dshrs")
    print("shell: ok")
