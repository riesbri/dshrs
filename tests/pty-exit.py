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

import fake_clipboard
import pexpect
import pyte

mock = Path(__file__).with_name("mock-sdk.py").resolve()
COLS, ROWS = 80, 24
# A desktop on this machine, whose clipboard tools are the stand-ins.
ENV = {name: value for name, value in os.environ.items() if name not in ("SSH_CONNECTION", "SSH_TTY")}
ENV["DISPLAY"] = ":99"


def run_case(binary, label, body):
    """One fresh session per exit trigger; `body` sends the trigger."""
    with tempfile.TemporaryDirectory() as home:
        screen = pyte.Screen(COLS, ROWS)
        stream = pyte.ByteStream(screen)
        raw = bytearray()
        child = pexpect.spawn(
            binary, ["--dsh", str(mock), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
            timeout=15, dimensions=(ROWS, COLS), env=ENV,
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


def case_reading_clipboard(child, pump, text, wait, shows, frontend_pid):
    # A clipboard owner that never answers: the tool asking it, and the
    # directory for its picture, must not outlive the frontend.
    scratch = Path(tempfile.gettempdir()).glob
    note = fake_clipboard.TEXT.with_name("reading")
    tools = {name: (fake_clipboard.BIN / name).read_text() for name in ("osascript", "wl-paste", "xclip")}
    for name in tools:
        (fake_clipboard.BIN / name).write_text(f'#!/bin/sh\necho $$ > "{note}"\nexec sleep 60\n')
    try:
        child.send("wait for it\x16")
        wait(lambda _: note.exists() and note.read_text().strip(), "the clipboard tool")
        tool = int(note.read_text())
        assert list(scratch(f"dshrs-{frontend_pid}-*")), "no directory for the picture"
        child.send("\r")
        shows("Still reading the clipboard")
        child.send("\x15\x04\x04")
        started = time.time()
        try:
            while time.time() - started < 10:
                pump()
        except pexpect.EOF:
            pass
        assert time.time() - started < 3, "quitting waited for the clipboard"
        assert subprocess.run(["ps", "-p", str(tool)], capture_output=True).returncode != 0, "tool left behind"
        assert not list(scratch(f"dshrs-{frontend_pid}-*")), "directory left behind"
    finally:
        for name, script in tools.items():
            (fake_clipboard.BIN / name).write_text(script)


def case_writing_clipboard(child, pump, text, wait, shows, frontend_pid):
    # The desktop's copy tool hangs: quitting gives it a moment, then ends it.
    note = fake_clipboard.TEXT.with_name("writing")
    tools = {name: (fake_clipboard.BIN / name).read_text() for name in ("pbcopy", "wl-copy", "xclip")}
    for name in tools:
        (fake_clipboard.BIN / name).write_text(f'#!/bin/sh\necho $$ > "{note}"\nexec sleep 60\n')
    try:
        child.send("copy this")
        shows("› copy this")
        row = next(y for y, line in enumerate(text().splitlines()) if "› copy this" in line)
        start = text().splitlines()[row].index("copy this")
        for button, column, end in ((0, start, "M"), (32, start + 9, "M"), (0, start + 9, "m")):
            child.send(f"\x1b[<{button};{column + 1};{row + 1}{end}")
        wait(lambda _: note.exists() and note.read_text().strip(), "the copy tool")
        tool = int(note.read_text())
        child.send("\x1b[C\x15\x04\x04")
        started = time.time()
        try:
            while time.time() - started < 30:
                pump()
        except pexpect.EOF:
            pass
        assert time.time() - started < 30, "quitting waited for the copy tool"
        assert subprocess.run(["ps", "-p", str(tool)], capture_output=True).returncode != 0, "tool left behind"
    finally:
        for name, script in tools.items():
            (fake_clipboard.BIN / name).write_text(script)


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
    run_case(binary, "exit-reading-clipboard", case_reading_clipboard)
    run_case(binary, "exit-writing-clipboard", case_writing_clipboard)
    run_case(binary, "exit-sigterm", case_signal(signal.SIGTERM))
    run_case(binary, "exit-sigint", case_signal(signal.SIGINT))
    run_case(binary, "exit-sighup", case_signal(signal.SIGHUP))
    run_case(binary, "exit-sdk-death", case_sdk_death)
    standalone_help_and_version(binary)
    print("PASS: /quit, /exit, Ctrl-D, armed Ctrl-C (with disarm), an unanswered Ctrl-V, a hung copy, "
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
