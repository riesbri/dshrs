#!/usr/bin/env python3
"""End-to-end check of schedules in the transcript and /work, on the pinned Harness.

Requires DSHRS_PINNED_RUNTIME, pexpect and pyte, like pty-subagent-view.py. A
loopback model creates one schedule, which runs a few seconds later.
"""
import datetime
import http.server
import importlib
import json
import os
from pathlib import Path
import sys
import tempfile
import threading
import time

import fake_clipboard  # noqa: F401
import pexpect

view = importlib.import_module("pty-subagent-view")
ENTER, ESC = view.ENTER, view.ESC


class Model(http.server.BaseHTTPRequestHandler):
    created = False

    def log_message(self, *_):
        pass

    def do_POST(self):
        text = json.dumps(json.loads(self.rfile.read(int(self.headers["content-length"])))["messages"])
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()

        def send(delta, finish=None):
            chunk = {"id": "x", "object": "chat.completion.chunk", "model": "mock/alpha",
                     "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}
            self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())

        call = "PLEASE-WATCH" in text and not Model.created
        if call:
            Model.created = True
            start = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=6)
            send({"role": "assistant", "tool_calls": [{"index": 0, "id": "c", "type": "function", "function": {
                "name": "schedule_create", "arguments": json.dumps({
                    "title": "Watch both PRs", "prompt": "Check the two pull requests.",
                    "target": "this_session",
                    "rrule": f"DTSTART:{start:%Y%m%dT%H%M%SZ}\nRRULE:FREQ=MINUTELY;INTERVAL=5;COUNT=24"})}}]})
        else:
            send({"role": "assistant", "content": "Nothing new." if "SCHEDULE REMINDER" in text else "Watching."})
        send({}, "tool_calls" if call else "stop")
        self.wfile.write(b"data: [DONE]\n\n")


def run(binary):
    runtime = os.environ.get("DSHRS_PINNED_RUNTIME")
    if not runtime or not Path(runtime, "node_modules/.bin/dsh").is_file():
        raise SystemExit("set DSHRS_PINNED_RUNTIME to an isolated pinned dsh install")
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    with tempfile.TemporaryDirectory(prefix="schedules-", dir="/tmp") as scratch:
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
                cwd=root / "work", env=env, dimensions=(32, 100), timeout=15)
            child.delaybeforesend = None
            return child, view.Terminal(child, 100, 32)

        child, tui = launch()
        try:
            tui.shows("● ready", "Type a message")
            tui.send("PLEASE-WATCH" + ENTER)
            tui.shows("Scheduled: Watch both PRs · /work", "Watching.", "1 schedule", absent=("Edited",))
            tui.shows("Scheduled run: Check the two pull requests.", "Nothing new.", "● ready")
            view.snap(tui, "transcript")
            tui.send("/work" + ENTER)
            tui.shows("Toggle subagents", "Dashboard")
            tui.send("\x1b[B" + ENTER)
            tui.shows("SCHEDULES", "Watch both PRs · in 4m", "every 5 minutes, 24 times")
            view.snap(tui, "overview")
            tui.send(ENTER)
            tui.shows("Schedule · Watch both PRs", "this session", "p pause · k delete")
            view.snap(tui, "schedule")
            tui.send("p")
            tui.shows("Schedule paused.", "p resume", absent=("next run",))
            tui.send("p")
            tui.shows("Schedule resumed.", "p pause", "next run")
            tui.send("k")
            tui.shows("Press k again to delete", "k confirm delete")
            time.sleep(1.2)  # the confirmation refuses a held key for a second
            tui.send("k")
            tui.shows("Schedule deleted.", "No active workflows, subagents, jobs or schedules.")
            tui.send(ESC)
            tui.shows("Type a message", absent=("1 schedule",))
            tui.send("/quit" + ENTER)
            child.expect(pexpect.EOF)
            child.close()

            # Reopening the session tells the same story.
            child, tui = launch("-c")
            tui.shows("Scheduled: Watch both PRs", "Scheduled run: Check the two pull requests.")
        finally:
            child.close(force=True)
            server.shutdown()


if __name__ == "__main__":
    run(sys.argv[1] if len(sys.argv) > 1 else "target/debug/dshrs")
    print("schedules: ok")
