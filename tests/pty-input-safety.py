"""PTY regression for startup Enter, overlays and gesture boundaries."""
import base64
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

MOCK = Path(__file__).with_name("mock-input-safety-sdk.py").resolve()
COLS, ROWS = 80, 24
FRAME_END = b"\x1b[?2026l"
DRAFT = "draft-keep"


def sgr(kind, x, y, button=0):
    return f"\x1b[<{button};{x};{y}{kind}".encode()


def sgr_down(x, y):
    return sgr("M", x, y)


def sgr_drag(x, y):
    return sgr("M", x, y, button=32)


def sgr_up(x, y):
    return sgr("m", x, y)


class Term:
    def __init__(self, binary, root):
        self.root = root
        self.screen = pyte.Screen(COLS, ROWS)
        self.stream = pyte.ByteStream(self.screen)
        self.raw = bytearray()
        self.all = bytearray()
        self.frames = 0
        env = {
            "PATH": os.environ["PATH"], "TERM": "xterm-256color",
            "LC_ALL": "C.UTF-8", "HOME": str(root / "home"),
            "XDG_CONFIG_HOME": str(root / "config"),
            "XDG_DATA_HOME": str(root / "data"),
            "XDG_CACHE_HOME": str(root / "cache"),
            "XDG_STATE_HOME": str(root / "state"),
            "XDG_RUNTIME_DIR": str(root / "run"),
            "TMPDIR": str(root / "tmp"),
        }
        self.child = pexpect.spawn(str(binary), [
            "--dsh", str(MOCK), "--profile", "sdk", "--home", str(root / "dsh"),
            "--model", "fixture/fixture",
        ], cwd=root / "work", dimensions=(ROWS, COLS), env=env, timeout=10)
        self.child.delaybeforesend = None

    def pump(self, timeout=0.05):
        try:
            data = self.child.read_nonblocking(65536, timeout=timeout)
        except pexpect.TIMEOUT:
            return False
        self.raw.extend(data)
        self.all.extend(data)
        self.frames = self.all.count(FRAME_END)
        self.stream.feed(data)
        return True

    def text(self):
        return "\n".join(line.rstrip() for line in self.screen.display)

    def wait(self, predicate, what, timeout=15):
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

    def row_of(self, needle):
        for y, row in enumerate(self.screen.display):
            if needle in row:
                return y, row.index(needle)
        raise AssertionError(f"{needle!r} not on screen:\n{self.text()}")

    def cell_style(self, x, y):
        cell = self.screen.buffer[y][x]
        return (cell.fg, cell.bg, cell.reverse, cell.bold, cell.underscore, cell.italics)

    def drag(self, start_x, start_y, end_x, end_y):
        """Press and drag across cells; wait for the anchor highlight."""
        before = self.cell_style(start_x, start_y)
        self.child.send(sgr_down(start_x + 1, start_y + 1))
        self.child.send(sgr_drag(end_x + 1, end_y + 1))
        self.wait(lambda _: self.cell_style(start_x, start_y) != before, "drag highlight")
        return before, self.cell_style(start_x, start_y)

    def composer_top(self):
        for y, row in enumerate(self.screen.display):
            if row.startswith("╭"):
                return y
        raise AssertionError(f"composer not on screen:\n{self.text()}")

    def transcript_rows(self):
        # The activity row sits directly above the composer and may change
        # from running status to the idle divider; the transcript above it
        # must not move while a selection holds the drawn layout.
        top = self.composer_top()
        return tuple(row.rstrip() for row in self.screen.display[:max(top - 1, 0)])

    def osc52_payloads(self):
        return re.findall(rb"\x1b\]52;c;([A-Za-z0-9+/=]+)(?:\x07|\x1b\\)", bytes(self.raw))

    def resize(self, rows, cols):
        before = self.frames
        self.child.setwinsize(rows, cols)
        self.screen.resize(rows, cols)
        self.stream = pyte.ByteStream(self.screen)
        self.wait(lambda _: self.frames > before, f"{rows}x{cols} redraw")

    def close(self):
        try:
            if self.child.isalive():
                self.child.send("\x03\x04\x04")
                try:
                    self.child.expect(pexpect.EOF, timeout=5)
                except pexpect.TIMEOUT:
                    pass
                self.raw.extend(self.child.before or b"")
                self.all.extend(self.child.before or b"")
            self.child.close(force=self.child.isalive())
        except Exception:
            try:
                self.child.close(force=True)
            except Exception:
                pass


