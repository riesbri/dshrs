"""Clicks, permission safety, mouse modes and smooth wheel in a real PTY,
over the approval and long-transcript fixtures. Runs on Linux and macOS."""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

HERE = Path(__file__).resolve().parent
# The long transcript only overflows a small screen.
COLS, ROWS = 80, 24
BEGIN = b"\x1b[?2026h"


class Terminal:
    def __init__(self, child, home):
        self.child, self.home = child, home
        self.screen = pyte.Screen(COLS, ROWS)
        self.stream = pyte.ByteStream(self.screen)
        self.raw = bytearray()

    def pump(self, timeout=0.02):
        try:
            data = self.child.read_nonblocking(65536, timeout=timeout)
        except pexpect.TIMEOUT:
            return False
        self.raw.extend(data)
        self.stream.feed(data)
        return True

    def text(self):
        return "\n".join(row.rstrip() for row in self.screen.display)

    def wait(self, predicate, what, timeout=10):
        end = time.monotonic() + timeout
        while not predicate():
            assert time.monotonic() < end, f"timed out waiting for {what}:\n{self.text()}"
            self.pump()

    def shows(self, text):
        self.wait(lambda: text in self.text(), repr(text))

    def hides(self, text):
        self.wait(lambda: text not in self.text(), f"{text!r} to go")

    def settle(self, quiet=0.15):
        end = time.monotonic() + 5
        while self.pump(quiet):
            assert time.monotonic() < end, "output never settled"

    def find(self, needle):
        for y in reversed(range(ROWS)):
            x = self.screen.display[y].find(needle)
            if x >= 0:
                return x + 1, y + 1
        raise AssertionError(f"{needle!r} not on screen:\n{self.text()}")

    def mouse(self, button, at, kind="M"):
        self.child.send(f"\x1b[<{button};{at[0]};{at[1]}{kind}")

    def click(self, at):
        self.mouse(0, at)
        self.mouse(0, at, "m")

    def log(self):
        path = self.home / "sdk.log"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def answers(self):
        return [entry["answer"] for entry in self.log() if "answer" in entry]


@contextmanager
def launch(binary, mock, home=None, env=None):
    with tempfile.TemporaryDirectory(prefix="mouse-") as scratch:
        home = Path(home or scratch)
        child = pexpect.spawn(
            binary, ["--dsh", str(HERE / mock), "--profile", "sdk", "--home", str(home), "--model", "fixture/fixture"],
            dimensions=(ROWS, COLS), timeout=10,
            env={"PATH": os.environ["PATH"], "TERM": "xterm-256color", "LC_ALL": "en_US.UTF-8",
                 "HOME": str(home), "XDG_CONFIG_HOME": str(home / "config"),
                 "TMPDIR": str(scratch), **(env or {})})
        child.delaybeforesend = None
        term = Terminal(child, home)
        try:
            term.shows("Type a message")
            term.settle()
            yield term
        finally:
            child.close(force=True)


def quit_cleanly(term):
    term.child.send("\x15\x04\x04")
    term.child.expect(pexpect.EOF)
    term.raw.extend(term.child.before)
    term.child.close()
    assert term.child.exitstatus == 0, term.child.exitstatus
    for mode in (b"1000", b"1003", b"1006"):
        on, off = term.raw.rfind(b"\x1b[?" + mode + b"h"), term.raw.rfind(b"\x1b[?" + mode + b"l")
        assert off > on, f"mouse mode {mode} left on"


def approval_shown(term):
    term.wait(lambda: "❯ Yes" in term.text(), "permission panel")


