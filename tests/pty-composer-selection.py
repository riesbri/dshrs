"""Composer mouse selection through SGR input and decoded OSC 52 output.

Run: python3 tests/pty-composer-selection.py /absolute/path/to/dshrs
Requires pexpect + pyte; uses a temporary HOME and a strict mock SDK.
"""
import base64
import os
from pathlib import Path
import re
import sys
import tempfile
import time

import fake_clipboard
import pexpect
import pyte

MOCK = Path(__file__).with_name("mock-paste-sdk.py").resolve()
COLS, ROWS = 80, 24
FRAME_END = b"\x1b[?2026l"
PASTE = "alpha\nbeta\ngamma\ndelta\nepsilon\nzeta\neta\ntheta\niota\nkappa"
MARKER = "[Pasted text 1: 10 lines]"
WRAPPED = "wrap-start " + "a" * 62 + "  漢字 🧠 e\u0301"
TAIL = "hard-line-end"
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
        raise AssertionError(f"frontend exited during the fixture:\n{text()}\n{bytes(raw[-500:])!r}") from error
    raw.extend(data)
    stream.feed(data)


def cells(y):
    # Keep terminal columns (including wide-character continuations), not
    # Python string indices into pyte's rendered display lines.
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


def composer_top():
    return next(y for y in range(ROWS) if cells(y)[0] == "╭")


def locate(needle):
    for y in range(composer_top() + 1, ROWS - 1):
        row = cells(y)
        if row[0] == "╰":
            break
        for x in range(COLS - len(needle) + 1):
            if row[x:x + len(needle)] == list(needle):
                return x, y
    raise AssertionError(f"{needle!r} not in composer:\n{text()}")


def right(point, width):
    return point[0] + width, point[1]


def cell(point):
    x, y = point
    return screen.buffer[y][x]


def sgr(point, button=0, release=False):
    x, y = point
    return f"\x1b[<{button};{x + 1};{y + 1}{'m' if release else 'M'}".encode()


def paste(payload):
    return b"\x1b[200~" + payload + b"\x1b[201~"


def copies():
    return [base64.b64decode(payload, validate=True) for payload in CLIPBOARD.findall(raw)]


def drag(child, start, end, watch=None):
    before = copies()
    if watch is not None:
        unhighlighted = cell(watch)
    child.send(sgr(start) + sgr(end, button=32))
    if watch is None:
        drain(child)
    else:
        wait(child, lambda: cell(watch) != unhighlighted, "composer drag highlight")
        assert cell(watch).data == unhighlighted.data, "highlight obscured draft text"
    assert copies() == before, "drag copied before release"
    return before


def finish_copy(child, end, before, expected):
    child.send(sgr(end, release=True))
    wait(child, lambda: len(copies()) > len(before), "OSC 52 on mouse release")
    assert copies() == before + [expected], (copies(), before + [expected])


