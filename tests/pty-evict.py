"""Linux PTY regression for history eviction: python3 tests/pty-evict.py /abs/path/dshrs

A transcript past the 512-cell bound keeps the reader's place in history
while Harness keeps adding cells (each evicting the oldest one), and Escape
still returns to the live tail.
"""
from pathlib import Path
import os
import re
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

mock = Path(__file__).with_name("mock-evict-sdk.py").resolve()
COLS, ROWS = 80, 24
screen = pyte.Screen(COLS, ROWS)
stream = pyte.ByteStream(screen)
CELL = re.compile(r"cell (\d{4})")


def pump(child, seconds=0.05):
    try:
        stream.feed(child.read_nonblocking(1 << 20, timeout=seconds))
    except pexpect.TIMEOUT:
        pass


def text():
    return "\n".join(line.rstrip() for line in screen.display)


def wait(child, predicate, what, timeout=20):
    end = time.time() + timeout
    while time.time() < end:
        pump(child)
        if predicate(text()):
            return
    raise AssertionError(f"timed out waiting for {what}:\n{text()}")


def settle(child, seconds=0.5):
    end = time.time() + seconds
    while time.time() < end:
        pump(child, 0.05)


def top_cell():
    for line in screen.display:
        match = CELL.search(line)
        if match:
            return int(match.group(1))
    return None


with tempfile.TemporaryDirectory() as home:
    child = pexpect.spawn(sys.argv[1], ["--dsh", str(mock), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
                          timeout=20, dimensions=(ROWS, COLS), env={**os.environ, "HOME": home})
    try:
        wait(child, lambda t: "Type a message" in t, "composer")
        # 540 cells now (past the 512 bound), 40 more after a pause.
        child.send("cells 540 40 6\r")
        wait(child, lambda t: "cell 0540" in t, "first batch")
        settle(child)
        child.send("\x1b[5~" * 6)
        settle(child, 1.0)
        anchored = top_cell()
        assert anchored is not None and anchored < 540, text()
        # The second batch arrives while we read; each cell evicts one.
        wait(child, lambda t: "Working" not in t, "turn end", timeout=20)
        settle(child, 1.0)
        assert top_cell() == anchored, f"top cell moved from {anchored} to {top_cell()}:\n{text()}"
        assert "Esc to latest" in text(), text()
        child.send("\x1b")
        wait(child, lambda t: "cell 0580" in t, "Escape returns to the live tail")
        child.send("\x04\x04")
        child.expect(pexpect.EOF)
        child.close()
        assert child.exitstatus == 0, child.exitstatus
    finally:
        child.close(force=True)
print(f"PASS: reading position kept at cell {anchored} while 40 cells were evicted; Escape to tail")
