"""Warm start on a real Harness (docs/adr/0020), opt-in:
python3 tests/spare-harness.py /absolute/path/to/dshrs /absolute/path/to/dsh [rounds].

`dsh` is a pinned install's `node_modules/.bin/dsh` or the desktop app's
`Contents/Resources/runtime/cli/bin/dsh`. Homes are temporary and the model is a
loopback endpoint. A session on a spare must send the model and give the tools
exactly what a cold one does, and a home with reminders must never keep a spare.
"""
import http.server
import importlib.util
import json
import re
import statistics
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

spec = importlib.util.spec_from_file_location("pty_spare", Path(__file__).with_name("pty-spare.py"))
pty_spare = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pty_spare)
alive, gone, holder_of, until = pty_spare.alive, pty_spare.gone, pty_spare.holder_of, pty_spare.until

COMMAND = ("pwd; cat marker.txt; echo dotenv=$FROM_DOTENV pane=$HERDR_PANE_ID gone=$TERM_SESSION_ID; "
           "echo hi > written.txt && echo wrote; touch ../other/escaped 2>/dev/null && echo escaped; "
           "umask; env | cut -d= -f1 | sort | tr '\\n' ' '")
LISTING_DELAY = 0.4


class Model(http.server.BaseHTTPRequestHandler):
    seen = []
    listings = 0

    def log_message(self, *_):
        pass

    def do_CONNECT(self):
        # Harness reads DeepSeek's model listing from the official host only.
        # As its proxy, answer late and without a connection.
        Model.listings += 1
        time.sleep(LISTING_DELAY)
        self.send_error(502)

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        Model.seen.append((self.headers.get("authorization"), body))
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()
        delta, reason = {"role": "assistant", "content": "all done"}, "stop"
        if not any(message["role"] == "tool" for message in body["messages"]):
            call = {"name": "bash", "arguments": json.dumps({"command": COMMAND, "description": "probe"})}
            delta = {"role": "assistant", "tool_calls": [{"index": 0, "id": "c1", "type": "function", "function": call}]}
            reason = "tool_calls"
        for choice in ({"delta": delta, "finish_reason": None}, {"delta": {}, "finish_reason": reason}):
            chunk = {"id": "x", "object": "chat.completion.chunk", "created": 1, "model": body["model"],
                     "choices": [{"index": 0, **choice}]}
            self.wfile.write(b"data: " + json.dumps(chunk).encode() + b"\n\n")
        self.wfile.write(b"data: [DONE]\n\n")


def world(binary, dsh, root, url, model="gateway/big"):
    made = pty_spare.World(binary, root, DSHRS_MODEL=model, GATEWAY_KEY="synthetic", DEEPSEEK_API_KEY="synthetic",
                           HTTPS_PROXY=url, LC_ALL="C.UTF-8")
    launcher = root / "app.app/Contents/Resources/runtime/cli/bin/dsh"
    launcher.write_text(f'#!/bin/sh\necho $$ >> "$SPARE_LOG/boots"\nexec "{dsh}" "$@"\n')
    provider = {"displayName": "Gateway", "api": "openai-completions", "baseURL": f"{url}/v1",
                "apiKeyEnv": "GATEWAY_KEY", "models": [{"id": "big", "contextWindow": 1000000, "maxTokens": 4096}]}
    (root / "dsh/cordis.patch.yml").write_text(
        json.dumps([{"id": "llm-pi-ai", "config": {"providers": {"gateway": provider}}}]))
    (root / "work/marker.txt").write_text("MARKER\n")
    (root / "work/.env").write_text("FROM_DOTENV=yes\n")
    (root / "work/AGENTS.md").write_text("Project rule: be brief.\n")
    return made


def launch(made, **env):
    window = made.window(without=["TERM_SESSION_ID"], HERDR_PANE_ID="mine", **env)
    window.shows("● ready")
    return window


def session(made):
    """What the model was sent and what the tool answered, without the times and IDs of the run."""
    Model.seen.clear()
    window = launch(made)
    outcome = made.last()
    window.child.send("go\r")
    window.shows("all done")
    window.shows("● ready")
    seen = list(Model.seen)
    window.quit()
    text = json.dumps(seen, indent=1)
    text = re.sub(r"\d{4}-\d\d-\d\d[T ]\d\d:\d\d(:\d\d)?(\.\d+)?Z?", "TIME", text)
    return outcome, re.sub(r"rust-\d+-\d+", "SESSION", text)


def check_parity(binary, dsh, root, url):
    made = world(binary, dsh, root, url)
    try:
        outcome, cold = session(made)
        assert outcome.startswith("cold"), outcome
        made.spare()
        outcome, warm = session(made)
        assert outcome == "warm", outcome
        assert "dotenv=yes pane=mine gone=" in cold and "wrote" in cold, cold[-3000:]
        if cold != warm:
            pairs = zip(cold.splitlines(), warm.splitlines())
            raise AssertionError("\n".join(f"cold {a}\nwarm {b}" for a, b in pairs if a != b)[:6000])
        return f"parity: {len(cold)} bytes of requests and tool results are identical"
    finally:
        made.close()


