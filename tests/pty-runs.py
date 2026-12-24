"""PTY regression for keyboard-only tool-run inspection."""
import json
import os
from pathlib import Path
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

MOCK = Path(__file__).with_name("mock-runs-sdk.py").resolve()
COLS, ROWS = 80, 30


class Term:
    def __init__(self, binary, root):
        self.root = root
        self.screen = pyte.Screen(COLS, ROWS)
        self.stream = pyte.ByteStream(self.screen)
        self.raw = bytearray()
        home = root / "home"
        env = {
            "PATH": os.environ["PATH"], "TERM": "xterm-256color",
            "LC_ALL": "C.UTF-8", "HOME": str(home),
            "XDG_CONFIG_HOME": str(root / "config"),
            "XDG_DATA_HOME": str(root / "data"),
            "XDG_CACHE_HOME": str(root / "cache"),
            "XDG_STATE_HOME": str(root / "state"),
            "XDG_RUNTIME_DIR": str(root / "run"),
            "TMPDIR": str(root / "tmp"), "NO_COLOR": "1",
        }
        self.child = pexpect.spawn(str(binary), [
            "--dsh", str(MOCK), "--profile", "sdk", "--home", str(root / "dsh"),
            "--model", "fixture/fixture",
        ], cwd=root / "work", dimensions=(ROWS, COLS), env=env, timeout=10)

    def pump(self, timeout=0.05):
        try:
            data = self.child.read_nonblocking(65536, timeout=timeout)
        except pexpect.TIMEOUT:
            return False
        self.raw.extend(data)
        self.stream.feed(data)
        return True

    def text(self):
        return "\n".join(line.rstrip() for line in self.screen.display)

    def wait(self, predicate, what, timeout=15):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            self.pump()
            if predicate(self.text()):
                return
        raise AssertionError(f"timed out waiting for {what}:\n{self.text()}")

    def shows(self, needle):
        self.wait(lambda text: needle in text, repr(needle))

    def hides(self, needle):
        self.wait(lambda text: needle not in text, f"{needle!r} gone")

    def send(self, text):
        self.child.send(text if isinstance(text, bytes) else text.encode())

    def resize(self, rows, cols):
        self.child.setwinsize(rows, cols)
        self.screen.resize(rows, cols)
        self.stream = pyte.ByteStream(self.screen)

    def close(self):
        try:
            if self.child.isalive():
                self.child.send("\x03\x04\x04")
                try:
                    self.child.expect(pexpect.EOF, timeout=4)
                except pexpect.TIMEOUT:
                    pass
                self.raw.extend(self.child.before or b"")
            self.child.close(force=self.child.isalive())
        except Exception:
            try:
                self.child.close(force=True)
            except Exception:
                pass


def scratch():
    root = Path(tempfile.mkdtemp(prefix="runs-"))
    for name in ("home", "dsh", "work", "run", "tmp", "config", "data", "cache", "state"):
        (root / name).mkdir()
    # An 8-byte PNG signature is enough for the frontend's content sniff.
    (root / "work" / "shot.png").write_bytes(b"\x89PNG\r\n\x1a\n" + b"\0" * 8)
    return root


def main(binary):
    root = scratch()
    child = Term(binary, root)
    try:
        child.shows("Type a message")
        child.shows("● ready")
        child.send("inspect\r")
        child.wait(lambda text: (root / "home" / "late-started").exists(),
                   "pending call started")
        child.pump(0.2)

        # Stage an attachment and a draft while the turn runs. Both must
        # survive every inspector gesture and the new result.
        child.send("/image shot.png\r")
        child.shows("shot.png")
        child.send("keep draft")
        child.shows("keep draft")

        # Ctrl-T opens results; Ctrl-T again lists every tool run, including
        # the running one and the failed call, in Plain NO_COLOR mode.
        child.child.sendcontrol("t")
        child.shows("Tool results")
        child.child.sendcontrol("t")
        child.shows("Tool runs")
        child.shows("late.txt")
        child.shows("1 failed")
        child.shows("running")
        assert "▌" in child.text(), child.text()

        # At 40 columns the focused state, failure and pending context remain
        # legible without colour or blink.
        child.resize(24, 40)
        child.shows("Tool runs")
        child.shows("closed")
        child.shows("1 failed")
        child.shows("running")
        assert "esc close" in child.text(), child.text()
        child.resize(ROWS, COLS)
        child.shows("Tool runs")

        # The focused pending run receives its result while the inspector is
        # open. Its identity stays selected; Enter toggles that same run.
        (root / "home" / "release-late").touch()
        end = time.monotonic() + 10
        while not (root / "home" / "late-delivered").exists() and time.monotonic() < end:
            child.pump(0.05)
        assert (root / "home" / "late-delivered").exists(), "late result was not delivered"
        child.pump(0.3)
        assert "late.txt (running)" not in child.text(), child.text()
        assert "left transcript" not in child.text(), child.text()
        assert "keep draft" in child.text() and "shot.png" in child.text(), child.text()
        # Focus stays on the newest run (the one that just settled); open it
        # from the keyboard. The inspector closes and the transcript shows it.
        child.send("\r")
        child.hides("Tool runs")
        child.shows("Read 2 lines")
        child.shows("keep draft")
        child.shows("shot.png")
        assert "▸ closed" not in child.text() and "▾ open" not in child.text(), child.text()

        # Reopen on the runs, fold the same run, and verify the failure stays
        # visible while its successful result folds.
        child.child.sendcontrol("t")
        child.shows("Tool results")
        child.child.sendcontrol("t")
        child.shows("Tool runs")
        child.shows("open")
        child.send("\r")
        child.hides("Tool runs")
        child.shows("1 failed")
        child.shows("epsilon-line-1")
        child.hides("Read 2 lines")
        child.shows("keep draft")
        child.shows("shot.png")

        # Esc leaves the inspector first and never clears the draft.
        child.child.sendcontrol("t")
        child.shows("Tool results")
        child.child.sendcontrol("t")
        child.shows("Tool runs")
        child.send("\x1b")
        child.hides("Tool runs")
        child.shows("keep draft")
        child.shows("shot.png")

        queries = [json.loads(line) for line in
                   (root / "home" / "queries.jsonl").read_text().splitlines()]
        assert queries == ["inspect"], queries
        # The draft was never submitted: the composer still holds it.
        assert "› keep draft" in child.text(), child.text()
    finally:
        child.close()
    output = bytes(child.raw)
    assert b"\x1b[?1049h" in output and b"\x1b[?1049l" in output
    assert b"\x1b[?2004l" in output


if __name__ == "__main__":
    main(sys.argv[1])
    print("PASS: keyboard run inspector opens/folds one run across a focused new result, "
          "plain NO_COLOR, narrow resize, preserved draft and staged attachment, no prompt sent")
