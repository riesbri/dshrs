"""Linux PTY smoke: python3 tests/pty-smoke.py /absolute/path/to/dshrs.

Drives the binary over a scripted SDK and checks the emulated screen with pyte.
"""
import os
from pathlib import Path
import pty
import select
import subprocess
import termios
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

mock = Path(__file__).with_name("mock-sdk.py").resolve()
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


def shows(child, needle):
    wait(child, lambda screen: needle in screen, repr(needle))


def hides(child, needle):
    wait(child, lambda screen: needle not in screen, f"no {needle!r}")


with tempfile.TemporaryDirectory() as home:
    child = pexpect.spawn(
        sys.argv[1], ["--dsh", str(mock), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
        timeout=10, dimensions=(ROWS, COLS),
        env={**os.environ, "HOME": home},
    )
    try:
        shows(child, "›_ dshrs")
        shows(child, "› Type a message · / menu")
        shows(child, "? shortcuts")

        child.send("/")
        shows(child, "/sessions")
        child.send("help\r")
        # /help shows the shortcut grid in place of the footer.
        shows(child, "send prompt")
        child.send("\x1b")
        hides(child, "send prompt")

        # A Kitty-compatible terminal uses the requested alternate-key flag to
        # include the layout's shifted character. Without it, Shift+7 is just 7.
        assert b"\x1b[>15u" in raw, "shifted-key reporting was not requested"
        child.send("\x1b[55:47;2:1u")
        shows(child, "/sessions")
        child.send("model\r")
        shows(child, "Models")
        child.send("\x1b")
        hides(child, "Models")

        child.send("/compact\r")
        shows(child, "Harness command · /compact")
        shows(child, "Compacted fixture items")
        assert "No reply from Harness for this turn." not in text(), text()

        child.send("promptX1\x1b[D\x7f-\r")
        shows(child, "● fixture-reply-1")

        child.send("prompt")
        child.sendcontrol("t")
        shows(child, "Tool results")
        child.send("first.txt\r")
        hides(child, "Tool results")
        shows(child, "first-8")
        assert "second-8" not in text(), text()
        child.sendcontrol("t")
        shows(child, "Tool results")
        child.send("first.txt\r")
        hides(child, "Tool results")
        hides(child, "first-8")
        shows(child, "› prompt")

        child.sendcontrol("r")
        shows(child, "Prompt history")
        child.send("does-not-match")
        shows(child, "No matching prompts")
        child.send("\x1b")
        hides(child, "Prompt history")
        child.send("\x1b[200~-2\x1b[201~\r")
        shows(child, "● fixture-reply-2")
        assert text().count("fixture-reply-1") == 1, text()

        child.sendcontrol("r")
        shows(child, "Prompt history")
        child.send("prompt-1\r")
        hides(child, "Prompt history")
        shows(child, "› prompt-1")
        child.send("\x7f3\r")
        shows(child, "No reply from Harness for this turn.")
        shows(child, "? shortcuts")

        # The typed /history command opens the same dialog: filtering narrows
        # to the recorded prompt and Enter recalls it into the composer
        # without submitting anything (the footer stays ready).
        child.send("/history\r")
        shows(child, "Prompt history")
        child.send("prompt-3")
        shows(child, "prompt-3")
        child.send("\r")
        hides(child, "Prompt history")
        shows(child, "› prompt-3")
        assert "● ready" in text(), text()
        child.sendcontrol("u")

        child.sendcontrol("c")
        shows(child, "Press ctrl+c again to quit")
        child.send("\x04\x04")
        child.expect(pexpect.EOF)
        raw.extend(child.before or b"")
        child.close()
        assert child.exitstatus == 0, child.exitstatus
        output = bytes(raw)
        assert b"\x1b[?1049h" in output and b"\x1b[?1049l" in output
        assert b"\x1b[?2004l" in output
    finally:
        child.close(force=True)
print("PASS: header, slash popup, help, history search and recall, editing, paste, "
      "single-tool expansion and collapse, two replies without duplicates, "
      "empty-turn notice, quit prompt, screen restoration")


# A vanished terminal must not leave the frontend spinning in an input read.
# Use an unowned PTY so the test does not rely on a kernel-delivered SIGHUP.
with tempfile.TemporaryDirectory() as home:
    master, slave = pty.openpty()
    try:
        if hasattr(termios, "tcsetwinsize"):
            termios.tcsetwinsize(slave, (ROWS, COLS))
        else:
            import fcntl, struct
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
        with subprocess.Popen(
            [sys.argv[1], "--dsh", str(mock), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
            stdin=slave, stdout=slave, stderr=slave, start_new_session=True,
        ) as child:
            try:
                deadline = time.monotonic() + 10
                output = bytearray()
                while b"Type a message" not in output:
                    remaining = deadline - time.monotonic()
                    assert remaining > 0 and select.select([master], [], [], remaining)[0], output
                    output.extend(os.read(master, 65536))
                os.close(master)
                master = None
                assert child.wait(timeout=5) == 0, "terminal hangup was not a clean exit"
            finally:
                if child.poll() is None:
                    child.kill()
    finally:
        os.close(slave)
        if master is not None:
            os.close(master)
print("PASS: hangup without SIGHUP exits the frontend")
