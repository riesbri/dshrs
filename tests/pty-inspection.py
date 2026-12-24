"""PTY regression for the docked /todos, /usage and /session inspection panel."""
import json
import os
from pathlib import Path
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

MOCK = Path(__file__).with_name("mock-inspection-sdk.py").resolve()
COLS, ROWS = 80, 28


class Term:
    def __init__(self, binary, home, *, no_bridge=False):
        self.home = Path(home)
        self.screen = pyte.Screen(COLS, ROWS)
        self.stream = pyte.ByteStream(self.screen)
        self.raw = bytearray()
        args = ["--dsh", str(MOCK), "--profile", "sdk", "--home", str(self.home / "dsh"),
                "--model", "fixture/fixture"]
        if no_bridge:
            args.append("--no-bridge")
        env = {
            "PATH": os.environ["PATH"], "TERM": "xterm-256color",
            "LC_ALL": "C.UTF-8", "HOME": str(self.home / "home"),
            "XDG_CONFIG_HOME": str(self.home / "config"),
            "XDG_DATA_HOME": str(self.home / "data"),
            "XDG_CACHE_HOME": str(self.home / "cache"),
            "XDG_STATE_HOME": str(self.home / "state"),
            "XDG_RUNTIME_DIR": str(self.home / "run"),
            "TMPDIR": str(self.home / "tmp"),
        }
        self.child = pexpect.spawn(str(binary), args, cwd=self.home / "work",
                                   dimensions=(ROWS, COLS), env=env, timeout=10)

    def pump(self, timeout=0.05):
        try:
            data = self.child.read_nonblocking(65536, timeout=timeout)
        except pexpect.TIMEOUT:
            return False
        self.raw.extend(data)
        self.stream.feed(data)
        return True

    def text(self):
        return "\n".join(line.rstrip() for line in self.screen.display)

    def wait(self, predicate, what, timeout=12):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            self.pump()
            if predicate(self.text()):
                return
        raise AssertionError(f"timed out waiting for {what}:\n{self.text()}")

    def shows(self, needle):
        self.wait(lambda text: needle in text, repr(needle))

    def hides(self, needle):
        self.wait(lambda text: needle not in text, f"{needle!r} gone")

    def line(self, text):
        self.child.send((text + "\r").encode())

    def wait_file(self, path, what, timeout=12):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            self.pump()
            if Path(path).exists():
                return
        raise AssertionError(f"timed out waiting for {what}:\n{self.text()}")

    def release(self, count, payload):
        path = self.home / "home" / f"info-release-{count}"
        tmp = path.with_suffix(".tmp")
        tmp.write_text(json.dumps(payload))
        tmp.replace(path)

    def close(self):
        try:
            self.child.send("\x04\x04")
            self.child.expect(pexpect.EOF, timeout=8)
            self.raw.extend(self.child.before or b"")
            self.child.close()
        finally:
            try:
                self.child.close(force=True)
            except Exception:
                pass


def scratch():
    root = Path(tempfile.mkdtemp(prefix="insp-"))
    for name in ("home", "dsh", "work", "run", "tmp", "config", "data", "cache", "state"):
        (root / name).mkdir()
    return root


def finish(child):
    output = bytes(child.raw)
    assert b"\x1b[?1049h" in output and b"\x1b[?1049l" in output
    assert b"\x1b[?2004l" in output


