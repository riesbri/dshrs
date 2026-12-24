"""Isolated Linux PTY regression for transcript scrolling: wheel steps, the
divider hint, Escape ownership, whole-frame output and page glides."""
from pathlib import Path
import os
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

mock = Path(__file__).with_name("mock-mouse-sdk.py").resolve()
COLS, ROWS = 80, 24
BEGIN, END = b"\x1b[?2026h", b"\x1b[?2026l"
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
    """Read until no output has arrived for `quiet` seconds."""
    end = time.time() + timeout
    while time.time() < end:
        size = len(raw)
        pump(child, quiet)
        if len(raw) == size:
            return
    raise AssertionError("output never settled")


def transcript_rows():
    rows = screen.display
    composer = next(i for i, row in enumerate(rows) if row.startswith("╭"))
    return rows[:composer - 1], rows[composer - 1]


def offset(before, after):
    """How many rows the transcript moved down between two screens. The last
    column is the scrollbar, which appears once history is shown."""
    before = [row[:-1].rstrip() for row in before]
    after = [row[:-1].rstrip() for row in after]
    for index, row in enumerate(before):
        if "mouse-output" in row and before.count(row) == 1 and row in after:
            return after.index(row) - index
    raise AssertionError("no shared transcript row")


def frames_for_page_up(child):
    settle(child)
    start = len(raw)
    child.send("\x1b[5~")
    settle(child)
    return raw[start:].count(BEGIN)


def text():
    return "\n".join(line.rstrip() for line in screen.display)


def wait(child, predicate, what, timeout=10):
    end = time.time() + timeout
    while time.time() < end:
        pump(child)
        if predicate(text()):
            return
    raise AssertionError(f"timed out waiting for {what}:\n{text()}")


