#!/usr/bin/env python3
"""Startup, early-input and session-reopen PTY benchmark.

Drives release binaries against the pinned Harness runtime over a real PTY,
using an isolated fresh HOME/DSH_HOME and a deterministic loopback model
endpoint (`bench-startup-llm.mjs`). Prints one JSON object per run (JSONL);
interleave builds by passing `--build` more than once.

    python3 tests/bench-startup-resume.py --prepare --prepared /tmp/ds199
    python3 tests/bench-startup-resume.py --prepared /tmp/ds199 \
      --runtime target/pinned --runs 5 \
      --scenarios startup turn early resume reopen \
      --build main=/tmp/base/target/release/dshrs \
      --build candidate=target/release/dshrs \
      --resume-sessions bench-small bench-medium bench-long bench-bytes \
      --out results.jsonl

Scenarios:
  startup   fresh profile to first frame and Ready
  early     type and bracketed-paste before Ready; blocked submit; draft kept;
            local /help after Ready
  turn      first and second prompt after Ready: receipt, reply, settlement
  resume    `--resume` a seeded session (process restart)
  reopen    `/resume` a seeded session inside one running Harness process
  validate  real pinned-Harness loopback fresh turn, process reopen, restored
            prior reply and context-dependent follow-up; plus the same on the
            long prepared session (no timing interleaving; one record per build)

Phase markers are enabled per run (`DSHRS_PHASE_LOG`); pass
`--no-phase-log` to measure instrumentation overhead or disable them.
Every marker carries only fixed names, numeric counts/durations and ids, never
prompts, replies, secrets, session ids or event payloads.

Run `python3 tests/bench-startup-resume.py --prepare` once to seed real Harness
sessions with ordinary turns through the loopback endpoint (no persistence
edits). Needs pyte (and zstandard for the pinned runtime tests) and Node 24.9+
(24.x) or 26.x
on PATH. Uses `DSHRS_PINNED_RUNTIME` only when locating the runtime for
seeding; pass `--runtime`. Spawns the frontend directly through a PTY (like
tests/pty-harness.py), avoiding pexpect's ~100 ms macOS fork/close-range
overhead so launch and frontend phases are visible in the measurements.
"""

import argparse
import fcntl
import hashlib
import json
import math
import os
from pathlib import Path
import re
import select
import shutil
import signal
import statistics
import struct
import subprocess
import sys
import tempfile
import termios
import time

import pyte

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import procstat  # noqa: E402

COLS, ROWS = 120, 40
BEGIN = b"\x1b[?2026h"
END = b"\x1b[?2026l"
READY = "● ready"
KEY = "sk-synthetic-bench-0001"
SEED_SPECS = [
    "bench-small:100:plain",
    "bench-medium:1000:plain",
    "bench-long:5000:plain",
    "bench-bytes:500:bytes",
]


# ---------------------------------------------------------------------------
# small helpers


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as stream:
        for chunk in iter(lambda: stream.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def stats(values):
    values = sorted(values)
    if not values:
        return None
    p95_index = min(len(values) - 1, max(0, math.ceil(0.95 * len(values)) - 1))
    return {
        "n": len(values),
        "median": round(statistics.median(values), 2),
        "min": round(values[0], 2),
        "max": round(values[-1], 2),
        "p95": round(values[p95_index], 2),
    }


def node_info():
    env = {"PATH": os.environ.get("PATH", "")}
    result = subprocess.run(
        ["node", "-e", "process.stdout.write(process.execPath + ' ' + process.version)"],
        env=env, capture_output=True, text=True, timeout=10,
    )
    if result.returncode != 0:
        raise SystemExit(f"Node 24.9+ (24.x) or 26.x is required: {result.stderr.strip()}")
    exec_path, version = result.stdout.strip().split(" ", 1)
    match = re.match(r"v(\d+)\.(\d+)\.(\d+)$", version)
    supported = bool(match) and (
        (int(match[1]) == 24 and int(match[2]) >= 9)
        or int(match[1]) == 26
    )
    if not supported:
        raise SystemExit(f"Node 24.9+ (24.x) or 26.x is required (found {version} at {exec_path})")
    return {
        "command": shutil.which("node", path=env["PATH"]),
        "exec_path": exec_path,
        "version": version,
    }


def runtime_info(path):
    path = Path(path).resolve()
    dsh = path / "node_modules/.bin/dsh"
    package = path / "node_modules/@deepseek-ai/dsh/package.json"
    if not dsh.is_file() or not package.is_file():
        raise SystemExit(f"missing pinned Harness runtime: {path}")
    version = json.loads(package.read_text())["version"]
    manifest = json.loads((HERE.parent / "distribution/compatibility.json").read_text())
    if version != manifest["harness_version"]:
        raise SystemExit(
            f"runtime {version} does not match pinned {manifest['harness_version']}"
        )
    return {"path": str(path), "dsh": str(dsh), "version": version}


def seed_profile(dsh_home, url):
    profile = Path(dsh_home) / "profiles/sdk/cordis.patch.yml"
    profile.parent.mkdir(parents=True, exist_ok=True)
    provider = {
        "mock-gw": {
            "displayName": "Mock Gateway",
            "api": "openai-completions",
            "baseURL": f"{url}/v1",
            "apiKeyEnv": "MOCK_GW_API_KEY",
            "models": [{"id": "big", "contextWindow": 100_000_000, "maxTokens": 4096}],
        }
    }
    profile.write_text(json.dumps([{"id": "llm-pi-ai", "config": {"providers": provider}}]))


def start_mock(requests_out=None, probes=()):
    args = ["node", str(HERE / "bench-startup-llm.mjs"), "--key", KEY]
    if requests_out is not None:
        args += ["--requests-out", str(requests_out)]
    if probes:
        args += ["--probes", ",".join(probes)]
    clean = {"PATH": os.environ.get("PATH", ""), "LC_ALL": "C.UTF-8"}
    proc = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            text=True, env=clean)
    deadline = time.monotonic() + 10
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            proc.kill()
            raise RuntimeError(f"mock endpoint did not start: {proc.stderr.read()}")
        ready, _, _ = select.select([proc.stdout], [], [], remaining)
        if not ready:
            continue
        line = proc.stdout.readline()
        if line.startswith("{"):
            return {"proc": proc, "url": json.loads(line)["url"],
                    "requests_out": requests_out}
        if proc.poll() is not None:
            raise RuntimeError(f"mock endpoint exited: {proc.stderr.read()}")


