"""Native transcript selection: drag, auto-scroll, stream hold and OSC 52 copy.

Runs on macOS and Linux with pexpect + pyte. It sends mouse bytes directly;
Herdr/tmux routing is covered by the manual matrix, not this PTY.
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

mock = Path(__file__).with_name("mock-selection-sdk.py").resolve()
COLS, ROWS = 80, 24
FRAME_END = b"\x1b[?2026l"
EXPECTED = (
    "selection-fixture\n\n"
    "Selection fixture start.\n\n"
    "printf 'alpha|beta' | sed 's/a/b/'\n"
    "echo 'alpha   beta   gamma   delta   epsilon   zeta   eta   theta   iota   kappa'\n"
    "    indented   code   with   repeated   spaces   across   the   wrap   boundary   and   more\n"
    "  --path=/Users/example/a/very/long/path/that/wraps/on/narrow/terminals/end-of-path\n\n"
    "Unicode: 漢字 🧠 e\u0301 done.\n\n"
    + "\n".join(f"page-line-{index:03}" for index in range(60))
)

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


def text():
    # pyte's public display helper assumes every cell has a non-empty symbol;
    # a wide-character stub can violate that on a partially overwritten row.
    lines = []
    for y in range(ROWS):
        chars = []
        for x in range(COLS):
            symbol = screen.buffer[y][x].data
            if symbol:
                chars.append(symbol)
        lines.append("".join(chars).rstrip())
    return "\n".join(lines)


def wait(child, predicate, what, timeout=15):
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


def composer_row():
    for index, row in enumerate(screen.display):
        if row.startswith("╭"):
            return index
    raise AssertionError(f"composer not on screen:\n{text()}")


def sgr(kind, x, y, button=0):
    """Down/drag/up in SGR mouse encoding, 1-based cells."""
    return f"\x1b[<{button};{x};{y}{kind}".encode()


def osc52_payloads():
    return re.findall(rb"\x1b\]52;c;([A-Za-z0-9+/=]+)(?:\x07|\x1b\\)", bytes(raw))


def check_stream_selection(child, home):
    child.send("selection-stream\r")
    wait(child, lambda: raw.endswith(FRAME_END) and "Stream tail: still live▍" in text(),
         "initial live rows")

    start_y = row_of("Stream anchor:")
    start_x = screen.display[start_y].index("alpha beta") + 1
    end_y = row_of("Stream endpoint:")
    end_x = screen.display[end_y].index("original") + len("original") + 1
    # Compare the original content rectangle at its screen coordinates, not the
    # scrollbar/chrome (the status line takes the single activity row directly
    # above the composer while the turn runs).
    height = composer_row() - 1
    assert 0 < start_y < end_y < height - 1, "endpoints must be off the auto-scroll edges"

    def transcript_rows():
        return tuple(row[:-1] for row in screen.display[:height])

    original = transcript_rows()
    raw.clear()
    child.delaybeforesend = None
    child.send(sgr("M", start_x, start_y + 1))
    # Confirm the app handled a lone down before allowing any more stream bytes.
    wait(child, lambda: raw.endswith(FRAME_END) and "Esc cancel selection" in text(),
         "mouse-down selection activity")
    (Path(home) / "selection-append").touch()

    # The bridge sends this footer marker after the delta on the same socket.
    wait(child, lambda: raw.endswith(FRAME_END) and "1 job · /work" in screen.display[-1],
         "stream append while the mouse is held down")
    assert transcript_rows() == original, f"mouse-down rows moved on stream append:\n{text()}"
    assert not osc52_payloads(), "mouse down wrote the clipboard"

    anchor_before_drag = screen.buffer[start_y][start_x - 1]
    child.send(sgr("M", end_x, end_y + 1, button=32))
    wait(child, lambda: raw.endswith(FRAME_END)
         and screen.buffer[start_y][start_x - 1] != anchor_before_drag, "live drag highlight")
    highlighted_anchor = screen.buffer[start_y][start_x - 1]
    (Path(home) / "selection-commit").touch()
    wait(child, lambda: raw.endswith(FRAME_END) and "ready" in screen.display[-1],
         "stream commit and idle footer while dragging")
    assert transcript_rows() == original, f"mouse-down rows moved on commit:\n{text()}"
    assert screen.buffer[start_y][start_x - 1] == highlighted_anchor, "commit moved the highlight"
    assert not osc52_payloads(), "drag wrote the clipboard before release"

    child.send(sgr("m", end_x, end_y + 1))
    wait(child, lambda: osc52_payloads(), "OSC 52 copy of mouse-down snapshot")
    # Escape clears the retained highlight and returns to the live tail.
    child.send(b"\x1b")
    wait(child, lambda: "Stream commit visible." in text(), "committed reply after navigation")
    expected = "alpha beta\n\nStream endpoint: original"
    copied = [base64.b64decode(payload).decode("utf-8") for payload in osc52_payloads()]
    assert copied == [expected], f"stream clipboard mismatch: {copied!r} != {[expected]!r}"
    print("PASS: mouse-down rows survive a stream append and commit; release copies the original live text")


def check_double_click(child):
    # Wait out the prior copy toast so idle redraws correspond to mouse events.
    wait(child, lambda: raw.endswith(FRAME_END) and "ready" in screen.display[-1]
         and "Copy sent" not in screen.display[-1], "idle transcript before double-click")
    row = row_of("Stream commit visible.")
    word = "commit"
    column = screen.display[row].index(word) + 3  # inside the word, 1-based
    down, up = sgr("M", column, row + 1), sgr("m", column, row + 1)
    raw.clear()

    # Queue the first click and second press together, without sleeps or
    # pexpect's per-send delay between the presses. Hold back the second release.
    child.delaybeforesend = None
    child.send(down + up + down)
    wait(child, lambda: raw.endswith(FRAME_END) and raw.count(FRAME_END) >= 3,
         "first click and second press")
    assert not osc52_payloads(), "double-click copied before the second release"

    child.send(up)
    wait(child, lambda: raw.endswith(FRAME_END) and osc52_payloads(),
         "double-click OSC 52 copy")
    copied = [base64.b64decode(payload).decode("utf-8") for payload in osc52_payloads()]
    assert copied == [word], f"double-click clipboard mismatch: {copied!r} != {[word]!r}"
    print("PASS: double-click copies exactly one word only on the second release")


with tempfile.TemporaryDirectory() as home:
    env = dict(os.environ, HOME=home)
    child = pexpect.spawn(
        sys.argv[1],
        ["--dsh", str(mock), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
        env=env,
        dimensions=(ROWS, COLS),
        timeout=10,
    )
    try:
        wait(child, lambda: "Type a message" in text(), "composer")
        child.send("selection-fixture\r")
        wait(child, lambda: "page-line-059" in text(), "reply tail")
        child.send("\x1b[1;5H")  # Ctrl+Home
        wait(child, lambda: "›_ dshrs" in text(), "top of transcript")
        pump(child, 0.2)
        start_y = row_of("selection-fixture")
        start_x = screen.display[start_y].index("selection-fixture") + 1
        bottom = composer_row() - 1
        assert "page-line-059" not in text(), "fixture must span multiple pages"

        # Focus loss cancels an active drag without copying.
        raw.clear()
        child.send(sgr("M", start_x, start_y + 1))
        child.send(sgr("M", 40, bottom, button=32))
        pump(child, 0.2)
        child.send("\x1b[O")  # focus lost
        pump(child, 0.2)
        child.send(sgr("m", 40, bottom))
        pump(child, 0.3)
        assert not osc52_payloads(), "focus loss still copied the selection"

        # A plain click and a wheel notch must not touch the clipboard.
        raw.clear()
        child.send(sgr("M", start_x, start_y + 1))
        child.send(sgr("m", start_x, start_y + 1))
        child.send(b"\x1b[<64;40;12M")
        pump(child, 0.4)
        assert not osc52_payloads(), "click or wheel wrote the clipboard"

        # Escape cancels an active drag without copying.
        raw.clear()
        child.send(sgr("M", start_x, start_y + 1))
        child.send(sgr("M", 40, bottom, button=32))
        pump(child, 0.2)
        child.send("\x1b")
        child.send(sgr("m", 40, bottom))
        pump(child, 0.3)
        assert not osc52_payloads(), "cancelled selection wrote the clipboard"

        # The cancelled drag may have auto-scrolled one row; return to the top
        # and read the current coordinates before the real selection.
        child.send("\x1b[1;5H")
        wait(child, lambda: "›_ dshrs" in text(), "top after cancellation")
        pump(child, 0.2)
        start_y = row_of("selection-fixture")
        start_x = screen.display[start_y].index("selection-fixture") + 1
        bottom = composer_row() - 1

        # Select from the first line to the bottom edge and let it auto-scroll
        # to the live tail without further mouse movement.
        raw.clear()
        child.send(sgr("M", start_x, start_y + 1))
        child.send(sgr("M", 78, bottom, button=32))
        wait(child, lambda: "page-line-059" in text(), "auto-scroll tail")
        # Give the last auto-scroll frame a moment to settle before release.
        pump(child, 0.15)
        child.send(sgr("m", 78, bottom))
        wait(child, lambda: osc52_payloads(), "OSC 52 copy")
        payloads = osc52_payloads()
        assert len(payloads) == 1, f"expected one clipboard write, got {len(payloads)}"
        copied = base64.b64decode(payloads[0]).decode("utf-8")
        assert copied == EXPECTED, f"clipboard mismatch:\n{copied!r}\n!=\n{EXPECTED!r}"

        # Clear the retained highlight and select upward from the tail to the
        # top edge. This exercises at least three pages in the other direction.
        child.send("\x1b")
        child.send("\x1b[1;5F")  # Ctrl+End
        wait(child, lambda: "page-line-059" in text(), "tail of transcript")
        last_y = row_of("page-line-059")
        raw.clear()
        child.send(sgr("M", 78, last_y + 1))
        child.send(sgr("M", 1, 1, button=32))
        wait(child, lambda: "›_ dshrs" in text(), "auto-scroll top")
        pump(child, 0.15)
        child.send(sgr("m", 1, 1))
        wait(child, lambda: osc52_payloads(), "upward OSC 52 copy")
        payloads = osc52_payloads()
        assert len(payloads) == 1, f"expected one upward copy, got {len(payloads)}"
        copied = base64.b64decode(payloads[0]).decode("utf-8")
        assert copied == EXPECTED, f"upward clipboard mismatch:\n{copied!r}\n!=\n{EXPECTED!r}"
        print("PASS: native drag selection, multi-page auto-scroll both ways, cancel/click safety and one clean OSC 52 copy")

        check_stream_selection(child, home)
        check_double_click(child)
    finally:
        child.send("\x04\x04")
        try:
            child.expect(pexpect.EOF, timeout=5)
        except Exception:
            child.close(force=True)
