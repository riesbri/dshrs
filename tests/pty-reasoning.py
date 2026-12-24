"""Native Shift+Tab reasoning cycle: advertised levels, confirmation and wrap."""
import os
from pathlib import Path
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

mock = Path(__file__).with_name("mock-reasoning-sdk.py").resolve()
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


def text():
    return "\n".join(line.rstrip() for line in screen.display)


def wait(child, predicate, what, timeout=15):
    end = time.time() + timeout
    while time.time() < end:
        pump(child)
        if predicate():
            return
    raise AssertionError(f"timed out waiting for {what}:\n{text()}")


def wait_file(child, path, what, timeout=15):
    end = time.time() + timeout
    while time.time() < end:
        pump(child)
        if path.exists():
            return
    raise AssertionError(f"timed out waiting for {what}:\n{text()}")


def title():
    return next(row for row in screen.display if row.startswith("╭")
                and "fixture/fixture" in row)


def cycle_reasoning(child, kitty=False):
    child.send("\x1b[9;2u" if kitty else "\x1b[Z")


def confirm(home, count):
    (Path(home) / f"reasoning-confirm-{count}").touch()


with tempfile.TemporaryDirectory() as home:
    child = pexpect.spawn(
        sys.argv[1],
        ["--dsh", str(mock), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
        env={**os.environ, "HOME": home},
        dimensions=(ROWS, COLS),
        timeout=10,
    )
    try:
        wait(child, lambda: "Type a message" in text() and "ready" in screen.display[-1],
             "composer")
        wait_file(child, Path(home) / "reasoning-bridge", "bridge ready")
        child.send("keep draft")
        wait(child, lambda: "› keep draft" in text(), "draft")
        request = lambda count: Path(home) / f"reasoning-request-{count}"

        # Unset → low, but the label waits for Harness's confirmation.
        cycle_reasoning(child)
        wait_file(child, request(1), "first model selection")
        assert "· low" not in title(), title()
        # Nothing flickers through the screen while the change is in flight.
        pump(child, 0.3)
        assert "Changing reasoning" not in text() and "witching model" not in text(), text()
        assert "ready" in screen.display[-1], screen.display[-1]
        confirm(home, 1)
        wait(child, lambda: "· low" in title()
             and "Reasoning: low" in text(), "confirmed low effort")
        assert "› keep draft" in text(), text()

        # A rapid second press while the change is outstanding is ignored.
        cycle_reasoning(child)
        wait_file(child, request(2), "second model selection")
        cycle_reasoning(child)
        pump(child, 0.3)
        assert not request(3).exists(), "rapid press sent another selection"
        assert "Wait for the current model selection" not in text(), text()
        confirm(home, 2)
        wait(child, lambda: "· high" in title(), "confirmed high effort")

        # Advertised order wraps through off and back to low.
        cycle_reasoning(child, kitty=True)
        wait_file(child, request(3), "third model selection")
        confirm(home, 3)
        wait(child, lambda: "· off" in title(), "confirmed off effort")
        cycle_reasoning(child)
        wait_file(child, request(4), "fourth model selection")
        confirm(home, 4)
        wait(child, lambda: "· low" in title(), "wrapped back to low")

        # A rejected change leaves the last confirmed effort in place and does
        # not wedge later presses.
        cycle_reasoning(child)
        wait_file(child, request(5), "rejected model selection")
        confirm(home, 5)
        wait(child, lambda: "Could not switch model" in text(), "rejected selection error")
        assert "· low" in title(), title()
        assert "· high" not in title(), title()
        assert "› keep draft" in text(), text()
        cycle_reasoning(child)
        wait_file(child, request(6), "retry after rejection")
        confirm(home, 6)
        wait(child, lambda: "· high" in title(), "effort after rejection")
        assert "› keep draft" in text(), text()

        child.send("\x03\x04\x04")
        child.expect(pexpect.EOF)
        child.close()
        assert child.exitstatus == 0, child.exitstatus
    finally:
        child.close(force=True)

assert raw.count(BEGIN) == raw.count(END), (raw.count(BEGIN), raw.count(END))
assert raw.rfind(END) > raw.rfind(BEGIN)
print("PASS: Shift+Tab cycles advertised efforts low→high→off→low, waits for "
      "confirmation, coalesces rapid presses and keeps a rejected prior effort")