def stop_mock(server):
    if server is None:
        return None
    proc = server["proc"]
    if proc.poll() is None:
        proc.send_signal(signal.SIGTERM)
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=5)
    summary = None
    out = server.get("requests_out")
    if out is not None and Path(out).is_file():
        summary = json.loads(Path(out).read_text())
    return summary


def error_tail(output, lines=30):
    return "\n".join(output.strip().splitlines()[-lines:])


# ---------------------------------------------------------------------------
# PTY driver and offline frame replay


class Tui:
    def __init__(self, binary, args, env, cwd, timeout=30):
        self.screen = pyte.Screen(COLS, ROWS)
        self.stream = pyte.ByteStream(self.screen)
        self.chunks = []
        self.raw = bytearray()
        self.eof = False
        master, slave = os.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))

        def controlling_tty():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        self.started_perf = time.perf_counter()
        self.started_wall_us = time.time_ns() // 1000
        self.proc = subprocess.Popen(
            [str(binary)] + [str(arg) for arg in args],
            stdin=slave, stdout=slave, stderr=slave,
            cwd=str(cwd), env=env, preexec_fn=controlling_tty, close_fds=True,
        )
        self.spawn_done_perf = time.perf_counter()
        self.spawn_ms = round((self.spawn_done_perf - self.started_perf) * 1000, 3)
        os.close(slave)
        self.fd = master

    def epoch_us(self, perf=None):
        now = time.perf_counter() if perf is None else perf
        return self.started_wall_us + round((now - self.started_perf) * 1e6)

    def rel_ms(self, perf):
        return round((perf - self.started_perf) * 1000, 3)

    def text(self):
        return "\n".join(self.screen.display)

    def visible_text(self):
        return "\n".join(line.rstrip() for line in self.screen.display if line.strip())

    def isalive(self):
        return self.proc.poll() is None

    def pump(self, timeout=0.01):
        if self.eof:
            return 0
        ready, _, _ = select.select([self.fd], [], [], max(0.0, timeout))
        if not ready:
            return 0
        try:
            data = os.read(self.fd, 1 << 20)
        except OSError:
            self.eof = True
            return 0
        if not data:
            self.eof = True
            return 0
        now = time.perf_counter()
        self.chunks.append((now, data))
        self.raw.extend(data)
        self.stream.feed(data)
        return len(data)

    def drain(self):
        """Read bytes already buffered in the PTY without waiting.

        A frame larger than the kernel's PTY read chunk can satisfy a screen
        predicate before its DEC 2026 end marker arrives in the next read.
        Draining before sampling or sending the next input keeps frame
        timestamps off the caller's untimed work.
        """
        while self.isalive() or not self.eof:
            if not select.select([self.fd], [], [], 0)[0]:
                break
            if self.pump(0) == 0:
                break

    def wait_for(self, predicate, description, timeout=60):
        deadline = time.perf_counter() + timeout
        while True:
            if predicate(self.text()):
                self.drain()
                return time.perf_counter()
            if not self.isalive():
                self.pump(0)
                if predicate(self.text()):
                    self.drain()
                    return time.perf_counter()
                raise AssertionError(
                    f"process exited while waiting for {description}:\n{self.visible_text()}"
                )
            remaining = deadline - time.perf_counter()
            if remaining <= 0:
                raise AssertionError(
                    f"timeout waiting for {description}:\n{self.visible_text()}"
                )
            self.pump(min(0.01, remaining))

    def send(self, data):
        if isinstance(data, str):
            data = data.encode()
        before = time.perf_counter()
        os.write(self.fd, data)
        after = time.perf_counter()
        # Input is written in one short syscall; timestamp its middle.
        return self.rel_ms((before + after) / 2)

    def quit(self, timeout=15):
        if self.isalive():
            self.send(b"\x04\x04")
            deadline = time.perf_counter() + timeout
            while self.isalive() and time.perf_counter() < deadline:
                self.pump(0.01)
            if self.isalive():
                self.proc.kill()
                self.proc.wait(timeout=5)
                raise AssertionError("frontend did not quit on Ctrl-D")
        while self.pump(0):
            pass
        code = self.proc.wait(timeout=1)
        if code != 0:
            raise AssertionError(f"frontend exited with status {code}")

    def close_force(self):
        if self.isalive():
            try:
                self.proc.kill()
            except ProcessLookupError:
                pass
        try:
            self.proc.wait(timeout=5)
        except Exception:
            pass
        try:
            os.close(self.fd)
        except OSError:
            pass


