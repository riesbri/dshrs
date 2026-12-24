#!/usr/bin/env python3
"""SDK stdin backpressure regression; pass an absolute path to the release binary.

Run `--include-deadline` to also exercise the production 60 s admission
backstop and detach while stdin is still stalled. Timeouts guard against hangs;
the assertions test causal order, not a latency threshold.
"""
import argparse
import ast
import json
import os
import signal
import tempfile
import termios
import time
from pathlib import Path

import fake_clipboard  # noqa: F401
import pexpect
import pyte

MOCK = Path(__file__).with_name("mock-stalled-stdin-sdk.py").resolve()
COLS, ROWS = 100, 30
PNG = b"\x89PNG\r\n\x1a\n"


def image(directory, name, size):
    """A file the frontend accepts as PNG (it checks the signature only)."""
    path = Path(directory) / name
    with open(path, "wb") as file:
        file.write(PNG)
        file.write(os.urandom(size - len(PNG)))
    return path


def pid_alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False


class Tui:
    def __init__(self, binary, home):
        self.home = Path(home)
        self.screen = pyte.Screen(COLS, ROWS)
        self.stream = pyte.ByteStream(self.screen)
        self.raw = bytearray()
        self.initial_modes = self.home / "initial-modes"

        def save_modes():
            self.initial_modes.write_text(repr(termios.tcgetattr(0)))

        env = {"PATH": os.environ["PATH"], "TERM": "xterm-256color", "HOME": str(home),
               "DSH_HOME": str(home), "TMPDIR": str(home)}
        self.child = pexpect.spawn(binary, ["--dsh", str(MOCK), "--profile", "sdk", "--home",
                                           str(home), "--model", "fixture/fixture", "--no-bridge"],
                                   dimensions=(ROWS, COLS), env=env, cwd=home,
                                   preexec_fn=save_modes)
        self.child.delaybeforesend = None

    def pump(self, seconds=0.002):
        try:
            data = self.child.read_nonblocking(1 << 20, timeout=seconds)
            self.raw.extend(data)
            self.stream.feed(data)
        except pexpect.TIMEOUT:
            pass

    def text(self):
        return "\n".join(line.rstrip() for line in self.screen.display)

    def wait(self, predicate, timeout=10):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            self.pump()
            if predicate(self.text()):
                return True
        return False

    def shows(self, value, timeout=10):
        if not self.wait(lambda text: value in text, timeout):
            raise AssertionError(f"timed out waiting for {value!r}:\n{self.text()}")

    def draft(self):
        for row in self.screen.display:
            if row.startswith("│ › "):
                return row[len("│ › "):].rstrip(" │")
        return ""

    def echoes(self, char, timeout):
        self.child.send(char)
        return self.wait(lambda _: self.draft().endswith(char), timeout)

    def attach(self, path):
        self.child.send(f"/image {path}\r")
        self.shows(f"Attached {path.name}", timeout=60)

    def wait_marker(self, name):
        path = self.home / name
        if not self.wait(lambda _: path.is_file()):
            raise AssertionError(f"SDK did not reach {name}:\n{self.text()}")
        return path

    def prompt(self, text):
        self.child.send(text)
        if not self.wait(lambda _: self.draft() == text):
            raise AssertionError(f"prompt not in composer:\n{self.text()}")
        self.child.send("\r")

    def start_stalled_write(self, size):
        self.prompt("stall")
        self.shows("received stall with 0 image(s)")
        self.wait_marker("stall-armed")
        self.attach(image(self.home, "stalled.png", size))
        self.prompt("after stall")
        self.wait_marker("stall-started")

    def terminate(self):
        """SIGTERM; whether the frontend exited by itself."""
        os.kill(self.child.pid, signal.SIGTERM)
        try:
            self.child.expect(pexpect.EOF, timeout=5)
            self.raw.extend(self.child.before or b"")
            return True
        except pexpect.TIMEOUT:
            self.child.kill(signal.SIGKILL)
            return False

    def close(self):
        self.child.close(force=True)
        # A failed run can orphan the mock. The
        # PID file names only our isolated fixture child, not real Harness.
        pid_file = self.home / "sdk-pid"
        if pid_file.exists():
            pid = int(pid_file.read_text())
            if pid_alive(pid):
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass


def run(binary, *, release=False, deadline=False, retain_stdin=False):
    with tempfile.TemporaryDirectory() as home:
        if retain_stdin:
            (Path(home) / "retain-stdin").touch()
        tui = Tui(binary, home)
        try:
            tui.shows("● ready")
            child_pid = int(tui.wait_marker("sdk-pid").read_text())
            descendant_pid = (int(tui.wait_marker("descendant-pid").read_text())
                              if retain_stdin else None)
            tui.start_stalled_write(256 * 1024)
            # The mock has observed the first bytes of the image-bearing
            # request, but cannot read it to completion until we release it.
            assert tui.echoes("z", 5), "no redraw with SDK stdin stalled"
            assert not (Path(home) / "stall-release").exists(), "fixture was not still stalled"
            assert "received after stall with 1 image(s)" not in tui.text()
            if deadline:
                tui.shows("Delivery unconfirmed", timeout=75)
                tui.child.sendcontrol("u")
                tui.prompt("/new")
                tui.shows("New Harness session")
                tui.prompt("successor")
            if release:
                (Path(home) / "stall-release").touch()
                if deadline:
                    tui.shows("received successor with 0 image(s)")
                    queries = [json.loads(row) for row in (Path(home) / "sdk-queries").read_text().splitlines()]
                    assert [row["text"] for row in queries] == ["stall", "after stall", "successor"], queries
                    assert queries[0]["session"] == queries[1]["session"], queries
                    assert queries[1]["session"] != queries[2]["session"], queries
                    assert queries[2]["images"] == 0, queries
                    assert "received after stall with 1 image(s)" not in tui.text()
                else:
                    tui.shows("received after stall with 1 image(s)")
            assert tui.terminate(), "SIGTERM could not exit while stdin was stalled"
            assert termios.tcgetattr(tui.child.child_fd) == ast.literal_eval(tui.initial_modes.read_text()), \
                "PTY termios settings not restored"
            tui.child.close()
            assert tui.child.exitstatus == 0, (tui.child.exitstatus, tui.child.signalstatus)
            assert not pid_alive(child_pid), f"owned SDK {child_pid} survived or became a zombie"
            for enter, leave in ((b"\x1b[?1049h", b"\x1b[?1049l"), (b"\x1b[?2004h", b"\x1b[?2004l")):
                assert 0 <= tui.raw.rfind(enter) < tui.raw.rfind(leave), f"mode {enter!r} not restored"
            if descendant_pid is not None:
                assert pid_alive(descendant_pid), "descendant stopped holding stdin before frontend exit"
            label = ("uncertain submission + /new" if deadline else "release" if release
                     else "forced exit with descendant retaining stdin" if retain_stdin else "forced exit")
            print("PASS", label)
        finally:
            if retain_stdin:
                (Path(home) / "descendant-release").touch()
                end = time.monotonic() + 2
                while not (Path(home) / "descendant-done").exists() and time.monotonic() < end:
                    time.sleep(0.01)
            tui.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=os.path.abspath)
    parser.add_argument("--include-deadline", action="store_true")
    args = parser.parse_args()
    run(args.binary, release=True)
    run(args.binary, retain_stdin=True)
    if args.include_deadline:
        run(args.binary, release=True, deadline=True)


if __name__ == "__main__":
    main()