def add_reminder(root, seconds):
    """Writes the store another Harness process would, with one active reminder; returns its bytes."""
    stored = root / "dsh/storages/schedule.json"
    stored.parent.mkdir(parents=True, exist_ok=True)
    at = time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(time.time() + seconds))
    row = {"record": {"kind": "at", "id": "schedule-a", "title": "t", "prompt": "p", "scheduledAt": at},
           "target": {"kind": "new", "create": {}}, "involvedSessionIds": [], "status": "active"}
    stored.write_text(json.dumps({"unit": {"name": "schedule", "version": 2}, "global": None,
                                  "tables": {"tasks": {"schedule-a": row}}}))
    return stored, stored.read_bytes()


def check_new_reminder(binary, dsh, root, url):
    """A reminder another process adds while a spare waits falls due, and outlives the spare."""
    made = world(binary, dsh, root, url)
    try:
        launch(made).quit()
        spare = made.spare()
        holder = holder_of(spare)
        stored, before = add_reminder(root, 2)
        time.sleep(4)
        assert stored.read_bytes() == before, "the idle spare wrote the store when the reminder fell due"
        started = time.time()
        gone(spare, "spare Harness", 20)
        gone(holder, "holder")
        assert stored.read_bytes() == before, "the spare wrote the store while shutting down"
        assert made.file("refused").read_text().endswith("schedule.json changed")
        window = launch(made)
        assert made.last().startswith("cold: no spare was waiting; "), made.last()
        window.quit()
        assert "schedule-a" in json.loads(stored.read_bytes())["tables"]["tasks"]
        return f"new reminder: untouched when due and after the spare retired, {time.time() - started:.0f} s later"
    finally:
        made.close()


def check_reminders(binary, dsh, root, url):
    made = world(binary, dsh, root, url)
    stored, before = add_reminder(root, 3600)
    try:
        window = launch(made)
        until(lambda: made.file("refused"), "the refusal")
        assert made.file("refused").read_text() == "reminders are scheduled", made.file("refused").read_text()
        gone(made.rows("boots")[1], "refused Harness")
        window.quit()
        until(lambda: len(made.rows("boots")) == 3, "the attempt on quitting")
        for pid in made.rows("boots"):
            gone(pid, "Harness")
        assert stored.read_bytes() == before
        return "reminders: no spare was kept and the reminder is untouched"
    finally:
        made.close()


def measure(binary, dsh, root, url, rounds):
    """Process start to a ready session, by dshrs's own clock, with a listing that takes LISTING_DELAY."""
    lines = []
    for model in ("gateway/big", "deepseek-official/deepseek-v4-flash"):
        (root / model.split("/")[0]).mkdir()
        made = world(binary, dsh, root / model.split("/")[0], url, model)
        log = root / "phases"
        made.env["DSHRS_PHASE_LOG"] = str(log)
        times = {"cold": [], "warm": []}

        def taken(window):
            """Microseconds from `main` to Ready; the log is written on exit."""
            pid = str(window.child.pid)
            window.quit()
            rows = [line.split("\t") for line in log.read_text().splitlines()]
            return next(int(row[4]) for row in rows if row[1:3] == [pid, "ready_applied"]) / 1000

        try:
            for _ in range(rounds):
                times["cold"].append(taken(launch(made, DSHRS_WARM_START="off")))
            launch(made).quit()
            for _ in range(rounds):
                spare = made.spare()
                window = launch(made)
                assert made.last() == "warm", made.last()
                times["warm"].append(taken(window))
                gone(spare, "spare Harness")
            assert ("deepseek" in model) == (Model.listings > 0), "the listing was not simulated"
            for kind, all_ms in times.items():
                lines.append(f"{model} {kind}: median {statistics.median(all_ms):.0f} ms, "
                             f"range {min(all_ms):.0f}-{max(all_ms):.0f}, n={rounds}")
        finally:
            made.close()
    return "\n".join(lines)


if __name__ == "__main__":
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_port}"
    rounds = int(sys.argv[3]) if len(sys.argv) > 3 else 5

    def run(check):
        with tempfile.TemporaryDirectory(prefix="ds-", dir="/tmp", ignore_cleanup_errors=True) as root:
            print(check(sys.argv[1], sys.argv[2], Path(root).resolve(), url), flush=True)

    # Waiting for a spare to retire takes seconds; measure undisturbed.
    with ThreadPoolExecutor(1) as pool:
        waiting = pool.submit(run, check_new_reminder)
        run(check_parity)
        run(check_reminders)
        waiting.result()
    run(lambda *args: measure(*args, rounds))
