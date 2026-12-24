"""Isolated PTY regression for local transcript find: a folded run with E0425
on line 450 (bounded matched excerpt), a later reply and a long Markdown table
with E0425 near its end, a preserved draft, stepping matches with wrap,
reverse-video highlight and Esc restoring folds and sequence."""
from pathlib import Path
import os
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

mock = Path(__file__).with_name("mock-find-sdk.py").resolve()
COLS, ROWS = 100, 32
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


def text():
    return "\n".join(line.rstrip() for line in screen.display)


def wait(child, predicate, what, timeout=15):
    end = time.time() + timeout
    while time.time() < end:
        pump(child)
        if predicate():
            return
    raise AssertionError(f"timed out waiting for {what}:\n{text()}")


def shows(child, needle):
    wait(child, lambda: needle in text(), repr(needle))


def hides(child, needle):
    wait(child, lambda: needle not in text(), f"no {needle!r}")


def reverse_cells(needle):
    """Count cells spelling `needle` on screen rows with reverse video set."""
    found = 0
    for y, row in enumerate(screen.display):
        start = row.find(needle)
        while start >= 0:
            if all(screen.buffer[y][start + offset].reverse for offset in range(len(needle))):
                found += 1
            start = row.find(needle, start + len(needle))
    return found


def reverse_on_row(row_needle, needle):
    """Whether `needle` is reverse-highlighted on a screen row containing
    `row_needle`."""
    for y, row in enumerate(screen.display):
        if row_needle not in row:
            continue
        start = row.find(needle)
        while start >= 0:
            if all(screen.buffer[y][start + offset].reverse for offset in range(len(needle))):
                return True
            start = row.find(needle, start + len(needle))
    return False


with tempfile.TemporaryDirectory(prefix="dshrs-find-") as home:
    env = {
        "HOME": home,
        "TMPDIR": home,
        "XDG_CONFIG_HOME": home,
        "XDG_STATE_HOME": home,
        "XDG_DATA_HOME": home,
        "XDG_CACHE_HOME": home,
        "PATH": os.environ["PATH"],
        "LANG": "C.UTF-8",
        "TERM": "xterm-256color",
    }
    child = pexpect.spawn(
        sys.argv[1],
        ["--dsh", str(mock), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
        env=env,
        cwd=home,
        dimensions=(ROWS, COLS),
        timeout=10,
    )
    try:
        wait(child, lambda: "Type a message" in text() and "ready" in screen.display[-1],
             "composer ready")
        child.send("seed transcript\r")
        shows(child, "table-error E0425 tail")
        hides(child, "compiler-error-marker")

        # Half-written draft stays in the composer while find is open.
        child.send("draft keep")
        shows(child, "› draft keep")
        child.sendcontrol("f")
        shows(child, "recent transcript")
        shows(child, "0/0")
        child.send("E0425")
        shows(child, "recent transcript: E0425")
        shows(child, "1/3")
        # The matching folded run opens; its hit past the inline row cap is a
        # bounded matched excerpt, not an unbounded result.
        shows(child, "compiler-error-marker E0425")
        shows(child, "matched excerpt")
        shows(child, "▴ collapse")
        shows(child, "› draft keep")
        wait(child, lambda: reverse_cells("E0425") >= 1, "reverse-video highlight")

        # Enter steps to the later reply; the tool run folds back.
        child.send("\r")
        shows(child, "2/3")
        shows(child, "reply-error E0425")
        hides(child, "compiler-error-marker")
        wait(
            child,
            lambda: reverse_on_row("reply-error", "E0425")
            and not reverse_on_row("table-error", "E0425"),
            "exact reply highlight",
        )
        # Enter steps to the error near the end of a long Markdown table: the
        # exact table row is revealed and highlighted, not the first row.
        child.send("\r")
        shows(child, "3/3")
        shows(child, "table-error E0425 tail")
        hides(child, "reply-error E0425")
        hides(child, "row │ note")
        wait(
            child,
            lambda: reverse_on_row("table-error", "E0425")
            and not reverse_on_row("reply-error", "E0425"),
            "exact table-row highlight only",
        )
        child.send("\r")
        shows(child, "1/3")
        shows(child, "wrapped")
        shows(child, "compiler-error-marker E0425")

        # Esc closes find, restores the folded run and leaves the draft.
        child.send("\x1b")
        hides(child, "recent transcript")
        hides(child, "compiler-error-marker")
        shows(child, "table-error E0425 tail")
        shows(child, "› draft keep")
        child.send("-tail")
        shows(child, "› draft keep-tail")
        child.send("\r")
        shows(child, "draft-continued")

        child.send("\x04\x04")
        child.expect(pexpect.EOF)
        child.close()
        assert child.exitstatus == 0, child.exitstatus
    finally:
        child.close(force=True)
print("PASS: local find opens with a draft, labels recent transcript, reveals only the "
      "matching folded run as a bounded excerpt with reverse highlight, steps through the "
      "reply and a long Markdown table row, wraps between matches, and Esc restores folds "
      "and the preserved draft")