with tempfile.TemporaryDirectory() as home:
    env = {
        "PATH": os.environ["PATH"],
        "HOME": home,
        "DISPLAY": ":99",  # for the stand-in xclip on Linux
        "TERM": "xterm-256color",
        "PYTHONDONTWRITEBYTECODE": "1",
    }
    child = pexpect.spawn(sys.argv[1], ["--dsh", str(MOCK), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
                          dimensions=(ROWS, COLS), env=env, timeout=10)
    child.delaybeforesend = None
    try:
        wait(child, lambda: "Type a message" in text(), "empty composer")
        child.send(WRAPPED.encode() + b"\n" + TAIL.encode())  # Ctrl+J inserts a hard newline.
        wait(child, lambda: TAIL in text(), "soft-wrapped Unicode draft and hard newline")
        head, tail = locate("wrap-start"), locate(TAIL)
        assert tail[1] - head[1] >= 2, "fixture did not soft-wrap before the hard newline"
        expected = (WRAPPED + "\n" + TAIL).encode()
        end = right(tail, len(TAIL))

        # Forward and reverse selection must produce the same original bytes.
        before = drag(child, head, end, watch=head)
        finish_copy(child, end, before, expected)
        before = drag(child, end, head)
        finish_copy(child, head, before, expected)
        child.send(b"\x1b[C?")  # Right drops the highlight, and stays at the end.
        wait(child, lambda: TAIL + "?" in text(), "a drag leaves the caret at the end")
        child.send(b"\x7f")
        wait(child, lambda: TAIL + "?" not in text(), "probe removed")

        # A lone click places the caret and copies nothing; the drags around
        # it leave the caret alone. Cancel a later drag by focus loss, then by
        # typing, and prove stale mouse-up cannot copy.
        before = copies()
        child.send(sgr(tail) + sgr(tail, release=True))
        drain(child)
        assert copies() == before, "plain click copied"
        before = drag(child, head, end, watch=head)
        child.send(b"\x1b[O" + sgr(end, release=True))
        drain(child)
        assert copies() == before, "focus loss did not cancel the drag"
        child.send(b"\x1b[I")
        before = drag(child, head, end, watch=head)
        child.send(b"!" + sgr(end, release=True))
        wait(child, lambda: "!" + TAIL in text(), "editing where the click put the caret")
        drain(child)
        assert copies() == before, "a draft edit left a stale drag active"
        child.sendcontrol("c")
        wait(child, lambda: "Type a message" in text(), "draft cleared")

        # An exclusive endpoint in the right margin must include the last
        # text cell when there is no spare cell inside the textbox.
        full_row = b"width-check-" + b"x" * (COLS - 6 - len("width-check-"))
        child.send(full_row)
        wait(child, lambda: full_row.decode() in text(), "exact-width draft row")
        start = locate("width-check-")
        end = right(start, len(full_row))
        before = drag(child, start, end, watch=right(end, -1))
        finish_copy(child, end, before, full_row)
        before = drag(child, end, start)
        finish_copy(child, start, before, full_row)
        # Ctrl+C copies the selection again and leaves the draft alone. No
        # earlier drag copied this text: once the desktop's clipboard has it,
        # no write is left, and what appears there next is Ctrl+C's.
        part = b"width-check"
        before = drag(child, start, right(start, len(part)))
        finish_copy(child, right(start, len(part)), before, part)
        native = fake_clipboard.TEXT
        wait(child, lambda: native.exists() and native.read_bytes() == part, "the native copy of the drag")
        native.unlink()
        child.sendcontrol("c")
        wait(child, lambda: copies() == before + [part, part], "Ctrl+C copied the selection")
        assert full_row.decode() in text(), "Ctrl+C cleared the draft"
        wait(child, lambda: native.exists() and native.read_bytes() == part, "the native copy of Ctrl+C")
        # Ctrl+V pastes it from there.
        child.send(b"\x05\x16")
        wait(child, lambda: text().count(part.decode()) == 2, "Ctrl+V pasted the text")
        child.sendcontrol("c")
        wait(child, lambda: "Type a message" in text(), "exact-width draft cleared")

        # Edge scrolling must expose earlier draft rows, not the transcript.
        long_draft = "\n".join(f"draft-row-{i:02}" for i in range(12))
        child.send(long_draft.encode())
        wait(child, lambda: "draft-row-11" in text(), "long draft tail")
        assert "draft-row-00" not in text(), "fixture fits in one composer page"
        last = locate("draft-row-11")
        start = right(last, len("draft-row-11"))
        edge = (last[0], composer_top() + 1)
        before = drag(child, start, edge)
        wait(child, lambda: "draft-row-00" in text(), "composer-local scroll to first draft row")
        assert locate("draft-row-00") == edge
        finish_copy(child, edge, before, long_draft.encode())
        child.send("\x1b[C\x03")
        wait(child, lambda: "Type a message" in text(), "long draft cleared")

        # A marker can hide terminal controls. They must survive the decoded
        # clipboard payload byte for byte without appearing raw on screen.
        control = b"\x1b[?9999h"
        payload = b"literal " + control + b"\t\r\nend  "
        offset = len(raw)
        child.send(paste(payload))
        wait(child, lambda: "[Pasted text 1: 2 lines]" in text(), "control-containing paste marker")
        marker = locate("[Pasted text 1: 2 lines]")
        before = drag(child, right(marker, 2), right(marker, 6), watch=marker)
        finish_copy(child, right(marker, 6), before, payload)
        assert control not in raw[offset:], "raw pasted terminal control escaped the marker or OSC 52"
        child.send("\x1b[C\x03")
        wait(child, lambda: "Type a message" in text(), "control-containing paste cleared")

        # The strict fixture checks the original marker payload and surrounding
        # text arrive unchanged on submit. Touch only the middle of the marker.
        child.send(b"before" + paste(PASTE.encode()))
        wait(child, lambda: "before" + MARKER in text(), "collapsed paste")
        marker = locate(MARKER)
        initial_right = cell(right(marker, len(MARKER) - 1))
        before = drag(child, right(marker, 3), right(marker, 7), watch=marker)
        assert cell(right(marker, len(MARKER) - 1)) != initial_right, "marker highlighted partially"
        finish_copy(child, right(marker, 7), before, PASTE.encode())
        copied_paste = copies()[-1]
        child.send(b"\x1b[Cafter\r")
        wait(child, lambda: "paste-ok-1" in text() and "Type a message" in text(), "exact draft submitted")

        # Round-trip the captured bytes as bracketed paste; the marker still
        # deletes atomically. Double-click a word first and check the transcript
        # does not receive a composer highlight.
        child.send(b"left " + paste(copied_paste))
        wait(child, lambda: "left " + MARKER in text(), "copied bytes pasted back")
        word = right(locate("left "), 1)
        down, up = sgr(word), sgr(word, release=True)
        before = copies()
        transcript = [[screen.buffer[y][x] for x in range(COLS)] for y in range(composer_top() - 1)]
        child.send(down + up + down)
        drain(child)
        assert copies() == before, "double-click copied before the second release"
        finish_copy(child, word, before, b"left")
        assert transcript == [[screen.buffer[y][x] for x in range(COLS)] for y in range(len(transcript))], (
            "composer selection changed transcript rows"
        )
        # The click placed the caret in the word; the marker is at the end.
        child.send(b"\x05\x7fright\r")
        wait(child, lambda: "paste-ok-2" in text() and "Type a message" in text(), "atomic deletion and second submit")
        child.send("\x04\x04")
        child.expect(pexpect.EOF)
        child.close()
        assert child.exitstatus == 0, child.exitstatus
        assert copies() == before + [b"left"], "unexpected additional clipboard write"
    finally:
        child.close(force=True)

print("PASS: composer drag, Unicode/wrap/newline, repeated copy, cancellation, atomic paste and double-click")
