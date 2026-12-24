"""PTY regression for the event-driven loop (also measures wakeups on Linux):
python3 tests/pty-idle.py /absolute/path/to/dshrs

- The new-session whale plays once and the frontend then barely wakes.
- A timer still fires with no input: a toast expires on its own.
- Harness data wakes a fully idle loop: a reply arrives without input.
- SIGTERM ends it promptly and restores the terminal.
"""
from pathlib import Path
import os
import signal
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

mock = Path(__file__).with_name("mock-mouse-sdk.py").resolve()
COLS, ROWS = 100, 30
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


def quiet(child, seconds):
    end = time.time() + seconds
    while time.time() < end:
        pump(child, 0.1)


def wakeups(pid):
    """Voluntary context switches over all threads: each is a thread that
    blocked and was woken. Involuntary ones are preemption, not wakeups."""
    total = 0
    for task in Path(f"/proc/{pid}/task").iterdir():
        for line in (task / "status").read_text().splitlines():
            if line.startswith("voluntary_ctxt_switches"):
                total += int(line.split()[1])
    return total


def cpu_ticks(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    return int(fields[11]) + int(fields[12])


def whale(text):
    return sum('\u2801' <= ch <= '\u28ff' for ch in text) > 50


with tempfile.TemporaryDirectory() as home:
    env = {**os.environ, "HOME": home, "DSHRS_THEME": "tide", "DSHRS_WHALE": "on", "NO_COLOR": ""}
    child = pexpect.spawn(sys.argv[1], ["--dsh", str(mock), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
                          timeout=10, dimensions=(ROWS, COLS), env=env)
    child.delaybeforesend = None
    try:
        wait(child, lambda t: "Type a message" in t, "composer")
        wait(child, whale, "startup whale")
        # Allow the last splash to clear before measuring idle sleep.
        quiet(child, 4.5)
        assert not any('\u2801' <= ch <= '\u28ff' for ch in text()), "whale stayed on screen"
        if sys.platform == "linux":
            before_wakeups, before_cpu = wakeups(child.pid), cpu_ticks(child.pid)
        before = len(raw)
        quiet(child, 5.0)
        assert len(raw) == before, "unexpected redraw after the whale disappeared"
        if sys.platform == "linux":
            per_second = (wakeups(child.pid) - before_wakeups) / 5.0
            cpu = cpu_ticks(child.pid) - before_cpu
            # The input thread checks for a hung-up terminal once a second; the
            # old loop woke ~50 times a second and spent ~25 ticks per 5 s.
            assert per_second <= 5, f"{per_second:.1f} wakeups/s while idle"
            assert cpu <= 3, f"{cpu} CPU ticks in 5 s while idle"
            print(f"PASS: idle {per_second:.1f} wakeups/s and {cpu} CPU ticks in 5 s")

        # A toast expires on its deadline with no input at all.
        child.send("/compact extra\r")
        wait(child, lambda t: "Usage: /compact" in t, "usage toast")
        child.sendcontrol("u")
        wait(child, lambda t: "Usage: /compact" not in t, "toast expires on its own", timeout=6)

        # A fully idle loop wakes for Harness data: the reply arrives.
        quiet(child, 1.0)
        child.send("mouse-fixture-1\r")
        wait(child, lambda t: "mouse-output-080" in t, "reply while idle")
        assert not whale(text()), "decoration over the transcript"

        child.send("/new\r")
        wait(child, lambda t: "New Harness session" in t and whale(t), "new-session whale")

        # SIGTERM during playback: prompt exit and a restored terminal.
        start = time.time()
        os.kill(child.pid, signal.SIGTERM)
        child.expect(pexpect.EOF, timeout=5)
        raw.extend(child.before or b"")
        elapsed = time.time() - start
        child.close()
        assert elapsed < 3.0, f"SIGTERM took {elapsed:.1f} s"
        assert b"\x1b[?1049l" in raw, "alternate screen was not left"
        # Every update opened was closed; teardown adds one extra close.
        begins, ends = raw.count(b"\x1b[?2026h"), raw.count(b"\x1b[?2026l")
        assert ends >= begins and raw.rfind(b"\x1b[?2026l") > raw.rfind(b"\x1b[?2026h")
    finally:
        child.close(force=True)
print(f"PASS: one-shot startup and /new whale, idle screen, toast deadline, "
      f"wake on Harness data, SIGTERM exit in {elapsed:.2f} s with restore")
