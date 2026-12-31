"""Approval, editor, suspend, preference and launch-prompt checks.

    python3 tests/pty-claude-keys.py /absolute/path/to/dshrs

Requires pexpect + pyte and bash; uses a fresh temporary HOME per case and
tests/mock-approval-sdk.py. Suspending needs a shell with job control, so that
case runs dshrs from an interactive bash.
"""
import json
import os
import sys
import tempfile
import time
from pathlib import Path

import fake_clipboard  # noqa: F401
import pexpect
import pyte

ROWS, COLS = 24, 100
MOCK = Path(__file__).with_name("mock-approval-sdk.py").resolve()
BINARY = os.path.abspath(sys.argv[1])


class Tui:
    def __init__(self, home, command, args, **env):
        self.home = Path(home)
        self.screen = pyte.Screen(COLS, ROWS)
        self.stream = pyte.ByteStream(self.screen)
        self.raw = b""
        environment = {"PATH": os.environ["PATH"], "TERM": "xterm-256color", "LC_ALL": "C.UTF-8",
                       "HOME": home, "PS1": "SHELL> ", **env}
        self.child = pexpect.spawn(command, args, dimensions=(ROWS, COLS), env=environment, timeout=10)
        self.child.delaybeforesend = None

    def text(self):
        return "\n".join(line.rstrip() for line in self.screen.display)

    def pump(self, seconds=0.05):
        end = time.monotonic() + seconds
        while (left := end - time.monotonic()) > 0:
            try:
                data = self.child.read_nonblocking(65536, timeout=left)
            except (pexpect.TIMEOUT, pexpect.EOF):
                return
            self.raw += data
            self.stream.feed(data)

    def wait(self, predicate, what):
        deadline = time.monotonic() + 10
        while not predicate():
            if time.monotonic() > deadline:
                raise AssertionError(f"timed out waiting for {what}:\n{self.text()}")
            self.pump()

    def shows(self, text):
        self.wait(lambda: text in self.text(), repr(text))

    def send(self, keys):
        self.child.send(keys)

    def log(self):
        path = self.home / "sdk.log"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def close(self):
        self.send("\x03\x04\x04")
        self.wait(lambda: not self.child.isalive() or self.child.eof(), "exit")
        self.child.close()
        assert self.child.exitstatus == 0, (self.child.exitstatus, self.child.signalstatus)
        assert self.raw.rfind(b"\x1b[?1049l") > self.raw.rfind(b"\x1b[?1049h")


def dshrs(home, *args, **env):
    return Tui(home, BINARY, ["--dsh", str(MOCK), "--home", home, "--model", "fixture/fixture", *args], **env)


def approvals(home):
    # The prompt on the command line is sent by itself, once.
    tui = dshrs(home, "clean up")
    tui.shows("Allow bash?")
    tui.shows("echo step-01")
    assert "rm -rf important" not in tui.text(), tui.text()
    tui.shows("of 41 · pgup/pgdn")
    for _ in range(5):
        tui.send("\x1b[6~")
        tui.pump(0.1)
    tui.shows("rm -rf important")
    tui.shows("–41 of 41")
    assert "❯ Yes" in tui.text() and "Allow bash?" in tui.text(), tui.text()
    tui.pump(0.6)  # Let the panel arm after 500 ms of quiet input.
    tui.send("\x1b[B")
    tui.shows("❯ No")
    tui.send("\r")
    tui.wait(lambda: len(tui.log()) == 2, "the answer")
    assert tui.log() == [{"prompt": "clean up"}, {"answer": {"outcome": {"kind": "rejected"}}}] \
        or "reject" in json.dumps(tui.log()[1]), tui.log()
    tui.close()


def typing_gap_approval(home):
    tui = dshrs(home, "clean up")
    tui.shows("Allow bash?")
    for key in ("h", "i", "\r"):
        tui.send(key)
        time.sleep(0.1)
    tui.pump(0.2)
    assert tui.log() == [{"prompt": "clean up"}], tui.log()
    assert "Allow bash?" in tui.text(), tui.text()
    tui.send("\x1b")
    tui.wait(lambda: "Allow bash?" not in tui.text(), "cancel after ignored typing")
    tui.close()