def has_sync_frame(raw):
    begin = raw.rfind(BEGIN)
    end = raw.rfind(END)
    return end >= 0 and begin >= 0 and begin < end


def replay_frames(chunks):
    """Replay recorded PTY chunks into synchronized frames.

    Returns `(perf_time, screen_text)` for every completed DEC 2026 frame.
    Bytes outside frames are still fed to the screen, so terminal setup output
    is handled exactly as a real terminal would. A marker split across chunks
    is carried until complete.
    """
    screen = pyte.Screen(COLS, ROWS)
    stream = pyte.ByteStream(screen)
    frames = []
    buffer = b""
    in_frame = False
    for perf, data in chunks:
        buffer += data
        position = 0
        while position < len(buffer):
            begin = buffer.find(BEGIN, position)
            end = buffer.find(END, position)
            candidates = [(index, kind, marker) for index, kind, marker in (
                (begin, "begin", BEGIN), (end, "end", END)) if index >= 0]
            if not candidates:
                keep = 0
                for marker in (BEGIN, END):
                    for length in range(min(len(marker) - 1, len(buffer)), 0, -1):
                        if buffer.endswith(marker[:length]):
                            keep = max(keep, length)
                feed_end = len(buffer) - keep
                if feed_end > position:
                    stream.feed(buffer[position:feed_end])
                buffer = buffer[feed_end:]
                position = 0
                break
            index, kind, marker = min(candidates)
            if index > position:
                stream.feed(buffer[position:index])
            stream.feed(marker)
            if kind == "begin":
                in_frame = True
            elif in_frame:
                in_frame = False
                frames.append((perf, "\n".join(screen.display)))
            position = index + len(marker)
        else:
            buffer = b""
            continue
    return frames


def frames_relative(chunks, started_perf):
    return [
        (round((perf - started_perf) * 1000, 3), text)
        for perf, text in replay_frames(chunks)
    ]


def first_frame_after(frames, after_ms, predicate):
    for at_ms, text in frames:
        if at_ms >= after_ms - 0.05 and predicate(text):
            return at_ms
    return None


# ---------------------------------------------------------------------------
# Phase log parsing


def parse_phase_log(path, started_wall_us):
    events = []
    if path is None or not Path(path).is_file():
        return events
    for line in Path(path).read_text(errors="replace").splitlines():
        parts = line.split("\t")
        if len(parts) < 5:
            continue
        role, _pid, phase, wall_text, elapsed_text = parts[:5]
        try:
            wall_us = int(wall_text)
            elapsed_us = int(elapsed_text)
        except ValueError:
            continue
        fields = {}
        if len(parts) > 5 and parts[5] != "-":
            for token in parts[5].split():
                if "=" in token:
                    key, value = token.split("=", 1)
                    try:
                        fields[key] = int(value)
                    except ValueError:
                        fields[key] = value
        events.append({
            "role": role,
            "phase": phase,
            "t_ms": round((wall_us - started_wall_us) / 1000, 3),
            "elapsed_ms": round(elapsed_us / 1000, 3),
            "fields": fields,
        })
    events.sort(key=lambda event: event["t_ms"])
    return events


def phase_after(events, name, after_ms):
    for event in events:
        if event["phase"] == name and event["t_ms"] >= after_ms - 1.0:
            return event
    return None


def phase_first(events, name):
    for event in events:
        if event["phase"] == name:
            return event
    return None


def marker_metrics(events, send_ms):
    """Latencies from one input write to the first matching phase markers."""
    wanted = [
        "submit_effect", "prompt_queued", "prompt_receipt", "accepted_applied",
        "reply_applied", "turn_ended_applied", "settled_applied",
        "resume_effect", "resume_queued", "resume_reply",
        "cwd_queued", "cwd_reply", "history_queued", "history_finished",
        "history_translate_done", "replay_start_applied", "replay_end_applied",
        "ready_emitted", "ready_applied",
    ]
    result = {}
    for name in wanted:
        event = phase_after(events, name, send_ms)
        if event is not None:
            result[f"{name}_ms"] = round(event["t_ms"] - send_ms, 2)
    return result


def phase_history_detail(events, send_ms=None):
    queued = next((e for e in events if e["phase"] == "history_queued"
                   and (send_ms is None or e["t_ms"] >= send_ms - 1.0)), None)
    history_id = queued["fields"].get("id") if queued else None
    detail = {}
    if queued is not None:
        detail["history_queued_at_ms"] = queued["t_ms"]
    for event in events:
        fields = event["fields"]
        if event["phase"] == "plugin_history":
            detail["plugin_all_events"] = fields.get("all")
            detail["plugin_eligible_events"] = fields.get("eligible")
            detail["plugin_page_events"] = fields.get("page")
            detail["plugin_history_read_us"] = fields.get("read_us")
            detail["plugin_history_slice_us"] = fields.get("slice_us")
            detail["plugin_history_at_ms"] = event["t_ms"]
        elif event["phase"] == "plugin_reply" and history_id is not None and fields.get("id") == history_id:
            detail["plugin_serialize_us"] = fields.get("serialize_us")
            detail["plugin_reply_bytes"] = fields.get("bytes")
            detail["plugin_reply_at_ms"] = event["t_ms"]
        elif event["phase"] == "bridge_inbound" and history_id is not None and fields.get("id") == history_id:
            detail["rust_parse_us"] = fields.get("parse_us")
            detail["bridge_inbound_at_ms"] = event["t_ms"]
        elif event["phase"] == "history_translate_done":
            detail["translate_us"] = fields.get("translate_us")
            detail["queued_updates"] = fields.get("queued_updates")
            detail["translate_done_ms"] = event["t_ms"]
    return detail


