#!/usr/bin/env python3
"""Pinned, keyless Linux PTY regression gate. See tests/pty-harness.md."""

import argparse
from contextlib import contextmanager, ExitStack
import errno
import fcntl
import hashlib
import json
import math
import os
from pathlib import Path
import pty
import re
import select
import signal
import statistics
import struct
import subprocess
import sys
import tempfile
import termios
import time

import fake_clipboard  # noqa: F401
import pyte
import wide_screen

from pty_sessions import persisted_sessions


MANIFEST = json.loads((Path(__file__).resolve().parents[1] / "distribution" / "compatibility.json").read_text())
PIN = MANIFEST["harness_source_commit"]
VERSION = MANIFEST["harness_version"]
ROWS, COLS = 44, 128
TIMEOUT = 20
MISSING = "rust-pty-nonexistent-session"
APPROVAL_TITLE = "Allow fixture-write?"
APPROVAL_HINT = "↑↓ select · enter confirm · esc cancel"
CTRL_Y, CTRL_G, CTRL_N, ESC = "\x19", "\x07", "\x0e", "\x1b"
DOWN, UP = "\x1b[B", "\x1b[A"
APPROVAL_JUNK = "/new PTY_APPROVAL_BUFFERED\r 0123456789yYnN\r"
APPROVAL_PASTE = f"\x1b[200~PTY_APPROVAL_PASTED\r12yn{CTRL_Y}{CTRL_G}{CTRL_N}\x1b[201~"
CONCEALED_REFUSED = "Slash commands must be visible, single-line text"


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def proc_identity(pid):
    """Linux procfs: state, parent PID, and process start time (PID reuse guard)."""
    try:
        fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    except FileNotFoundError:
        return None
    return fields[0], int(fields[1]), fields[19]


class Terminal:
    def __init__(self, master, child):
        self.master, self.child = master, child
        self.raw = bytearray()
        self.screen = wide_screen.Screen(COLS, ROWS)
        self.stream = pyte.ByteStream(self.screen)

    def text(self):
        return "\n".join(line.rstrip() for line in self.screen.display)

    def pump(self, timeout):
        if not select.select([self.master], [], [], timeout)[0]:
            return False
        try:
            data = os.read(self.master, 65536)
        except OSError as error:
            if error.errno != errno.EIO:
                raise
            return False
        if not data:
            return False
        self.raw.extend(data)
        self.stream.feed(data)
        return True

    def wait(self, predicate, description):
        deadline = time.monotonic() + TIMEOUT
        while not predicate():
            remaining = deadline - time.monotonic()
            if self.child.poll() is not None or remaining <= 0:
                raise AssertionError(f"waiting for {description}\n{self.text()}")
            self.pump(min(remaining, 0.05))

    def shows(self, text):
        self.wait(lambda: text in self.text(), repr(text))

    def ready(self):
        self.shows("● ready")

    def send(self, text):
        data = text.encode()
        require(os.write(self.master, data) == len(data), f"short PTY write: {data!r}")

    def line(self, text):
        self.send(text + "\r")

    def reply_count(self, text):
        return self.text().count(f"● {text}")

    def resume_hint(self):
        matches = re.findall(rb" --resume ([-a-zA-Z0-9_]+)\r?\n", self.raw)
        require(matches, "teardown did not print a resumable session id")
        return matches[-1].decode()

    def quit(self, signum=None):
        if signum is None:
            self.send("\x03\x04\x04")  # Clear any draft, then Ctrl-D twice
        else:
            self.child.send_signal(signum)
        deadline = time.monotonic() + TIMEOUT
        while self.child.poll() is None and time.monotonic() < deadline:
            self.pump(0.02)
        code = self.child.wait(timeout=0)
        while self.pump(0):
            pass
        require(code == 0, f"{signal.Signals(signum).name if signum else 'Ctrl-D'} exit status {code}\n{self.text()}")
        for enable, disable in ((b"\x1b[?1049h", b"\x1b[?1049l"),
                                (b"\x1b[?2004h", b"\x1b[?2004l")):
            require(0 <= self.raw.rfind(enable) < self.raw.rfind(disable),
                    f"terminal mode {enable!r} was not restored")
        if b"\x1b[?25l" in self.raw:
            require(self.raw.rfind(b"\x1b[?25h") > self.raw.rfind(b"\x1b[?25l"),
                    "terminal cursor stayed hidden")


