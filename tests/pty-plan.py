"""Native plan-review wait: static status, scrolling and transcript selection.

Runs on Linux with pexpect + pyte. The fixture uses Harness's semantic
``intent.kind = "plan-review"`` signal, not header or plan text.
"""
import base64
import os
from pathlib import Path
import re
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte
from wide_screen import Screen

mock = Path(__file__).with_name("mock-plan-sdk.py").resolve()
COLS, ROWS = 80, 24
BEGIN, END = b"\x1b[?2026h", b"\x1b[?2026l"
screen = Screen(COLS, ROWS)
stream = pyte.ByteStream(screen)
raw = bytearray()


def pump(child, seconds=0.05):
    try:
        data = child.read_nonblocking(65536, timeout=seconds)
        raw.extend(data)
        stream.feed(data)
    except pexpect.TIMEOUT:
        pass


def settle(child, quiet=0.25, timeout=5):
    end = time.time() + timeout
    while time.time() < end:
        size = len(raw)
        pump(child, quiet)
        if len(raw) == size:
            return
    raise AssertionError("output never settled")


def text():
    return "\n".join(line.rstrip() for line in screen.display)


def drain(child, seconds=0.3):
    """Keep pumping for a wall-clock interval so queued input is consumed."""
    end = time.time() + seconds
    while time.time() < end:
        pump(child, 0.05)


def wait_frame(child):
    wait(child, lambda: raw.endswith(END), "synchronized frame")


def wait(child, predicate, what, timeout=10):
    end = time.time() + timeout
    while time.time() < end:
        pump(child)
        if predicate():
            return
    raise AssertionError(f"timed out waiting for {what}:\n{text()}")


def row_of(needle):
    for index, row in enumerate(screen.display):
        if needle in row:
            return index
    raise AssertionError(f"{needle!r} not on screen:\n{text()}")


def sgr(kind, x, y, button=0):
    """Down/drag/up in SGR mouse encoding, 1-based cells."""
    return f"\x1b[<{button};{x};{y}{kind}".encode()


def osc52_payloads():
    return re.findall(rb"\x1b\]52;c;([A-Za-z0-9+/=]+)(?:\x07|\x1b\\)", bytes(raw))


def clipboard():
    return [base64.b64decode(payload).decode("utf-8") for payload in osc52_payloads()]


def drag_copy(child, needle, length, expected, click_y=None):
    drain(child, 0.2)
    wait_frame(child)
    before = len(osc52_payloads())
    y = row_of(needle) if click_y is None else click_y
    x = screen.display[y].index(needle) + 1
    child.delaybeforesend = None
    child.send(sgr("M", x, y + 1))
    pump(child, 0.15)
    child.send(sgr("M", x + length, y + 1, button=32))
    pump(child, 0.15)
    child.send(sgr("m", x + length, y + 1))
    wait(child, lambda: len(osc52_payloads()) == before + 1, f"copy of {needle}")
    assert clipboard()[-1] == expected, clipboard()[-1]


def double_click_copy(child, needle, expected):
    drain(child, 0.2)
    wait_frame(child)
    before = len(osc52_payloads())
    y = row_of(needle)
    x = screen.display[y].index(needle) + 1
    down, up = sgr("M", x, y + 1), sgr("m", x, y + 1)
    child.delaybeforesend = None
    child.send(down + up + down)
    pump(child, 0.2)
    assert len(osc52_payloads()) == before, "double-click copied before its second release"
    child.send(up)
    wait(child, lambda: len(osc52_payloads()) == before + 1,
         f"double-click copy of {needle}")
    assert clipboard()[-1] == expected, clipboard()[-1]