# ---------------------------------------------------------------------------
# Run lifecycle


def prepare_run_root(prepared, with_sessions=False):
    root = Path(tempfile.mkdtemp(prefix="ds199-"))
    for relative in ("home/config", "home/data", "home/cache", "home/state",
                     "dsh", "work", "run", "tmp"):
        (root / relative).mkdir(parents=True, exist_ok=True)
    if with_sessions:
        shutil.copytree(prepared / "template-dsh", root / "dsh", dirs_exist_ok=True)
    return root


def frontend_env(root, phase_log):
    env = {
        "PATH": os.environ.get("PATH", ""),
        "TERM": "xterm-256color",
        "LC_ALL": "C.UTF-8",
        "HOME": str(root / "home"),
        "DSH_HOME": str(root / "dsh"),
        "XDG_CONFIG_HOME": str(root / "home/config"),
        "XDG_DATA_HOME": str(root / "home/data"),
        "XDG_CACHE_HOME": str(root / "home/cache"),
        "XDG_STATE_HOME": str(root / "home/state"),
        "XDG_RUNTIME_DIR": str(root / "run"),
        "TMPDIR": str(root / "tmp"),
        "MOCK_GW_API_KEY": KEY,
    }
    if phase_log is not None:
        env["DSHRS_PHASE_LOG"] = str(phase_log)
    return env


def spawn_frontend(binary, root, runtime, url, session=None, phase_log=None):
    seed_profile(root / "dsh", url)
    args = [
        "--dsh", runtime["dsh"], "--profile", "sdk",
        "--home", str(root / "dsh"), "--model", "mock-gw/big",
    ]
    if session is not None:
        args += ["--resume", session]
    return Tui(binary, args, frontend_env(root, phase_log), root / "work")


def child_pids(pid):
    result = subprocess.run(
        ["ps", "-axo", "pid=,ppid="], capture_output=True, text=True, timeout=5,
    )
    found = []
    for line in result.stdout.splitlines():
        fields = line.split()
        if len(fields) == 2:
            try:
                if int(fields[1]) == pid:
                    found.append(int(fields[0]))
            except ValueError:
                pass
    return found


def process_counters(pid):
    try:
        memory = procstat.memory_fields(pid)
    except (ProcessLookupError, OSError):
        return None
    peak = memory.get("peak_rss_kib")
    if peak is None:
        peak = memory.get("peak_phys_footprint_kib")
    result = {"memory_kib": memory, "peak_kib": peak}
    try:
        result["cpu_s"] = round(procstat.cpu_seconds(pid), 3)
    except (ProcessLookupError, OSError):
        pass
    return result


def sample_processes(tui):
    sample = {"frontend": process_counters(tui.proc.pid)}
    runtime = None
    for pid in child_pids(tui.proc.pid):
        info = process_counters(pid)
        if info is not None:
            runtime = {"pid": pid, **info}
            break
    sample["runtime"] = runtime
    return sample


# ---------------------------------------------------------------------------
# Preparation: seed real sessions through the loopback endpoint


def prepare(args, runtime, node):
    prepared = Path(args.prepared).resolve()
    metadata_path = prepared / "metadata.json"
    if metadata_path.is_file() and not args.reseed:
        return json.loads(metadata_path.read_text())
    if prepared.exists():
        # Explicit generated scratch directory; only replace it when asked.
        if not args.reseed:
            raise SystemExit(f"{prepared} exists without metadata.json; pass --reseed")
        if prepared == Path("/") or len(prepared.parts) < 3:
            raise SystemExit(f"refusing to remove unsafe prepared path {prepared}")
        shutil.rmtree(prepared)
    prepared.mkdir(parents=True)
    specs = args.seed_specs or SEED_SPECS
    seed_root = Path(tempfile.mkdtemp(prefix="ds199-seed-"))
    server = start_mock()
    try:
        env = {
            "PATH": os.environ.get("PATH", ""),
            "LC_ALL": "C.UTF-8",
            "TMPDIR": str(seed_root / "tmp"),
            "DSHRS_PINNED_RUNTIME": runtime["path"],
        }
        (seed_root / "tmp").mkdir(parents=True, exist_ok=True)
        command = [
            "node", str(HERE / "bench-startup-seed.mjs"),
            "--root", str(seed_root), "--url", server["url"],
            "--key", KEY,
        ]
        for spec in specs:
            command += ["--session", spec]
        result = subprocess.run(
            command, env=env, capture_output=True, text=True, timeout=3600,
            cwd=str(prepared),
        )
        if result.returncode != 0:
            raise SystemExit(
                f"seeding failed ({result.returncode}):\n{result.stdout}\n{result.stderr}"
            )
        seed = json.loads(result.stdout.strip().splitlines()[-1])
    finally:
        stop_mock(server)
    template = prepared / "template-dsh"
    shutil.copytree(seed_root / "dsh", template)
    # The seeded sessions retain their persisted cwd; keep that directory
    # present across benchmark invocations.
    metadata = {
        "prepared_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "runtime_version": runtime["version"],
        "node": node,
        "seed_specs": specs,
        "seed_root": str(seed_root),
        "template_dsh": str(template),
        "sessions": {entry["id"]: entry for entry in seed["sessions"]},
        "session_log_bytes": {},
    }
    for session_id in metadata["sessions"]:
        matches = list((template / "sessions").rglob(f"{session_id}/session.v4.jsonl.zstd"))
        if matches:
            metadata["session_log_bytes"][session_id] = matches[0].stat().st_size
    (prepared / "metadata.json").write_text(json.dumps(metadata, indent=2) + "\n")
    return metadata


