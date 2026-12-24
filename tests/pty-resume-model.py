#!/usr/bin/env python3
"""End-to-end check that reopening a session restores its saved model route.

Requires DSHRS_PINNED_RUNTIME (an isolated install of the pinned
@deepseek-ai/dsh), pexpect and pyte. A loopback provider records the exact
model and reasoning effort of every request; each run uses fresh
HOME/DSH_HOME/XDG/TMPDIR directories and no inherited credentials.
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

ENTER, ESC = "\r", "\x1b"
REQUESTS = []


class Model(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        body = json.dumps({
            "object": "list",
            "data": [{"id": "launch", "object": "model"}, {"id": "parent", "object": "model"}],
        }).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        REQUESTS.append(body)
        model = body.get("model", "")
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()

        def send(delta, finish=None):
            chunk = {
                "id": "x", "object": "chat.completion.chunk", "model": model,
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            }
            self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
            self.wfile.flush()

        send({"role": "assistant"})
        send({"content": f"REPLY {model}"})
        send({}, "stop")
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()


class Terminal:
    def __init__(self, child, columns=100, rows=32):
        self.child = child
        self.screen = pyte.Screen(columns, rows)
        self.stream = pyte.ByteStream(self.screen)
        self.raw = bytearray()
        self.eof = False

    def text(self):
        return "\n".join(line.rstrip() for line in self.screen.display)

    def pump(self, timeout=0.05):
        if self.eof:
            return
        try:
            data = self.child.read_nonblocking(65536, timeout=timeout)
        except pexpect.TIMEOUT:
            return
        except pexpect.EOF:
            self.eof = True
            return
        if data:
            self.raw.extend(data)
            self.stream.feed(data)

    def wait(self, predicate, what, timeout=20):
        end = time.time() + timeout
        while time.time() < end:
            self.pump()
            if predicate():
                return
        raise AssertionError(f"timed out waiting for {what}:\n{self.text()}")

    def shows(self, *wanted, absent=()):
        self.wait(
            lambda: all(part in self.text() for part in wanted)
            and not any(part in self.text() for part in absent),
            f"{wanted} without {absent}",
        )

    def selection(self, route, effort=None):
        title = f" {route}" + (f" · {effort}" if effort else "") + " ╮"
        self.wait(lambda: any(title in line for line in self.screen.display),
                  f"composer model {route} {effort or ''}")

    def send(self, keys):
        self.child.send(keys)

    def quit(self):
        self.send("/quit" + ENTER)
        end = time.time() + 15
        while not self.eof and time.time() < end:
            self.pump()
        self.child.close(force=True)
        matches = re.findall(rb"--resume ([-a-zA-Z0-9_]+)", bytes(self.raw))
        if not matches:
            raise AssertionError("teardown did not print a resumable session id")
        return matches[-1].decode()

    def close(self):
        if self.child.isalive():
            self.child.close(force=True)


def launch(binary, runtime, root, env, extra=(), model="fixture/launch", env_extra=None):
    args = [
        "--dsh", str(Path(runtime, "node_modules/.bin/dsh").resolve()), "--profile", "sdk",
        "--home", str(root / "dsh"),
    ]
    if model is not None:
        args += ["--model", model]
    args += list(extra)
    child = pexpect.spawn(
        str(Path(binary).resolve()), args, cwd=root / "work",
        env={**env, **(env_extra or {})}, dimensions=(32, 100), timeout=15,
    )
    child.delaybeforesend = None
    return Terminal(child)


def prompt(tui, text, expected_model, expected_effort=None):
    before = len(REQUESTS)
    tui.send(text + ENTER)
    tui.shows(f"● REPLY {expected_model}")
    tui.wait(lambda: len(REQUESTS) > before, "the provider request")
    request = REQUESTS[-1]
    assert request.get("model") == expected_model, request
    if expected_effort is not None:
        assert request.get("reasoning_effort") == expected_effort, request


def run(binary):
    runtime = os.environ.get("DSHRS_PINNED_RUNTIME")
    if not runtime or not Path(runtime, "node_modules/.bin/dsh").is_file():
        raise SystemExit("set DSHRS_PINNED_RUNTIME to an isolated pinned dsh install")
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        with tempfile.TemporaryDirectory(prefix="resume-model-", dir="/tmp") as scratch:
            root = Path(scratch)
            for name in ("home", "work", "run", "tmp", "dsh/profiles/sdk"):
                (root / name).mkdir(parents=True)
            (root / "dsh/profiles/sdk/cordis.patch.yml").write_text(json.dumps([
                {"id": "llm-pi-ai", "config": {"providers": {"fixture": {
                    "api": "openai-completions",
                    "baseURL": f"http://127.0.0.1:{server.server_port}/v1",
                    "apiKeyEnv": "MOCK_KEY",
                    "models": [
                        {"id": model, "contextWindow": 128000, "maxTokens": 4096,
                         "reasoningEfforts": {"high": "high"}}
                        for model in ("launch", "parent")
                    ],
                }}}},
            ]))
            env = {
                "PATH": os.environ["PATH"], "TERM": "xterm-kitty", "LC_ALL": "C.UTF-8",
                "HOME": str(root / "home"), "DSH_HOME": str(root / "dsh"),
                "XDG_CONFIG_HOME": str(root / "home/config"), "XDG_DATA_HOME": str(root / "home/data"),
                "XDG_CACHE_HOME": str(root / "home/cache"), "XDG_STATE_HOME": str(root / "home/state"),
                "XDG_RUNTIME_DIR": str(root / "run"), "TMPDIR": str(root / "tmp"),
                "MOCK_KEY": "synthetic", "DSHRS_WARM_START": "off",
            }

            # Seed: fresh launch on fixture/launch, then switch to parent/high.
            tui = launch(binary, runtime, root, env)
            try:
                tui.shows("● ready", "Type a message")
                tui.selection("fixture/launch")
                prompt(tui, "FIRST_ON_LAUNCH", "launch")
                tui.send("/model fixture/parent high" + ENTER)
                tui.selection("fixture/parent", "high")
                prompt(tui, "SECOND_ON_PARENT", "parent", "high")
                tui.send("/session" + ENTER)
                tui.shows("model fixture/parent • reasoning high")
                tui.send(ESC)
                tui.shows("Type a message")
                session = tui.quit()
            finally:
                tui.close()
            assert session, "empty session id"

            # --resume with the launch model still restores the saved route.
            tui = launch(binary, runtime, root, env, extra=("--resume", session))
            try:
                tui.shows("● ready")
                tui.selection("fixture/parent", "high")
                prompt(tui, "THIRD_AFTER_RESUME", "parent", "high")
                tui.quit()
            finally:
                tui.close()

            # --continue restores the same saved route.
            tui = launch(binary, runtime, root, env, extra=("--continue",))
            try:
                tui.shows("● ready")
                tui.selection("fixture/parent", "high")
                prompt(tui, "FOURTH_AFTER_CONTINUE", "parent", "high")
                tui.quit()
            finally:
                tui.close()

            # A saved default supplies the launch route without --model.
            for config in (
                root / "home/state/dshrs/config.json",
                root / "home/data/dshrs/state/config.json",
            ):
                config.parent.mkdir(parents=True, exist_ok=True)
                config.write_text(json.dumps({"model": "fixture/launch"}))
            tui = launch(binary, runtime, root, env, extra=("--resume", session), model=None)
            try:
                tui.shows("● ready")
                tui.selection("fixture/parent", "high")
                prompt(tui, "FIFTH_SAVED_DEFAULT", "parent", "high")
                tui.quit()
            finally:
                tui.close()

            # DSHRS_MODEL supplies a fresh session's route over the saved
            # default; interactive /resume restores the saved session route.
            for config in (
                root / "home/state/dshrs/config.json",
                root / "home/data/dshrs/state/config.json",
            ):
                config.write_text(json.dumps({"model": "fixture/parent"}))
            tui = launch(binary, runtime, root, env, model=None,
                         env_extra={"DSHRS_MODEL": "fixture/launch"})
            try:
                tui.shows("● ready")
                tui.selection("fixture/launch")
                prompt(tui, "SIXTH_ENV_OVERRIDE", "launch")
                tui.send(f"/resume {session}" + ENTER)
                tui.selection("fixture/parent", "high")
                tui.shows("● ready")
                prompt(tui, "SEVENTH_INTERACTIVE_RESUME", "parent", "high")
                tui.quit()
            finally:
                tui.close()
    finally:
        server.shutdown()


if __name__ == "__main__":
    run(sys.argv[1] if len(sys.argv) > 1 else "target/debug/dshrs")
    print("resume model: ok")
