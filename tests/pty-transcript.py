"""PTY regression for transcript presentation: tool runs, display modes,
in-place expansion by click, selection safety and the new-content cue."""
import os
from pathlib import Path
import base64
import re
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

mock = Path(__file__).with_name("mock-transcript-sdk.py").resolve()
COLS, ROWS = 80, 30
screen = pyte.Screen(COLS, ROWS)
stream = pyte.ByteStream(screen)
raw = bytearray()


def pump(child, seconds=0.05):
    try:
        data = child.read_nonblocking(65536, timeout=seconds)
        raw.extend(data)
        stream.feed(data)
    except pexpect.TIMEOUT:
        pass


def settle(child, quiet=0.3, timeout=5):
    end = time.time() + timeout
    while time.time() < end:
        size = len(raw)
        pump(child, quiet)
        if len(raw) == size:
            return
    raise AssertionError("output never settled")


def text():
    return "\n".join(line.rstrip() for line in screen.display)


def wait(child, predicate, what, timeout=10):
    end = time.time() + timeout
    while time.time() < end:
        pump(child)
        if predicate(text()):
            return
    raise AssertionError(f"timed out waiting for {what}:\n{text()}")


def shows(child, needle):
    wait(child, lambda t: needle in t, repr(needle))


def hides(child, needle):
    wait(child, lambda t: needle not in t, f"no {needle!r}")


def find(needle):
    for y, row in enumerate(screen.display):
        x = row.find(needle)
        if x >= 0:
            return x, y
    raise AssertionError(f"missing {needle!r}:\n{text()}")


def click(child, x, y):
    """A stationary left click at a 0-based cell (SGR mouse reports are 1-based)."""
    child.send(f"\x1b[<0;{x + 1};{y + 1}M".encode())
    child.send(f"\x1b[<0;{x + 1};{y + 1}m".encode())


def rule():
    rows = screen.display
    composer = next(i for i, row in enumerate(rows) if row.startswith("╭"))
    return rows[composer - 1].strip()


with tempfile.TemporaryDirectory() as home:
    child = pexpect.spawn(sys.argv[1], ["--dsh", str(mock), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
                          timeout=10, dimensions=(ROWS, COLS), env={**os.environ, "HOME": home})
    try:
        shows(child, "Type a message")
        child.send("transcript-1\r")
        shows(child, "run-reply")
        # Normal: one Claude Code style summary, no total count; the
        # failure stays listed under it.
        shows(child, "◇ Read 4 files · 1 failed")
        shows(child, "◇ Read File delta.txt")
        shows(child, "⎿ delta-line-1 · 3 lines")
        assert "alpha.txt" not in text() and "tool calls" not in text(), text()

        # Focus keeps the same summary and the failure.
        child.send("/view focus\r")
        shows(child, "View: focus")
        assert "◇ Read 4 files · 1 failed" in text() and "delta-line-1" in text(), text()

        # Clicking the summary opens the run; clicking a call's icon expands
        # its arguments and output in place; "▴ collapse" closes it.
        settle(child)
        click(child, *find("◇ Read 4 files"))
        shows(child, "◇ Read File alpha.txt")
        shows(child, "⎿ Read 9 lines")
        settle(child)
        time.sleep(0.4)  # past the double-click window
        x, y = find("◇ Read File beta.txt")
        click(child, x, y)
        shows(child, "┆ path: beta.txt")
        shows(child, "beta-line-9")
        settle(child)
        time.sleep(0.4)
        click(child, *find("▴ collapse"))
        hides(child, "beta-line-9")

        # Ctrl-O toggles Detailed (longer previews) and back.
        child.sendcontrol("o")
        shows(child, "gamma-line-8")
        shows(child, "+1 line · click to expand")
        child.sendcontrol("o")
        hides(child, "gamma-line-8")

        # Dragging across the run copies the calls, never the summary.
        settle(child)
        time.sleep(0.4)
        start = len(raw)
        x0, y0 = find("◇ Read File alpha.txt")
        x1, y1 = find("run-reply")
        child.send(f"\x1b[<0;{x0 + 1};{y0 + 1}M".encode())
        child.send(f"\x1b[<32;{x1 + 10};{y1 + 1}M".encode())
        child.send(f"\x1b[<0;{x1 + 10};{y1 + 1}m".encode())
        shows(child, "Copy sent")
        copies = re.findall(rb"\x1b\]52;c;([A-Za-z0-9+/=]*)\x07", bytes(raw[start:]))
        assert copies, bytes(raw[start:])[-400:]
        copied = base64.b64decode(copies[-1]).decode()
        assert "Read File alpha.txt" in copied and "run-reply" in copied, copied
        assert "Read 4 files" not in copied, copied

        # New content while reading history is counted, not followed.
        child.send("\x1b")
        settle(child)
        time.sleep(0.4)
        child.send("transcript-2\r")
        shows(child, "filler-060")
        child.send("\x1b[5~")  # PageUp
        wait(child, lambda t: "more lines · Esc to latest" in rule() or "↓" in rule(), "history cue")
        assert "new" not in rule(), rule()
        wait(child, lambda t: "1 new message" in rule(), "new-message cue", timeout=15)
        assert "late-reply-arrived" not in text(), text()
        child.send("\x1b")
        shows(child, "late-reply-arrived")
        wait(child, lambda t: "new" not in rule(), "cue cleared")

        # An applied edit shows its diff under the call; /diffs toggles it.
        child.send("/view normal\r")
        shows(child, "View: normal")
        child.send("transcript-3\r")
        shows(child, "edit-reply")
        shows(child, "◆ Edited 1 file +1 −1")
        shows(child, "◆ Edit src/lib.rs")
        shows(child, "⎿ Added 1 line, removed 1 line")
        shows(child, "- old-line")
        shows(child, "+ new-line")
        child.send("/diffs\r")
        shows(child, "Diffs: off")
        hides(child, "+ new-line")
        # Off, the summary is today's: no arguments to estimate counts from.
        shows(child, "◆ Edited 1 file")
        assert "+1 −1" not in text(), text()
        child.send("/diffs on\r")
        shows(child, "+ new-line")

        child.send("\x04\x04")
        child.expect(pexpect.EOF)
        child.close()
        assert child.exitstatus == 0, child.exitstatus
    finally:
        child.close(force=True)
print("PASS: Claude Code style run summaries, focus/normal/detailed, click open/expand/collapse "
      "in place, copy without summaries, new-content cue while reading history, applied diffs "
      "and /diffs")