# ---------------------------------------------------------------------------
# Scenario runners


def run_once(args, build, runtime, node, prepared, metadata, scenario, session_id,
             run_index):
    label, binary = build
    phase_on = args.phase_log
    root = prepare_run_root(prepared, with_sessions=scenario in ("resume", "reopen"))
    phase_log = root / "phase.log" if phase_on else None
    requests_out = root / "requests.json" if scenario in (
        "turn", "early", "resume", "reopen") else None
    server = None
    tui = None
    try:
        server = start_mock(requests_out=requests_out)
        tui = spawn_frontend(
            binary, root, runtime, server["url"],
            session=session_id if scenario == "resume" else None,
            phase_log=phase_log,
        )
        inputs = {}
        extra = {}
        if scenario == "startup":
            tui.wait_for(lambda text: READY in text, "ready", timeout=90)
        elif scenario == "early":
            tui.wait_for(
                lambda text: "Connecting to Harness" in text or "Waiting for Harness" in text,
                "connecting frame", timeout=60,
            )
            inputs["early_send"] = tui.send(b"early\x1b[200~PASTED_EARLY\x1b[201~")
            tui.wait_for(
                lambda text: "early" in text and "PASTED_EARLY" in text,
                "early echo", timeout=30,
            )
            inputs["blocked_enter"] = tui.send(b"\r")
            tui.wait_for(
                lambda text: "Still connecting to Harness" in text or READY in text,
                "blocked submit feedback", timeout=60,
            )
            extra["blocked_submit_visible"] = "Still connecting to Harness" in tui.text()
            tui.wait_for(lambda text: READY in text, "ready", timeout=60)
            extra["draft_preserved"] = "early" in tui.text() and "PASTED_EARLY" in tui.text()
            tui.send(b"\x1b")
            tui.wait_for(lambda text: "Type a message" in text, "draft cleared", timeout=15)
            inputs["help_send"] = tui.send(b"/help\r")
            tui.wait_for(lambda text: "Shortcuts" in text, "help modal", timeout=15)
            inputs["help_close"] = tui.send(b"\x1b")
            tui.wait_for(lambda text: "Type a message" in text, "help closed", timeout=15)
        elif scenario == "turn":
            tui.wait_for(lambda text: READY in text, "ready", timeout=90)
            for index, token in ((1, "TOKEN_P1"), (2, "TOKEN_P2")):
                prompt = f"p{index} BENCH_ECHO={token}"
                tui.send(prompt)
                tui.wait_for(lambda text, p=prompt: p in text, "typed prompt", timeout=10)
                inputs[f"prompt{index}_send"] = tui.send(b"\r")
                tui.wait_for(
                    lambda text, t=token: f"BENCH_REPLY {t}" in text
                    and READY in text and "Type a message" in text,
                    f"prompt {index} settled", timeout=60,
                )
        elif scenario in ("resume", "reopen"):
            entry = metadata["sessions"][session_id]
            expected = entry["last_reply"]
            if scenario == "reopen":
                tui.wait_for(lambda text: READY in text, "initial ready", timeout=90)
                command = f"/resume {session_id}"
                tui.send(command)
                tui.wait_for(lambda text, c=command: c in text, "typed resume", timeout=10)
                inputs["resume_send"] = tui.send(b"\r")
            tui.wait_for(
                lambda text, expected=expected: expected in text
                and "history restored" in text.lower() and READY in text,
                "reopened ready", timeout=120,
            )
        else:
            raise AssertionError(f"unknown scenario {scenario}")
        sample = sample_processes(tui)
        tui.quit()
        server_summary = stop_mock(server)
        server = None
        events = parse_phase_log(phase_log, tui.started_wall_us) if phase_on else []
        metrics = analyse_scenario(
            scenario, tui, events, inputs, extra, metadata, session_id,
            server_summary,
        )
        return {
            "label": label,
            "scenario": scenario,
            "session": session_id if scenario in ("resume", "reopen") else None,
            "run": run_index,
            "binary": str(binary),
            "binary_sha256": sha256(binary),
            "binary_bytes": os.path.getsize(binary),
            "node": node,
            "runtime_version": runtime["version"],
            "phase_log": phase_on,
            "machine": {
                "platform": f"{sys.platform} {os.uname().machine}",
                "cpus": os.cpu_count(),
                "python": sys.version.split()[0],
            },
            "metrics": metrics,
            "inputs_ms": inputs,
            "sample": sample,
            "server": server_summary,
            "extra": extra,
            "phases": events,
        }
    finally:
        if tui is not None:
            tui.close_force()
        if server is not None:
            stop_mock(server)
        shutil.rmtree(root, ignore_errors=True)