def run_bridge(binary):
    root = scratch()
    child = Term(binary, root)
    try:
        child.shows("Type a message")
        child.wait_file(root / "home" / "inspection-bridge", "bridge ready")
        child.shows("● ready")

        # /todos opens in a loading state, then updates the same docked panel.
        child.line("/todos")
        child.wait_file(root / "home" / "info-request-1", "first info request")
        child.shows("Loading todos from Harness…")
        child.shows("Todos")
        child.shows("esc/ctrl+c close")
        child.release(1, {"todos": [
            {"content": "collect materials", "status": "completed"},
            {"content": "assemble", "status": "in_progress"},
            {"content": "verify", "status": "pending"},
        ]})
        child.shows("Todos 1/3")
        child.shows("✓ collect materials")
        child.shows("▸ assemble")
        child.shows("○ verify")
        # Esc closes the panel without touching the composer.
        child.child.send(b"\x1b")
        child.hides("Todos 1/3")
        child.shows("Type a message")

        # /usage renders in the same panel; Ctrl+C closes and is consumed.
        child.line("/usage")
        child.wait_file(root / "home" / "info-request-2", "usage request")
        child.release(2, {
            "tokenUsage": {"uncachedInputTokens": 1500, "cacheReadTokens": 500,
                           "cacheWriteTokens": 25, "outputTokens": 120},
        })
        child.shows("Usage this session")
        child.shows("input 2.0k (uncached 1.5k • cache read 500 • cache write 25)")
        child.shows("output 120")
        child.shows("total 2.1k")
        child.child.sendcontrol("c")
        child.hides("Usage this session")
        assert "Press ctrl+c again to quit" not in child.text(), child.text()
        child.shows("● ready")

        # /session and a held request: closing while loading retires the read,
        # so the late reply cannot reopen the panel or leak into the transcript.
        child.line("/session")
        child.wait_file(root / "home" / "info-request-3", "session request")
        child.shows("Loading session info from Harness…")
        child.child.send(b"\x1b")
        child.hides("Loading session info from Harness…")
        child.release(3, {
            "title": "LATE-TITLE",
            "current": {"provider": "fixture", "model": "fixture"},
        })
        child.wait_file(root / "home" / "info-responded-3", "late reply sent")
        child.pump(0.2)
        assert "LATE-TITLE" not in child.text(), child.text()
        assert "Session LATE-TITLE" not in child.text(), child.text()
        child.shows("Type a message")

        # /session success shows the same authoritative fields in the panel.
        child.line("/session")
        child.wait_file(root / "home" / "info-request-4", "session request 2")
        child.release(4, {
            "title": "Fixture title",
            "current": {"provider": "fixture", "model": "fixture", "reasoningEffort": "high"},
            "workingDirectory": "/work/place",
            "permissions": {"currentValue": "workspace-write"},
            "contextPressure": {"contextWindow": 1000, "projectedTokens": 250},
            "tokenUsage": {"uncachedInputTokens": 100, "cacheReadTokens": 0,
                           "cacheWriteTokens": 0, "outputTokens": 10},
        })
        child.shows("Session Fixture title")
        child.shows("id ")
        child.shows("model fixture/fixture • reasoning high")
        child.shows("directory /work/place")
        child.shows("permission workspace-write")
        child.shows("context ")
        child.shows("tokens 100 in • 10 out")
        child.child.send(b"\x1b")
        child.hides("Session Fixture title")

        # Unavailable, empty and error states stay inside the panel.
        child.line("/todos")
        child.wait_file(root / "home" / "info-request-5", "unavailable request")
        child.release(5, {})
        child.shows("Harness todo projection unavailable.")
        child.child.send(b"\x1b")
        child.hides("Harness todo projection unavailable.")
        child.line("/todos")
        child.wait_file(root / "home" / "info-request-6", "empty request")
        child.release(6, {"todos": []})
        child.shows("Harness todo list is empty.")
        child.hides("Harness todo projection unavailable.")
        child.child.send(b"\x1b")
        child.line("/usage")
        child.wait_file(root / "home" / "info-request-7", "error request")
        child.release(7, {"error": "fixture read failed"})
        child.shows("/usage: fixture read failed")
        child.child.send(b"\x1b")
        child.hides("fixture read failed")

        # A long list is bounded, scrolls inside the panel, and keeps the
        # composer/footer visible and the close hint intact.
        todos = [{"content": f"item-{index:02d}", "status": "pending"} for index in range(30)]
        child.line("/todos")
        child.wait_file(root / "home" / "info-request-8", "long request")
        child.release(8, {"todos": todos})
        child.shows("Todos 0/30")
        assert "item-29" not in child.text(), child.text()
        assert "Type a message" in child.text() or "Enter to send" in child.text(), child.text()
        assert "● ready" in child.text(), child.text()
        assert "esc/ctrl+c close" in child.text(), child.text()
        child.child.send(b"\x1b[B" * 30)
        child.shows("item-29")
        child.shows("esc/ctrl+c close")
        child.child.send(b"\x1b")
        child.hides("Todos 0/30")
        # Ctrl+C closing the panel never sends an interrupt.
        child.line("/usage")
        child.wait_file(root / "home" / "info-request-9", "usage close request")
        child.release(9, {"tokenUsage": {"uncachedInputTokens": 1, "cacheReadTokens": 0,
                                         "cacheWriteTokens": 0, "outputTokens": 1}})
        child.shows("Usage this session")
        child.child.sendcontrol("c")
        child.hides("Usage this session")
        requests = [json.loads(line) for line in
                    (root / "home" / "info-requests.jsonl").read_text().splitlines()]
        assert len(requests) == 9, requests
        methods = [json.loads(line)["method"] for line in
                   (root / "home" / "bridge-methods.jsonl").read_text().splitlines()]
        assert "session/interrupt" not in methods, methods
    finally:
        child.close()
    finish(child)


def run_no_bridge(binary):
    # Fresh session, no bridge: /todos before any observed event is unavailable.
    root = scratch()
    child = Term(binary, root, no_bridge=True)
    try:
        child.shows("Type a message")
        child.line("/todos")
        child.shows("No todo snapshot observed for the latest turn (no Harness bridge).")
        child.child.send(b"\x1b")
        child.hides("No todo snapshot observed for the latest turn (no Harness bridge).")

        # An observed todo/write event stays in the transcript as before, and
        # /todos shows its snapshot in the panel (distinct from unavailable).
        child.line("seed-todo")
        child.shows("todo-reply")
        child.shows("Todos")
        child.shows("observed one")
        child.line("/clear")
        child.hides("todo-reply")
        child.line("/todos")
        child.shows("Latest observed todo event (no Harness bridge):")
        child.shows("✓ observed one")
        child.shows("▸ observed two")
        child.child.send(b"\x1b")
        child.hides("Latest observed todo event (no Harness bridge):")
    finally:
        child.close()
    finish(child)


if __name__ == "__main__":
    binary = sys.argv[1]
    run_bridge(binary)
    run_no_bridge(binary)
    print("PASS: docked inspection panel for /todos, /usage and /session: loading, "
          "results, errors, stale-close, scroll bounds, Esc/Ctrl+C consumption, no-bridge fallback")
