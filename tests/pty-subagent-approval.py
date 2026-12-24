"""Child subagent approval details in a real PTY, over a scripted SDK.

    python3 tests/pty-subagent-approval.py /absolute/path/to/dshrs

The fixture sends a child `tool/call` as a `session.event` with the child's
session ID, then a child approval request. Known arguments render in full and
preselect Yes; a missing child call shows the warning and preselects No. Each
answer must go back to its own JSON-RPC approval request id.
"""
from contextlib import contextmanager
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

import pexpect

from pty_terminal import Terminal

MOCK = Path(__file__).with_name("mock-subagent-approval-sdk.py").resolve()
COLS, ROWS = 100, 24
PROMPT = "run the child approval fixture"
FIRST_LINE = "echo CHILD-APPROVAL-FIRST-LINE"
SECOND_LINE = "echo CHILD-APPROVAL-SECOND-LINE-MARKER-7f3a"
WARNING = "Harness did not show this call's details here."
CHILD_MARK = "(from a subagent)"


def process_gone(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return True
    except PermissionError:
        return False
    status = subprocess.run(["ps", "-p", str(pid), "-o", "stat="],
                            capture_output=True, text=True)
    return status.returncode != 0 or status.stdout.strip().startswith("Z")


@contextmanager
def launch(binary):
    # Never touch the user's Harness home, sessions or XDG state.
    with tempfile.TemporaryDirectory(prefix="subagent-approval-", dir="/tmp") as scratch:
        root = Path(scratch)
        for name in ("home", "dsh", "work", "run", "tmp"):
            (root / name).mkdir()
        home = root / "home"
        env = {
            "PATH": os.environ["PATH"], "TERM": "xterm-256color", "LC_ALL": "C.UTF-8",
            "HOME": str(home),
            "XDG_CONFIG_HOME": str(home / "config"), "XDG_DATA_HOME": str(home / "data"),
            "XDG_CACHE_HOME": str(home / "cache"), "XDG_STATE_HOME": str(home / "state"),
            "XDG_RUNTIME_DIR": str(root / "run"), "TMPDIR": str(root / "tmp"),
        }
        child = pexpect.spawn(binary, [
            "--dsh", str(MOCK), "--profile", "sdk", "--home", str(root / "dsh"),
            "--model", "fixture/fixture", PROMPT,
        ], cwd=root / "work", dimensions=(ROWS, COLS), env=env, timeout=10)
        term = Terminal(child, home, COLS, ROWS)
        child.delaybeforesend = None
        try:
            yield term
        finally:
            child.close(force=True)


def case(binary):
    with launch(binary) as term:
        term.wait(lambda: term.log()[:1] == [{"prompt": PROMPT}], "admitted prompt")
        term.wait(
            lambda: all(part in term.text() for part in (
                "Allow bash?", CHILD_MARK, FIRST_LINE, SECOND_LINE, "❯ Yes")),
            "child approval with full call details",
        )
        assert WARNING not in term.text(), term.text()
        assert "❯ No" not in term.text(), term.text()
        term.quiet()

        term.send("\r")
        term.wait(lambda: len(term.answers()) == 1, "first approval answer")
        assert term.answers() == [{
            "id": "child-approval-1", "result": {"outcome": "allowed-once"},
        }], term.log()

        term.wait(
            lambda: all(part in term.text() for part in (
                "Allow edit?", CHILD_MARK, WARNING, "❯ No"))
            and FIRST_LINE not in term.text(),
            "missing-details child approval",
        )
        assert "❯ Yes" not in term.text(), term.text()
        term.quiet()

        term.send("\r")
        term.wait(lambda: len(term.answers()) == 2, "second approval answer")
        assert term.answers() == [
            {"id": "child-approval-1", "result": {"outcome": "allowed-once"}},
            {"id": "child-approval-2", "result": {"outcome": "rejected"}},
        ], term.log()
        term.shows("● ready")
        assert "Allow edit?" not in term.text(), term.text()

        term.send("\x03\x04\x04")
        term.child.expect(pexpect.EOF)
        term.raw.extend(term.child.before or b"")
        term.child.close()
        assert term.child.exitstatus == 0, (term.child.exitstatus, term.child.signalstatus)
        assert (term.home / "clean-shutdown").is_file(), "mock never received Harness shutdown"
        for enable, disable in ((b"\x1b[?1049h", b"\x1b[?1049l"),
                                (b"\x1b[?2004h", b"\x1b[?2004l")):
            assert 0 <= term.raw.rfind(enable) < term.raw.rfind(disable), \
                f"terminal mode {enable!r} not restored"
        mock_pid = int((term.home / "mock.pid").read_text())
        deadline = time.monotonic() + 2
        while not process_gone(mock_pid):
            assert time.monotonic() < deadline, f"mock SDK child {mock_pid} was left behind"
            time.sleep(0.02)


if __name__ == "__main__":
    executable = str(Path(sys.argv[1]).resolve(strict=True))
    case(executable)
    print("PASS: child approval shows its own call details, known details preselect Yes "
          "and allow, missing child details warn and preselect No and reject, "
          "answers use the child request ids, and the terminal and child are cleaned up")