class Gate:
    def __init__(self, binary, runtime, upstream, scratch):
        self.binary, self.scratch = binary, scratch
        self.dsh = runtime / "node_modules/.bin/dsh"
        require(os.access(self.dsh, os.X_OK), f"missing executable {self.dsh}")
        for package in ("dsh", "dsh-llm-replay"):
            data = runtime / "node_modules/@deepseek-ai" / package / "package.json"
            found = json.loads(data.read_text())["version"]
            require(found == VERSION, f"{package}: expected {VERSION}, found {found}")
        self.replay = runtime / "node_modules/@deepseek-ai/dsh-llm-replay/lib/index.js"
        require(self.replay.is_file(), f"missing replay plugin {self.replay}")
        self.upstream = upstream
        self.case_index = 0
        self.text_fixture = self.extract("snapshots/sdk/text-turn/session.v4.jsonl", "text.jsonl")

    def extract(self, upstream_path, dest):
        output = self.scratch / dest
        with output.open("wb") as stream:
            subprocess.run(["git", "-C", self.upstream, "show", f"{PIN}:{upstream_path}"],
                           stdout=stream, check=True, timeout=30)
        return output

    def case(self, name):
        # Keep roots one character wide for Linux Unix-socket pathname limits,
        # while making them unique even for names sharing the same first letter.
        alphabet = "0123456789abcdefghijklmnopqrstuvwxyz"
        index = self.case_index
        key = ""
        while True:
            key = alphabet[index % len(alphabet)] + key
            index = index // len(alphabet) - 1
            if index < 0:
                break
        self.case_index += 1
        root = self.scratch / key
        for directory in ("home", "dsh", "work", "run", "tmp"):
            (root / directory).mkdir(parents=True)
        return root

    @contextmanager
    def open(self, root, label, *, resume=None, fixture=None, override=None, providers=None,
             child_fixtures=(), extra=(), patches=(), exit_signal=None, term="xterm-256color", pace_ms=0,
             accepts_images=False, launch=()):
        pid_path = root / f"{label}.pid"
        patch = root / f"{label}.yml"
        replay_config = {
            "file": str(fixture or self.text_fixture),
            "providers": providers if providers is not None else [
                {"id": "fixture", "name": "Fixture", "models": [
                    {"id": "fixture", "contextWindow": 128000},
                ]},
            ],
        }
        if child_fixtures:
            replay_config["childFiles"] = [str(path) for path in child_fixtures]
        if pace_ms:
            replay_config["paceMs"] = pace_ms
        if accepts_images:
            replay_config["providers"][0]["models"][0]["inputModalities"] = ["text", "image"]
        if override is not None:
            sidecar = root / f"{label}.json"
            sidecar.write_text(json.dumps(override))
            replay_config["overrideFile"] = str(sidecar)
        # JSON is a subset of YAML; absolute paths need no shell/YAML interpolation.
        patch.write_text(json.dumps([{"insert": [{
            "id": "llm-replay", "name": str(self.replay), "config": replay_config,
        }, *extra]}]))
        launcher = root / f"{label}.sh"
        # Track the direct child across exec, without an intermediate supervisor.
        launcher.write_text("#!/bin/sh\n"
                            'printf "%s\\n" "$$" > "$PTY_HARNESS_PID_FILE" || exit 1\n'
                            'exec "$PTY_HARNESS_DSH" "$@" --patch "$PTY_HARNESS_PATCH"\n')
        launcher.chmod(0o700)
        # The pinned store fsyncs DSH_HOME ancestors. Resolve any short socket
        # path alias before passing it to the storage service.
        dsh_home = (root / "dsh").resolve()
        args = [self.binary, "--dsh", launcher, "--home", dsh_home, "--profile", "sdk",
                "--model", "fixture/fixture"]
        if resume is not None:
            args += ["--resume", resume]
        for layer in patches:
            args += ["--patch", layer]
        args += launch
        # Do not inherit DSH/XDG settings, provider credentials, NODE_OPTIONS,
        # or agent metadata. The only configured selected route is keyless replay.
        env = {"PATH": os.environ["PATH"], "TERM": term, "LC_ALL": "C.UTF-8",
               # Input bursts include Ctrl-G; the editor must return at once.
               "VISUAL": "true", "HOME": str(root / "home"), "DSH_HOME": str(dsh_home),
               "XDG_CONFIG_HOME": str(root / "home/config"),
               "XDG_DATA_HOME": str(root / "home/data"),
               "XDG_CACHE_HOME": str(root / "home/cache"),
               "XDG_STATE_HOME": str(root / "home/state"),
               "XDG_RUNTIME_DIR": str(root / "run"), "TMPDIR": str(root / "tmp"),
               "PTY_HARNESS_PID_FILE": str(pid_path), "PTY_HARNESS_DSH": str(self.dsh),
               "PTY_HARNESS_PATCH": str(patch)}
        # Linux Unix domain sockets have a 108-byte pathname field (NUL included).
        socket_template = root / "run/dshrs-bridge-1234567890/bridge.sock"
        require(len(os.fsencode(socket_template)) < 108,
                "scratch directory too long for the bridge socket; choose a shorter TMPDIR")

        def controlling_tty():
            # No threads in this test runner; safe to set the controlling terminal here.
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        master, slave = pty.openpty()
        child = tui = None
        try:
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
            saved_modes = termios.tcgetattr(slave)
            child = subprocess.Popen(args, cwd=root / "work", env=env, stdin=slave,
                                     stdout=slave, stderr=slave, preexec_fn=controlling_tty)
            tui = Terminal(master, child)
            tui.wait(lambda: pid_path.is_file() and pid_path.stat().st_size > 0, "owned Harness PID")
            pid = int(pid_path.read_text())
            identity = proc_identity(pid)
            require(identity is not None and identity[1] == child.pid,
                    f"Harness PID {pid} is not a direct child of frontend PID {child.pid}")
            tui.harness_pid = pid
            tui.harness_identity = identity
            yield tui
            tui.quit(exit_signal)
            require(termios.tcgetattr(slave) == saved_modes, "PTY termios state was not restored")
            after = proc_identity(pid)
            require(after is None or after[2] != identity[2], f"Harness PID {pid} stayed alive or zombie")
        except (AssertionError, subprocess.TimeoutExpired):
            if child is not None:
                log = root / "tmp" / f"dshrs-{child.pid}.log"
                if log.is_file():
                    print(f"Harness diagnostics ({label}):\n{log.read_text(errors='replace')[-6000:]}",
                          file=sys.stderr)
            raise
        finally:
            if child is not None and child.poll() is None:
                # Even on a failed assertion, give Rust a chance to reap its own child.
                if tui is not None:
                    tui.send("\x04")
                    deadline = time.monotonic() + 4
                    while child.poll() is None and time.monotonic() < deadline:
                        tui.pump(0.05)
                if child.poll() is None:
                    # Only the still-live frontend's test-only session/process group.
                    try:
                        os.killpg(child.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    child.wait(timeout=5)
            os.close(slave)
            os.close(master)


def assistant_text(events):
    return [block["text"] for row in events if row.get("type") == "assistant/message"
            for block in row["data"]["message"]["content"] if block["type"] == "text"]


def user_prompts(events):
    return [block["text"] for row in events if row.get("type") == "user/message"
            and row["data"].get("source", {}).get("kind") == "user"
            for block in row["data"]["content"] if block["type"] == "text"]


def require_event(events, kind, **fields):
    require(any(row.get("type") == kind and all(row["data"].get(k) == v for k, v in fields.items())
                for row in events), f"no durable event {kind} for {fields}")


def route_settled(tui, route, description):
    """The composer shows `route` and Harness has confirmed the switch: the
    footer stops saying "Switching model…" and the empty composer is idle."""
    tui.wait(lambda: any(f" {route} " in line for line in tui.screen.display)
             and "Type a message" in tui.text(), description)


def current_session_id(tui):
    """Read the local /status line without touching the SDK or materializing a session."""
    status = re.compile(r"model\s+.*?\s+·\s+directory\s+.*?\s+·\s+session\s+(rust-[0-9]+-[0-9]+)$",
                        re.M | re.S)
    tui.line("/status")
    tui.wait(lambda: status.search(tui.text()), "local session ID from /status")
    return status.findall(tui.text())[-1]


def switch_model(tui, route, description):
    """Run `/model <route>` and wait until Harness has confirmed the switch, so
    the next prompt is not held behind a pending model change."""
    tui.line(f"/model {route}")
    route_settled(tui, route, description)


def missing_resume(gate):
    root = gate.case("missing")
    blocked = "PTY_MISSING_RESUME_MUST_NOT_SEND"
    recovered = "PTY_AFTER_EXPLICIT_NEW"
    with gate.open(root, "missing", resume=MISSING) as tui:
        tui.shows(f"Could not resume {MISSING}")
        tui.line(blocked)
        # Positive acknowledgement of the refusal, not sleep-and-assert absence.
        tui.shows("no session • Use /new to start a fresh session")
        tui.shows(f"› {blocked}")
        tui.send("\x03")  # clear retained draft
        tui.line("/new")
        tui.ready()
        tui.line(recovered)
        tui.shows("● SDK snapshot OK")
        tui.ready()
    session = tui.resume_hint()
    sessions = persisted_sessions(root, settled=True)
    require(session != MISSING and set(sessions) == {session},
            f"expected only the explicitly created session {session!r}, got {list(sessions)}")
    log = json.dumps(sessions[session])
    require(blocked not in log and recovered in log, "prompt escaped failed resume or recovery did not persist")
    require(assistant_text(sessions[session]) == ["SDK snapshot OK"], "expected one recovered reply")


def reply_entry(text):
    return {"kind": "chunks", "chunks": [
        {"type": "block-start", "index": 0, "blockType": "text"},
        {"type": "text-delta", "index": 0, "text": text},
        {"type": "block-end", "index": 0, "block": {"type": "text", "text": text}},
        {"type": "usage", "usage": {"inputTokens": 10, "outputTokens": 2}},
        {"type": "finish", "reason": {"kind": "stop"}},
    ]}


def thinking_presentation(gate):
    root = gate.case("visibility")
    first, last = "PTY_FIRST_THOUGHT", "PTY_SECOND_THOUGHT"
    answer = "PTY_VISIBLE_ANSWER"
    reasoning = first + "\n" + last
    entry = reply_entry(answer)
    for chunk in entry["chunks"]:
        if "index" in chunk:
            chunk["index"] = 1
    entry["chunks"][:0] = [
        {"type": "block-start", "index": 0, "blockType": "reasoning"},
        {"type": "reasoning-delta", "index": 0, "text": first},
        {"type": "reasoning-delta", "index": 0, "text": "\n" + last},
        {"type": "block-end", "index": 0, "block": {"type": "reasoning", "text": reasoning}},
    ]
    with gate.open(root, "thinking", override=[entry], pace_ms=400) as tui:
        tui.ready()
        tui.line("/thinking hidden")
        tui.shows("Thinking: hidden")
        tui.line("PTY_REASONING_PRESENTATION")
        tui.shows("Thinking •")
        require(first not in tui.text() and last not in tui.text() and "✻" not in tui.text(),
                f"hidden mode exposed provisional reasoning\n{tui.text()}")
        tui.send("\x0f")  # Ctrl-O still expands tools, not hidden reasoning.
        tui.shows("View: detailed")
        require("Thinking •" in tui.text() and "✻" not in tui.text(),
                f"Ctrl-O exposed hidden provisional reasoning or stream already ended\n{tui.text()}")
        tui.line("/thinking full")
        tui.shows("Thinking: full")
        tui.shows(last)
        require(f"✻ {first}" in tui.text() and f"● {answer}" not in tui.text(),
                f"full mode did not expand provisional reasoning\n{tui.text()}")
        tui.line("/thinking hidden")
        tui.shows("Thinking: hidden")
        tui.shows(f"● {answer}")
        tui.wait(lambda: "Esc interrupt" not in tui.text(), "turn settlement")
        # The settled turn keeps its "✻ Thought for …" duration line; only the
        # reasoning text itself must stay hidden.
        require(first not in tui.text() and last not in tui.text() and f"✻ {first}" not in tui.text(),
                f"hidden mode exposed settled reasoning\n{tui.text()}")
        tui.line("/thinking full")
        tui.shows(f"✻ {first}")
        require(tui.text().count(first) == tui.text().count(last) == 1 and tui.reply_count(answer) == 1,
                f"committed reasoning/reply missing or duplicated\n{tui.text()}")
    events = persisted_sessions(root, settled=True)[tui.resume_hint()]
    blocks = [block["text"] for row in events if row.get("type") == "assistant/message"
              for block in row["data"]["message"]["content"] if block["type"] == "reasoning"]
    require(blocks == [reasoning] and assistant_text(events) == [answer],
            "expected one durable reasoning block and one durable reply")


def resume_interrupt(gate):
    root = gate.case("resume")
    with gate.open(root, "seed") as tui:
        tui.ready()
        tui.line("PTY_DURABLE_OLD_PROMPT")
        tui.shows("● SDK snapshot OK")
        tui.ready()
    session = tui.resume_hint()
    require(set(persisted_sessions(root, settled=True)) == {session},
            "initial session did not persist by exact id")

    ready = root / "model-hanging"
    again = root / "model-hanging-again"
    override = [{"kind": "hang", "readyFile": str(ready)}, {"kind": "hang", "readyFile": str(again)},
                reply_entry("PTY_LIVE_AFTER_INTERRUPT")]
    with gate.open(root, "resume", resume=session, override=override) as tui:
        tui.shows("History restored from Harness")
        tui.shows("PTY_DURABLE_OLD_PROMPT")
        tui.shows("● SDK snapshot OK")
        tui.ready()
        require(tui.reply_count("SDK snapshot OK") == 1, "duplicated replayed reply")
        tui.line("PTY_TURN_TO_INTERRUPT")
        tui.wait(ready.exists, "provider suspended after partial chunk")
        tui.shows("partial")
        tui.send("\x1b")  # Esc: interrupt the turn, not the Harness process.
        tui.shows("Interrupted.")
        tui.ready()
        tui.line("PTY_SECOND_TURN")
        tui.wait(again.exists, "provider suspended again")
        tui.send("PTY_NEW_")
        tui.shows("PTY_NEW_")
        tui.send("\x03")  # Ctrl+C: the same, and what was typed stays.
        tui.wait(lambda: tui.text().count("Interrupted.") == 2, "the second interrupt")
        tui.ready()
        tui.line("LIVE_PROMPT")
        tui.shows("● PTY_LIVE_AFTER_INTERRUPT")
        tui.ready()
        require(tui.reply_count("SDK snapshot OK") == tui.reply_count("PTY_LIVE_AFTER_INTERRUPT") == 1,
                f"replay/live handoff duplicated or removed committed output\n{tui.text()}")
    require(tui.resume_hint() == session, "resume did not keep the exact prior id")
    sessions = persisted_sessions(root, settled=True)
    require(set(sessions) == {session}, "resume created a different persisted session")
    events = sessions[session]
    for prompt in ("PTY_DURABLE_OLD_PROMPT", "PTY_TURN_TO_INTERRUPT", "PTY_NEW_LIVE_PROMPT"):
        require(prompt in json.dumps(events), f"missing durable prompt {prompt}")
    replies = assistant_text(events)
    require(replies.count("SDK snapshot OK") == replies.count("PTY_LIVE_AFTER_INTERRUPT") == 1,
            f"expected one durable old and one durable new response, got {replies}")


def compact_cancel(gate):
    """Esc stops a manual /compact whose summary request is in flight.

    Harness runs it as idle maintenance, so no turn is running; the bridge's
    `session/compaction/cancel` aborts exactly that attempt. The command still
    settles through the SDK query, once, in Harness's words."""
    root = gate.case("compact")
    ready = root / "summary-hanging"
    prompts = ("PTY_COMPACT_ONE", "PTY_COMPACT_TWO", "PTY_COMPACT_THREE")
    override = [*(reply_entry(f"{prompt}_REPLY") for prompt in prompts),
                {"kind": "hang", "readyFile": str(ready)}]
    with gate.open(root, "compact", override=override) as tui:
        tui.ready()
        for prompt in prompts:
            tui.line(prompt)
            tui.shows(f"● {prompt}_REPLY")
            tui.ready()
        tui.line("/compact")
        tui.wait(ready.exists, "summary request suspended")
        tui.shows("Compacting context…")
        tui.shows("Esc cancel")
        tui.send("\x1b")
        tui.shows("Compaction cancelled.")
        tui.wait(lambda: "Compacting" not in tui.text(), "compaction status settles")
        tui.ready()
        text = tui.text()
        require(text.count("Compaction cancelled.") == 1 and "Compaction failed" not in text
                and "Context compacted" not in text, f"expected one cancelled result\n{text}")
    events = persisted_sessions(root, settled=True)[tui.resume_hint()]
    runs = [row["data"]["commandId"] for row in events
            if row.get("type") == "command/run" and row["data"].get("name") == "compact"]
    require(len(runs) == 1, f"expected one /compact run, got {runs}")
    done = [row["data"] for row in events if row.get("type") == "command/done"]
    require(done == [{"commandId": runs[0], "kind": "error", "text": "Compaction cancelled."}],
            f"unexpected command outcome {done}")
    starts = [row["data"] for row in events if row.get("type") == "compaction/start"]
    ends = [row["data"] for row in events if row.get("type") == "compaction/end"]
    require(len(starts) == len(ends) == 1 and starts[0]["turn"] is None
            and starts[0]["sourceCommandId"] == runs[0] and ends[0].get("error"),
            f"expected one cancelled standalone attempt: {starts} {ends}")
    require(not any(row.get("type") == "compaction/summary" for row in events),
            "a cancelled compaction committed a summary")
    require(assistant_text(events) == [f"{prompt}_REPLY" for prompt in prompts],
            "the conversation changed")


def compaction_brackets(events):
    """Each compaction attempt's start/summary/checkpoint/end by compaction id, in order."""
    attempts = {}
    for row in events:
        kind = row.get("type", "")
        if kind.startswith("compaction/"):
            attempt = attempts.setdefault(row["data"]["compactionId"], {})
            attempt[kind.split("/")[1]] = row
            if kind == "compaction/summary":
                attempt["seq"] = row["seq"]
        elif kind == "user/message" and "<compacted-summary>" in json.dumps(row["data"]["content"]):
            for attempt in attempts.values():
                if "summary" in attempt and "end" not in attempt:
                    require("checkpoint" not in attempt, f"two checkpoints for one attempt: {attempt}")
                    attempt["checkpoint"] = row
    for attempt in attempts.values():
        require("start" in attempt and "end" in attempt, f"unmatched compaction bracket: {attempt}")
        require(attempt["end"]["data"]["turn"] == attempt["start"]["data"]["turn"],
                f"end released another owner: {attempt}")
        committed = "summary" in attempt
        if committed:
            framed = "".join(block.get("text", "") for block in attempt["checkpoint"]["data"]["content"]) \
                if "checkpoint" in attempt else ""
            summary = "".join(block["text"] for block in attempt["summary"]["data"]["summary"])
            require(f"<compacted-summary>{summary}</compacted-summary>" in framed,
                    f"the checkpoint does not carry its summary: {attempt}")
        require(committed == ("checkpoint" in attempt) == (not attempt["end"]["data"].get("error")),
                f"a summary, its checkpoint and an error-free end must agree: {attempt}")
    return list(attempts.values())


def compact_manual(gate):
    """Manual /compact against pinned compaction-basic, failure then success.

    The first summary request fails, so Harness's error is the only result.
    The second commits a checkpoint while a draft typed during the live
    "Compacting context…" status stays in the composer and is submitted after."""
    root = gate.case("compact-manual")
    prompts = ("PTY_COMPACT_ONE", "PTY_COMPACT_TWO", "PTY_COMPACT_THREE")
    failure = {"kind": "throw", "chunks": [], "message": "PTY scripted summary failure",
               "code": "PTY_SCRIPTED_FAILURE"}
    override = [*(reply_entry(f"{prompt}_REPLY") for prompt in prompts), failure,
                reply_entry("PTY_COMPACT_SUMMARY"), reply_entry("PTY_AFTER_COMPACT_REPLY")]
    draft = "PTY_DRAFT_DURING_COMPACT"
    # Pacing keeps the summary in flight long enough to type while it runs.
    with gate.open(root, "compact", override=override, pace_ms=300) as tui:
        tui.ready()
        for prompt in prompts:
            tui.line(prompt)
            tui.shows(f"● {prompt}_REPLY")
            tui.ready()
        tui.line("/compact")
        tui.shows("Compaction could not produce a useful summary")
        tui.wait(lambda: "Compacting" not in tui.text(), "failed compaction settles")
        tui.ready()
        text = tui.text()
        require("Compacted " not in text and "Context compacted" not in text,
                f"a failed attempt was shown as success\n{text}")
        tui.line("/compact")
        tui.shows("Compacting context…")
        tui.send(draft)
        tui.shows("Compacted ")
        tui.wait(lambda: "Compacting" not in tui.text(), "compaction status settles")
        text = tui.text()
        require(text.count("Compacted ") == 1 and "Compaction failed" not in text
                and text.count("Compaction could not produce a useful summary") == 1,
                f"expected one failure and one success result\n{text}")
        require(f"› {draft}" in text, f"the draft typed during compaction was lost\n{text}")
        tui.send("\r")
        tui.shows("● PTY_AFTER_COMPACT_REPLY")
        tui.ready()
    events = persisted_sessions(root, settled=True)[tui.resume_hint()]
    runs = [row["data"]["commandId"] for row in events
            if row.get("type") == "command/run" and row["data"].get("name") == "compact"]
    require(len(runs) == 2, f"expected two /compact runs, got {runs}")
    done = {row["data"]["commandId"]: row["data"] for row in events if row.get("type") == "command/done"}
    failed, committed = compaction_brackets(events)
    require(failed["start"]["data"]["turn"] is None and failed["start"]["data"]["sourceCommandId"] == runs[0]
            and "summary" not in failed and done[runs[0]]["kind"] == "error",
            f"the failed attempt was not recorded as failed: {failed} {done}")
    summary = committed["summary"]["data"]
    require(committed["start"]["data"]["turn"] is None and committed["start"]["data"]["sourceCommandId"] == runs[1]
            and summary["summary"] == [{"type": "text", "text": "PTY_COMPACT_SUMMARY"}]
            and done[runs[1]]["kind"] == "success" and done[runs[1]]["text"].startswith("Compacted ")
            and done[runs[1]]["sourceEventSeq"] == committed["seq"],
            f"the committed attempt and its command do not match: {committed} {done}")
    prompt_seqs = {block["text"]: row["seq"] for row in events if row.get("type") == "user/message"
                   for block in row["data"]["content"] if block.get("text") in (*prompts, draft)}
    require(all(prompt_seqs[prompt] in summary["shadowedSeqs"] for prompt in prompts),
            f"the old prompts were not shadowed: {prompt_seqs} {summary['shadowedSeqs']}")
    require(prompt_seqs[draft] > committed["end"]["seq"], "the draft was submitted before the attempt closed")
    require(not any(row.get("type") == "user/message"
                    and [block.get("text", "").strip() for block in row["data"]["content"]] == ["/compact"]
                    for row in events), "a native command became a prompt")
    require(assistant_text(events) == [*(f"{prompt}_REPLY" for prompt in prompts), "PTY_AFTER_COMPACT_REPLY"],
            f"unexpected durable replies {assistant_text(events)}")


def compact_auto(gate):
    """Pressure compaction inside a turn, from a fixture-only small window.

    With a 23540-token window, 1024 reserved output tokens and 1024 headroom
    tokens, compaction-basic's threshold is floor(min(0.8 W, W - 2048)) = 18832.
    The token meter anchors pressure on the latest provider usage, so the
    replayed tool step reports 20700 prompt tokens: the next step starts over
    the threshold, and shadowing the three bulky replies brings it back under,
    so exactly one attempt commits between the turn's steps. (On this fixture
    one attempt commits for reported usage from about 19000 to 22000.)"""
    root = gate.case("compact-auto")
    prompts = ("PTY_AUTO_ONE", "PTY_AUTO_TWO", "PTY_AUTO_THREE")
    todos = [{"content": f"PTY_AUTO_TODO {'detail ' * 850}", "status": "in_progress"}]
    arguments = json.dumps({"todos": todos})
    tool = {"type": "tool-call", "id": "pty-auto-todo", "name": "todo_write", "arguments": arguments}
    tool_entry = {"kind": "chunks", "chunks": [
        {"type": "block-start", "index": 0, "blockType": "tool-call"},
        {"type": "tool-call-delta", "index": 0, "id": tool["id"], "name": tool["name"], "argumentsDelta": arguments},
        {"type": "block-end", "index": 0, "block": tool},
        {"type": "usage", "usage": {"inputTokens": 20700, "outputTokens": 5}},
        {"type": "finish", "reason": {"kind": "tool-calls"}},
    ]}
    override = [*(reply_entry(f"{prompt}_REPLY {'filler ' * 570}") for prompt in prompts), tool_entry,
                reply_entry("PTY_AUTO_SUMMARY"), reply_entry("PTY_AUTO_DONE")]
    providers = [{"id": "fixture", "name": "Fixture", "models": [
        {"id": "fixture", "contextWindow": 23540, "defaultMaxTokens": 1024}]}]
    policy = root / "compaction-policy.yml"
    policy.write_text(json.dumps([{"id": "compaction-basic", "config": {"modelPolicies": [{
        "provider": "fixture", "model": "fixture", "headroomTokens": 1024, "maxTokens": 512,
        "retainTokens": 200}]}}]))
    draft = "PTY_DRAFT_DURING_AUTO"
    with gate.open(root, "auto", override=override, providers=providers, patches=[policy], pace_ms=300) as tui:
        tui.ready()
        for prompt in prompts:
            tui.line(prompt)
            tui.shows(f"● {prompt}_REPLY")
            tui.ready()
        tui.line("PTY_AUTO_TOOL")
        tui.shows("Compacting context…")
        tui.send(draft)
        tui.shows("✓ Context compacted")
        tui.shows("● PTY_AUTO_DONE")
        tui.wait(lambda: "Compacting" not in tui.text(), "compaction status settles")
        text = tui.text()
        require(text.count("✓ Context compacted") == 1 and "Compaction failed" not in text,
                f"expected one automatic success notice\n{text}")
        require(f"› {draft}" in text, f"the draft typed during compaction was lost\n{text}")
        tui.ready()  # Before the turn settles, Ctrl+C would interrupt it.
        tui.send("\x03")
        tui.wait(lambda: f"› {draft}" not in tui.text(), "draft cleared")
        tui.ready()
    events = persisted_sessions(root, settled=True)[tui.resume_hint()]
    attempts = compaction_brackets(events)
    require(len(attempts) == 1, f"expected exactly one attempt: {attempts}")
    (attempt,) = attempts
    turn = [row["data"]["turn"] for row in events if row.get("type") == "turn/start"][-1]
    require(attempt["start"]["data"]["turn"] == turn and "sourceCommandId" not in attempt["start"]["data"]
            and "summary" in attempt, f"expected one committed attempt owned by turn {turn}: {attempt}")
    steps = [row for row in events if row.get("type") == "step/start" and row["data"]["turn"] == turn]
    results = [row for row in events if row.get("type") == "tool/result"]
    require(len(steps) == 2 and len(results) == 1
            and results[0]["seq"] < attempt["start"]["seq"] < attempt["end"]["seq"] < steps[1]["seq"],
            "the attempt did not land between the tool step and the next step")
    require(results[0]["seq"] not in attempt["summary"]["data"]["shadowedSeqs"], "the tool result was shadowed")
    ends = [row["data"] for row in events if row.get("type") == "turn/end"]
    require(ends[-1] == {"turn": turn, "reason": {"kind": "completed"}}, f"the turn did not complete: {ends}")
    require(not any(row.get("type") == "command/run" for row in events), "a native command ran")
    require(assistant_text(events) == [*(f"{prompt}_REPLY {'filler ' * 570}" for prompt in prompts), "PTY_AUTO_DONE"],
            "unexpected durable replies")


def seed_ownership_session(gate, root, marker="PTY_OWNERSHIP_SEED"):
    """Create one persisted root and return its exact durable ID."""
    with gate.open(root, "seed") as seed:
        seed.ready()
        seed.line(marker)
        seed.shows("● SDK snapshot OK")
        seed.ready()
    session = seed.resume_hint()
    require(set(persisted_sessions(root, settled=True)) == {session},
            "seed session was not materialized")
    return session


@contextmanager
def owner_switched_to_new(gate, root, session, marker="PTY_OWNERSHIP_SEED"):
    """Open A in a separate owner, switch it to idle B with /new, and yield it."""
    with gate.open(root, "owner", resume=session) as owner:
        owner.shows("History restored from Harness")
        owner.ready()
        owner.shows(marker)
        owner.line("/new")
        owner.wait(lambda: marker not in owner.text()
                   and "● SDK snapshot OK" not in owner.text()
                   and "● ready" in owner.text(), "fresh idle session B")
        idle_b = current_session_id(owner)
        require(idle_b != session, "/new reused A's ID")
        yield owner, idle_b


def owner_conflict_assertions(root, contender, session, reply, prompt):
    require(contender.resume_hint() == session, "retry changed the session id")
    sessions = persisted_sessions(root, settled=True)
    require(set(sessions) == {session}, "conflict created an unexpected session")
    require(prompt in json.dumps(sessions[session]),
            "retry did not persist to the original session")
    require(reply in json.dumps(sessions[session]),
            "retry did not persist the distinct reply")


def ownership_conflict(gate):
    root = gate.case("ownership")
    session = seed_ownership_session(gate, root)

    # Separate Harness children share only this case's isolated state. Keep the
    # owner alive while the contender attempts the exact same durable session.
    with ExitStack() as owner_stack:
        owner = owner_stack.enter_context(gate.open(root, "owner", resume=session))
        owner.shows("History restored from Harness")
        owner.ready()
        with gate.open(root, "contender", resume=session,
                       override=[reply_entry("PTY_OWNERSHIP_RETRY_REPLY")]) as contender:
            contender.shows("Session in use")
            require(owner.child.poll() is None, "owner exited before conflict")
            owner_stack.close()  # releases the real kernel lease before retry
            contender.send("\r")
            contender.shows("History restored from Harness")
            contender.ready()
            contender.line("PTY_OWNERSHIP_AFTER_RETRY")
            # The restored transcript already contains SDK snapshot OK. Wait for
            # a distinct live reply before quitting, not that stale history.
            contender.shows("● PTY_OWNERSHIP_RETRY_REPLY")
            contender.ready()
    owner_conflict_assertions(root, contender, session, "PTY_OWNERSHIP_RETRY_REPLY",
                              "PTY_OWNERSHIP_AFTER_RETRY")


def ownership_conflict_after_new(gate):
    """Switching the owner to idle B keeps A leased until that owner exits.

    The contender must still see the writer conflict while the owner sits on
    B, then regain A with the exact durable ID and a fresh distinct reply only
    after the owner exits and an explicit retry.
    """
    root = gate.case("ownership-new")
    session = seed_ownership_session(gate, root)
    with ExitStack() as owner_stack:
        owner, _idle_b = owner_stack.enter_context(
            owner_switched_to_new(gate, root, session))
        require(owner.child.poll() is None, "owner exited before contender")
        with gate.open(root, "contender", resume=session,
                       override=[reply_entry("PTY_OWNERSHIP_RETRY_REPLY")]) as contender:
            contender.shows("Session in use")
            require(owner.child.poll() is None, "owner exited before conflict")
            owner_stack.close()  # releases the real kernel lease before retry
            contender.send("\r")
            contender.shows("History restored from Harness")
            contender.ready()
            contender.line("PTY_OWNERSHIP_AFTER_RETRY")
            contender.shows("● PTY_OWNERSHIP_RETRY_REPLY")
            contender.ready()
    owner_conflict_assertions(root, contender, session, "PTY_OWNERSHIP_RETRY_REPLY",
                              "PTY_OWNERSHIP_AFTER_RETRY")


def ownership_clean_exit_after_new(gate):
    """A clean owner exit after /new must unlock A before the contender starts.

    No retry Enter is sent: a conflict here means the child lifecycle still
    held A after the owner was verified gone.
    """
    root = gate.case("ownership-new-exit")
    session = seed_ownership_session(gate, root)
    with owner_switched_to_new(gate, root, session):
        pass
    # The gate verified the owner's direct Harness child is gone on exit.
    with gate.open(root, "contender", resume=session,
                   override=[reply_entry("PTY_OWNERSHIP_CLEAN_REPLY")]) as contender:
        contender.shows("History restored from Harness")
        contender.ready()
        require("Session in use" not in contender.text(),
                f"clean exit left A blocked\n{contender.text()}")
        contender.line("PTY_OWNERSHIP_AFTER_CLEAN_EXIT")
        contender.shows("● PTY_OWNERSHIP_CLEAN_REPLY")
        contender.ready()
    require(contender.resume_hint() == session, "clean reopen changed the session id")
    sessions = persisted_sessions(root, settled=True)
    require(set(sessions) == {session}, "clean reopen created an unexpected session")
    require("PTY_OWNERSHIP_AFTER_CLEAN_EXIT" in json.dumps(sessions[session]),
            "clean reopen did not persist to the original session")


def wait_for_switched_session(tui, expected_id, expected_reply, absent_reply=None):
    """Wait for a completed switch/replay, then confirm the exact attached ID."""
    tui.wait(lambda: expected_reply in tui.text()
             and (absent_reply is None or absent_reply not in tui.text())
             and "● ready" in tui.text(), f"switched to session {expected_id}")
    require(current_session_id(tui) == expected_id,
            f"picker switched to the wrong session; expected {expected_id}")
    require(tui.reply_count(expected_reply) == 1,
            f"switched transcript duplicated or lost {expected_reply}")


def seed_picker_session(gate, root, label, prompt, reply):
    """Persist one root in its own frontend/replay fixture and return its ID."""
    with gate.open(root, label, override=[reply_entry(reply)]) as seed:
        seed.ready()
        seed.line(prompt)
        seed.shows(f"● {reply}")
        seed.ready()
        session_id = current_session_id(seed)
    return session_id


@contextmanager
def cached_review_to_implementation(gate, root, review_id, review, reply_review,
                                    implementation, reply_impl, cached_roots, refreshed_roots):
    """Share the stale-cache preparation: cache Review, create Implementation,
    resume Review by ID, then rapid /sessions + Enter and switch to Implementation."""
    with gate.open(root, "cache", resume=review_id,
                   override=[reply_entry(reply_impl)]) as tui:
        tui.shows("History restored from Harness")
        tui.shows(f"● {reply_review}")
        tui.ready()
        # Populate the frontend's cache before Implementation exists.
        tui.line("/sessions")
        tui.shows("enter switch")
        tui.shows(cached_roots)
        tui.send("\x1b")
        tui.wait(lambda: "enter switch" not in tui.text(), "sessions picker closed")
        tui.line("/new")
        tui.wait(lambda: review not in tui.text() and reply_review not in tui.text()
                 and "● ready" in tui.text(), "fresh Implementation session")
        tui.line(implementation)
        tui.shows(f"● {reply_impl}")
        tui.ready()
        implementation_id = current_session_id(tui)
        require(implementation_id != review_id, "/new reused Review's ID")
        # Return to Review by exact ID; switching records Implementation as previous.
        tui.line(f"/resume {review_id}")
        tui.shows("History restored from Harness")
        tui.shows(f"● {reply_review}")
        tui.ready()
        require(current_session_id(tui) == review_id, "exact resume did not restore Review")
        # The refresh resolves the previous root after replacing the cached
        # list. (Rapid Enter while the refresh is pending is covered by the
        # deterministic app tests; the bridge no longer delays Ready on titles.)
        tui.line("/sessions")
        tui.shows(refreshed_roots)
        tui.shows("enter switch")
        tui.send("\r")
        wait_for_switched_session(tui, implementation_id, reply_impl, reply_review)
        tui.shows(implementation)
        yield implementation_id


def session_picker_alternation(gate):
    """Picker-only A -> B -> A using the previous-session highlight."""
    root = gate.case("picker-toggle")
    marker_a, marker_b = "PTY_PICKER_A", "PTY_PICKER_B"
    reply_a, reply_b = "PTY_PICKER_A_REPLY", "PTY_PICKER_B_REPLY"
    id_a = seed_picker_session(gate, root, "seed-a", marker_a, reply_a)
    id_b = seed_picker_session(gate, root, "seed-b", marker_b, reply_b)
    require(id_a != id_b, "seed frontends reused a session ID")
    require(set(persisted_sessions(root, settled=True)) == {id_a, id_b},
            "picker seed did not materialize two sessions")

    with gate.open(root, "picker", resume=id_a) as tui:
        tui.shows("History restored from Harness")
        tui.shows(f"● {reply_a}")
        tui.ready()
        # With A attached and no previous session recorded yet, the picker's
        # initial highlight is the other root B. Enter alone must switch.
        tui.line("/sessions")
        tui.shows("enter switch")
        tui.send("\r")
        wait_for_switched_session(tui, id_b, reply_b, reply_a)
        tui.shows(marker_b)
        # Returning records A as the previous root, so another Enter switches back.
        tui.line("/sessions")
        tui.shows("enter switch")
        tui.send("\r")
        wait_for_switched_session(tui, id_a, reply_a, reply_b)
        tui.shows(marker_a)

    sessions = persisted_sessions(root, settled=True)
    require(set(sessions) == {id_a, id_b}, "picker switching created or lost a session")
    require(user_prompts(sessions[id_a]) == [marker_a], "A's durable turn changed")
    require(user_prompts(sessions[id_b]) == [marker_b], "B's durable turn changed")


def session_picker_stale_cache(gate):
    """A cached picker must resolve the previous root after a /new and exact resume."""
    root = gate.case("picker-cache")
    unrelated, review, implementation = (
        "PTY_CACHE_UNRELATED", "PTY_CACHE_REVIEW", "PTY_CACHE_IMPLEMENTATION")
    replies = {
        unrelated: "PTY_CACHE_UNRELATED_REPLY",
        review: "PTY_CACHE_REVIEW_REPLY",
        implementation: "PTY_CACHE_IMPLEMENTATION_REPLY",
    }
    unrelated_id = seed_picker_session(gate, root, "seed-unrelated", unrelated,
                                       replies[unrelated])
    review_id = seed_picker_session(gate, root, "seed-review", review, replies[review])
    require(unrelated_id != review_id, "seed frontends reused a session ID")

    with cached_review_to_implementation(
            gate, root, review_id, review, replies[review], implementation,
            replies[implementation], "Sessions · 2 roots", "Sessions · 3 roots") as implementation_id:
        pass

    sessions = persisted_sessions(root, settled=True)
    require(set(sessions) == {unrelated_id, review_id, implementation_id},
            f"picker scenario created or lost sessions: {list(sessions)}")
    for session_id, text in ((unrelated_id, unrelated), (review_id, review),
                             (implementation_id, implementation)):
        require(user_prompts(sessions[session_id]) == [text],
                f"session {session_id} did not retain exactly its own prompt")
        require(replies[text] in json.dumps(sessions[session_id]), "reply was not persisted")


def session_picker_current_cache(gate):
    """Rapid Enter with only the current root cached must wait for the refresh."""
    root = gate.case("picker-current-cache")
    review, implementation = "PTY_CURRENT_REVIEW", "PTY_CURRENT_IMPL"
    reply_review, reply_impl = "PTY_CURRENT_REVIEW_REPLY", "PTY_CURRENT_IMPL_REPLY"
    review_id = seed_picker_session(gate, root, "seed-review", review, reply_review)

    with cached_review_to_implementation(
            gate, root, review_id, review, reply_review, implementation,
            reply_impl, "Sessions · 1 root", "Sessions · 2 roots") as impl_id:
        pass

    sessions = persisted_sessions(root, settled=True)
    require(set(sessions) == {review_id, impl_id},
            f"current-cache scenario created or lost sessions: {list(sessions)}")
    require(user_prompts(sessions[review_id]) == [review], "Review prompt changed")
    require(user_prompts(sessions[impl_id]) == [implementation], "Implementation prompt changed")
    require(reply_impl in json.dumps(sessions[impl_id]), "Implementation reply was not persisted")


def approval_fixture(gate, root):
    fixture = gate.extract("snapshots/sdk/approval/session.v4.jsonl", "approval.jsonl")
    plugin = gate.extract("packages/sdk/server/tests/fixtures/approval.mjs", "approval.mjs")
    marker = root / "work/approved.txt"
    extra = [{"id": "sdk-approval-fixture", "name": str(plugin), "config": {"path": str(marker)}}]
    return fixture, extra, marker


def wait_approval(tui, title=APPROVAL_TITLE):
    tui.wait(lambda: title in tui.text() and APPROVAL_HINT in tui.text(),
             "pending approval panel")


def wait_unwritten_approval(tui, marker, title=APPROVAL_TITLE):
    def matches():
        require(not marker.exists(), f"guarded operation ran before an explicit decision\n{tui.text()}")
        return title in tui.text() and APPROVAL_HINT in tui.text()

    tui.wait(matches, "pending approval with no guarded write")


def select_approval(tui, value):
    """Move the highlight; retry until the panel's freshness gate has armed.

    The UI intentionally shows no extra readiness cue, so a test cannot read one
    from the screen. Keys before the 500 ms idle gate are ignored, and input
    restarts the wait, so each attempt waits out the quiet period without
    sending anything before pressing the arrow. Only a highlight that moves
    proves the gate, so one already on `value` leaves it first."""
    if f"❯ {value}" in tui.text():
        select_approval(tui, "Yes" if value == "No" else "No")
    key = DOWN if value == "No" else UP
    for _ in range(20):
        quiet_until = time.monotonic() + 0.65
        while time.monotonic() < quiet_until:
            tui.pump(min(0.05, quiet_until - time.monotonic()))
        tui.send(key)
        deadline = time.monotonic() + 1.0
        while time.monotonic() < deadline:
            if f"❯ {value}" in tui.text():
                return
            tui.pump(0.02)
    raise AssertionError(f"{value!r} was never highlighted\n{tui.text()}")


def require_undecided(root, tui):
    def asked_without_decision():
        events = [row for rows in persisted_sessions(root).values() for row in rows]
        decisions = [row for row in events if row.get("type") == "approval/decided"]
        require(not decisions, f"decision persisted before explicit response: {decisions}")
        return any(row.get("type") == "approval/asked" for row in events)

    # Harness flushes asynchronously; do not accept an empty journal as proof.
    tui.wait(asked_without_decision, "a durable unanswered approval request")


def require_approvals(root, tui, *expected):
    sessions = persisted_sessions(root, settled=True)
    session = tui.resume_hint()
    require(set(sessions) == {session}, "approval session did not persist by exact id")
    events = sessions[session]
    asks = [row["data"] for row in events if row.get("type") == "approval/asked"]
    require([ask["toolName"] for ask in asks] == [tool for tool, _ in expected],
            f"unexpected approval requests: {asks}")
    ids = [ask["id"] for ask in asks]
    require(len(ids) == len(set(ids)), f"reused approval ids: {ids}")
    decisions = [(row["data"]["id"], row["data"]["outcome"]) for row in events
                 if row.get("type") == "approval/decided"]
    require(decisions == [(request, outcome) for request, (_, outcome) in zip(ids, expected)],
            f"unexpected decisions for requests {ids}: {decisions}")
    return events


def approval(gate):
    root = gate.case("approval")
    fixture, extra, marker = approval_fixture(gate, root)
    with gate.open(root, "approval", fixture=fixture, extra=extra) as tui:
        tui.ready()
        # The prompt, buffered Enters, paste and the removed chord bindings
        # arrive together with the request. None may decide the panel.
        tui.send("Reply with exactly the word: ONE. No tools.\r\r" + APPROVAL_PASTE
                 + CTRL_Y + CTRL_G + CTRL_N + "\x1b\r")
        wait_unwritten_approval(tui, marker)
        require_undecided(root, tui)

        # Arrows show the panel is armed; one fresh Enter allows once.
        select_approval(tui, "No")
        select_approval(tui, "Yes")
        tui.send("\r")
        tui.shows("● ONE")
        tui.ready()
        require(marker.read_bytes() == b"approved\n", "allow-once did not run exactly one operation")
        tui.send("x\x03")  # Clear any pre-panel paste without quitting.
        tui.shows("Type a message")

        # The fixture asks outside a tool call, so there are no details to
        # show and the panel starts on No. Enter there rejects without a write.
        tui.line("Reply with exactly the word: TWO. No tools.")
        wait_approval(tui)
        require("❯ No" in tui.text(), f"an approval without details did not start on No\n{tui.text()}")
        select_approval(tui, "No")
        tui.send("\r")
        tui.shows("● TWO")
        tui.ready()
        require(marker.read_bytes() == b"approved\n", "rejected operation wrote the marker")
    events = require_approvals(root, tui, ("fixture-write", "allowed-once"), ("fixture-write", "rejected"))
    log = json.dumps(events)
    require("PTY_APPROVAL_BUFFERED" not in log and "PTY_APPROVAL_PASTED" not in log,
            "approval input leaked into the Harness session")


def kitty_key(char, *, modifiers=4, kind=1):
    # Kitty CSI-u modifier mask: Shift=1, Alt=2, Ctrl=4, Super=8. Event
    # types are explicit Press=1, Repeat=2, Release=3.
    return f"\x1b[{ord(char)};{modifiers + 1}:{kind}u"


def approval_keys(gate):
    root = gate.case("keys")
    fixture, extra, marker = approval_fixture(gate, root)
    with gate.open(root, "keys", fixture=fixture, extra=extra, term="xterm-kitty") as tui:
        tui.ready()
        require(b"\x1b[>15u" in tui.raw, "frontend did not request Kitty keyboard event types")
        tui.line("Reply with exactly the word: ONE. No tools.")
        wait_unwritten_approval(tui, marker)

        # Repeats/releases, modified Enter and the removed chord bindings never
        # decide. Testing them one at a time leaves the panel pending.
        ignored = [kitty_key(key, modifiers=4, kind=kind)
                   for key in "ygn" for kind in (1, 2, 3)]
        ignored += [kitty_key("\r", kind=kind) for kind in (2, 3)]
        ignored += [f"\x1b[13;{modifiers}u" for modifiers in (2, 3, 5, 6, 9)]
        for key in ignored:
            tui.send(key)
            wait_unwritten_approval(tui, marker)
        require_undecided(root, tui)

        # Arrows prove the panel is armed; one fresh Enter Press allows once.
        select_approval(tui, "No")
        select_approval(tui, "Yes")
        tui.send("\x1b[13;1:1u")
        tui.shows("● ONE")
        tui.ready()
        require(marker.read_bytes() == b"approved\n", "Kitty allow-once did not run exactly one operation")

        tui.line("Reply with exactly the word: TWO. No tools.")
        wait_approval(tui)
        select_approval(tui, "No")
        tui.send(kitty_key(ESC, modifiers=0) + kitty_key(ESC, modifiers=0, kind=3))
        tui.shows("● TWO")
        tui.ready()
        require(marker.read_bytes() == b"approved\n", "cancelled operation wrote the marker")
    require(tui.raw.rfind(b"\x1b[>15u") < tui.raw.rfind(b"\x1b[<1u"),
            "terminal keyboard enhancement mode was not restored")
    require_approvals(root, tui, ("fixture-write", "allowed-once"), ("fixture-write", "cancelled"))


def approval_loop(gate):
    """The approval freshness gate through the event-driven loop."""
    root = gate.case("loop")
    fixture, extra, marker = approval_fixture(gate, root)
    with gate.open(root, "loop", fixture=fixture, extra=extra) as tui:
        tui.ready()
        # A long burst of Enters, paste and removed chord bindings arrives with
        # the request, all queued behind the prompt in one write.
        burst = "\r" * 40 + APPROVAL_PASTE + CTRL_Y + CTRL_G + CTRL_N + "\x1b\r"
        tui.send("Reply with exactly the word: ONE. No tools.\r" + burst)
        wait_unwritten_approval(tui, marker)
        require_undecided(root, tui)
        # The panel is still pending after the burst; arrow input proves it is
        # armed, then one deliberate Enter allows once.
        select_approval(tui, "No")
        select_approval(tui, "Yes")
        tui.send("\r")
        tui.shows("● ONE")
        tui.ready()
        require(marker.read_bytes() == b"approved\n", "allow-once did not run exactly one operation")
    require_approvals(root, tui, ("fixture-write", "allowed-once"))


def approval_withdraw(gate):
    root = gate.case("withdraw")
    marker = root / "cancel-approval"
    fixture = Path(__file__).with_name("approval-withdraw.mjs").resolve(strict=True)
    extra = [{"id": "pty-approval-withdraw", "name": str(fixture), "config": {"cancelFile": str(marker)}}]
    with gate.open(root, "withdraw", extra=extra) as tui:
        tui.ready()
        tui.line("PTY_APPROVAL_WILL_BE_WITHDRAWN")
        title = "Allow fixture-withdraw?"
        wait_unwritten_approval(tui, root / "never-written", title)
        select_approval(tui, "No")
        select_approval(tui, "Yes")
        require_undecided(root, tui)
        marker.touch()  # Withdraw the unanswered request.
        tui.wait(lambda: title not in tui.text() and "● ready" in tui.text(),
                 "withdrawn approval to leave the composer")
        tui.line("PTY_PROMPT_AFTER_WITHDRAWAL")
        tui.shows("● SDK snapshot OK")
        tui.ready()
    events = require_approvals(root, tui, ("fixture-withdraw", "cancelled"))
    require("PTY_PROMPT_AFTER_WITHDRAWAL" in json.dumps(events), "withdrawal blocked the next composer prompt")
    require(assistant_text(events) == ["SDK snapshot OK"], "turn consumed replay before withdrawal")


def sigterm(gate):
    root = gate.case("terminate")
    ready = root / "model-hanging"
    with gate.open(root, "terminate", override=[{"kind": "hang", "readyFile": str(ready)}],
                   exit_signal=signal.SIGTERM) as tui:
        tui.ready()
        tui.line("PTY_TERMINATE_WHILE_STREAMING")
        tui.wait(ready.exists, "provider suspended before SIGTERM")
        tui.shows("partial")


def sdk_death(gate):
    root = gate.case("death")
    with gate.open(root, "death") as tui:
        tui.ready()
        current = proc_identity(tui.harness_pid)
        require(current is not None and current[1:] == tui.harness_identity[1:],
                "refusing to signal a process other than this frontend's Harness")
        os.kill(tui.harness_pid, signal.SIGKILL)
        tui.shows("Harness disconnected")


def turn_review(gate):
    root = gate.case("files")
    work = root / "work"
    marker = work / "review.txt"
    marker.write_text("pty-review-baseline\n")
    env = {"PATH": os.environ["PATH"], "HOME": str(root / "home"), "GIT_CONFIG_NOSYSTEM": "1",
           "GIT_CONFIG_GLOBAL": os.devnull}

    def git(*args):
        subprocess.run(["git", "-C", work, *args], env=env, check=True, timeout=10)

    git("init", "--quiet", "--template=")
    git("add", "--", marker.name)
    patch = Path(__file__).resolve().parent.parent / "examples/turn-review.patch.yml"
    require(patch.is_file(), f"review patch missing: {patch}")
    # Use a real tool execution so Harness's recorder observes the mutation
    # only after its baseline is ready. The command only touches the scratch repo.
    arguments = json.dumps({"command": "printf '%s\\n' pty-review-added >> review.txt",
                            "description": "Append a test-only line"})
    tool = {"type": "tool-call", "id": "pty-review-edit", "name": "bash", "arguments": arguments}
    edit = {"kind": "chunks", "chunks": [
        {"type": "block-start", "index": 0, "blockType": "tool-call"},
        {"type": "tool-call-delta", "index": 0, "id": tool["id"], "name": tool["name"],
         "argumentsDelta": arguments},
        {"type": "block-end", "index": 0, "block": tool},
        {"type": "usage", "usage": {"inputTokens": 10, "outputTokens": 5}},
        {"type": "finish", "reason": {"kind": "tool-calls"}},
    ]}
    with gate.open(root, "review", patches=[patch], override=[edit, reply_entry("PTY_REVIEW_COMPLETE")]) as tui:
        tui.ready()
        tui.line("PTY_RECORD_ONE_CHANGE")
        tui.shows("● PTY_REVIEW_COMPLETE")
        tui.ready()
        require(marker.read_text() == "pty-review-baseline\npty-review-added\n",
                f"recorded turn did not modify its scratch file\n{tui.text()}")
        tui.line("/turns")
        tui.shows("Turns · saved outline")
        tui.shows("Δ 1")
        tui.send("\r")
        tui.shows("Turn 1 · Harness previews")
        tui.shows("Prompt preview")
        tui.shows("Response preview")
        tui.shows("Changes: 1 files · +1 -0")
        tui.send("\r")
        tui.shows("Changed files · 1/1 listed · +1 -0")
        tui.shows(marker.name)
        tui.send("\r")
        tui.shows("Diff · review.txt")
        tui.shows("+pty-review-added")
    rows = persisted_sessions(root, settled=True)[tui.resume_hint()]
    require_event(rows, "workspace/changes", turn=1)


def history_navigation(gate):
    root = gate.case("navigation")
    patch = Path(__file__).resolve().parent.parent / "examples/session-search.patch.yml"
    with gate.open(root, "navigation") as tui:
        tui.ready()
        tui.line("Hello preview penguin, this sentence is only in the saved message.")
        tui.shows("● SDK snapshot OK")
        tui.ready()
        tui.line("/older")
        tui.shows("Saved transcript · /older")
        tui.shows("│ › Hello preview penguin, this sentence is only in the saved message.")
    saved_id = tui.resume_hint()

    # Search from a fresh frontend, so the live transcript cannot satisfy the assertion.
    with gate.open(root, "search", patches=[patch]) as search:
        search.ready()
        search.line("/sessions preview penguin")
        search.shows("Session content matches")
        # The hit row renders the content snippet beside the session title.
        search.wait(lambda: search.text().count("Hello preview penguin") >= 2, "content snippet beside the title")
        search.send("\r")
        # Ready lands in /older on the page containing the matched prompt.
        search.shows("Saved transcript · /older")
        search.shows("│ › Hello preview penguin, this sentence is only in the saved message.")
        search.send("\x1b")
        search.shows("History restored from Harness")
        search.shows("● SDK snapshot OK")
    require(search.resume_hint() == saved_id, "search did not reopen the matching session")


def empty_review(gate):
    root = gate.case("zero-turn-review")
    patch = Path(__file__).resolve().parent.parent / "examples/turn-review.patch.yml"
    older = "Saved transcript · /older"
    turns = "Turns · saved outline"

    def review(tui, command, title, text):
        tui.line(command)
        tui.shows(title)
        tui.shows(text)
        tui.send("\x1b")
        tui.wait(lambda: title not in tui.text(), f"{command} closed")

    def check_empty(tui):
        review(tui, "/older", older, "No transcript rows on this page.")
        review(tui, "/turns", turns, "No turns recorded on this page.")

    def current_id(tui):
        # /status is local; /session would touch the SDK and materialize the ID.
        status = re.compile(r"model\s+.*?\s+·\s+directory\s+.*?\s+·\s+session\s+(rust-[0-9]+-[0-9]+)$",
                            re.M | re.S)
        tui.line("/status")
        tui.wait(lambda: status.search(tui.text()), "local session ID from /status")
        return status.findall(tui.text())[-1]

    with gate.open(root, "without-outline") as tui:
        tui.ready()
        review(tui, "/older", older, "No transcript rows on this page.")
        # A fresh session has no Session yet, so no outline to read; Harness 0.3
        # cannot report a missing outline registration until the session exists.
        review(tui, "/turns", turns, "No turns recorded on this page.")
    require(not persisted_sessions(root, settled=True),
            "review without the optional patch wrote a session")

    prompt_a, reply_a = "PTY_FRESH_REVIEW_A", "SDK snapshot OK"
    with gate.open(root, "review", patches=[patch]) as tui:
        tui.ready()
        session_a = current_id(tui)
        check_empty(tui)
        require(not persisted_sessions(root), "startup review wrote a session before any prompt")
        tui.line(prompt_a)
        tui.shows(f"● {reply_a}")
        tui.ready()

        review(tui, "/older", older, f"│ › {prompt_a}")
        tui.line("/turns")
        tui.shows(turns)
        tui.shows(f"│ ▌ Turn 1  {prompt_a}")
        tui.send("\r")
        tui.shows("Turn 1 · Harness previews")
        tui.shows(f"│ {reply_a}")
        tui.send("\x1b")
        tui.shows(turns)
        tui.send("\x1b")
        tui.wait(lambda: turns not in tui.text(), "turn list closed")

        tui.line("/new")
        tui.wait(lambda: prompt_a not in tui.text() and "● ready" in tui.text(), "fresh composer B")
        session_b = current_id(tui)
        require(session_b != session_a, "/new reused A's ID")
        check_empty(tui)
        require(set(persisted_sessions(root)) == {session_a}, "review materialized B before its first prompt")
        # Deliberately open B only after the read-only assertions. This uses
        # SDK cwd-get, not a second provider call in the single-session replay.
        tui.line("/session")
        tui.shows(f"id {session_b}")
        tui.send("\x1b")
        tui.wait(lambda: "esc/ctrl+c close" not in tui.text(), "session panel closed")
        check_empty(tui)

        tui.line(f"/resume {session_a}")
        tui.shows("History restored from Harness")
        tui.shows(f"● {reply_a}")
        tui.ready()
        require(tui.reply_count(reply_a) == 1 and session_b not in tui.text(), "A replay duplicated or leaked B")
        require(current_id(tui) == session_a, "same-process resume did not restore A's exact ID")
        review(tui, "/older", older, f"│ › {prompt_a}")

    require(tui.resume_hint() == session_a, "teardown hint did not retain A's exact ID")
    sessions = persisted_sessions(root, settled=True)
    require(session_a in sessions and set(sessions) <= {session_a, session_b},
            f"expected A's durable log and no third session: {list(sessions)}")
    events = sessions[session_a]
    prompts = [block["text"] for row in events if row.get("type") == "user/message"
               and row["data"].get("source", {}).get("kind") == "user"
               for block in row["data"]["content"] if block["type"] == "text"]
    require(prompts == [prompt_a] and assistant_text(events) == [reply_a],
            f"A did not retain exactly one durable turn: {prompts}, {assistant_text(events)}")
    require(not any(row.get("type") in ("turn/start", "user/message", "assistant/message")
                    for row in sessions.get(session_b, [])), "B unexpectedly recorded a turn")


def invalid_local_suffixes(gate):
    root = gate.case("bare-commands")
    # /image checks the signature when staging. The image is detached before any send.
    (root / "work" / "é shot.gif").write_bytes(b"GIF89a")
    real_prompt = "PTY_ONLY_EXPLICIT_PROMPT"
    with gate.open(root, "bare-commands") as tui:
        tui.ready()
        tui.line(real_prompt)
        tui.shows("● SDK snapshot OK")
        tui.ready()
        tui.line("/image é shot.gif")
        tui.shows("Attached é shot.gif")
        for line, usage in (("/new later", "/new"), ("/quit later", "/quit or /exit"),
                            (" /clear  screen", "/clear"), ("/exit later", "/quit or /exit"),
                            ("/detach é shot.gif", "/detach")):
            tui.line(line)
            tui.shows(f"Usage: {usage}")
            tui.shows(f"› {line}")
            tui.shows("● SDK snapshot OK")
            tui.send("\x03")
            tui.wait(lambda: line not in tui.text(), "invalid draft cleared")
        tui.line("/detach")
        tui.shows("Removed 1 staged attachment(s)")
    sessions = persisted_sessions(root, settled=True)
    require(set(sessions) == {tui.resume_hint()}, "invalid /new switched sessions")
    events = sessions[tui.resume_hint()]
    prompts = [block["text"] for row in events if row.get("type") == "user/message"
               and row["data"].get("source", {}).get("kind") == "user"
               for block in row["data"]["content"] if block["type"] == "text"]
    require(prompts == [real_prompt], f"unexpected durable prompts: {prompts}")


def grammar_dispatch(gate):
    root = gate.case("grammar")
    providers = [{"id": "fixture", "name": "Fixture", "models": [
        {"id": model, "contextWindow": 128000} for model in ("fixture", "alternate")
    ]}]
    custom = "/Unlisted-Skill  Keep MiXeD 雪"
    with gate.open(root, "grammar", providers=providers) as tui:
        tui.ready()
        tui.line("/model fixture/alternate")
        tui.shows("Model: fixture/alternate")
        # Type the exact original fallthrough reproduction, not bracketed paste.
        tui.line("/MODEL fixture/fixture")
        tui.shows("Model: fixture/fixture")

        for line, usage in (("/COMPACT extra", "Usage: /compact"),
                            ("/FeEdBaCk private", "not supported through session/query"),
                            ("/ENTER wrong", "Usage: /enter [queue|steer]")):
            tui.line(line)
            tui.shows(usage)
            tui.shows(f"› {line}")
            tui.send("\x03")
            tui.wait(lambda: f"› {line}" not in tui.text(), "invalid draft cleared")

        def native(command, outcome, paste=False):
            # These outcomes repeat, so an earlier one is already on screen and
            # cannot show that this command ran. Synchronize on the composer:
            # the submitted draft stays there until Harness accepts it. The
            # next line is typed only once it is consumed; typed earlier, it
            # would extend the held draft and be submitted with it.
            tui.send(f"\x1b[200~{command}\x1b[201~" if paste else command)
            draft = f"│ › {command}"
            tui.wait(lambda: any(row.startswith(draft) for row in tui.screen.display),
                     f"{command!r} in the composer")
            tui.send("\r")
            tui.wait(lambda: not any(row.startswith(draft) for row in tui.screen.display),
                     f"{command!r} accepted and its draft consumed")
            tui.shows(outcome)
            tui.ready()

        # A deliberately submitted single-line paste executes through the same
        # native path; a concealed or multiline paste never dispatches one.
        native("/PlAn", "Plan mode on. Use /plan off to leave.", paste=True)
        tui.send("\x1b[200~\n\n\n/PlAn\x1b[201~\r")
        tui.shows(CONCEALED_REFUSED)
        tui.shows("[Pasted text 1: 4 lines]")
        tui.send("\x03")
        tui.wait(lambda: "[Pasted text 1: 4 lines]" not in tui.text(),
                 "concealed draft cleared")
        native("/PlAn off", "Plan mode off.")

        native("/计划", "Plan mode on. Use /plan off to leave.")
        native("/PlAn off", "Plan mode off.")

        # Nobody knows this name: the first Enter asks, the second sends it as typed.
        tui.line(custom)
        tui.shows("No command or skill /Unlisted-Skill · Enter again sends it")
        tui.shows(f"│ › {custom}")
        tui.send("\r")
        tui.shows("● SDK snapshot OK")
        tui.ready()

    session = tui.resume_hint()
    sessions = persisted_sessions(root, settled=True)
    require(set(sessions) == {session}, "unexpected sessions created by command dispatch")
    events = sessions[session]
    choices = [row["data"]["model"] for row in events if row.get("type") == "model/selection"]
    require(choices == ["alternate", "fixture"], f"unexpected durable model selections: {choices}")
    plan = [row["data"]["active"] for row in events if row.get("type") == "plan/mode"]
    require(plan == [True, False, True, False],
            f"unexpected durable plan transitions: {plan}")
    prompts = [row["data"]["content"] for row in events if row.get("type") == "user/message"
               and row["data"].get("source", {}).get("kind") == "user"]
    require(prompts == [[{"type": "text", "text": custom}]],
            f"unexpected durable prompts: {prompts}")


def model_selection(gate):
    root = gate.case("selection")
    alpha, beta = "lab/alpha", "lab/beta"
    providers = [{"id": "fixture", "name": "Fixture", "models": [
        {"id": "fixture", "contextWindow": 128000},
        *[{"id": model, "contextWindow": 128000, "reasoningEfforts": ["low", "high"],
           "defaultReasoningEffort": "low"} for model in (alpha, beta)],
    ]}]
    old_prompt, new_prompt = "PTY_MODEL_EXPLICIT_EFFORT", "PTY_MODEL_NEW_SESSION"
    old_reply, new_reply = "PTY_MODEL_HIGH_REPLY", "SDK snapshot OK"

    def profile_files():
        profile = root / "dsh/profiles/sdk"
        return {path.relative_to(profile): path.read_bytes() for path in profile.rglob("*")
                if path.is_file()}

    def shows_selection(tui, model, effort=None):
        title = f" fixture/{model}" + (f" · {effort}" if effort else "") + " "
        tui.wait(lambda: any(title + "╮" in line for line in tui.screen.display),
                 f"composer model {title.strip()}")

    def verify_request(events, prompt, reply, effort, defaulted):
        prompts = [block["text"] for row in events if row.get("type") == "user/message"
                   and row["data"].get("source", {}).get("kind") == "user"
                   for block in row["data"]["content"] if block["type"] == "text"]
        require(prompts == [prompt], f"unexpected durable prompts: {prompts}")
        require(assistant_text(events) == [reply], f"missing unique durable replay reply for {prompt}")
        headers = [row["data"]["header"] for row in events if row.get("type") == "request/header"]
        configs = [(h["config"]["provider"], h["config"]["model"], h["config"].get("reasoningEffort"),
                    h.get("adapterDefaults", {}).get("reasoningEffort", False)) for h in headers]
        require(configs == [("fixture", beta, effort, defaulted)],
                f"unexpected durable request config for {prompt}: {configs}")
        require_event(events, "request/context", provider="fixture", model=beta)

    # Replay binds one script per live session. Use a distinct override reply for
    # the first session and the pinned text script for the successor.
    with gate.open(root, "selection", providers=providers, child_fixtures=(gate.text_fixture,),
                   override=[reply_entry(old_reply)]) as tui:
        tui.ready()
        before = profile_files()
        require(before, "scratch SDK profile was not initialized")
        tui.line(f"/model fixture/{alpha} high")
        shows_selection(tui, alpha, "high")
        tui.line(f"/models fixture/{beta} high")
        shows_selection(tui, beta, "high")

        for command, problem in (
            (f"/model pty-absent/{beta}", "Could not switch model: Provider pty-absent is unavailable"),
            ("/models fixture/lab/absent", "Model fixture/lab/absent is unavailable"),
            (f"/model fixture/{alpha} medium", "does not support reasoning effort"),
        ):
            tui.line(command)
            tui.shows(problem)
            shows_selection(tui, beta, "high")
        tui.line("/session")
        tui.shows(f"model fixture/{beta} • reasoning high")
        tui.send("\x1b")
        tui.wait(lambda: "esc/ctrl+c close" not in tui.text(), "session panel closed")
        tui.line(old_prompt)
        tui.shows(f"● {old_reply}")
        tui.ready()

        tui.line("/reasoning default")
        shows_selection(tui, beta)
        tui.line("/new")
        # The retained model/effort is reapplied silently: it updates the
        # composer title without replacing the transient new-session notice.
        # The predecessor's prompt and reply must leave the transcript too.
        tui.shows("New Harness session")
        tui.wait(lambda: old_prompt not in tui.text() and old_reply not in tui.text(),
                 "the new session cleared the previous transcript")
        tui.ready()
        # Do not issue another model switch or an info RPC before the first
        # prompt: the successor must use the retained selection on its own.
        tui.line(new_prompt)
        tui.shows(f"● {new_reply}")
        shows_selection(tui, beta)
        tui.ready()

    successor = tui.resume_hint()
    sessions = persisted_sessions(root, settled=True)
    require(len(sessions) == 2 and successor in sessions,
            f"expected the new session {successor!r} plus its predecessor, got {list(sessions)}")
    (predecessor,) = (session for session in sessions if session != successor)
    old, new = sessions[predecessor], sessions[successor]
    choices = [row["data"] for row in old if row.get("type") == "model/selection"]
    require(choices == [
        {"provider": "fixture", "model": alpha, "reasoningEffort": "high"},
        {"provider": "fixture", "model": beta, "reasoningEffort": "high"},
        {"provider": "fixture", "model": beta},
    ], f"rejected selection persisted or a valid selection was lost: {choices}")
    verify_request(old, old_prompt, old_reply, "high", False)
    verify_request(new, new_prompt, new_reply, "low", True)
    require(profile_files() == before, "session-only selection modified the scratch SDK profile")


def native_command_contracts(gate):
    root = gate.case("x-native-command-contracts")
    with gate.open(root, "native") as tui:
        tui.ready()

        def native(command, outcome):
            tui.line(command)
            echo = f"Harness command · {command.rstrip()}"
            # Compaction and goal status repeat a result. Require it after this
            # command's distinct echo, not merely anywhere in the transcript.
            tui.wait(lambda: outcome in tui.text().partition(echo)[2],
                     f"{command!r} settled as {outcome!r}")
            tui.ready()

        def refused_draft(command, outcome, *, paste=False):
            if paste:
                tui.send(f"\x1b[200~{command}\x1b[201~\r")
            else:
                tui.line(command)
            tui.shows(outcome)
            tui.shows(f"› {command}")
            tui.send("\x03")
            tui.wait(lambda: f"› {command}" not in tui.text(), "refused draft cleared")

        native("/CoMpAcT", "No compactable history yet.")
        native("/计划", "Plan mode on. Use /plan off to leave.")
        native("/PlAn off", "Plan mode off.")

        def permission_direct(command, value):
            tui.line(command)
            tui.wait(lambda: value in tui.screen.display[-1],
                     f"{command!r} effective in Harness's projection")
            tui.ready()
            # Successful permission commands consume only their own draft.
            tui.shows("Type a message")

        permission_direct("/权限 read-only", "read-only")
        refused_draft("/PeRmIsSiOn pty-absent", "Unknown permission preset: pty-absent")
        refused_draft("/permissions read-only extra", "Unknown permission preset: read-only extra")
        tui.line("/permissions")
        tui.shows("Permission presets")
        tui.wait(lambda: any("▌" in line and "read-only" in line.lower() and "✓ current" in line
                             for line in tui.screen.display), "read-only selected as the live preset")
        tui.send("\x1b[B")
        tui.wait(lambda: any("▌" in line and "workspace-write" in line for line in tui.screen.display),
                 "workspace-write focused before applying")
        tui.send("\r")
        tui.wait(lambda: "workspace-write" in tui.screen.display[-1],
                 "ordinary picker choice settled through native Harness")
        tui.ready()
        tui.shows("Type a message")
        # A deliberately submitted paste reaches the same validated path.
        def pasted_native(command, value):
            tui.send(f"\x1b[200~{command}\x1b[201~\r")
            tui.wait(lambda: value in tui.screen.display[-1],
                     f"{command!r} effective in Harness's projection")
            tui.ready()
            tui.shows("Type a message")

        pasted_native("/permissions read-only", "read-only")
        pasted_native("/权限 workspace-write", "workspace-write")
        # Concealed content cannot dispatch a command at all.
        tui.send("\x1b[200~\n\n\n/权限 danger-full-access\x1b[201~\r")
        tui.shows(CONCEALED_REFUSED)
        tui.shows("[Pasted text 1: 4 lines]")
        tui.send("\x03")
        tui.wait(lambda: "[Pasted text 1: 4 lines]" not in tui.text(),
                 "concealed draft cleared")
        # Neither form arms a goal. The typed space bypasses English completion.
        native("/GoAl ", "No goal is currently set.")
        native("/目标", "No goal is currently set.")
        refused_draft("/Compact extra", "Usage: /compact")
        for command in ("/FeEdBaCk pty-text", "/导出 pty-text"):
            refused_draft(command, "not supported through session/query")
        for command in ("/反馈 pty-text", "/ExPoRt pty-text"):
            refused_draft(command, "not supported through session/query", paste=True)
        native("/压缩", "No compactable history yet.")

    session = tui.resume_hint()
    sessions = persisted_sessions(root, settled=True)
    require(set(sessions) == {session}, "expected exactly one native command session")
    events = sessions[session]

    def payloads(kind):
        return [row["data"] for row in events if row["type"] == kind]

    runs, done = payloads("command/run"), payloads("command/done")
    run_ids = [row["commandId"] for row in runs]
    require(len(set(run_ids)) == len(run_ids) and run_ids == [row["commandId"] for row in done],
            f"native executions did not settle once each in order: {runs!r}, {done!r}")
    require(all(row["source"] == {"kind": "user"} for row in runs), "non-user native execution")
    outcomes = [(run["name"], run["args"], result["kind"], result["text"])
                for run, result in zip(runs, done)]
    no_history = "No compactable history yet."
    no_goal = ("No goal is currently set.\n"
               "Usage: /goal [<objective>|clear|edit <objective>|pause|resume]")
    require(outcomes == [
        ("compact", "", "success", no_history),
        ("plan", "", "success", "Plan mode on. Use /plan off to leave."),
        ("plan", " off", "success", "Plan mode off."),
        ("permission", " read-only", "success", "preset read-only"),
        ("permission", " workspace-write", "success", "preset workspace-write"),
        ("permission", " read-only", "success", "preset read-only"),
        ("permission", " workspace-write", "success", "preset workspace-write"),
        ("goal", "", "success", no_goal),
        ("goal", "", "success", no_goal),
        ("compact", "", "success", no_history),
    ], f"unexpected durable native settlements: {outcomes!r}")
    safe_transition = [
        "workspace-write", "read-only", "workspace-write", "read-only", "workspace-write",
    ]
    for kind, expected in (
        ("plan/mode", [{"active": True}, {"active": False}]),
        ("permission/preset", [{"preset": value} for value in safe_transition]),
        ("sandbox/mode", [{"mode": value} for value in safe_transition]),
        ("approval/policy", [{"policy": "ask"}]),
    ):
        actual = payloads(kind)
        require(actual == expected, f"unexpected durable {kind}: {actual!r}")
    unwanted = [row["type"] for row in events
                if row["type"] in {"user/message", "assistant/message", "turn/start"}
                or row["type"].startswith(("request/", "goal/", "compaction/"))]
    require(not unwanted, f"native commands caused unexpected durable work: {unwanted}")


def steering_admission(gate):
    root = gate.case("enqueue")
    work = root / "work"
    tool_started = work / "tool-started"
    release = work / "release-tool"
    (work / "stage.gif").write_bytes(b"GIF89a")  # staging only; never submitted
    command = (
        "touch tool-started; i=0; while [ ! -f release-tool ]; do "
        "i=$((i + 1)); [ \"$i\" -lt 300 ] || exit 3; sleep 0.05; done; "
        "printf 'tool released\\n'"
    )
    arguments = json.dumps({"command": command, "description": "Wait for a scratch marker"})
    tool = {"type": "tool-call", "id": "pty-steer-wait", "name": "bash", "arguments": arguments}
    pause = {"kind": "chunks", "chunks": [
        {"type": "block-start", "index": 0, "blockType": "tool-call"},
        {"type": "tool-call-delta", "index": 0, "id": tool["id"], "name": "bash",
         "argumentsDelta": arguments},
        {"type": "block-end", "index": 0, "block": tool},
        {"type": "finish", "reason": {"kind": "tool-calls"}},
    ]}
    request, steer = "PTY_STEER_BEGIN", "PTY_STEER_EXACT_PAYLOAD"
    with gate.open(root, "steer", override=[pause, reply_entry("PTY_STEER_DONE")]) as tui:
        tui.ready()
        tui.line("/enter steer")
        tui.shows("Enter steers the running turn")
        tui.line(request)
        tui.wait(tool_started.exists, "the tool waiting in the disposable workspace")
        tui.line("/image stage.gif")
        tui.shows("Attached stage.gif")
        # Attachments cannot steer, so Enter offers to queue while one is staged.
        tui.shows("Enter queue")
        tui.send("PTY_MUST_NOT_STEER_ATTACHMENT")
        tui.shows("› PTY_MUST_NOT_STEER_ATTACHMENT")
        tui.send("\x15")  # Ctrl-U removes only the draft line.
        tui.wait(lambda: "PTY_MUST_NOT_STEER_ATTACHMENT" not in tui.text(), "clear the unsent draft")
        tui.line("/detach")
        tui.shows("Removed 1 staged attachment(s)")
        tui.send(steer)
        draft = f"│ › {steer}"
        tui.shows(draft)
        tui.send("\r\r")
        tui.wait(lambda: draft not in tui.text(), "the steer receipt clears the submitted draft")
        require(not release.exists(), "the next model step must still be blocked")
        release.touch()
        tui.shows("● PTY_STEER_DONE")
        tui.ready()
    events = persisted_sessions(root, settled=True)[tui.resume_hint()]
    user_blocks = [row["data"]["content"] for row in events if row.get("type") == "user/message"
                   and row["data"].get("source", {}).get("kind") == "user"]
    require(user_blocks == [[{"type": "text", "text": request}], [{"type": "text", "text": steer}]],
            f"unexpected durable user payloads (steer loss or duplicate): {user_blocks}")
    require(sum(row.get("type") == "turn/start" for row in events) == 1,
            "steer opened a new turn rather than joining the working turn")


def live_permission(gate):
    """Alt+P during a real running turn changes policy for later tools."""
    root = gate.case("live-permission")
    work = root / "work"
    outside_danger = root / "outside-danger.txt"
    outside_readonly = root / "outside-readonly.txt"
    first_started, second_started = work / "first-started", work / "second-started"
    first_release, second_release = work / "first-release", work / "second-release"
    first_done, second_done = work / "first-done", work / "second-done"

    def tool(call_id, command):
        arguments = json.dumps({"command": command, "description": "Pinned live permission probe"})
        return {"kind": "chunks", "chunks": [
            {"type": "block-start", "index": 0, "blockType": "tool-call"},
            {"type": "tool-call-delta", "index": 0, "id": call_id, "name": "bash",
             "argumentsDelta": arguments},
            {"type": "block-end", "index": 0, "block": {
                "type": "tool-call", "id": call_id, "name": "bash", "arguments": arguments}},
            {"type": "finish", "reason": {"kind": "tool-calls"}},
        ]}

    def wait(command):
        return (f"i=0; while [ ! -f {{release}} ]; do i=$((i + 1)); "
                "[ \"$i\" -lt 300 ] || exit 3; sleep 0.05; done; " + command)

    entries = [
        tool("probe-first", f"touch {first_started}; " + wait(f"touch {first_done}")
             .format(release=first_release)),
        tool("probe-danger", f"printf danger > {outside_danger}; cat {outside_danger}"),
        tool("probe-second", f"touch {second_started}; " + wait(f"touch {second_done}")
             .format(release=second_release)),
        tool("probe-readonly", f"printf blocked > {outside_readonly}; cat {outside_readonly}"),
        reply_entry("PINNED_LIVE_SWITCH_DONE"),
    ]
    with gate.open(root, "live-permission", override=entries) as tui:
        tui.ready()
        # Establish the initial authoritative footer, then keep a real turn open.
        tui.line("/permissions")
        tui.shows("Permission presets")
        tui.wait(lambda: any("▌" in line and "workspace-write" in line and "✓ current" in line
                             for line in tui.screen.display), "initial live preset")
        tui.send(ESC)
        tui.wait(lambda: "Permission presets" not in tui.text(), "picker closed")
        tui.send("\x03")
        tui.shows("Type a message")
        tui.line("PINNED_LIVE_SWITCH")
        tui.wait(lambda: first_started.exists(), "first tool executing in the disposable workspace")

        started = time.monotonic()
        tui.send("\x1bp")  # Alt+P: workspace-write -> danger-full-access.
        tui.wait(lambda: "danger-full-access" in tui.screen.display[-1],
                 "danger-full-access effective before the turn ends")
        loosen_ms = (time.monotonic() - started) * 1000
        first_release.touch()
        tui.wait(lambda: first_done.is_file(), "already-running tool finished after the switch")
        tui.wait(lambda: outside_danger.is_file(), "later tool allowed under danger-full-access")
        tui.wait(lambda: second_started.exists(), "second tool executing under danger-full-access")

        started = time.monotonic()
        tui.send("\x1bp")  # Alt+P: danger-full-access -> read-only (wrap).
        tui.wait(lambda: "read-only" in tui.screen.display[-1],
                 "read-only effective before the turn ends")
        tighten_ms = (time.monotonic() - started) * 1000
        second_release.touch()
        tui.wait(lambda: second_done.is_file(), "second running tool finished after the switch")
        tui.shows("● PINNED_LIVE_SWITCH_DONE")
        tui.ready()
        require(not outside_readonly.exists(),
                "a later tool wrote outside the workspace under read-only")
        print(f"PASS live permission: loosen {loosen_ms:.1f} ms, tighten {tighten_ms:.1f} ms "
              "from key to authoritative footer")

    session = tui.resume_hint()
    sessions = persisted_sessions(root, settled=True)
    require(set(sessions) == {session}, "live switching created an extra session")
    events = sessions[session]
    presets = [row["data"]["preset"] for row in events if row.get("type") == "permission/preset"]
    require(presets == ["workspace-write", "danger-full-access", "read-only"],
            f"unexpected durable permission transitions: {presets}")
    modes = [row["data"]["mode"] for row in events if row.get("type") == "sandbox/mode"]
    require(modes == ["workspace-write", "danger-full-access", "read-only"],
            f"unexpected durable sandbox transitions: {modes}")
    prompts = [block["text"] for row in events if row.get("type") == "user/message"
               and row["data"].get("source", {}).get("kind") == "user"
               for block in row["data"]["content"] if block["type"] == "text"]
    require(prompts == ["PINNED_LIVE_SWITCH"], f"unexpected durable prompts: {prompts}")
    require(sum(row.get("type") == "turn/start" for row in events) == 1,
            "live switching interrupted or restarted the turn")
    require(not any(row.get("type") == "approval/asked" for row in events),
            "live switching introduced an approval request")
    require(assistant_text(events) == ["PINNED_LIVE_SWITCH_DONE"],
            f"unexpected assistant replies: {assistant_text(events)}")


def plan_toggle(gate):
    """Alt+G enters and leaves plan mode without consuming a typed draft."""
    root = gate.case("plan-toggle")
    with gate.open(root, "plan") as tui:
        tui.ready()
        require(b"\x1b[>15u" in tui.raw, "keyboard event types were not requested")
        tui.send("keep this draft")
        tui.shows("› keep this draft")

        tui.send("\x1bg")  # Legacy Alt+G: enter plan mode.
        tui.shows("Plan mode on. Use /plan off to leave.")
        tui.wait(lambda: "╭ Plan ─" in tui.text(),
                 "authoritative plan label on the composer")
        tui.shows("› keep this draft")

        # A toggle is ignored until Harness has accepted the last one.
        tui.ready()
        # Kitty repeats, releases and shift+alt must not toggle again.
        tui.send("\x1b[103;3:2u\x1b[103;3:3u\x1b[103;4u")
        tui.pump(0.2)
        assert "╭ Plan ─" in tui.text(), tui.text()

        tui.send("\x1b[103;6u")  # Kitty Ctrl+Shift+G: leave plan mode.
        tui.shows("Plan mode off.")
        tui.wait(lambda: "╭ Plan ─" not in tui.text(),
                 "plan label cleared from the composer")
        tui.shows("› keep this draft")

        tui.ready()
        tui.send("\x1b[103;3u")  # Kitty Alt+G: enter again.
        tui.shows("Plan mode on. Use /plan off to leave.")
        tui.wait(lambda: "╭ Plan ─" in tui.text(),
                 "plan label restored on the composer")
        tui.ready()
        tui.send("\x1bg")  # Legacy Alt+G: leave again.
        tui.shows("Plan mode off.")
        tui.wait(lambda: "╭ Plan ─" not in tui.text(),
                 "plan label cleared again from the composer")
        tui.shows("› keep this draft")
        tui.ready()

    sessions = persisted_sessions(root, settled=True)
    require(len(sessions) == 1, f"expected one plan-mode session, got {list(sessions)}")
    (events,) = sessions.values()
    modes = [row["data"]["active"] for row in events if row.get("type") == "plan/mode"]
    require(modes == [True, False, True, False],
            f"unexpected durable plan transitions: {modes}")
    runs = [(row["data"]["name"], row["data"]["args"]) for row in events
            if row.get("type") == "command/run"]
    require(runs == [("plan", ""), ("plan", " off"), ("plan", ""), ("plan", " off")],
            f"unexpected native plan executions: {runs}")

    # The frontend must see every authoritative plan/mode event before the
    # command receipt that closes its admission; otherwise a second toggle
    # could act on stale state. Harness appends run, mode, done in this order.
    run_rows = [(index, row["data"]) for index, row in enumerate(events)
                if row.get("type") == "command/run"]
    mode_rows = [(index, row["data"]["active"]) for index, row in enumerate(events)
                 if row.get("type") == "plan/mode"]
    done_at = {row["data"]["commandId"]: index for index, row in enumerate(events)
               if row.get("type") == "command/done"}
    require(len(run_rows) == len(mode_rows) == 4, (run_rows, mode_rows))
    for (run_at, run), (mode_at, _) in zip(run_rows, mode_rows):
        done_at_id = done_at.get(run["commandId"])
        require(done_at_id is not None and run_at < mode_at < done_at_id,
                f"pinned plan event order changed: run {run_at}, mode {mode_at}, "
                f"done {done_at_id}")

    unwanted = [row["type"] for row in events
                if row["type"] in {"user/message", "assistant/message", "turn/start"}]
    require(not unwanted, f"the plan shortcut caused unexpected durable work: {unwanted}")


def durable_file_staging(gate):
    root = gate.case("file-staging")
    work = root / "work"
    sub = work / "sub"
    sub.mkdir()
    leaf = "é notes.bin"
    # Binary data spanning multiple 256 KiB bridge read windows, plus a short tail.
    payload = bytes(range(256)) * 2100 + b"\x00\xffend"
    (work / leaf).write_bytes(b"wrong cwd")
    source = sub / leaf
    source.write_bytes(payload)
    prompt = "PTY_ATTACH_DURABLE_PAYLOAD"
    with gate.open(root, "attach", override=[reply_entry("PTY_ATTACH_DONE")]) as tui:
        tui.ready()
        tui.line("/cd sub")
        tui.shows("Working directory:")
        tui.line(f"/attach {leaf}")
        tui.shows(f"Attached {leaf}")
        tui.line("/attach missing.bin")
        tui.shows("missing.bin: no such file")
        # Submission must use the stored reference, not reread the input path.
        source.write_bytes(b"changed after staging")
        tui.line(prompt)
        tui.shows("● PTY_ATTACH_DONE")
        tui.ready()
    events = persisted_sessions(root, settled=True)[tui.resume_hint()]
    messages = [row["data"]["content"] for row in events if row.get("type") == "user/message"
                and row["data"].get("source", {}).get("kind") == "user"]
    digest = hashlib.sha256(payload).hexdigest()
    require(messages == [[{"type": "text", "text": prompt}, {"type": "file", "attachment": {
        "attachmentId": f"sha256:{digest}", "name": leaf, "bytes": len(payload),
    }}]], f"expected one prompt with the durable reference: {messages}")
    # Inspect only this pinned runtime's isolated store; this layout is not a Rust API.
    stored = root / "dsh/attachments/v1/files" / digest[:2] / digest / leaf
    require(stored.read_bytes() == payload, "stored attachment differs from source bytes at staging")


def inline_image_admission(gate):
    root = gate.case("inline-image")
    image = gate.extract("snapshots/sdk/minimal-image-compaction/workspace/red.png", "pinned-red.png").read_bytes()
    source = root / "work" / "é preview.png"
    source.write_bytes(image)
    (root / "work" / "invalid.png").write_text("not image content")
    with gate.open(root, "image", override=[reply_entry("PTY_IMAGE_DONE")], accepts_images=True) as tui:
        tui.ready()
        tui.line(f"/image {source.name}")
        tui.shows(f"Attached {source.name}")
        tui.line("/image invalid.png")
        tui.shows("not a PNG, JPEG, WebP or GIF image")
        source.write_bytes(b"changed after staging")
        tui.send("\r")  # The staged image is the whole prompt.
        tui.shows("● PTY_IMAGE_DONE")
        tui.ready()
    journal = persisted_sessions(root, settled=True)[tui.resume_hint()]
    user = [row["data"]["content"] for row in journal if row.get("type") == "user/message"
            and row["data"].get("source", {}).get("kind") == "user"]
    digest = hashlib.sha256(image).hexdigest()
    require(user == [[{"type": "image", "attachment": {
        "attachmentId": f"sha256:{digest}", "mediaType": "image/png", "width": 1, "height": 1,
        "bytes": len(image), "name": source.name,
    }}]], f"expected a single lossless image-only prompt, got {user}")
    stored = [p for p in (root / "dsh/attachments").rglob("*") if p.is_file() and p.read_bytes() == image]
    require(len(stored) == 1, "expected exactly one durable object matching the staged image")


CONTEXT_PICKER_HINT = "enter choose · esc close · type to filter"
CONTEXT_DASHBOARD_HINT = "╰ esc close"


def open_context_dashboard(tui):
    """/context opens the Toggle meter / Dashboard picker; choose Dashboard."""
    tui.line("/context")
    tui.shows(CONTEXT_PICKER_HINT)
    tui.shows("▌ Toggle meter")
    tui.send(DOWN)
    tui.shows("▌ Dashboard")
    tui.send("\r")
    tui.wait(lambda: CONTEXT_PICKER_HINT not in tui.text() and CONTEXT_DASHBOARD_HINT in tui.text(),
             "the Context dashboard replaces the picker")


def context_dashboard_text(tui):
    """The open dashboard's body with its word wrap undone (the box is narrower
    than the transcript, so a long estimate wraps), or None when no complete
    `╭ Context` … CONTEXT_DASHBOARD_HINT box is on screen."""
    rows, inside = [], False
    for line in tui.screen.display:
        if "╭ Context " in line:
            inside = True
        elif inside and CONTEXT_DASHBOARD_HINT in line:
            return " ".join(" ".join(rows).split())
        elif inside and line.count("│") >= 2:
            rows.append(line[line.index("│") + 1:line.rindex("│")])
    return None


def dashboard_shows(tui, text):
    """Wait for `text` in the dashboard body. The dashboard may still be drawing
    on early polls, so a miss keeps polling; on timeout the failure says whether
    the box was never found or was found without `text` (the screen follows)."""
    last = [None]

    def body_has_text():
        last[0] = context_dashboard_text(tui)
        return last[0] is not None and text in last[0]

    try:
        tui.wait(body_has_text, f"Context dashboard {text!r}")
    except AssertionError as error:
        if last[0] is None:
            state = "the Context dashboard box was never found"
        else:
            state = f"the Context dashboard box was found without it; unwrapped body: {last[0]!r}"
        raise AssertionError(f"Context dashboard {text!r}: {state}\n{error}") from None


def close_context_dashboard(tui):
    tui.send(ESC)
    tui.wait(lambda: CONTEXT_DASHBOARD_HINT not in tui.text(), "the Context dashboard closes")


def context_usage(gate):
    root = gate.case("usage")
    with gate.open(root, "usage", override=[reply_entry("PTY_CONTEXT_REPLY")]) as tui:
        tui.ready()
        open_context_dashboard(tui)
        dashboard_shows(tui, "Estimate unavailable (no measured prompt)")
        close_context_dashboard(tui)
        tui.line("PTY_CONTEXT_SEED")
        tui.shows("● PTY_CONTEXT_REPLY")
        tui.ready()
        open_context_dashboard(tui)
        dashboard_shows(tui, "recent request capacity")
        dashboard_shows(tui, "Last measured prompt 10 tokens")
        dashboard_shows(tui, "Approximate composition")
        close_context_dashboard(tui)
        tui.line("/usage")
        tui.shows("input 10 (uncached 10")
        tui.shows("output 2")
        tui.shows("total 12")
        tui.send("\x1b")
        tui.wait(lambda: "esc/ctrl+c close" not in tui.text(), "usage panel closed")
    events = persisted_sessions(root, settled=True)[tui.resume_hint()]
    require(assistant_text(events) == ["PTY_CONTEXT_REPLY"], "unexpected durable model output")
    require(sum(row.get("type") == "turn/start" for row in events) == 1,
            "read-only inspection unexpectedly sent a model prompt")


def y_todos(gate):
    root = gate.case("y-todos")
    created = [{"content": "Todo collect materials", "status": "in_progress"},
               {"content": "Todo arrange materials", "status": "pending"}]
    replacement = [{"content": "Todo verify assembly", "status": "completed"}]

    def write_todos(index, todos):
        arguments = json.dumps({"todos": todos})
        tool = {"type": "tool-call", "id": f"pty-todo-{index}", "name": "todo_write",
                "arguments": arguments}
        return {"kind": "chunks", "chunks": [
            {"type": "block-start", "index": 0, "blockType": "tool-call"},
            {"type": "tool-call-delta", "index": 0, "id": tool["id"], "name": tool["name"],
             "argumentsDelta": arguments},
            {"type": "block-end", "index": 0, "block": tool},
            {"type": "usage", "usage": {"inputTokens": 10, "outputTokens": 5}},
            {"type": "finish", "reason": {"kind": "tool-calls"}},
        ]}

    turns = [("CREATE", [created], ["▸ Todo collect materials", "○ Todo arrange materials"]),
             ("REPLACE", [created, replacement], ["✓ Todo verify assembly"]),
             ("RESET", [], ["Harness todo list is empty."]),
             ("CLEAR", [created, []], ["Harness todo list is empty."])]
    override, snapshots = [], []
    for action, writes, _ in turns:
        for todos in writes:
            override.append(write_todos(len(snapshots), todos))
            snapshots.append(todos)
        override.append(reply_entry(f"PTY_TODOS_{action}_DONE"))

    with gate.open(root, "todos", override=override) as tui:
        tui.ready()
        tui.line("/todos")
        tui.shows("Harness todo list is empty.")
        tui.send("\x1b")
        tui.wait(lambda: "esc/ctrl+c close" not in tui.text(), "todo panel closed")
        for action, _, expected in turns:
            reply = f"● PTY_TODOS_{action}_DONE"
            tui.line(f"PTY_TODOS_{action}")
            tui.shows(reply)
            tui.ready()
            # Remove live todo cells so only the explicit inspection can show the list.
            tui.line("/clear")
            tui.wait(lambda: reply not in tui.text(), "live transcript cleared")
            tui.line("/todos")
            for text in expected:
                tui.shows(text)
            require(all(item["content"] not in tui.text() for item in created) == (action != "CREATE"),
                    f"unexpected previous todo snapshot after {action}\n{tui.text()}")
            require((replacement[0]["content"] in tui.text()) == (action == "REPLACE"),
                    f"unexpected replacement todo snapshot after {action}\n{tui.text()}")
            tui.send("\x1b")
            tui.wait(lambda: "esc/ctrl+c close" not in tui.text(), "todo panel closed")

    sessions = persisted_sessions(root, settled=True)
    require(set(sessions) == {tui.resume_hint()}, "todo inspection should keep one persisted session")
    events = sessions[tui.resume_hint()]
    prompts = [block["text"] for row in events if row.get("type") == "user/message"
               and row["data"].get("source", {}).get("kind") == "user"
               for block in row["data"]["content"] if block["type"] == "text"]
    require(prompts == [f"PTY_TODOS_{action}" for action, _, _ in turns],
            f"unexpected durable prompts: {prompts}")
    require(sum(row.get("type") == "turn/start" for row in events) == len(turns),
            "todo inspection unexpectedly started a turn")
    actual = [row["data"]["todos"] for row in events if row.get("type") == "todo/write"]
    require(actual == snapshots, f"unexpected durable todo snapshots: {actual}")


def cwd_transition(gate):
    root = gate.case("cwd")
    work = root / "work"
    first = work / "雪 day"
    live = first / "nested space"
    live.mkdir(parents=True)
    (live / "not a directory").write_text("test file\n")

    def pwd_entry(marker):
        arguments = json.dumps({"command": f"pwd -P > {marker}",
                                "description": "Record the tool's working directory"})
        tool = {"type": "tool-call", "id": marker, "name": "bash", "arguments": arguments}
        return {"kind": "chunks", "chunks": [
            {"type": "block-start", "index": 0, "blockType": "tool-call"},
            {"type": "tool-call-delta", "index": 0, "id": marker, "name": tool["name"],
             "argumentsDelta": arguments},
            {"type": "block-end", "index": 0, "block": tool},
            {"type": "finish", "reason": {"kind": "tool-calls"}},
        ]}

    markers = ("before-invalid.txt", "after-invalid.txt")
    replies = ("PTY_FIRST_CWD_COMPLETE", "PTY_SECOND_CWD_COMPLETE")
    override = [entry for marker, reply in zip(markers, replies)
                for entry in (pwd_entry(marker), reply_entry(reply))]
    with gate.open(root, "cwd", override=override) as tui:
        tui.ready()
        tui.line(f"/cd {first.name}")
        tui.shows(f"Working directory: {first}")
        tui.line(f"/cd {live.name}")
        tui.shows(f"Working directory: {live}")
        tui.line("PTY_PROBE_CHANGED_CWD")
        tui.shows(f"● {replies[0]}")
        tui.ready()
        for invalid in ("absent path", "not a directory"):
            tui.line(f"/cd {invalid}")
            tui.shows(f'Could not change directory: working-directory: directory does not exist: "{invalid}"')
        tui.line("PTY_PROBE_CWD_AFTER_REJECTIONS")
        tui.shows(f"● {replies[1]}")
        tui.ready()
        for marker in markers:
            require((live / marker).is_file(), f"{marker} was not written in {live}")
            require((live / marker).read_text() == str(live) + "\n", f"wrong tool cwd in {marker}")
    rows = persisted_sessions(root, settled=True)[tui.resume_hint()]
    # Harness 0.3 records Host directory moves as `workspace-root/change`.
    changes = [row["data"]["cwd"] for row in rows if row.get("type") == "workspace-root/change"]
    require(changes == [str(first), str(live)], f"unexpected committed directory changes: {changes}")


def skills_scope(gate):
    root = gate.case("project-skills")
    first = root / "work"
    second = first / "second 雪 project"
    second.mkdir()
    for project, name in ((first, "pty-first-skill"), (second, "pty-second-skill")):
        (project / ".git").mkdir()  # Separate cwd-based project roots.
        skill = project / ".agents" / "skills" / name
        skill.mkdir(parents=True)
        (skill / "SKILL.md").write_text(
            f"---\nname: {name}\ndescription: Disposable fixture for {name}\n---\n\nOnly answer with the replay fixture.\n"
        )
    with gate.open(root, "skills") as tui:
        tui.ready()
        tui.line("/skills")
        tui.shows("/pty-first-skill")
        require("/pty-second-skill" not in tui.text(), "skill from a different cwd leaked into catalog")
        tui.send("\x1b")
        tui.wait(lambda: "/pty-first-skill" not in tui.text(), "first skill picker closed")
        tui.line("/cd second 雪 project")
        tui.shows("Working directory:")
        tui.line("/skills")
        tui.shows("/pty-second-skill")
        require("/pty-first-skill" not in tui.text(), "catalog reused the earlier project scope")
        tui.send("\x1b")
        tui.wait(lambda: "/pty-second-skill" not in tui.text(), "second skill picker closed")
        tui.line("/pty-second-skill keep this argument")
        tui.shows("● SDK snapshot OK")
        tui.ready()
    journal = persisted_sessions(root, settled=True)[tui.resume_hint()]
    require_event(journal, "user/message", source={"kind": "skill-invocation", "name": "pty-second-skill", "form": "instructions"})
    require(sum(row.get("type") == "turn/start" for row in journal) == 1,
            "skill listing sent a model prompt")


def snapshot_tree(root):
    """Capture files under a scratch state directory for local-mutation checks."""
    return {path.relative_to(root): path.read_bytes() for path in root.rglob("*") if path.is_file()}


def session_state(gate):
    root = gate.case("q-session-state")
    image = root / "work" / "staged.gif"
    image.write_bytes(b"GIF89a")
    first_prompt, next_prompt = "PTY_SESSION_STATE_SEED", "PTY_SESSION_STATE_AFTER_CLEAR"

    next_reply = "PTY_SESSION_STATE_CLEAR_REPLY"
    with gate.open(root, "session-state", override=[reply_entry("SDK snapshot OK"),
                                                    reply_entry(next_reply)]) as tui:
        tui.ready()
        tui.line(first_prompt)
        tui.shows("● SDK snapshot OK")
        tui.ready()
        sessions = persisted_sessions(root)
        require(len(sessions) == 1, f"expected one seeded session, got {list(sessions)}")
        (session,) = sessions
        tui.line("/image staged.gif")
        tui.shows("Attached staged.gif")

        # /status renders the already-live route and cwd. Compare the isolated
        # Harness state around it; this does not assert absence of read-only IO.
        before_status = snapshot_tree(root / "dsh")
        tui.line("/status")
        expected_status = f"model fixture/fixture · directory {root / 'work'} · session {session}"
        tui.wait(lambda: expected_status in " ".join(tui.text().split()),
                 "exact live route, cwd, and session in /status")
        require(snapshot_tree(root / "dsh") == before_status,
                "/status unexpectedly changed local Harness storage")

        before_clear = snapshot_tree(root / "dsh")
        tui.line("/clear")
        tui.shows("Screen cleared · Harness keeps the session")
        tui.shows("staged.gif")
        require(first_prompt not in tui.text(), "/clear left the old prompt visible")
        require(snapshot_tree(root / "dsh") == before_clear,
                "/clear unexpectedly changed local Harness storage")
        tui.line("/detach")
        tui.shows("Removed 1 staged attachment(s)")
        tui.line(next_prompt)
        tui.shows(f"● {next_reply}")
        tui.ready()
        require(set(persisted_sessions(root)) == {session}, "/clear changed the live session id")

    sessions = persisted_sessions(root, settled=True)
    require(set(sessions) == {session}, f"/clear created or selected another session: {list(sessions)}")
    prompts = [block["text"] for row in sessions[session] if row.get("type") == "user/message"
               and row["data"].get("source", {}).get("kind") == "user"
               for block in row["data"]["content"] if block["type"] == "text"]
    require(prompts == [first_prompt, next_prompt], f"/clear lost or added durable prompts: {prompts}")
    require(assistant_text(sessions[session]) == ["SDK snapshot OK", next_reply],
            "expected both replies to persist in the same session")

    # Check the in-memory queue separately while a turn is running. Clear is
    # a local transcript action here; SIGTERM then tears down the owned child
    # without claiming that queued work is durable or will be scheduled later.
    ready = root / "model-hanging"
    queued_prompt = "PTY_SESSION_STATE_QUEUED"
    with gate.open(root, "queued", resume=session,
                   override=[{"kind": "hang", "readyFile": str(ready)}],
                   exit_signal=signal.SIGTERM) as busy:
        busy.shows("History restored from Harness")
        busy.ready()
        busy.line("PTY_SESSION_STATE_HANG")
        busy.wait(ready.exists, "provider suspended before queue check")
        busy.shows("partial")
        busy.line("/enter queue")
        busy.shows("Enter queues a follow-up turn")
        busy.line(queued_prompt)
        busy.shows(f"queued  {queued_prompt}")
        busy.line("/clear")
        busy.shows("Screen cleared · Harness keeps the session")
        busy.shows(f"queued  {queued_prompt}")

    require(set(persisted_sessions(root, settled=True)) == {session},
            "queued-state teardown changed the live session id")


def measure_command(tui, command, complete, progress=None):
    # Time the Enter dispatch, not typing the command or launching the processes.
    tui.send(command)
    tui.shows(f"› {command}")
    start = time.perf_counter_ns()
    first = None
    saw_progress = False
    tui.send("\r")

    def observe():
        nonlocal first, saw_progress
        screen = tui.text()
        done = complete in screen
        loading = progress is not None and progress in screen
        if loading or done:
            first = first if first is not None else time.perf_counter_ns()
        saw_progress |= loading and not done
        return done

    tui.wait(observe, repr(complete))
    end = time.perf_counter_ns()
    return (first - start) / 1e6, (end - start) / 1e6, saw_progress


def command_timings(gate, samples):
    root = gate.case("latency")
    measurements = {"local /help": [], "seeded bridge /older": [], "pinned SDK /cd": []}
    seed = "PTY_COMMAND_TIMING_SEED"
    with gate.open(root, "latency") as tui:
        tui.ready()
        tui.line(seed)
        tui.shows("● SDK snapshot OK")
        tui.ready()
        # Five warm-up repetitions per command; sample all commands in the same session.
        for index in range(samples + 5):
            dirname = f"stage {index:02}"
            directory = root / "work" / dirname
            directory.mkdir()
            cd = dirname if index == 0 else f"../{dirname}"
            results = [measure_command(tui, "/help", "send prompt")]
            tui.send("\x1b")
            tui.wait(lambda: "send prompt" not in tui.text(), "help closed")
            results.append(measure_command(tui, "/older", f"│ › {seed}", "Loading from Harness"))
            tui.send("\x1b")
            tui.wait(lambda: "Saved transcript · /older" not in tui.text(), "history closed")
            results.append(measure_command(tui, f"/cd {cd}", f"Working directory: {directory}"))
            if index >= 5:
                for bucket, result in zip(measurements.values(), results):
                    bucket.append(result)
    for command, observations in measurements.items():
        def stats(column):
            values = sorted(row[column] for row in observations)
            median = f"median {statistics.median(values):.2f} ms"
            if len(values) < 20:
                return median
            return f"{median}, p95 {values[math.ceil(len(values) * .95) - 1]:.2f} ms"

        print(f"{command}: n={samples}; first {stats(0)}; complete {stats(1)}; "
              f"separate progress frame {sum(row[2] for row in observations)}/{samples}", flush=True)


def work_dashboard(gate):
    """A real owned job exercises the live dashboard, its output and a human stop."""
    root = gate.case("work")
    plugin = Path(__file__).with_name("work-fixture.mjs").resolve()
    extra = [{"id": "work-fixture", "name": str(plugin)}]
    with gate.open(root, "work", extra=extra) as tui:
        tui.ready()
        tui.line("Reply with exactly: SDK snapshot OK")
        tui.shows("● SDK snapshot OK")
        tui.ready()
        # The fixture job is registered as soon as Harness publishes the root
        # Agent, so the footer's cheap summary observes it before /work opens.
        tui.wait(lambda: "1 job" in tui.text(), "footer work summary")
        tui.line("/work")
        tui.shows("Running")
        tui.shows("cargo test --work-fixture")
        tui.shows("Output")
        tui.wait(lambda: "fixture step" in tui.text(), "streamed job output")
        tui.send("x")
        tui.shows("Press x again to stop")
        tui.shows("x confirm stop")
        # Legacy terminals may report autorepeat as Press; the UI requires a
        # deliberate quiet gap before the confirming key.
        time.sleep(1.05)
        tui.send("x")
        tui.shows("Stop requested")
        tui.wait(lambda: "Finished" in tui.text() and "Running" not in tui.text(),
                 "stopped job moves to what finished")
        tui.send("\x1b")
        tui.ready()
        # Work is transient: reopening observes a fresh snapshot, and Ctrl-C
        # closes it rather than interrupting any parent activity.
        tui.line("/work")
        tui.shows("Finished")
        tui.send("\x03")
        tui.ready()


def custom_provider(gate):
    """Create, discover, save, select, stream, fence, reselect and remove a
    custom provider through the editor against a loopback endpoint."""
    root = gate.case("custom")
    key = "sk-synthetic-pty-gateway"
    mock = subprocess.Popen(["node", str(Path(__file__).with_name("mock-llm-endpoint.mjs"))],
                            env={"PATH": os.environ["PATH"], "MOCK_LLM_KEY": key},
                            stdout=subprocess.PIPE, text=True)
    try:
        url = mock.stdout.readline().strip()
        require(url.startswith("http://127.0.0.1:"), f"mock endpoint did not start: {url!r}")
        profile = root / "dsh/profiles/sdk/cordis.patch.yml"
        credentials = root / "dsh/.credentials.yaml"
        with gate.open(root, "custom") as tui:
            tui.ready()
            tui.line("/providers")
            tui.shows("+ Add custom provider")
            tui.send("\r")
            tui.shows("Add custom provider")
            tui.shows("Provider ID")
            tui.send("pty-gw\t" + "PTY Gateway\t")
            tui.send(f"\x1b[200~{url}/v1\x1b[201~\t")
            tui.send("\t")  # protocol: the schema's first choice
            tui.send("\x1b[C")  # API key: type one
            tui.shows("Backspace to cancel")
            tui.send(key)
            tui.shows("•" * len(key))
            require(key not in tui.text(), "a typed key reached the screen")
            tui.send("\t")  # + Add model
            tui.shows("▌ + Add model")
            tui.send("\t")  # Fetch available models
            tui.shows("▌ Fetch available models")
            tui.send("\r")
            tui.shows("Available models · 0/2 selected")
            tui.send(ESC)  # esc discards the pending discovery
            tui.shows("tab next · enter select · ctrl+s save")
            tui.send("\r")  # fetch again; the editor still focuses Fetch
            tui.shows("Available models · 0/2 selected")
            tui.send("\x04")  # ctrl+d selects every fetched model
            tui.shows("2/2 selected")
            tui.send("\x04")  # ctrl+d clears them again
            tui.shows("0/2 selected")
            tui.send("\r")  # enter toggles only the highlighted model
            tui.shows("1/2 selected")
            tui.send("beta")  # filter
            tui.shows("⌕ beta")
            tui.send("\x04")  # ctrl+d selects the one matching model
            tui.shows("2/2 selected")
            tui.send("\x7f" * 4)  # clear the filter
            tui.send("\x13")  # ctrl+s confirms into the draft
            tui.shows("2 added · 0 removed")
            require(not profile.exists() or "pty-gw" not in profile.read_text(),
                    "discovery or adoption wrote settings")
            tui.send("\x13")  # ctrl+s saves through Harness
            tui.shows("pty-gw (PTY Gateway)")
            document = profile.read_text()
            require("pty-gw" in document and "PTY_GW_API_KEY" in document and key not in document,
                    f"unexpected profile document:\n{document}")
            require("PTY_GW_API_KEY" in credentials.read_text(), "key not stored by Harness")
            tui.send("\x1b")
            tui.shows("pty-gw: custom provider added")
            # The session model is unchanged until chosen with /model.
            tui.wait(lambda: any(" fixture/fixture " in line for line in tui.screen.display),
                     "composer still on the launch route")
            switch_model(tui, "pty-gw/mock/alpha", "custom route selected")
            tui.line("MOCK_TOOL please")
            tui.shows("● MOCK_REPLY mock/alpha")
            tui.ready()

            # Remove the selected model: prompts wait for an explicit choice.
            tui.line("/providers")
            tui.shows("pty-gw (PTY Gateway)")
            tui.send("pty-gw")
            tui.send("\r")
            tui.shows("Edit provider")
            tui.send("\r")
            tui.shows("Edit provider · pty-gw")
            # The title renders while the route is still loading; navigate only
            # once Harness's route is loaded and the editor focuses its first row.
            tui.shows("▌ Display name")
            tui.send("\x1b[B" * 4)  # Name, URL, Protocol, Key, then the first model
            tui.shows("▌ mock/alpha")
            tui.send("\r")
            tui.shows("Edit model · mock/alpha")
            tui.send("\t" * 5)  # ID, name, context, output, input -> Reasoning
            tui.shows("enter choose · map level[=wire]")
            tui.send("\r")
            tui.shows("provider default")  # the reasoning selector is open
            tui.send(ESC)  # cancelling the selector leaves reasoning inherited
            tui.shows("enter choose · map level[=wire]")
            tui.send("\t")  # Reasoning -> Remove model
            tui.shows("Remove model")
            tui.send("\r")  # draft-only removal
            tui.shows("Model removed · save to keep")
            tui.send("\x13")
            tui.shows("pty-gw (PTY Gateway)")  # the acknowledged save returns to /providers
            tui.send("\x1b")
            tui.shows("pty-gw/mock/alpha is no longer configured")
            tui.line("PTY_FENCED_PROMPT")
            tui.shows("was removed · choose a model with /model")
            tui.shows("› PTY_FENCED_PROMPT")
            tui.send("\x03")
            switch_model(tui, "pty-gw/mock/beta", "explicit reselection")
            tui.line("PTY_AFTER_RESELECT")
            tui.shows("● MOCK_REPLY mock/beta")
            tui.ready()

            # Remove the provider; its credential stays.
            switch_model(tui, "fixture/fixture", "back on the launch route")
            tui.line("/providers")
            tui.shows("pty-gw (PTY Gateway)")
            tui.send("pty-gw\r\r")
            tui.shows("Remove provider…")
            tui.send("\x1b[A" * 3 + "\r")  # Save, Cancel, then Remove provider
            tui.shows("Remove pty-gw from this profile?")
            tui.send("\x1b[C\r")
            tui.wait(lambda: "pty-gw (PTY Gateway)" not in tui.text() and "Providers" in tui.text(),
                     "the removed route leaves /providers")
            tui.send("\x1b")
            tui.shows("pty-gw: provider removed · key PTY_GW_API_KEY kept")
        require("pty-gw" not in profile.read_text(), "route still configured after removal")
        require("PTY_GW_API_KEY" in credentials.read_text(), "removal deleted the credential")
        session = tui.resume_hint()
        events = persisted_sessions(root, settled=True)[session]
        configs = [(row["data"]["header"]["config"]["provider"], row["data"]["header"]["config"]["model"])
                   for row in events if row.get("type") == "request/header"]
        require(("pty-gw", "mock/alpha") in configs and ("pty-gw", "mock/beta") in configs,
                f"custom routes did not serve the turns: {configs}")
        require_event(events, "todo/write")
        require("PTY_FENCED_PROMPT" not in json.dumps(events), "a fenced prompt reached Harness")
        log = b"".join(path.read_bytes() for path in root.rglob("*.log"))
        require(key.encode() not in log, "the key appeared in a log")
    finally:
        mock.terminate()
        mock.wait(timeout=5)


def early_local(gate):
    """Local presentation commands, typing and paste work before Ready;
    Harness actions stay fenced, Ready keeps the draft, and Enter then submits."""
    root = gate.case("early")
    typed = "PTY_EARLY_DRAFT"
    pasted = "PTY_EARLY_PASTE"
    with gate.open(root, "early", override=[reply_entry("PTY_EARLY_REPLY")]) as tui:
        tui.shows("Connecting to Harness")
        tui.line("/theme")
        tui.shows("Theme")
        tui.send("\x1b")
        tui.wait(lambda: "Theme" not in tui.text(), "theme picker closed")
        tui.line("/thinking full")
        tui.shows("Thinking: full")
        tui.send(typed)
        tui.shows(typed)
        tui.send(f"\x1b[200~{pasted}\x1b[201~")
        tui.shows(pasted)
        tui.send("\r")
        tui.shows("Still connecting to Harness")
        require(typed in tui.text() and pasted in tui.text(),
                f"blocked submit lost the early draft\n{tui.text()}")
        tui.ready()
        require(typed in tui.text() and pasted in tui.text(),
                f"Ready dropped the pending draft or auto-submitted it\n{tui.text()}")
        tui.send("\r")
        tui.shows("● PTY_EARLY_REPLY")
        tui.ready()
    events = persisted_sessions(root, settled=True)[tui.resume_hint()]
    users = [row for row in events if row.get("type") == "user/message"]
    require(users and typed in json.dumps(users) and pasted in json.dumps(users),
            "the recovered draft did not persist in the one submitted prompt")
    require(assistant_text(events) == ["PTY_EARLY_REPLY"],
            f"expected one settled reply, got {assistant_text(events)}")


def completion(gate):
    """`/` and `@` completion and taking queued prompts back, on real services."""
    root = gate.case("completion")
    work = root / "work"
    skill = work / ".dsh/skills/pty-fresh/SKILL.md"
    skill.parent.mkdir(parents=True)
    skill.write_text("---\nname: pty-fresh\ndescription: Listed before the first prompt\n---\nbody\n")
    (work / "src").mkdir()
    (work / "src/alpha notes.txt").write_text("x")
    with gate.open(root, "fresh") as tui:
        tui.ready()
        tui.send("/pty-fr")
        tui.shows("Listed before the first prompt")
    require(not persisted_sessions(root), "opening the slash menu created a session")

    ready = root / "model-hanging"
    with gate.open(root, "files", override=[{"kind": "hang", "readyFile": str(ready)}],
                   exit_signal=signal.SIGTERM) as tui:
        tui.ready()
        tui.send("read @alph")
        tui.shows("src/alpha notes.txt")
        tui.send("\t")
        tui.shows('› read @"src/alpha notes.txt"')
        tui.send("\r")
        tui.wait(ready.exists, "provider suspended")
        tui.line("/enter queue")
        tui.shows("Enter queues a follow-up turn")
        for prompt in ("PTY_QUEUED_ONE", "PTY_QUEUED_TWO"):
            tui.line(prompt)
            tui.shows(f"queued  {prompt}")
        tui.send("typed\x1b[A")
        tui.shows("Editing 2 queued prompts")
        tui.shows("› PTY_QUEUED_ONE")
        tui.wait(lambda: "queued  PTY" not in tui.text(), "the queue rows leave with their prompts")
        rows = [line.strip("│ ›") for line in tui.text().splitlines() if line.startswith("│")]
        require(rows == ["PTY_QUEUED_ONE", "PTY_QUEUED_TWO", "typed"], f"recalled draft: {rows}")
        # Ctrl+C would interrupt the turn: from the last line, delete each one.
        tui.send("\x1b[B" * 3 + "\x05" + "\x15" * 6)
        tui.shows("Enter queue")
        tui.line("/enter steer")
        tui.shows("Enter steers the running turn")
        tui.line("PTY_STEER_BACK")
        tui.wait(lambda: "PTY_STEER_BACK" in tui.text() and "› PTY_STEER_BACK" not in tui.text(), "pending steer")
        tui.pump(0.3)
        tui.send("\x1b[A")
        tui.shows("│ › PTY_STEER_BACK")


def relaunch(gate):
    """A launch prompt, --continue and bare --resume over persisted sessions."""
    root = gate.case("relaunch")
    with gate.open(root, "older", launch=["PTY_LAUNCH_OLDER"]) as tui:
        tui.shows("› PTY_LAUNCH_OLDER")
        tui.shows("● SDK snapshot OK")
        tui.ready()
    older = tui.resume_hint()
    with gate.open(root, "newer") as tui:
        tui.ready()
        tui.line("PTY_LAUNCH_NEWER")
        tui.shows("● SDK snapshot OK")
        tui.ready()
    newer = tui.resume_hint()
    require(older != newer, "two launches shared a session")

    with gate.open(root, "continue-newer", launch=["--continue"]) as tui:
        tui.shows("› PTY_LAUNCH_NEWER")
        tui.ready()
    require(tui.resume_hint() == newer, "--continue did not reopen the latest session")

    with gate.open(root, "pick", launch=["--resume"]) as tui:
        tui.shows("PTY_LAUNCH_OLDER")
        tui.shows("PTY_LAUNCH_NEWER")
        tui.send("OLDER")
        tui.wait(lambda: "PTY_LAUNCH_NEWER" not in tui.text(), "the picker filters")
        tui.send("\r")
        tui.shows("› PTY_LAUNCH_OLDER")
        tui.ready()
    require(tui.resume_hint() == older, "the picker opened another session")

    # Last used wins over last created, and the prompt joins that session.
    with gate.open(root, "continue-older", launch=["-c", "PTY_LAUNCH_AGAIN"]) as tui:
        tui.shows("› PTY_LAUNCH_AGAIN")
        tui.shows("● SDK snapshot OK")
        tui.ready()
    require(tui.resume_hint() == older, "-c ignored the session used last")
    sessions = persisted_sessions(root, settled=True)
    require(set(sessions) == {older, newer}, f"unexpected sessions: {list(sessions)}")
    require("PTY_LAUNCH_AGAIN" in json.dumps(sessions[older]), "the launch prompt went elsewhere")


def main():
    cases = {"completion": completion,
             "relaunch": relaunch,
             "missing-resume": missing_resume, "resume-interrupt": resume_interrupt,
             "compact-cancel": compact_cancel, "compact-manual": compact_manual,
             "compact-auto": compact_auto,
             "ownership-conflict": ownership_conflict,
             "ownership-conflict-after-new": ownership_conflict_after_new,
             "ownership-clean-exit-after-new": ownership_clean_exit_after_new,
             "session-picker-toggle": session_picker_alternation,
             "session-picker-cache": session_picker_stale_cache,
             "session-picker-current-cache": session_picker_current_cache,
             "approval": approval, "approval-keys": approval_keys, "approval-loop": approval_loop,
             "approval-withdraw": approval_withdraw,
             "sigterm": sigterm, "sdk-death": sdk_death, "turn-review": turn_review,
             "history-navigation": history_navigation, "invalid-local-suffixes": invalid_local_suffixes,
             "grammar-dispatch": grammar_dispatch, "model-selection": model_selection,
             "native-command-contracts": native_command_contracts,
             "plan-toggle": plan_toggle,
             "thinking-presentation": thinking_presentation,
             "steering-admission": steering_admission,
             "live-permission": live_permission, "durable-file-staging": durable_file_staging,
             "inline-image-admission": inline_image_admission,
             "context-usage": context_usage, "y-todos": y_todos,
             "empty-review": empty_review,
             "cwd-transition": cwd_transition,
             "skills-scope": skills_scope,
             "work": work_dashboard,
             "session-state": session_state,
             "early-local": early_local,
             "custom-provider": custom_provider}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--runtime", type=Path, required=True, help=f"runtime with both {VERSION} npm packages")
    parser.add_argument("--upstream", type=Path, required=True, help=f"Harness git repo containing {PIN}")
    parser.add_argument("--case", choices=cases, action="append", help="repeatable; default runs all")
    parser.add_argument("--timing-samples", type=int, metavar="N",
                        help="sample three commands without asserting thresholds; without --case, only time")
    args = parser.parse_args()
    if args.timing_samples is not None and args.timing_samples < 1:
        parser.error("--timing-samples must be positive")
    if sys.platform != "linux":
        parser.error("requires a Linux PTY and procfs")
    failed = False
    with tempfile.TemporaryDirectory(prefix="pty-") as directory:
        gate = Gate(args.binary.resolve(strict=True), args.runtime.resolve(strict=True),
                    args.upstream.resolve(strict=True), Path(directory))
        selected = args.case or (cases if args.timing_samples is None else ())
        for name in dict.fromkeys(selected):
            try:
                cases[name](gate)
            except (AssertionError, OSError, ValueError, subprocess.SubprocessError) as error:
                print(f"FAIL {name}: {error}", file=sys.stderr, flush=True)
                failed = True
            else:
                print(f"PASS {name}: runtime exit, termios and owned-child cleanup verified", flush=True)
        if args.timing_samples is not None:
            command_timings(gate, args.timing_samples)
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