def permissions(binary):
    with launch(binary, "mock-approval-sdk.py") as term:
        term.child.send("first\r")
        approval_shown(term)
        yes = term.find("Yes")
        term.click(yes)  # at once: aimed at whatever was there before
        term.settle(0.3)
        assert term.answers() == [], "an early click answered"
        approval_shown(term)
        # Dragged from Yes to No: neither.
        no = term.find("No")
        term.mouse(0, yes)
        term.mouse(32, no)
        term.mouse(0, no, "m")
        term.settle(0.3)
        assert term.answers() == [], "a drag answered"
        term.settle(0.6)  # Let the panel arm after 500 ms of quiet input.
        term.click(yes)
        term.wait(lambda: len(term.answers()) == 1, "the click's answer")
        # The second half of a double-click reaches nothing.
        term.click(yes)
        term.settle(0.3)
        assert len(term.answers()) == 1, term.answers()
    with launch(binary, "mock-approval-sdk.py") as term:
        # Moving the pointer all the time must not stop the keys from arming.
        term.child.send("first\r")
        end = time.monotonic() + 1.2
        x = 1
        while time.monotonic() < end:  # a report every ~5 ms
            term.mouse(35, (x % COLS + 1, 3))
            x += 1
            term.pump(0.005)
        approval_shown(term)
        for _ in range(20):
            term.mouse(35, (x % COLS + 1, 3))
            x += 1
            term.pump(0.005)
        term.child.send("\r")
        term.wait(lambda: len(term.answers()) == 1, "Enter while the pointer moves")


def scrolled_permission(binary):
    """A click cannot approve a command that only just scrolled into view."""
    with launch(binary, "mock-approval-sdk.py") as term:
        term.child.send("first\r")
        approval_shown(term)
        term.settle(0.3)
        yes = term.find("Yes")
        before = term.text()
        term.mouse(65, yes)
        term.wait(lambda: term.text() != before, "the command to scroll")
        term.click(yes)
        term.settle(0.3)
        assert term.answers() == [], "a click right after scrolling answered"
        approval_shown(term)
        # Pressed on one view of the command, released on another.
        term.mouse(0, yes)
        before = term.text()
        term.mouse(65, yes)
        term.wait(lambda: term.text() != before, "the command to scroll again")
        term.settle(0.3)
        term.mouse(0, yes, "m")
        term.settle(0.3)
        assert term.answers() == [], "a press outlived the command it was aimed at"
        term.settle(0.6)  # Let the panel arm after 500 ms of quiet input.
        term.click(yes)
        term.wait(lambda: len(term.answers()) == 1, "a settled click's answer")


def hover_then_enter(binary):
    """Hover repaints between the choices must not keep Enter from arming."""
    with launch(binary, "mock-approval-sdk.py") as term:
        term.child.send("first\r")
        approval_shown(term)
        targets = term.find("Yes"), term.find("No")
        deadline = time.monotonic() + 0.7  # Past the 500 ms quiet gate.
        report = 0
        while time.monotonic() < deadline:
            term.mouse(35, targets[report % 2])
            report += 1
            time.sleep(0.007)
        term.child.send("\r")
        term.wait(lambda: len(term.answers()) == 1, "Enter while hovering the choices", 3)


def covered_links(binary):
    """Links behind panels, Help and completions stay shut; the stub stands in for a browser."""
    with tempfile.TemporaryDirectory(prefix="mouse-bin-") as stubs:
        opened = Path(stubs) / "opened"
        for name in ("open", "xdg-open"):
            stub = Path(stubs) / name
            stub.write_text(f'#!/bin/sh\nprintf "%s\\n" "$1" >> "{opened}"\n')
            stub.chmod(0o755)
        env = {"PATH": f"{stubs}{os.pathsep}{os.environ['PATH']}"}
        with launch(binary, "mock-approval-sdk.py", env=env) as term:
            urls = [f"https://example.test/{number:02}" for number in range(12)]
            term.child.send("\n".join(["edit", *urls]) + "\r")  # a short request
            approval_shown(term)
            term.settle(0.35)
            # The permission panel owns the mouse, also beside itself.
            term.click(term.find("https://example.test/"))
            term.settle(0.3)
            assert not opened.exists(), "a link opened behind a permission request"
            approval_shown(term)
            term.child.send("\x1b")
            term.hides("❯ Yes")
            term.settle(0.3)
            rows = [term.find(url) for url in urls if url in term.text()]
            for key, shown in (("?", "send prompt"), ("/", "Commands")):
                term.child.send(key)
                term.shows(shown)
                term.settle()
                # Under the menu, only its top border: its rows act.
                hidden = [
                    (x + 15, y) for x, y in rows
                    if "example.test" not in term.screen.display[y - 1]
                    and (key == "?" or "╭" in term.screen.display[y - 1])
                ]
                assert hidden, f"{shown} covers no link:\n{term.text()}"
                for at in hidden:
                    term.click(at)
                    term.settle(0.05)
                term.child.send("\x1b" if key == "?" else "\x7f")
                term.hides(shown)
                term.settle()
                assert not opened.exists(), f"{key} let a hidden link open: {opened.read_text()}"
            time.sleep(0.5)  # clear of the double-click guard
            term.click(rows[-1])
            term.wait(opened.exists, "the uncovered link to open")
            term.wait(lambda: opened.read_text().strip() in urls, "its address")