def analyse_scenario(scenario, tui, events, inputs, extra, metadata, session_id,
                     server_summary):
    frames = frames_relative(tui.chunks, tui.started_perf)
    text_at = lambda frame: frame[1]
    metrics = {
        "spawn_return_ms": tui.spawn_ms,
        "first_output_ms": (
            round((tui.chunks[0][0] - tui.started_perf) * 1000, 2) if tui.chunks else None
        ),
        "first_frame_ms": round(frames[0][0], 3) if frames else None,
        "frames": len(frames),
    }
    first_ready = next((at for at, text in frames if READY in text), None)
    metrics["ready_frame_ms"] = round(first_ready, 3) if first_ready is not None else None
    for event in events:
        if event["phase"] in (
            "main_start", "args_parsed", "managed_resolved", "runtime_selected",
            "bridge_prepare_done", "child_spawned", "initialize_queued",
            "terminal_ready", "app_created", "input_started",
            "first_frame_submitted", "initialize_acked", "bridge_ready",
            "ready_emitted", "ready_applied",
        ):
            metrics.setdefault(f"phase_{event['phase']}_ms", round(event["t_ms"], 3))
    if scenario == "startup":
        if events:
            marker = phase_first(events, "ready_applied")
            if marker:
                metrics["phase_ready_applied_ms"] = marker["t_ms"]
    elif scenario == "early":
        early_send = inputs.get("early_send", 0.0)
        echo = first_frame_after(
            frames, early_send,
            lambda text: "early" in text and "PASTED_EARLY" in text,
        )
        metrics["early_echo_ms"] = (
            round(echo - early_send, 2) if echo is not None else None
        )
        help_send = inputs.get("help_send", 0.0)
        help_frame = first_frame_after(frames, help_send, lambda text: "Shortcuts" in text)
        metrics["local_command_ms"] = (
            round(help_frame - help_send, 2) if help_frame is not None else None
        )
    elif scenario == "turn":
        for index, token in ((1, "TOKEN_P1"), (2, "TOKEN_P2")):
            send = inputs.get(f"prompt{index}_send", 0.0)
            reply = f"BENCH_REPLY {token}"
            first_reply = first_frame_after(frames, send, lambda text, r=reply: r in text)
            committed = first_frame_after(frames, send, lambda text, r=reply: r in text)
            idle = first_frame_after(
                frames, send,
                lambda text, r=reply: r in text and READY in text and "Type a message" in text,
            )
            metrics[f"prompt{index}_first_reply_frame_ms"] = (
                round(first_reply - send, 2) if first_reply is not None else None
            )
            metrics[f"prompt{index}_reply_frame_ms"] = (
                round(committed - send, 2) if committed is not None else None
            )
            metrics[f"prompt{index}_idle_frame_ms"] = (
                round(idle - send, 2) if idle is not None else None
            )
            for key, value in marker_metrics(events, send).items():
                if key in (
                    "submit_effect_ms", "prompt_queued_ms", "prompt_receipt_ms",
                    "accepted_applied_ms", "reply_applied_ms",
                    "turn_ended_applied_ms", "settled_applied_ms",
                ):
                    metrics[f"prompt{index}_{key}"] = value
    elif scenario in ("resume", "reopen"):
        entry = metadata["sessions"][session_id]
        expected = entry["last_reply"]
        send_ms = inputs.get("resume_send", 0.0)
        complete = first_frame_after(
            frames, send_ms,
            lambda text: expected in text and "history restored" in text.lower(),
        )
        ready = first_frame_after(
            frames, send_ms,
            lambda text: expected in text and "history restored" in text.lower() and READY in text,
        )
        metrics["first_complete_frame_ms"] = (
            round(complete, 3) if complete is not None else None
        )
        metrics["reopened_ready_frame_ms"] = round(ready, 3) if ready is not None else None
        detail = phase_history_detail(events, send_ms if scenario == "reopen" else None)
        metrics.update(detail)
        if "plugin_reply_at_ms" in detail and complete is not None:
            metrics["replay_reply_to_frame_ms"] = round(
                complete - detail["plugin_reply_at_ms"], 2
            )
        if "history_queued_at_ms" in detail and complete is not None:
            metrics["replay_total_ms"] = round(
                complete - detail["history_queued_at_ms"], 2
            )
        if "history_queued_at_ms" in detail and ready is not None:
            metrics["reopen_total_ms"] = round(ready - detail["history_queued_at_ms"], 2)
        if scenario == "reopen":
            for key, value in marker_metrics(events, send_ms).items():
                if key in (
                    "resume_effect_ms", "resume_queued_ms", "resume_reply_ms",
                    "cwd_reply_ms", "history_queued_ms", "ready_applied_ms",
                ):
                    metrics[key] = value
        else:
            for key, value in marker_metrics(events, 0.0).items():
                if key in (
                    "initialize_acked_ms", "resume_queued_ms", "resume_reply_ms",
                    "cwd_reply_ms", "history_queued_ms", "ready_emitted_ms",
                    "ready_applied_ms",
                ):
                    metrics[key] = value
    if server_summary is not None:
        metrics["provider_requests"] = server_summary.get("count")
    return {key: value for key, value in metrics.items() if value is not None}


def extract_resume_hint(raw):
    text = raw.decode("utf-8", "replace")
    found = re.findall(r"--resume\s+([A-Za-z0-9_.-]+)", text)
    if not found:
        raise AssertionError("frontend exit did not print a --resume hint")
    return found[-1]


