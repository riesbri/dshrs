"""Verify theme preview/rollback against an isolated mock SDK and ANSI screen."""
import os
from pathlib import Path
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

COLS, ROWS = 100, 32
MARKER = "palette-marker"
PLAIN = ("default", "default")
TIDE = ("dce6f0", "1e2632")
EMBER = ("ece0d4", "2c241f")
PAPER = ("1c1c1c", "e8eef6")
PICKER_HINT = "enter keep"


def run(binary, no_color):
    mock = Path(__file__).with_name("mock-theme-sdk.py").resolve()
    screen = pyte.Screen(COLS, ROWS)
    stream = pyte.ByteStream(screen)
    baseline = PLAIN if no_color else TIDE

    def wait(what, *, palette=None, shown=(), hidden=()):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            try:
                stream.feed(child.read_nonblocking(65536, timeout=0.05))
            except pexpect.TIMEOUT:
                pass
            lines = screen.display
            visible = "\n".join(lines)
            for y, line in enumerate(lines):
                x = line.find(MARKER)
                if x >= 0:
                    cell = screen.buffer[y][x]
                    color = (cell.fg, cell.bg)
                    break
            else:
                color = None
            if ((palette is None or color == palette) and all(s in visible for s in shown)
                    and all(s not in visible for s in hidden)):
                return
        raise AssertionError(f"{what}: expected {palette}, saw {color}\n{visible}")

    with tempfile.TemporaryDirectory(prefix="dshrs-theme-") as home:
        fifo = Path(home) / "question.fifo"
        os.mkfifo(fifo)
        env = {"HOME": home, "XDG_CONFIG_HOME": home, "XDG_STATE_HOME": home,
               "XDG_DATA_HOME": home, "XDG_CACHE_HOME": home, "PATH": os.environ["PATH"],
               "LANG": "C.UTF-8", "TERM": "xterm-256color", "DSHRS_THEME": "tide",
               "THEME_QUESTION_FIFO": str(fifo)}
        if no_color:
            env["NO_COLOR"] = "1"
        # Open a nonblocking writer before allowing the mock reader to start;
        # keeping our own read end open avoids a timing dependency on the mock.
        trigger = os.open(fifo, os.O_RDWR | os.O_NONBLOCK)
        try:
            with pexpect.spawn(str(binary), ["--dsh", str(mock), "--profile", "sdk",
                               "--home", home, "--no-bridge", "--model", "fixture/fixture"],
                               env=env, cwd=home, dimensions=(ROWS, COLS), timeout=10) as child:
                wait("composer ready", shown=("Type a message",))
                child.send(MARKER + "\r")
                wait("startup palette", palette=baseline, shown=("palette-ready",))

                def preview(initial, changed):
                    child.send("/theme\r")
                    wait("picker opened", palette=initial, shown=(PICKER_HINT,))
                    child.send(b"\x1b[B")
                    wait("live preview repaints existing transcript", palette=changed,
                         shown=(PICKER_HINT,))

                for key in (b"\x1b", b"\x03"):
                    preview(baseline, EMBER)
                    child.send(key)
                    wait(f"{key!r} restores startup palette", palette=baseline,
                         hidden=(PICKER_HINT, "Press ctrl+c again"))

                preview(baseline, EMBER)
                os.write(trigger, b"?")
                wait("Harness question interrupts preview", palette=baseline,
                     shown=("Interrupted theme preview?",), hidden=(PICKER_HINT,))
                child.send(b"\x1b")
                wait("question dismisses without reopening preview", palette=baseline,
                     shown=("Dismissed the question",), hidden=(PICKER_HINT,))

                preview(baseline, EMBER)
                child.send("\r")
                wait("Enter commits the preview", palette=EMBER, shown=("Theme: Ember",),
                     hidden=(PICKER_HINT,))
                preview(EMBER, PAPER)
                child.send(b"\x1b")
                wait("cancel restores the committed palette", palette=EMBER, hidden=(PICKER_HINT,))
                child.send("\x04\x04")
                child.expect(pexpect.EOF)
                child.close()
                assert child.exitstatus == 0, child.exitstatus
        finally:
            os.close(trigger)


if __name__ == "__main__":
    for no_color in (False, True):
        run(Path(sys.argv[1]).resolve(), no_color)
    print("PASS: palette startup, preview, Esc/Ctrl-C/question rollback, and explicit commit")
