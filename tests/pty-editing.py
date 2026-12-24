"""Linux PTY regression for composer editing: python3 tests/pty-editing.py /abs/path/dshrs

Editing keys act on whole graphemes, and Up moves between soft-wrapped
rows of the draft before it recalls history, through the real event loop.
"""
from pathlib import Path
import os
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

mock = Path(__file__).with_name("mock-sdk.py").resolve()
COLS, ROWS = 40, 20
screen = pyte.Screen(COLS, ROWS)
stream = pyte.ByteStream(screen)


def pump(child, seconds=0.05):
    try:
        stream.feed(child.read_nonblocking(65536, timeout=seconds))
    except pexpect.TIMEOUT:
        pass


def text():
    return "\n".join(line.rstrip() for line in screen.display)


def wait(child, predicate, what, timeout=10):
    end = time.time() + timeout
    while time.time() < end:
        pump(child)
        if predicate(text()):
            return
    raise AssertionError(f"timed out waiting for {what}:\n{text()}")


def composer():
    rows = screen.display
    top = next(i for i, row in enumerate(rows) if row.startswith("╭"))
    bottom = next(i for i, row in enumerate(rows) if i > top and row.startswith("╰"))
    return [row.strip().strip("│").strip() for row in rows[top + 1:bottom]], top


with tempfile.TemporaryDirectory() as home:
    child = pexpect.spawn(sys.argv[1], ["--dsh", str(mock), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
                          timeout=10, dimensions=(ROWS, COLS), env={**os.environ, "HOME": home})
    try:
        wait(child, lambda t: "Type a message" in t, "composer")
        # A decomposed é (e + U+0301) is one grapheme: Left steps over it and
        # Backspace removes it whole. (Emoji clusters are covered by unit
        # tests; pyte cannot display skin-tone or ZWJ sequences.)
        child.send("ae\u0301b")
        wait(child, lambda t: "› ae\u0301b" in t or "› aéb" in t, "typed text")
        child.send("\x1b[D")          # Left: before "b"
        child.send("\x7f")            # Backspace: the whole é
        wait(child, lambda t: "› ab" in t, "é removed whole")
        assert "\u0301" not in text(), "a lone combining mark was left behind"
        child.sendcontrol("c")        # clears a non-empty draft
        wait(child, lambda t: "Type a message" in t, "draft cleared")

        # A draft that soft-wraps; Up moves the caret up one drawn row and
        # keeps the draft (it does not recall history).
        draft = "the quick brown fox jumps over the lazy dog and keeps running far"
        child.send(draft)
        wait(child, lambda t: "running far" in t, "wrapped draft")
        rows, top = composer()
        assert len([row for row in rows if row]) >= 2, rows
        before = screen.cursor.y
        child.send("\x1b[A")          # Up
        time.sleep(0.3)
        pump(child, 0.2)
        assert screen.cursor.y == before - 1, (before, screen.cursor.y, text())
        rows_after, _ = composer()
        assert rows_after == rows, "Up changed the draft instead of moving the caret"
        child.send("\x03\x04\x04")
        child.expect(pexpect.EOF)
        child.close()
        assert child.exitstatus == 0, child.exitstatus
    finally:
        child.close(force=True)
print("PASS: whole-grapheme Left/Backspace, Up by drawn row without recalling history")