def validate_once(args, build, runtime, node, prepared, metadata):
    """One build's loopback end-to-end checks: fresh turn, reopen, follow-up.

    Probes sent to the loopback server are synthetic unique tokens; the output
    records only counts/booleans, never request or response bodies.
    """
    label, binary = build
    safe_label = re.sub(r"[^A-Za-z0-9_.-]", "_", label)
    token = f"TOKEN_validate_{safe_label}"
    fresh_root = prepare_run_root(prepared)
    long_root = None
    server = None
    tui = None
    record = {
        "label": label,
        "binary": str(binary),
        "binary_sha256": sha256(binary),
        "binary_bytes": os.path.getsize(binary),
        "node": node,
        "runtime_version": runtime["version"],
        "phase_log": False,
        "machine": {"platform": f"{sys.platform} {os.uname().machine}", "cpus": os.cpu_count()},
    }
    try:
        # 1. Fresh loopback turn.
        server = start_mock(requests_out=fresh_root / "req1.json",
                            probes=[token, "BENCH_FOLLOWUP", "BENCH_REPLY"])
        tui = spawn_frontend(binary, fresh_root, runtime, server["url"])
        tui.wait_for(lambda text: READY in text, "validation ready", timeout=90)
        prompt = f"remember BENCH_ECHO={token}"
        reply = f"BENCH_REPLY {token}"
        tui.send(prompt)
        tui.wait_for(lambda text: prompt in text, "validation prompt typed", timeout=10)
        tui.send(b"\r")
        tui.wait_for(
            lambda text: reply in text and READY in text and "Type a message" in text,
            "validation fresh turn settled", timeout=60,
        )
        tui.quit()
        session_id = extract_resume_hint(tui.raw)
        tui = None
        summary1 = stop_mock(server)
        server = None
        request1 = (summary1 or {}).get("requests", [{}])[-1]
        fresh_ok = (
            (summary1 or {}).get("count") == 1
            and request1.get("probes", {}).get(token, 0) >= 1
            and request1.get("probes", {}).get("BENCH_FOLLOWUP", 0) == 0
        )
        record["fresh"] = {
            "session_reused_for_reopen": True,
            "turn_settled": True,
            "provider_requests": (summary1 or {}).get("count"),
            "probe_token_seen": request1.get("probes", {}).get(token, 0) >= 1,
            "ok": fresh_ok,
        }
        if not fresh_ok:
            raise AssertionError(f"fresh loopback validation failed: {summary1}")

        # 2. Reopen the exact persisted session in a fresh process, restore the
        # prior turn, then send a follow-up the model can answer only from it.
        server = start_mock(requests_out=fresh_root / "req2.json",
                            probes=[token, "BENCH_FOLLOWUP", "BENCH_REPLY"])
        tui = spawn_frontend(binary, fresh_root, runtime, server["url"], session=session_id)
        tui.wait_for(
            lambda text: reply in text and "history restored" in text.lower() and READY in text,
            "validation reopened ready", timeout=120,
        )
        restored_text = tui.text()
        restored_once = restored_text.count(reply) == 1 and prompt in restored_text
        tui.send("BENCH_FOLLOWUP")
        tui.wait_for(lambda text: "BENCH_FOLLOWUP" in text, "validation follow-up typed", timeout=10)
        tui.send(b"\r")
        follow_reply = f"FOLLOWUP_REPLY {token}"
        tui.wait_for(
            lambda text: follow_reply in text and READY in text and "Type a message" in text,
            "validation follow-up settled", timeout=60,
        )
        tui.quit()
        tui = None
        summary2 = stop_mock(server)
        server = None
        request2 = (summary2 or {}).get("requests", [{}])[-1]
        probes2 = request2.get("probes", {})
        reopened_ok = (
            restored_once
            and (summary2 or {}).get("count") == 1
            and probes2.get(token, 0) >= 2
            and probes2.get("BENCH_REPLY", 0) >= 1
            and probes2.get("BENCH_FOLLOWUP", 0) >= 1
        )
        record["reopened"] = {
            "prior_prompt_and_reply_restored_once": restored_once,
            "provider_requests": (summary2 or {}).get("count"),
            "context_token_occurrences": probes2.get(token, 0),
            "prior_reply_in_request": probes2.get("BENCH_REPLY", 0) >= 1,
            "followup_settled": True,
            "ok": reopened_ok,
        }
        if not reopened_ok:
            raise AssertionError(f"reopened loopback validation failed: {summary2}")

        # 3. The same process reopen and follow-up on the long prepared session.
        long_entry = metadata.get("sessions", {}).get("bench-long")
        if long_entry is not None:
            long_root = prepare_run_root(prepared, with_sessions=True)
            long_token = long_entry["final_token"]
            long_expected = long_entry["last_reply"]
            server = start_mock(requests_out=long_root / "req-long.json",
                                probes=[long_token, "BENCH_FOLLOWUP", "BENCH_REPLY"])
            tui = spawn_frontend(binary, long_root, runtime, server["url"], session="bench-long")
            tui.wait_for(
                lambda text: long_expected in text and "history restored" in text.lower() and READY in text,
                "validation long reopened ready", timeout=120,
            )
            long_restored_text = tui.text()
            long_restored_once = long_restored_text.count(long_expected) == 1
            tui.send("BENCH_FOLLOWUP")
            tui.wait_for(lambda text: "BENCH_FOLLOWUP" in text, "validation long follow-up typed", timeout=10)
            tui.send(b"\r")
            long_follow = f"FOLLOWUP_REPLY {long_token}"
            tui.wait_for(
                lambda text: long_follow in text and READY in text and "Type a message" in text,
                "validation long follow-up settled", timeout=60,
            )
            tui.quit()
            tui = None
            long_summary = stop_mock(server)
            server = None
            long_request = (long_summary or {}).get("requests", [{}])[-1]
            long_probes = long_request.get("probes", {})
            long_ok = (
                long_restored_once
                and (long_summary or {}).get("count") == 1
                and long_probes.get(long_token, 0) >= 2
                and long_probes.get("BENCH_REPLY", 0) >= 1
                and long_probes.get("BENCH_FOLLOWUP", 0) >= 1
            )
            record["long"] = {
                "session": "bench-long",
                "events": long_entry["events"],
                "session_log_bytes": metadata.get("session_log_bytes", {}).get("bench-long"),
                "prior_tail_restored_once": long_restored_once,
                "provider_requests": (long_summary or {}).get("count"),
                "request_body_bytes": long_request.get("bytes"),
                "context_token_occurrences": long_probes.get(long_token, 0),
                "prior_reply_in_request": long_probes.get("BENCH_REPLY", 0) >= 1,
                "followup_settled": True,
                "ok": long_ok,
            }
            if not long_ok:
                raise AssertionError(f"long loopback validation failed: {long_summary}")
        record["ok"] = True
        return record
    finally:
        if tui is not None:
            tui.close_force()
        if server is not None:
            stop_mock(server)
        shutil.rmtree(fresh_root, ignore_errors=True)
        if long_root is not None:
            shutil.rmtree(long_root, ignore_errors=True)


