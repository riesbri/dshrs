"""Linux PTY check for live compaction status: python3 tests/pty-compaction.py BIN

Over a scripted SDK, a manual `/compact` and an automatic attempt inside a
turn each show "Compacting context…" while open, then restore normal
activity. Success is announced once (the manual attempt by its command
result), a failed attempt says so, and the duplicate end adds nothing.
Without the bridge Esc cannot stop a manual compaction and leaves it alone.

A second run connects the bridge: Esc during a manual `/compact` sends one
`session/compaction/cancel` for that attempt, and Harness's own
"Compaction cancelled." is the only outcome shown.
"""
import os
from pathlib import Path
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

mock = Path(__file__).with_name("mock-compaction-sdk.py").resolve()
COLS, ROWS = 80, 24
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


def wait(child, predicate, what, timeout=10):
    end = time.time() + timeout
    while time.time() < end:
        pump(child)
        if predicate(text()):
            return
    raise AssertionError(f"timed out waiting for {what}:\n{text()}")


def count(needle):
    return text().count(needle)


def spawn(home, bridge):
    global screen, stream
    screen = pyte.Screen(COLS, ROWS)
    stream = pyte.ByteStream(screen)
    env = dict(os.environ, HOME=home, MOCK_COMPACTION_BRIDGE="1" if bridge else "0",
               MOCK_COMPACTION_DONE=str(Path(home) / "fixture-done"))
    # Without MOCK_COMPACTION_BRIDGE the fixture never connects the bridge.
    args = ["--dsh", str(mock), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"]
    return pexpect.spawn(sys.argv[1], args, timeout=10, dimensions=(ROWS, COLS), env=env)


with tempfile.TemporaryDirectory() as home:
    child = spawn(home, bridge=False)
    try:
        wait(child, lambda s: "Type a message" in s, "composer")

        # Manual attempt between turns. Without the bridge there is no cancel
        # cue, and Esc does not stop it.
        child.send("/compact\r")
        wait(child, lambda s: "Compacting context…" in s, "manual compaction status")
        assert "Esc cancel" not in text(), text()
        child.send("\x1b")
        wait(child, lambda s: "Compacted 4 history items" in s, "manual command result")
        wait(child, lambda s: "Compacting" not in s, "manual status settles")
        assert count("Compacted 4 history items") == 1, text()
        assert "Context compacted" not in text(), text()

        # Automatic attempt inside a turn: the turn continues afterwards.
        child.send("auto-ok\r")
        wait(child, lambda s: "Compacting context…" in s, "automatic compaction status")
        wait(child, lambda s: "auto-ok-reply" in s, "turn continues after compaction")
        wait(child, lambda s: "Compacting" not in s and "Working" not in s, "turn settles")
        assert count("✓ Context compacted") == 1, text()

        # A failed attempt is not success, and its duplicate end is ignored.
        child.send("auto-fail\r")
        wait(child, lambda s: "Compacting context…" in s, "failing compaction status")
        wait(child, lambda s: "auto-fail-reply" in s, "turn continues after failure")
        wait(child, lambda s: "Working" not in s, "turn settles")
        assert count("Compaction failed: summarizer: timeout") == 1, text()
        assert count("✓ Context compacted") == 1, text()

        child.send("\x04\x04")
        child.expect(pexpect.EOF)
        child.close()
        assert child.exitstatus == 0, child.exitstatus
        assert (Path(home) / "fixture-done").read_text() == "ok\n", "fixture assertions failed"
    finally:
        child.close(force=True)

with tempfile.TemporaryDirectory() as home:
    child = spawn(home, bridge=True)
    try:
        wait(child, lambda s: "Type a message" in s, "composer")
        child.send("/compact\r")
        wait(child, lambda s: "Compacted 4 history items" in s, "first manual result")
        wait(child, lambda s: "Compacting" not in s, "first manual status settles")

        child.send("/compact\r")
        wait(child, lambda s: "Compacting context…" in s and "Esc cancel" in s,
             "cancellable compaction status")
        child.send("\x1b")
        wait(child, lambda s: "Compaction cancelled." in s, "cancelled command result")
        wait(child, lambda s: "Compacting" not in s, "cancelled status settles")
        assert count("Compaction cancelled.") == 1, text()
        assert count("Harness command · /compact") == 2, text()
        assert "Compaction failed" not in text(), text()
        assert "Context compacted" not in text(), text()

        child.send("\x04\x04")
        child.expect(pexpect.EOF)
        child.close()
        assert child.exitstatus == 0, child.exitstatus
        assert (Path(home) / "fixture-done").read_text() == "ok\n", "fixture assertions failed"
    finally:
        child.close(force=True)

print("PASS: manual and automatic compaction show live status, settle, "
      "and report success once and failure honestly; Esc cancels a manual "
      "compaction through the bridge with one result, and only with the bridge")