def scratch():
    root = Path(tempfile.mkdtemp(prefix="safety-"))
    for name in ("home", "dsh", "work", "run", "tmp", "config", "data", "cache", "state"):
        (root / name).mkdir()
    return root


def queries(root):
    path = root / "home" / "queries.jsonl"
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()]


def approval_responses(root):
    path = root / "home" / "responses.jsonl"
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()]


def main(binary):
    root = scratch()
    child = Term(binary, root)
    try:
        child.shows("Waiting for Harness…")
        # Type and press Enter while Harness initialize is still held.
        child.child.send("ready-prompt")
        child.shows("› ready-prompt")
        child.child.send("\r")
        child.shows("Still connecting to Harness")
        child.shows("› ready-prompt")
        assert queries(root) == [], queries(root)
        assert child.child.isalive()

        # Ready arrives: the held draft is not submitted by the transition or
        # a redraw, and no request was sent.
        (root / "home" / "release-ready").touch()
        child.shows("● ready")
        child.shows("› ready-prompt")
        child.pump(0.3)
        assert queries(root) == [], queries(root)
        assert "● safety-reply" not in child.text(), child.text()

        # One deliberate Enter sends the exact prompt once.
        child.child.send("\r")
        child.wait(lambda _: queries(root) == ["ready-prompt"], "single admitted prompt")
        child.shows("safety-reply")
        child.shows("line-025")
        child.wait(lambda text: "● ready" in text, "idle footer after first reply")
        assert queries(root) == ["ready-prompt"], queries(root)

        # Keep a draft in the composer across the overlay, resize and approval
        # checks: none of them may consume or leak it.
        child.child.send(DRAFT)
        child.shows(f"› {DRAFT}")

        # Picker overlay opened mid-drag and closed before the mouse release:
        # the stale release must not revive the selection or copy obscured
        # text, and the draft stays intact.
        y, x = child.row_of("line-025")
        child.raw.clear()
        plain_style, selected_style = child.drag(x, y, x + len("line-025"), y)
        assert plain_style != selected_style
        child.child.send(b"\x14")  # Ctrl-T
        child.shows("Tool results")
        assert not child.osc52_payloads(), bytes(child.raw)
        child.child.send(b"\x1b")
        child.wait(
            lambda text: "Tool results" not in text and f"› {DRAFT}" in text
            and child.cell_style(x, y) == plain_style,
            "picker closed before release",
        )
        assert not child.osc52_payloads(), bytes(child.raw)
        child.child.send(sgr_up(x + len("line-025") + 1, y + 1))
        # The next key effect proves the stale release was already consumed.
        child.child.send("!")
        child.shows(f"› {DRAFT}!")
        assert not child.osc52_payloads(), bytes(child.raw)
        child.child.send("\x7f")
        child.shows(f"› {DRAFT}")
        assert f"› {DRAFT}!" not in child.text()
        assert queries(root) == ["ready-prompt"], queries(root)

        # Narrow resize while the mouse is still held cancels the gesture; its
        # later release cannot copy stale coordinates and the composer stays
        # usable.
        y, x = child.row_of("line-025")
        child.raw.clear()
        child.drag(x, y, x + len("line-025"), y)
        child.resize(20, 40)
        child.wait(
            lambda text: "line-025" in text and "line-030" in text
            and not any("line-025" in row and "line-030" in row
                        for row in child.screen.display)
            and f"› {DRAFT}" in text and "Esc cancel selection" not in text,
            "narrow resize cancels the held drag",
        )
        assert (child.screen.lines, child.screen.columns) == (20, 40)
        assert not child.osc52_payloads(), bytes(child.raw)
        child.child.send(sgr_up(x + len("line-025") + 1, y + 1))
        child.child.send("!")
        child.shows(f"› {DRAFT}!")
        assert not child.osc52_payloads(), bytes(child.raw)
        child.child.send("\x7f")
        child.shows(f"› {DRAFT}")
        assert queries(root) == ["ready-prompt"], queries(root)
        child.resize(ROWS, COLS)
        child.wait(
            lambda text: any("line-025" in row and "line-030" in row
                             for row in child.screen.display)
            and f"› {DRAFT}" in text,
            "wide layout after restoring the terminal size",
        )
        assert (child.screen.lines, child.screen.columns) == (ROWS, COLS)

        # Start a second held turn; its reply arrives only while the mouse is
        # held. The frozen viewport keeps every visible row in place and the
        # release copies only the originally visible selection.
        child.child.send("\x15")  # Ctrl-U clears the preserved draft.
        child.shows("Type a message")
        child.child.send("incoming-prompt\r")
        child.wait(lambda _: queries(root) == ["ready-prompt", "incoming-prompt"],
                   "second admitted prompt")
        child.wait(lambda text: "Type a message" in text and "● ready" not in text,
                   "second turn running")
        child.child.send(DRAFT)
        child.shows(f"› {DRAFT}")

        start_y, start_x = child.row_of("line-017")
        end_y, end_x = child.row_of("line-030")
        end_x += len("line-030")
        expected_copy = " ".join(f"line-{index:03d}" for index in range(17, 31))
        child.raw.clear()
        _, selected_style = child.drag(start_x, start_y, end_x, end_y)
        held = child.transcript_rows()
        assert "incoming-reply" not in child.text(), child.text()
        assert not child.osc52_payloads(), bytes(child.raw)
        (root / "home" / "deliver-incoming").touch()
        child.wait(
            lambda text: "● ready" in text and "incoming-reply" not in text
            and child.cell_style(start_x, start_y) == selected_style,
            "incoming reply settled while the selection is held",
        )
        assert child.transcript_rows() == held, (
            f"held viewport moved on incoming output:\n{held}\n!=\n{child.transcript_rows()}"
        )
        assert not child.osc52_payloads(), bytes(child.raw)
        child.child.send(sgr_up(end_x + 1, end_y + 1))
        child.wait(lambda _: child.osc52_payloads(), "OSC 52 copy on release")
        payloads = child.osc52_payloads()
        assert len(payloads) == 1, f"expected one clipboard write, got {len(payloads)}"
        copied = [base64.b64decode(payload).decode("utf-8") for payload in payloads]
        assert copied == [expected_copy], f"clipboard mismatch: {copied!r}"
        assert "incoming-reply" not in child.text(), child.text()
        child.child.send(b"\x1b")
        child.wait(
            lambda text: "incoming-reply" in text and "incoming-030" in text
            and f"› {DRAFT}" in text,
            "incoming reply visible after the selection is released",
        )
        assert queries(root) == ["ready-prompt", "incoming-prompt"], queries(root)

        # An approval overlay arriving mid-drag cancels the gesture: the old
        # release and a stray key neither approve, copy, nor leak into the
        # draft; cancelling records only the cancelled outcome.
        y, x = child.row_of("incoming-020")
        width = len("incoming-020")
        child.raw.clear()
        child.drag(x, y, x + width, y)
        (root / "home" / "request-approval").touch()
        child.wait(
            lambda text: "Allow fixture-write?" in text
            and "Esc cancel selection" not in text,
            "approval overlay mid-drag",
        )
        assert not child.osc52_payloads(), bytes(child.raw)
        child.child.send(sgr_up(x + width + 1, y + 1))
        child.child.send("x")
        child.child.send(b"\x03")  # Ctrl-C cancels the panel without clearing the draft.
        child.wait(lambda _: approval_responses(root), "approval cancellation recorded")
        child.wait(
            lambda text: "Allow fixture-write?" not in text and f"› {DRAFT}" in text
            and f"› {DRAFT}x" not in text,
            "draft intact after the approval overlay",
        )
        assert approval_responses(root) == [
            {"id": "safety-approval", "result": {"outcome": "cancelled"}}
        ], approval_responses(root)
        assert not child.osc52_payloads(), bytes(child.raw)
        assert queries(root) == ["ready-prompt", "incoming-prompt"], queries(root)
    finally:
        child.close()
    output = bytes(child.all)
    assert b"\x1b[?1049l" in output
    assert b"\x1b[?2004l" in output
    assert queries(root) == ["ready-prompt", "incoming-prompt"], queries(root)


if __name__ == "__main__":
    main(sys.argv[1])
    print("PASS: Enter before Ready keeps the draft and sends once; picker open/close before "
          "release copies nothing and keeps the draft; narrow resize cancels a held drag; "
          "incoming output during a held selection keeps rows and copies exact OSC 52 text; "
          "approval overlay consumes a release/key without approving, copying or leaking")