with tempfile.TemporaryDirectory() as home:
    child = pexpect.spawn(sys.argv[1], ["--dsh", str(mock), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
                          timeout=10, dimensions=(ROWS, COLS), env={**os.environ, "HOME": home})
    try:
        wait(child, lambda t: "Type a message" in t, "composer")
        child.send("/help\r")
        wait(child, lambda t: "send prompt" in t, "help overlay")
        # The shortcut sheet and the slash menu share this space; wait for
        # the last frame bytes so a partially painted help sheet cannot look
        # like a wheel scroll.
        settle(child)
        held = text()
        child.send(b"\x1b[<65;40;12M")
        pump(child, 0.2)
        assert text() == held, "wheel changed transcript while modal owned input"
        child.send("\x1b")
        child.send("mouse-fixture-1\r")
        wait(child, lambda t: "mouse-output-080" in t, "long transcript tail")
        child.send("draft-keep")
        before = text()
        child.send(b"\x1b[<64;40;12M" * 3)
        wait(child, lambda t: "mouse-output-001" in t and t != before,
             "wheel-up changes viewport")
        assert "› draft-keep" in text(), text()
        child.send("\x1b")
        wait(child, lambda t: "mouse-output-080" in t, "Esc returns to live tail")
        assert "› draft-keep" in text(), text()
        child.send(b"\x1b[<65;40;12M")
        wait(child, lambda t: "mouse-output-080" in t, "wheel-down reaches bottom")
        assert "› draft-keep" in text(), text()

        # One wheel report moves exactly one row. A mouse notch arrives as
        # several reports at once (Ghostty sends three) and a trackpad flick
        # as a fast run; neither is scaled again or accelerated.
        settle(child)
        before, _ = transcript_rows()
        child.send(b"\x1b[<64;40;12M")
        settle(child)
        after, rule = transcript_rows()
        assert offset(before, after) == 1, (before, after)
        before = after
        child.send(b"\x1b[<64;40;12M" * 3)
        settle(child)
        after, rule = transcript_rows()
        assert offset(before, after) == 3, (before, after)
        # A fast run from the tail (the old acceleration turned five quick
        # reports into 21 rows).
        child.send("\x1b")
        wait(child, lambda t: "mouse-output-080" in t, "Esc returns to live tail")
        settle(child)
        time.sleep(0.35)  # past the Escape double-press guard
        before, _ = transcript_rows()
        for _ in range(5):
            child.send(b"\x1b[<64;40;12M")
            time.sleep(0.008)
        settle(child)
        after, rule = transcript_rows()
        assert offset(before, after) == 5, (before, after)
        # The way back is on the row above the composer, never drawn over the transcript.
        assert "─" not in rule and "Esc to latest" in rule, rule
        assert not any("↓" in row for row in after), after

        # Escape returns home; a quick second Escape must not clear the draft.
        child.send("\x1b")
        time.sleep(0.06)
        child.send("\x1b")
        settle(child)
        assert "› draft-keep" in text(), text()
        _, rule = transcript_rows()
        assert rule.strip("─ ") == "", rule

        # A held Escape whose first auto-repeat comes after the 300 ms guard
        # (kitty keyboard protocol: press, repeat, release) stays owned by the
        # return to the tail, so the late repeats cannot clear the draft.
        child.send(b"\x1b[<64;40;12M")
        settle(child)
        child.send("\x1b[27u")
        time.sleep(0.6)
        for _ in range(5):
            child.send("\x1b[27;1:2u")
            time.sleep(0.03)
        child.send("\x1b[27;1:3u")
        settle(child)
        assert "› draft-keep" in text(), text()
        # Released: deliberate fresh presses after the guard act as usual.
        time.sleep(0.35)
        child.send("\x1b[27u\x1b[27;1:3u")
        wait(child, lambda t: "Press esc again to clear" in t, "fresh Escape arms the clear")
        assert "› draft-keep" in text(), text()
        child.send("\x1b[27u")
        wait(child, lambda t: "› draft-keep" not in t, "fresh Escape clears the draft")
        child.send("\x1b[27;1:3u")
        child.send("draft-keep")
        wait(child, lambda t: "› draft-keep" in t, "draft retyped")

        # Page navigation glides over several whole frames and lands exactly.
        glide_frames = frames_for_page_up(child)
        assert glide_frames >= 3, glide_frames
        _, rule = transcript_rows()
        assert "more lines · Esc to latest" in rule, rule
        child.send("\x1b")
        settle(child)
        child.sendcontrol("u")
        child.sendcontrol("c")
        wait(child, lambda t: "Press ctrl+c again" in t, "quit prompt")
        child.send("\x04\x04")
        child.expect(pexpect.EOF)
        child.close()
        assert child.exitstatus == 0, child.exitstatus
    finally:
        child.close(force=True)
    # Every synchronized update the frontend opened, it closed.
    assert raw.count(BEGIN) == raw.count(END), (raw.count(BEGIN), raw.count(END))
    assert raw.rfind(END) > raw.rfind(BEGIN)

# With DSHRS_SMOOTH_SCROLL=0, a page moves in a single frame.
screen.reset()
raw.clear()
with tempfile.TemporaryDirectory() as home:
    child = pexpect.spawn(sys.argv[1], ["--dsh", str(mock), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
                          timeout=10, dimensions=(ROWS, COLS),
                          env={**os.environ, "HOME": home, "DSHRS_SMOOTH_SCROLL": "0"})
    try:
        wait(child, lambda t: "Type a message" in t, "composer")
        child.send("mouse-fixture-1\r")
        wait(child, lambda t: "mouse-output-080" in t, "long transcript tail")
        instant_frames = frames_for_page_up(child)
        assert instant_frames == 1, instant_frames
        _, rule = transcript_rows()
        assert "more lines · Esc to latest" in rule, rule
        child.send("\x04\x04")
        child.expect(pexpect.EOF)
        child.close()
        assert child.exitstatus == 0, child.exitstatus
    finally:
        child.close(force=True)
print(f"PASS: one row per wheel report, divider hint, Escape ownership (incl. late repeats), overlay ownership, "
      f"whole frames, page glide ({glide_frames} frames; 1 with smoothing off)")