def edit_approval(home):
    tui = dshrs(home, "edit it")
    tui.shows("Allow edit?")
    for row in ("src/main.rs", "- let a = 1;", "+ let a = 2;"):
        tui.shows(row)
    tui.send("\x1b")
    tui.pump(0.2)
    tui.close()


def editor(home):
    script = Path(home) / "editor"
    # Reads a key itself, so a dshrs still reading the terminal would steal it.
    script.write_text('#!/bin/sh\necho EDITOR-OPEN\nread word\nprintf "%s %s\\n" "$(cat "$1")" "$word" > "$1"\n')
    script.chmod(0o755)
    tui = dshrs(home, VISUAL=str(script))
    tui.shows("ready")
    tui.send("draft")
    tui.shows("› draft")
    tui.send("\x07")
    tui.shows("EDITOR-OPEN")
    tui.send("extended\r")
    tui.shows("› draft extended")
    # Ctrl-C belongs to the editor: dshrs and its Harness survive it.
    tui.send("\x07")
    tui.shows("EDITOR-OPEN")
    tui.send("\x03")
    tui.shows("draft unchanged")
    tui.shows("› draft extended")
    assert "ready" in tui.text(), tui.text()
    tui.close()


def suspend(home):
    tui = Tui(home, "bash", ["--norc", "--noprofile", "-i"])
    tui.shows("SHELL>")
    tui.send(f"{BINARY} --dsh {MOCK} --home {home} --model fixture/fixture\r")
    tui.shows("ready")
    tui.send("kept draft")
    tui.shows("› kept draft")
    tui.send("\x1a")
    tui.shows("Stopped")
    tui.send("echo back-in-$((40+2))\r")
    tui.shows("back-in-42")
    tui.send("fg\r")
    tui.shows("› kept draft")
    tui.send("!")
    tui.shows("› kept draft!")
    # pyte has no alternate screen, so look for the prompt after leaving it.
    before = len(tui.raw)
    tui.send("\x03\x04\x04")
    tui.wait(lambda: b"SHELL> " in tui.raw[before:].partition(b"\x1b[?1049l")[2], "the shell after dshrs quits")
    tui.send("exit\r")
    tui.child.expect(pexpect.EOF)
    tui.child.close()


def preferences(home):
    tui = dshrs(home)
    tui.shows("ready")
    for command, answer in (("/enter queue", "Enter queues"), ("/thinking full", "Thinking: full")):
        tui.send(command + "\r")
        tui.shows(answer)
    tui.close()
    saved = list(Path(home).rglob("config.json"))
    assert len(saved) == 1, saved
    config = json.loads(saved[0].read_text())
    assert config == {"enter": "queue", "thinking": "full"}, config
    config["model"] = "kept/model"
    saved[0].write_text(json.dumps(config))
    tui = dshrs(home)
    tui.shows("ready")
    tui.send("/enter\r")
    tui.shows("current")
    row = next(line for line in tui.text().splitlines() if "current" in line)
    assert "queue" in row, tui.text()
    tui.send("\x1b")
    tui.pump(0.2)
    tui.send("/diffs off\r")
    tui.shows("Diffs: off")
    tui.close()
    assert json.loads(saved[0].read_text()) == {**config, "diffs": False}


def prompt_history(home):
    tui = dshrs(home, "clean up")
    tui.shows("Allow bash?")
    tui.send("\x1b")
    tui.wait(lambda: "Allow bash?" not in tui.text(), "the approval to close")
    tui.send("/enter queue\r")
    tui.shows("Enter queues")
    tui.send("never sent")
    tui.shows("never sent")
    tui.close()
    # A new session in the same directory: Up brings back what was sent.
    tui = dshrs(home)
    tui.shows("ready")
    assert "clean up" not in tui.text(), tui.text()
    tui.send("\x1b[A")
    tui.shows("› /enter queue")
    tui.send("\x1b[A")
    tui.shows("› clean up")
    tui.close()
    saved, = Path(home).rglob("prompts/*.jsonl")
    assert saved.stat().st_mode & 0o777 == 0o600
    assert [json.loads(line)["text"] for line in saved.read_text().splitlines()] == ["clean up", "/enter queue"]


for case in (
    approvals,
    typing_gap_approval,
    edit_approval,
    editor,
    suspend,
    preferences,
    prompt_history,
):
    with tempfile.TemporaryDirectory(prefix="dshrs-keys-") as home:
        case(home)
        print("ok", case.__name__)
