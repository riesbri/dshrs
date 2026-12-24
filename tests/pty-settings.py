#!/usr/bin/env python3
"""Drive /settings in a real PTY against the scripted settings bridge.

Covers lazy reads, search/category filtering, editor navigation, explicit
apply/reset, conflict/read-only/unavailable outcomes, narrow terminals and
that /settings never becomes an SDK prompt or touches session queries.
"""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

MOCK = Path(__file__).with_name("mock-settings-sdk.py").resolve()
ESC, DOWN, ENTER, BACKSPACE = "\x1b", "\x1b[B", "\r", "\x7f"


class Terminal:
    def __init__(self, child, home, columns=116, rows=40):
        self.child = child
        self.home = home
        self.screen = pyte.Screen(columns, rows)
        self.stream = pyte.ByteStream(self.screen)
        self.raw = bytearray()

    def text(self):
        return "\n".join(line.rstrip() for line in self.screen.display)

    def pump(self, timeout):
        try:
            data = self.child.read_nonblocking(65536, timeout=timeout)
        except pexpect.TIMEOUT:
            return False
        self.raw.extend(data)
        self.stream.feed(data)
        return True

    def wait(self, predicate, what):
        deadline = time.monotonic() + 12
        while not predicate():
            remaining = deadline - time.monotonic()
            assert remaining > 0, (
                f"waiting for {what}:\n{self.text()}\n"
                f"settings: {self.records('settings')}\nqueries: {self.records('queries')}"
            )
            self.pump(min(remaining, 0.05))

    def shows(self, text):
        self.wait(lambda: text in self.text(), repr(text))

    def hides(self, text):
        self.wait(lambda: text not in self.text(), f"{text!r} to close")

    def quiet(self):
        deadline = time.monotonic() + 3
        while self.pump(0.12):
            assert time.monotonic() < deadline, self.text()

    def send(self, text):
        payload = text.encode()
        assert self.child.send(payload) == len(payload), repr(text)

    def line(self, text):
        self.send(text + ENTER)

    def records(self, name):
        log = self.home / f"{name}.jsonl"
        return [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []


@contextmanager
def launch(binary, *, scenario="", columns=116, rows=40):
    with tempfile.TemporaryDirectory(prefix="settings-", dir="/tmp") as scratch:
        root = Path(scratch)
        for name in ("home", "dsh", "work", "run", "tmp"):
            (root / name).mkdir()
        home = root / "home"
        args = ["--dsh", str(MOCK), "--profile", "sdk", "--home", str(root / "dsh"),
                "--model", "fixture/fixture"]
        env = {
            "PATH": os.environ["PATH"], "TERM": "xterm-kitty", "LC_ALL": "C.UTF-8",
            "HOME": str(home),
            "XDG_CONFIG_HOME": str(home / "config"), "XDG_DATA_HOME": str(home / "data"),
            "XDG_CACHE_HOME": str(home / "cache"), "XDG_STATE_HOME": str(home / "state"),
            "XDG_RUNTIME_DIR": str(root / "run"), "TMPDIR": str(root / "tmp"),
            "PTY_SETTINGS_SCENARIO": scenario,
        }
        child = pexpect.spawn(binary, args, cwd=root / "work", dimensions=(rows, columns),
                              env=env, timeout=10)
        term = Terminal(child, home, columns, rows)
        child.delaybeforesend = None
        try:
            term.shows("● ready")
            term.shows("Type a message")
            yield term
            child.send("\x04\x04")
            child.expect(pexpect.EOF)
            term.raw.extend(child.before or b"")
            child.close()
            assert child.exitstatus == 0, child.exitstatus
            assert (home / "clean-shutdown").is_file(), "mock never received Harness shutdown"
            assert not term.records("queries"), "settings must never reach session/query"
            for enable, disable in ((b"\x1b[?1049h", b"\x1b[?1049l"), (b"\x1b[?2004h", b"\x1b[?2004l"),
                                    (b"\x1b[>15u", b"\x1b[<1u")):
                assert 0 <= term.raw.rfind(enable) < term.raw.rfind(disable), (enable, disable)
        except Exception:
            for log in (root / "tmp").glob("dshrs-*.log"):
                print(log.read_text(), file=sys.stderr)
            raise
        finally:
            child.close(force=True)


def core(binary):
    with launch(binary) as tui:
        assert tui.records("settings") == [], "settings are loaded lazily"
        tui.line("/settings")
        for text in ("Settings", "Search settings…", "Providers", "Model discovery timeout",
                     "DeepSeek · API key", "DeepSeek · Account", "5,000 ms", "1,234.5 ms",
                     "Default", "Custom"):
            tui.shows(text)
        assert tui.records("settings") == [{"method": "settings/describe"}]
        assert tui.records("queries") == []

        # Search filters by provider/category without touching the composer draft.
        tui.send("account")
        tui.wait(lambda: "⌕ account" in tui.text(), "account filter")
        assert "DeepSeek · API key" not in tui.text(), tui.text()
        for _ in range(len("account")):
            tui.send(BACKSPACE)
        tui.wait(lambda: "⌕ Search settings…" in tui.text(), "cleared search")
        tui.send("providers")
        tui.wait(lambda: "⌕ providers" in tui.text(), "category filter")
        tui.shows("DeepSeek · API key")
        tui.shows("DeepSeek · Account")
        for _ in range(len("providers")):
            tui.send(BACKSPACE)
        tui.wait(lambda: "⌕ Search settings…" in tui.text(), "cleared search")
        tui.quiet()

        # Open the API-key selector, choose 300 ms: one explicit revisioned update.
        tui.send(ENTER)
        for text in ("DeepSeek · API key", "Current: 5,000 ms · Default", "Default",
                     "Fast fallback", "Patient discovery", "Shorter waits reduce startup delays",
                     "enter apply", "esc back"):
            tui.shows(text)
        tui.send(DOWN + ENTER)
        tui.shows("Updated DeepSeek · API key · 300 ms · Custom")
        tui.shows("300 ms")
        updates = [entry for entry in tui.records("settings") if entry.get("method") == "settings/update"]
        assert updates == [{
            "method": "settings/update", "id": "deepseek-official.modelsTimeoutMs",
            "action": "set", "value": 300, "revision": 0,
        }], updates

        # Reopen the selector: current value is custom; Default resets by unset.
        tui.send(ENTER)
        tui.shows("Current: 300 ms · Custom")
        tui.send("\x1b[A" + ENTER)  # Up from 300 ms to Default, then apply reset.
        tui.shows("Updated DeepSeek · API key · 5,000 ms · Default")
        updates = [entry for entry in tui.records("settings") if entry.get("method") == "settings/update"]
        assert updates[-1] == {
            "method": "settings/update", "id": "deepseek-official.modelsTimeoutMs",
            "action": "reset", "revision": 1,
        }, updates

        # Query and selection survive entering and leaving the selector.
        tui.send("account")
        tui.shows("DeepSeek · Account")
        tui.send(ENTER)
        tui.shows("Current: 1,234.5 ms · Custom")
        tui.shows("Current custom value")
        tui.send(ESC)
        tui.wait(lambda: "⌕ account" in tui.text() and "Current custom value" not in tui.text(), "back to filtered browser")
        tui.shows("DeepSeek · Account")
        assert "DeepSeek · API key" not in tui.text(), tui.text()
        tui.send(ESC)
        tui.hides("Model discovery timeout")
        tui.hides("Providers")
        assert tui.records("queries") == []
        assert len([entry for entry in tui.records("settings") if entry.get("method") == "settings/update"]) == 2


def loading(binary):
    with launch(binary, scenario="loading") as tui:
        tui.line("/settings")
        tui.shows("Reading settings from Harness…")
        tui.shows("Model discovery timeout")
        tui.send(ESC)
        tui.hides("Model discovery timeout")


def conflict(binary):
    with launch(binary, scenario="conflict") as tui:
        tui.line("/settings")
        tui.shows("DeepSeek · API key")
        tui.send(ENTER + DOWN + ENTER)
        tui.shows("Setting changed elsewhere; refreshed current value")
        tui.shows("750 ms")
        tui.quiet()
        # The editor closed; no second write was sent.
        assert "enter apply" not in tui.text(), tui.text()
        updates = [entry for entry in tui.records("settings") if entry.get("method") == "settings/update"]
        assert len(updates) == 1 and updates[0]["value"] == 300, updates
        tui.send(ESC)
        tui.hides("Model discovery timeout")


def readonly(binary):
    with launch(binary, scenario="readonly") as tui:
        tui.line("/settings")
        tui.shows("External")
        tui.shows("Read-only: Overridden by a home patch or command-line overlay")
        tui.send(ENTER)
        tui.quiet()
        tui.shows("Read-only: Overridden by a home patch or command-line overlay")
        assert "Current:" not in tui.text(), tui.text()
        assert [entry for entry in tui.records("settings") if entry.get("method") == "settings/update"] == []
        tui.send(ESC)
        tui.hides("Settings")


def unavailable(binary):
    with launch(binary, scenario="unavailable") as tui:
        tui.line("/settings")
        tui.shows("Settings unavailable: This Harness profile mounts no settings service")
        tui.send(ESC)
        tui.hides("Settings unavailable")


def narrow(binary):
    with launch(binary, columns=44, rows=20) as tui:
        tui.line("/settings")
        tui.shows("Model discovery timeout")
        tui.shows("Default")
        tui.send(ENTER)
        tui.shows("DeepSeek · API key")
        tui.shows("Current: 5,000 ms · Default")
        tui.shows("Fast fallback")
        tui.send(ESC)
        tui.hides("Current: 5,000 ms · Default")
        tui.shows("Providers")
        tui.send(ESC)
        tui.hides("Model discovery timeout")


if __name__ == "__main__":
    executable = str(Path(sys.argv[1]).resolve(strict=True))
    core(executable)
    loading(executable)
    conflict(executable)
    readonly(executable)
    unavailable(executable)
    narrow(executable)
    print("PASS: settings lazy load, search/category filter, edit/reset, conflict/read-only/"
          "unavailable states, query preservation, narrow terminal, no SDK prompts")
