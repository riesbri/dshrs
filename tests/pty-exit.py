"""Exit-path regression: python3 tests/pty-exit.py /absolute/path/to/dshrs.

Every trigger that can end the frontend — /quit, /exit, Ctrl-D, the armed
Ctrl-C path, SIGTERM/SIGINT/SIGHUP, and the SDK dying — must leave a clean
exit status, restore the terminal (alternate screen, bracketed paste, cursor)
and reap the owned mock SDK child. Quitting with a staged draft discards the
draft without submitting it.
"""
import os
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import fake_clipboard  # noqa: F401
import pexpect
import pyte

mock = Path(__file__).with_name("mock-sdk.py").resolve()
COLS, ROWS = 80, 24


def run_case(binary, label, body):
    """One fresh session per exit trigger; `body` sends the trigger."""
    with tempfile.TemporaryDirectory() as home:
        screen = pyte.Screen(COLS, ROWS)
        stream = pyte.ByteStream(screen)
        raw = bytearray()
        child = pexpect.spawn(
            binary, ["--dsh", str(mock), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
            timeout=15, dimensions=(ROWS, COLS),
        )
        frontend_pid = child.pid

        def pump(seconds=0.05):
            try:
                data = child.read_nonblocking(65536, timeout=seconds)
                raw.extend(data)
                stream.feed(data)
            except pexpect.TIMEOUT:
                pass

        def text():
            return "\n".join(line.rstrip() for line in screen.display)

        def wait(predicate, what, timeout=15):
            end = time.time() + timeout
            while time.time() < end:
                pump()
                if predicate(text()):
                    return
            raise AssertionError(f"{label}: timed out waiting for {what}:\n{text()}")

        def shows(needle):
            wait(lambda t: needle in t, repr(needle))

        try:
            shows("Type a message")
            body(child, pump, text, wait, shows, frontend_pid)

            child.expect(pexpect.EOF)
            raw.extend(child.before or b"")
            child.close()
            assert child.exitstatus == 0, f"{label}: exit status {child.exitstatus}"
            output = bytes(raw)
            for enable, disable in ((b"\x1b[?1049h", b"\x1b[?1049l"),
                                    (b"\x1b[?2004h", b"\x1b[?2004l")):
                assert 0 <= output.rfind(enable) < output.rfind(disable), \
                    f"{label}: terminal mode {enable!r} not restored"
            if b"\x1b[?25l" in output:
                assert output.rfind(b"\x1b[?25h") > output.rfind(b"\x1b[?25l"), \
                    f"{label}: cursor left hidden"
            # The owned mock SDK must be gone, not reparented to init: its
            # bridge patch path is named after the frontend's pid.
            leftover = subprocess.run(
                ["pgrep", "-f", f"mock-sdk.py.*dshrs-bridge-{frontend_pid}-"],
                capture_output=True, text=True).stdout.split()
            assert not leftover, f"{label}: mock SDK child left behind: {leftover}"
        finally:
            child.close(force=True)


def case_quit(child, pump, text, wait, shows, frontend_pid):
    child.send("/quit\r")


def case_exit(child, pump, text, wait, shows, frontend_pid):
    child.send("/exit\r")


def case_ctrl_d(child, pump, text, wait, shows, frontend_pid):
    # With a draft Ctrl-D edits instead of quitting, however often it is
    # pressed; the cleared draft is never submitted: no reply chip may appear.
    child.send("draft that must not be submitted")
    shows("› draft that must not be submitted")
    child.send("\x04\x04\x04")
    pump(0.2)
    assert "› draft that must not be submitted" in text(), text()
    child.sendcontrol("u")
    pump(0.2)
    child.sendcontrol("d")
    shows("Press ctrl+d again to quit")
    child.sendcontrol("d")
    assert "● draft that must not be submitted" not in text()


def case_ctrl_c_twice(child, pump, text, wait, shows, frontend_pid):
    # Under heavy machine load a frame can be delayed past the toast expiry
    # (3 s); a swallowed arm would also be a defect, so re-arm rather than
    # assume, and only assert the disarm path once the arm has been seen.
    for _ in range(3):
        child.sendcontrol("c")
        try:
            wait(lambda t: "Press ctrl+c again to quit" in t, "quit arm", timeout=5)
            break
        except AssertionError:
            continue
    else:
        raise AssertionError("ctrl+c never armed the quit prompt")
    # Any other key disarms the pending quit (and types into the draft); the
    # toast itself lingers for TOAST (3 s), so wait for it to expire, clear
    # the draft, and only then re-arm: Ctrl-C with a draft would clear the
    # draft instead of quitting.
    child.send("x")
    pump(0.3)
    wait(lambda t: "Press ctrl+c again to quit" not in t, "quit arm to expire", timeout=10)
    child.sendcontrol("u")
    pump(0.2)
    child.sendcontrol("c")
    shows("Press ctrl+c again to quit")
    child.sendcontrol("c")


def case_signal(signum):
    def run(child, pump, text, wait, shows, frontend_pid):
        os.kill(child.pid, signum)
    run.__name__ = f"signal {signum.name}"
    return run


def case_sdk_death(child, pump, text, wait, shows, frontend_pid):
    # The owned SDK dies without a shutdown handshake: the frontend says so,
    # stays alive to read it, and Ctrl-D still exits cleanly.
    mock_pid = subprocess.run(
        ["pgrep", "-f", f"mock-sdk.py.*dshrs-bridge-{frontend_pid}-"],
        capture_output=True, text=True).stdout.split()
    assert mock_pid, "could not find the mock SDK child"
    os.kill(int(mock_pid[0]), signal.SIGKILL)
    shows("Harness is not running")
    pump(0.5)
    child.send("\x04\x04")


def main():
    binary = os.path.abspath(sys.argv[1])
    run_case(binary, "exit-slash-quit", case_quit)
    run_case(binary, "exit-slash-exit", case_exit)
    run_case(binary, "exit-ctrl-d", case_ctrl_d)
    run_case(binary, "exit-ctrl-c-armed", case_ctrl_c_twice)
    run_case(binary, "exit-sigterm", case_signal(signal.SIGTERM))
    run_case(binary, "exit-sigint", case_signal(signal.SIGINT))
    run_case(binary, "exit-sighup", case_signal(signal.SIGHUP))
    run_case(binary, "exit-sdk-death", case_sdk_death)
    standalone_help_and_version(binary)
    print("PASS: /quit, /exit, Ctrl-D, armed Ctrl-C (with disarm), "
          "SIGTERM/SIGINT/SIGHUP and SDK death all exit cleanly with "
          "terminal restoration, no accidental admission and a reaped SDK child; "
          "standalone --help/--version need no terminal, Harness or state")


def standalone_help_and_version(binary):
    """Standalone modes work without a TTY, Harness or any managed state."""
    with tempfile.TemporaryDirectory() as home:
        for args, expect in ((["--help"], "Usage: dshrs"),
                             (["--version"], "dshrs ")):
            out = subprocess.run([binary] + args, capture_output=True, text=True,
                                 timeout=10, stdin=subprocess.DEVNULL, env={"HOME": home, "PATH": os.environ["PATH"]})
            assert out.returncode == 0, f"{args}: exit {out.returncode}: {out.stderr}"
            assert expect in out.stdout, f"{args}: {out.stdout[:200]!r}"
        # An extra version argument is rejected with usage and exit status 2.
        out = subprocess.run([binary, "--version", "extra"], capture_output=True,
                             text=True, timeout=10, stdin=subprocess.DEVNULL,
                             env={"HOME": home, "PATH": os.environ["PATH"]})
        assert out.returncode == 2, out.returncode
        assert "Usage:" in out.stderr, out.stderr[:200]


if __name__ == "__main__":
    main()
