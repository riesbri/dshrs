"""Isolated bracketed-paste regression: python3 tests/pty-paste.py /absolute/path/to/dshrs."""
import os
from pathlib import Path
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

COLS, ROWS = 80, 24
screen = pyte.Screen(COLS, ROWS)
stream = pyte.ByteStream(screen)
raw = bytearray()
mock = Path(__file__).with_name("mock-paste-sdk.py").resolve()
paste = "alpha\nbeta\ngamma\ndelta\nepsilon\nzeta\neta\ntheta\niota\nkappa"


def wait(child, predicate, description):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        try:
            data = child.read_nonblocking(65536, timeout=0.1)
            raw.extend(data)
            stream.feed(data)
        except pexpect.TIMEOUT:
            pass
        display = "\n".join(screen.display)
        if predicate(display):
            return display
    raise AssertionError(f"timed out waiting for {description}:\n{display}")


def shows(child, value):
    return wait(child, lambda display: value in display, value)


with tempfile.TemporaryDirectory() as home:
    editor = Path(home, "editor.sh")
    editor.write_text("#!/bin/sh\nprintf 'from-editor\\n' >> \"$1\"\n")
    editor.chmod(0o755)
    child = pexpect.spawn(sys.argv[1], ["--dsh", str(mock), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
                          timeout=10, dimensions=(ROWS, COLS), env={**os.environ, "HOME": home, "VISUAL": str(editor)})
    try:
        shows(child, "› Type a message")
        child.send("before\x1b[200~" + paste + "\x1b[201~")
        # The large payload must be represented by a single compact marker.
        display = shows(child, "[Pasted text 1: 10 lines]")
        assert "alpha" not in display and "kappa" not in display, display
        child.send("after\r")
        shows(child, "paste-ok-1")
        child.send("left \x1b[200~" + paste + "\x1b[201~")
        shows(child, "[Pasted text 1: 10 lines]")
        child.send("\x7fright\r")
        shows(child, "paste-ok-2")

        # Ctrl-P edits the block in place: typed, pasted and external edits
        # reach the prompt only when saved, and the rest stays exact.
        child.send("see \x1b[200~" + paste + "\x1b[201~ ok")
        shows(child, "[Pasted text 1: 10 lines] ok")
        child.send("\x10")
        shows(child, "esc save")
        child.send("zero\r\x1b[200~\ttab\r\n\x1b[201~")
        shows(child, "tab")
        child.send("\x07")
        shows(child, "from-editor")
        child.send("\x1b")
        wait(child, lambda display: "[Pasted text 1: 12 lines] ok" in display
             and "esc save" not in display, "panel saved")
        child.send("\r")
        shows(child, "paste-ok-3")

        # Discarding changes takes a second Ctrl-C and leaves the prompt alone.
        child.send("\x1b[200~" + paste + "\x1b[201~")
        shows(child, "[Pasted text 1: 10 lines]")
        child.send("\x10")
        shows(child, "esc save")
        child.send("junk\x03")
        shows(child, "again to discard")
        child.send("\x03")
        wait(child, lambda display: "discard" not in display
             and "[Pasted text 1: 10 lines]" in display, "panel discarded")
        child.send("\r")
        shows(child, "paste-ok-4")

        # Some terminals send pasted line breaks as CR alone.
        child.send("\x1b[200~r1\rr2\rr3\rr4\x1b[201~")
        shows(child, "[Pasted text 1: 4 lines]")
        child.send("\r")
        shows(child, "paste-ok-5")

        # Paste provenance must not block a command typed after the pasted
        # text is gone: erase it, then deliberately submit /help.
        child.send("\x1b[200~discard me\x1b[201~")
        shows(child, "discard me")
        child.send("\x15")
        wait(child, lambda display: "discard me" not in display and "Type a message" in display,
             "pasted text erased")
        child.send("/help\r")
        # Assert the modal body, not the completion row that closes with it.
        shows(child, "enter send prompt")
        child.send("\x1b")
        wait(child, lambda display: "enter send prompt" not in display, "help closed")

        # A short visible single-line paste can be submitted as a command.
        child.send("\x1b[200~/help\x1b[201~\r")
        shows(child, "enter send prompt")
        child.send("\x1b")
        wait(child, lambda display: "enter send prompt" not in display, "pasted help closed")

        # A concealed paste block never dispatches a command.
        child.send("\x1b[200~\n\n\n/help\x1b[201~\r")
        shows(child, "Slash commands must be visible, single-line text")
        assert "enter send prompt" not in "\n".join(screen.display), screen.display
        child.sendcontrol("c")
        wait(child, lambda display: "[Pasted text 1: 4 lines]" not in display,
             "concealed draft cleared")

        child.send("\x04\x04")
        child.expect(pexpect.EOF)
        raw.extend(child.before or b"")
        child.close()
        assert child.exitstatus == 0, child.exitstatus
        assert b"\x1b[?1049h" in raw and b"\x1b[?1049l" in raw
        assert b"\x1b[?2004l" in raw
    finally:
        child.close(force=True)
print("PASS: collapsed paste, exact payload, edited block, CR line breaks, typed and pasted commands, concealed refusal")
