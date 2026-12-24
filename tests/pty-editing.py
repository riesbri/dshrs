"""Linux PTY regression for composer editing: python3 tests/pty-editing.py /abs/path/dshrs

Editing keys act on whole graphemes, and Up moves between soft-wrapped
rows of the draft before it recalls history. Blocks, tabs, the external
editor, undo and Command chords go through the real event loop too.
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
                          timeout=10, dimensions=(ROWS, COLS), env={**os.environ, "HOME": home,
                                         "VISUAL": "append() { printf ' a\\tb\\n' >> \"$1\"; }; append"})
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
        child.sendcontrol("c")
        wait(child, lambda t: "Type a message" in t, "wrapped draft cleared")

        # A block is one word to Ctrl+W, and Ctrl+Y puts it back folded.
        child.send("c \x1b[200~1\n2\n3\n4\n\x1b[201~")
        wait(child, lambda t: "› c [Pasted text 1: 5 lines]" in t, "block")
        child.send("\x17")
        wait(child, lambda t: "› c" in t and "Pasted" not in t, "only the block removed")
        child.send("\x19")
        wait(child, lambda t: "› c [Pasted text 1: 5 lines]" in t, "block yanked back")
        # Ctrl+G keeps the block and the tab; Ctrl+_ and Alt+/ undo and redo.
        child.send("\x07")
        wait(child, lambda t: "5 lines] a    b" in t, "editor result")
        child.send("\x1f")
        wait(child, lambda t: "5 lines]" in t and "a    b" not in t, "undone")
        child.send("\x1b/")
        wait(child, lambda t: "5 lines] a    b" in t, "redone")
        # Command chords, as the Kitty protocol reports them, type nothing.
        # The first Cmd+Backspace joins the empty last line the editor left.
        child.send("\x1b[118;9u\x1b[127;9u\x1b[127;9u")
        wait(child, lambda t: "Type a message" in t, "Cmd+Backspace cleared the line")
        # A short paste with a tab and a final newline stays readable.
        child.send("\x1b[200~x\ty\n\x1b[201~")
        wait(child, lambda t: "› x    y" in t and "Pasted" not in t, "inline paste")
        child.send("\x03\x04\x04")
        child.expect(pexpect.EOF)
        child.close()
        assert child.exitstatus == 0, child.exitstatus
    finally:
        child.close(force=True)
print("PASS: whole-grapheme Left/Backspace, Up by drawn row without recalling history, blocks, tabs and the editor")