def wheel(binary):
    with launch(binary, "mock-mouse-sdk.py") as term:
        term.child.send("mouse-fixture-1\r")
        term.shows("mouse-output-080")
        term.settle()
        last = term.find("mouse-output-080")[1]
        start = len(term.raw)
        began = time.monotonic()
        term.child.send("\x1b[<64;40;8M" * 12)
        term.wait(lambda: "mouse-output-080" not in term.text(), "scrolling")
        term.settle()
        took = time.monotonic() - began - 0.15
        frames = term.raw[start:].count(BEGIN)
        assert frames >= 3, f"a burst jumped in {frames} frame(s)"
        assert took < 0.5, f"a burst took {took:.2f}s"
        term.child.send("\x1b[<65;40;8M" * 12)
        term.settle()
        assert term.find("mouse-output-080")[1] == last, "down did not undo up"
        # A long draft takes the wheel over itself, and only there.
        for number in range(14):
            term.child.send(f"draft-{number:02}\n")
        term.shows("draft-13")
        term.settle()
        assert "draft-00" not in term.text(), term.text()
        term.child.send("\x1b[<64;10;{}M".format(term.find("draft-13")[1]) * 14)
        term.shows("draft-00")
        assert "mouse-output-080" in term.text(), "the transcript moved too"
        term.child.send("!")
        term.hides("draft-00")
        term.child.send("\x15\x03")
        term.settle()
        quit_cleanly(term)
        return frames


def modes(binary):
    with tempfile.TemporaryDirectory(prefix="mouse-home-") as home:
        with launch(binary, "mock-mouse-sdk.py", home) as term:
            assert b"\x1b[?1003h" in term.raw
            term.child.send("keep me")
            term.shows("keep me")
            term.child.send("\x15/settings\r")
            term.shows("Interface")
            term.settle(0.3)
            start = len(term.raw)
            term.click(term.find("Mouse"))
            term.shows("Scroll only")
            term.settle()
            sent = bytes(term.raw[start:])
            assert b"\x1b[?1003l" in sent and b"\x1b[?1000h" in sent, sent
            assert b"\x1b[?1003h" not in sent[sent.index(b"\x1b[?1000h"):], "motion still asked for"
            # Clicks are no longer dshrs's; the keyboard still changes it.
            term.click(term.find("Mouse"))
            term.settle(0.3)
            assert "Scroll only" in term.text(), term.text()
            term.child.send("\r")
            term.shows("‹ Off ›")
            term.child.send("\x1b")
            term.hides("Interface")
            quit_cleanly(term)
        config = [path for path in Path(home).rglob("config.json") if "mouse" in path.read_text()]
        assert config and json.loads(config[0].read_text())["mouse"] == "off", config
        with launch(binary, "mock-mouse-sdk.py", home) as term:
            for mode in (rb"\x1b\[\?1000h", rb"\x1b\[\?1003h"):
                assert not re.search(mode, bytes(term.raw)), "Off was not remembered"


CASES = {"permissions": permissions,
         "scrolled_permission": scrolled_permission,
         "hover_then_enter": hover_then_enter,
         "covered_links": covered_links, "wheel": wheel, "modes": modes}
if __name__ == "__main__":
    binary = str(Path(sys.argv[1]).resolve())
    for name in sys.argv[2:] or CASES:
        result = CASES[name](binary)
        print(f"PASS: {name}" + (f" ({result} frames for a burst)" if result else ""))