with tempfile.TemporaryDirectory() as home:
    child = pexpect.spawn(
        sys.argv[1],
        ["--dsh", str(mock), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
        env={**os.environ, "HOME": home},
        dimensions=(ROWS, COLS),
        timeout=10,
    )
    try:
        wait(child, lambda: "Type a message" in text(), "composer")
        child.send("plan-fixture\r")
        wait(child, lambda: "Plan ready · awaiting approval" in text()
             and "Harness asks" in text() and "plan-line-059" in text(),
             "plan review panel and plan tail")
        wait(child, lambda: "Working" not in text(), "plan activity settles")

        # Keys typed about 100 ms apart are ordinary typing, not an answer.
        child.send(b"2")
        pump(child, 0.1)
        child.send(b"\r")
        drain(child, 0.2)
        assert "Harness asks" in text() and "Plan ready · awaiting approval" in text(), text()

        # The plan starts above the visible transcript. The wheel must reach it
        # while the decision panel remains anchored.
        assert "plan-line-000" not in text(), text()
        child.send(b"\x1b[<64;40;10M" * 90)
        wait(child, lambda: "plan-line-000" in text(), "wheel-up reaches plan start")
        assert "Plan ready · awaiting approval" in text(), text()
        assert "Harness asks" in text() and "Approve" in text(), text()

        # Drag-select a plan line and copy it without answering the plan.
        drag_copy(child, "plan-line-000", len("plan-line-000"), "plan-line-000")
        assert "Harness asks" in text(), text()

        # PgDn returns to the tail. The old highlight and its presentation
        # hold may go, but the clipboard and the panel must stay.
        for _ in range(8):
            child.send("\x1b[6~")
            pump(child, 0.15)
        wait(child, lambda: "plan-line-059" in text(), "PgDn returns to the plan tail")
        assert clipboard() == ["plan-line-000"], clipboard()
        assert "Plan ready · awaiting approval" in text(), text()
        assert "Harness asks" in text(), text()

        # Copy a second passage while the same plan is still pending.
        drag_copy(child, "plan-line-059", len("plan-line-059"), "plan-line-059")
        assert clipboard() == ["plan-line-000", "plan-line-059"], clipboard()
        assert "Harness asks" in text(), text()

        # Wheel back to the top; scrolling must not copy or dismiss anything.
        child.send(b"\x1b[<64;40;10M" * 90)
        wait(child, lambda: "plan-line-000" in text(), "wheel-up returns to plan start")
        assert clipboard() == ["plan-line-000", "plan-line-059"], clipboard()
        assert "Harness asks" in text(), text()

        # Double-click the Unicode word and the identifier split by a soft
        # wrap. The identifier copy must join its wrapped segments exactly.
        unicode_word = "漢字e\u0301"
        identifier = "long_identifier_value_" + "wrapped_" * 8
        wait(child, lambda: "Unicode" in text(), "Unicode plan word")
        double_click_copy(child, "漢", unicode_word)
        wait(child, lambda: "long_identifier_value_" in text(), "wrapped identifier")
        double_click_copy(child, "long_identifier_value_", identifier)
        assert clipboard()[:2] == ["plan-line-000", "plan-line-059"], clipboard()
        assert "Harness asks" in text(), text()

        # Escape clears the copied highlight and returns to the live tail, but
        # must not dismiss the pending plan. The clipboard stays intact.
        before_escape = len(osc52_payloads())
        child.send(b"\x1b")
        wait(child, lambda: "plan-line-059" in text() and "Harness asks" in text(),
             "Escape cancels selection without dismissing the plan")
        assert len(osc52_payloads()) == before_escape, clipboard()

        # Up/Down still navigates the question: Down cancels any selection and
        # moves to Keep planning; Enter answers rather than scrolling/approving.
        drain(child, 0.6)  # Let the panel arm after 500 ms of quiet input.
        child.send(b"\x1b[B\r")
        wait(child, lambda: "Plan review kept planning." in text()
             and "Plan ready" not in text() and "ready" in screen.display[-1],
             "answered plan review resumed normal state")
        assert "Harness asks" not in text(), text()

        child.send("\x04\x04")
        child.expect(pexpect.EOF)
        child.close()
        assert child.exitstatus == 0, child.exitstatus
    finally:
        child.close(force=True)

assert raw.count(BEGIN) == raw.count(END), (raw.count(BEGIN), raw.count(END))
assert raw.rfind(END) > raw.rfind(BEGIN)
print("PASS: plan review waits statically; wheel/PgDn scroll while the panel stays; "
      "drag, repeated and double-click copies use the native selection path; "
      "question navigation still answers")