# ---------------------------------------------------------------------------
# CLI


def parse_builds(raw):
    builds = []
    for item in raw:
        if "=" not in item:
            raise SystemExit(f"--build expects LABEL=PATH, got {item!r}")
        label, path = item.split("=", 1)
        resolved = Path(path).resolve()
        if not resolved.is_file():
            raise SystemExit(f"binary not found for {label}: {resolved}")
        builds.append((label, resolved))
    return builds


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--build", action="append", default=[],
                        help="LABEL=PATH of a frontend binary (repeatable)")
    parser.add_argument("--runtime", default="target/pinned",
                        help="pinned Harness npm runtime root")
    parser.add_argument("--prepared", required=True,
                        help="scratch directory for prepared profiles/sessions")
    parser.add_argument("--prepare", action="store_true",
                        help="seed prepared profiles/sessions before running")
    parser.add_argument("--reseed", action="store_true",
                        help="replace an existing prepared directory")
    parser.add_argument("--seed-specs", nargs="+", default=None,
                        help="SCOPED override of seeded SESSION:EVENTS:KIND specs")
    parser.add_argument("--scenarios", nargs="+", default=[],
                        choices=["startup", "early", "turn", "resume", "reopen", "validate"])
    parser.add_argument("--resume-sessions", nargs="+",
                        default=["bench-small", "bench-medium", "bench-long", "bench-bytes"])
    parser.add_argument("--reopen-session", default="bench-long")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--warmup", type=int, default=0,
                        help="discarded warm-up runs per build before timed runs")
    parser.add_argument("--phase-log", dest="phase_log", action="store_true", default=True)
    parser.add_argument("--no-phase-log", dest="phase_log", action="store_false")
    parser.add_argument("--out", default=None, help="append JSON lines here")
    args = parser.parse_args()

    node = node_info()
    runtime = runtime_info(args.runtime)
    prepared = Path(args.prepared).resolve()
    metadata = None
    if args.prepare:
        metadata = prepare(args, runtime, node)
        if not args.build:
            print(json.dumps({"prepared": str(prepared), "runtime": runtime,
                              "node": node, "sessions": metadata["sessions"]}))
            return
    elif not args.build:
        parser.error("--build is required unless used with --prepare")
    if args.prepare or any(tag in args.scenarios for tag in ("resume", "reopen", "validate")):
        if metadata is None:
            meta_path = prepared / "metadata.json"
            if not meta_path.is_file():
                raise SystemExit(f"missing {meta_path}; run with --prepare first")
            metadata = json.loads(meta_path.read_text())

    builds = parse_builds(args.build)
    scenarios = args.scenarios or ["startup", "early", "turn", "resume", "reopen"]
    out = open(args.out, "a") if args.out else None
    try:
        if "validate" in scenarios:
            for build in builds:
                record = validate_once(args, build, runtime, node, prepared, metadata)
                line = json.dumps(record, separators=(",", ":"))
                print(line, flush=True)
                if out is not None:
                    out.write(line + "\n")
                    out.flush()
        for scenario in scenarios:
            if scenario == "validate":
                continue
            sessions = [None]
            if scenario == "resume":
                sessions = args.resume_sessions
            elif scenario == "reopen":
                sessions = [args.reopen_session]
            for session_id in sessions:
                for warmup in range(args.warmup):
                    for build in builds:
                        run_once(
                            args, build, runtime, node, prepared, metadata,
                            scenario, session_id, -1 - warmup,
                        )
                for run_index in range(args.runs):
                    count = len(builds)
                    order = builds[run_index % count:] + builds[:run_index % count]
                    for build in order:
                        record = run_once(
                            args, build, runtime, node, prepared, metadata,
                            scenario, session_id, run_index,
                        )
                        line = json.dumps(record, separators=(",", ":"))
                        print(line, flush=True)
                        if out is not None:
                            out.write(line + "\n")
                            out.flush()
    finally:
        if out is not None:
            out.close()


if __name__ == "__main__":
    main()
