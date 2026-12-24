"""Composer title and footer selection through SGR input and decoded OSC 52.

Run: python3 tests/pty-chrome-selection.py /absolute/path/to/dshrs
Requires pexpect + pyte; uses a temporary HOME and a strict mock SDK.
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

MOCK = Path(__file__).with_name("mock-mouse-sdk.py").resolve()
COLS, ROWS = 80, 24
FRAME_END = b"\x1b[?2026l"
CLIPBOARD = re.compile(rb"\x1b\]52;c;([A-Za-z0-9+/=]+)(?:\x07|\x1b\\)")

screen = pyte.Screen(COLS, ROWS)
stream = pyte.ByteStream(screen)
raw = bytearray()


def pump(child, timeout=0.05):
    try:
        data = child.read_nonblocking(65536, timeout=timeout)
    except pexpect.TIMEOUT:
        return
    except pexpect.EOF as error:
        raise AssertionError(f"frontend exited during the fixture:\n{text()}") from error
    raw.extend(data)
    stream.feed(data)


def cells(y):
    return [screen.buffer[y][x].data for x in range(COLS)]


def text():
    return "\n".join("".join(cells(y)).rstrip() for y in range(ROWS))


def wait(child, predicate, what):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        pump(child)
        if raw.endswith(FRAME_END) and predicate():
            return
    raise AssertionError(f"timed out waiting for {what}:\n{text()}")


def drain(child, seconds=0.25):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        pump(child)


def locate(y, needle):
    row = cells(y)
    for x in range(COLS - len(needle) + 1):
        if row[x:x + len(needle)] == list(needle):
            return x, y
    raise AssertionError(f"{needle!r} not on row {y}:\n{text()}")


def composer_top():
    return next(y for y in range(ROWS) if cells(y)[0] == "╭")


def sgr(point, button=0, release=False):
    x, y = point
    return f"\x1b[<{button};{x + 1};{y + 1}{'m' if release else 'M'}".encode()


def copies():
    return [base64.b64decode(payload, validate=True) for payload in CLIPBOARD.findall(raw)]


def cell(point):
    x, y = point
    return screen.buffer[y][x]


def copy(child, start, end, expected, watch):
    before = copies()
    plain, corner = cell(watch), cell((COLS - 1, watch[1]))
    child.send(sgr(start) + sgr(end, button=32))
    wait(child, lambda: cell(watch) != plain, "chrome drag highlight")
    assert cell(watch).data == plain.data, "highlight obscured the text"
    assert cell((COLS - 1, watch[1])) == corner, "highlight reached the border"
    assert copies() == before, "drag copied before release"
    child.send(sgr(end, release=True))
    wait(child, lambda: len(copies()) > len(before), "OSC 52 on mouse release")
    assert copies() == before + [expected], (copies(), before + [expected])


with tempfile.TemporaryDirectory() as home:
    env = {
        "PATH": os.environ["PATH"],
        "HOME": home,
        "TERM": "xterm-256color",
        "PYTHONDONTWRITEBYTECODE": "1",
    }
    child = pexpect.spawn(sys.argv[1], ["--dsh", str(MOCK), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
                          dimensions=(ROWS, COLS), env=env, timeout=10, cwd=home)
    child.delaybeforesend = None
    try:
        wait(child, lambda: "Type a message" in text(), "empty composer")
        child.send(b"mouse-fixture-1\r")
        wait(child, lambda: "mouse-output-080" in text() and "ready" in text(), "fixture turn")

        # The model title: whole, then reversed and partial. Border cells,
        # padding and the model setting stay untouched.
        top = composer_top()
        route = locate(top, "fixture/fixture")
        end = (route[0] + len("fixture/fixture"), top)
        assert cells(top)[end[0]:] == [" ", "╮"], cells(top)
        copy(child, route, (COLS - 1, top), b"fixture/fixture", watch=route)
        copy(child, end, (route[0] + 8, top), b"fixture", watch=(route[0] + 8, top))

        # A plain click is not a copy: it opens the model picker.
        before = copies()
        click = (route[0] + 2, top)
        child.send(sgr(click) + sgr(click, release=True))
        drain(child)
        assert copies() == before, "plain click copied"
        wait(child, lambda: "Models" in text(), "model picker")
        child.send("\x1b")
        wait(child, lambda: "Models" not in text(), "model picker closed")
        assert locate(composer_top(), "fixture/fixture")

        # Footer text, ending past the right edge of the row.
        footer = ROWS - 1
        ready = locate(footer, "ready")
        copy(child, ready, (ready[0] + 5, footer), b"ready", watch=ready)

        # Focus loss and typing both cancel; a stale release copies nothing.
        before = copies()
        child.send(sgr(route) + sgr((route[0] + 7, top), button=32))
        drain(child)
        child.send(b"\x1b[O" + sgr((route[0] + 7, top), release=True))
        drain(child)
        assert copies() == before, "focus loss did not cancel the title drag"
        child.send(b"\x1b[I" + sgr(ready) + sgr((ready[0] + 5, footer), button=32))
        drain(child)
        child.send(b"x" + sgr((ready[0] + 5, footer), release=True))
        wait(child, lambda: "› x" in text(), "typing after a footer drag")
        drain(child)
        assert copies() == before, "typing left a stale footer drag active"

        child.send("\x03\x04\x04")
        child.expect(pexpect.EOF)
        child.close()
        assert child.exitstatus == 0, child.exitstatus
    finally:
        child.close(force=True)

print("PASS: title and footer drag copy, reverse/partial ranges, plain click, focus loss and typing cancel")
