#!/usr/bin/env python3
"""End-to-end /settings PTY check against the real pinned Harness runtime.

Requires DSHRS_PINNED_RUNTIME pointing at an isolated install of the pinned
@deepseek-ai/dsh, pexpect and pyte. Each run uses fresh HOME/DSH_HOME/XDG/TMPDIR
with no provider credentials and no network calls.
"""
import json
import os
from pathlib import Path
import re
import shutil
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

ROOT = Path(__file__).resolve().parents[1]
ESC, DOWN, UP, ENTER = "\x1b", "\x1b[B", "\x1b[A", "\r"


class Terminal:
    def __init__(self, child, columns=120, rows=40):
        self.child = child
        self.screen = pyte.Screen(columns, rows)
        self.stream = pyte.ByteStream(self.screen)
        self.raw = bytearray()

    def text(self):
        return "\n".join(line.rstrip() for line in self.screen.display)

    def pump(self, timeout=0.1):
        try:
            data = self.child.read_nonblocking(65536, timeout=timeout)
        except pexpect.TIMEOUT:
            return False
        self.raw.extend(data)
        self.stream.feed(data)
        return True

    def wait(self, predicate, what):
        deadline = time.monotonic() + 20
        while not predicate():
            remaining = deadline - time.monotonic()
            assert remaining > 0, f"waiting for {what}:\n{self.text()}"
            self.pump(min(remaining, 0.1))

    def shows(self, text):
        self.wait(lambda: text in self.text(), repr(text))

    def hides(self, text):
        self.wait(lambda: text not in self.text(), f"{text!r} to close")


def patch_file(root):
    return root / "dsh/profiles/sdk/cordis.patch.yml"


def snap(tui, name):
    """Keep a screen for a look at the design: DSHRS_SNAPSHOTS=<directory>."""
    if directory := os.environ.get("DSHRS_SNAPSHOTS"):
        Path(directory, f"{name}.txt").write_text(tui.text())


def run(binary):
    runtime = os.environ.get("DSHRS_PINNED_RUNTIME")
    if not runtime or not Path(runtime, "node_modules/.bin/dsh").is_file():
        raise SystemExit("set DSHRS_PINNED_RUNTIME to an isolated pinned dsh install")
    runtime = Path(runtime).resolve()
    manifest = json.loads((ROOT / "distribution/compatibility.json").read_text())
    installed = json.loads((runtime / "node_modules/@deepseek-ai/dsh/package.json").read_text())["version"]
    assert installed == manifest["harness_version"], (installed, manifest["harness_version"])

    with tempfile.TemporaryDirectory(prefix="settings-pin-", dir="/tmp") as scratch:
        root = Path(scratch)
        for name in ("home/config", "home/data", "home/cache", "home/state", "work", "run", "tmp", "dsh"):
            (root / name).mkdir(parents=True, exist_ok=True)
        env = {
            "PATH": os.environ["PATH"],
            "TERM": "xterm-kitty",
            "LC_ALL": "C.UTF-8",
            "HOME": str(root / "home"),
            "DSH_HOME": str(root / "dsh"),
            "XDG_CONFIG_HOME": str(root / "home/config"),
            "XDG_DATA_HOME": str(root / "home/data"),
            "XDG_CACHE_HOME": str(root / "home/cache"),
            "XDG_STATE_HOME": str(root / "home/state"),
            "XDG_RUNTIME_DIR": str(root / "run"),
            "TMPDIR": str(root / "tmp"),
        }
        # Models to allow: a route that is only listed, never called.
        patch_file(root).parent.mkdir(parents=True)
        patch_file(root).write_text(json.dumps([{"id": "llm-pi-ai", "config": {"providers": {"probe-gw": {
            "api": "openai-completions", "baseURL": "http://127.0.0.1:9/v1", "apiKeyEnv": "PROBE_KEY",
            "models": [{"id": "vendor/flash", "name": "Probe Flash", "contextWindow": 200000},
                       {"id": "vendor/neon", "name": "Probe Neon", "contextWindow": 200000}],
        }}}}]))
        env["PROBE_KEY"] = "synthetic"
        args = [
            "--dsh", str(runtime / "node_modules/.bin/dsh"),
            "--profile", "sdk",
            "--home", str(root / "dsh"),
            "--model", "deepseek-official/deepseek-flash",
        ]
        child = pexpect.spawn(str(Path(binary).resolve()), args, cwd=root / "work",
                              env=env, dimensions=(40, 120), timeout=15)
        child.delaybeforesend = None
        tui = Terminal(child)
        patch = patch_file(root)
        try:
            tui.shows("● ready")
            tui.shows("Type a message")
            tui.child.send("/settings" + ENTER)
            tui.shows("DeepSeek · API key")
            tui.shows("DeepSeek · Account")
            assert tui.text().count("5,000 ms") >= 2, tui.text()
            tui.shows("Default")
            before = patch.read_text()
            assert "modelsTimeoutMs" not in before, before

            # Subagents: nothing allowed, then two models, then a default.
            tui.shows("Same as main session")
            tui.child.send(DOWN + ENTER)
            tui.shows("Allow a model first")
            tui.child.send(UP + ENTER)
            tui.shows("0 allowed")
            tui.child.send("probe")
            tui.shows("Probe Neon")
            snap(tui, "checklist")
            tui.child.send(ENTER)
            tui.wait(lambda: "[✓] Probe Flash" in tui.text() and "Saving" not in tui.text(), "a saved tick")
            tui.child.send(DOWN + ENTER)
            tui.wait(lambda: "2 allowed" in tui.text() and "Saving" not in tui.text(), "a second tick")
            snap(tui, "ticked")
            allowed = patch.read_text()
            assert "subagent-model-selection-settings" in allowed, allowed
            assert re.search(r"modelSelection:\s*true\b", allowed), allowed
            tui.child.send(ESC)
            tui.shows("Probe Flash, Probe Neon")
            tui.child.send(ENTER)
            tui.wait(lambda: "Refreshing" not in tui.text() and "2 allowed" in tui.text(), "every provider")
            snap(tui, "providers")
            tui.child.send(ESC)
            tui.shows("Default model")
            tui.child.send(DOWN + ENTER)
            tui.shows("Default subagent model")
            tui.child.send(DOWN * 2)
            tui.wait(lambda: "▌   Probe Neon" in tui.text(), "the second model")
            snap(tui, "default")
            tui.child.send(ENTER)
            tui.shows("Default model · Probe Neon")
            snap(tui, "browser")
            assert re.search(r"defaultModel:", patch.read_text()), patch.read_text()
            tui.child.send(DOWN)

            # The subagent limit: a typed number, a warning for many, a reset.
            tui.child.send(ENTER)
            tui.shows("Current: 8 at once · Default")
            tui.child.send("150")
            tui.shows("150 at once")
            tui.shows("That is a lot at once")
            snap(tui, "limit-warning")
            tui.child.send("\x7f" * 3 + "24")
            tui.wait(lambda: "24 at once" in tui.text() and "That is a lot" not in tui.text(), "a number without a warning")
            snap(tui, "limit")
            assert "maxActiveSubagents" not in patch.read_text(), patch.read_text()
            tui.child.send(ENTER)
            tui.shows("Updated Subagents · 24 at once · Custom")
            snap(tui, "limit-saved")
            assert re.search(r"maxActiveSubagents:\s*24\b", patch.read_text()), patch.read_text()
            tui.child.send(ENTER)
            tui.shows("Current: 24 at once · Custom")
            tui.child.send("8" + ENTER)
            tui.shows("Updated Subagents · 8 at once · Default")
            assert "maxActiveSubagents" not in patch.read_text(), patch.read_text()
            tui.child.send(DOWN)

            # API-key route: selector -> 300 ms -> persisted profile override.
            tui.child.send(ENTER)
            tui.shows("Current: 5,000 ms · Default")
            tui.shows("Fast fallback")
            tui.child.send(DOWN + ENTER)
            tui.shows("Updated DeepSeek · API key · 300 ms · Custom")
            after_set = patch.read_text()
            assert re.search(r"id:\s*llm-deepseek\b", after_set), after_set
            assert re.search(r"modelsTimeoutMs:\s*300\b", after_set), after_set
            assert "llm-deepseek-account" not in after_set, after_set

            # Reopen: current custom value; Default resets by unset (removes the row).
            tui.child.send(ENTER)
            tui.shows("Current: 300 ms · Custom")
            tui.child.send(UP + ENTER)
            tui.shows("Updated DeepSeek · API key · 5,000 ms · Default")
            after_reset = patch.read_text()
            assert "modelsTimeoutMs" not in after_reset, after_reset

            # Account route is independent; set 750 ms then reset by unset.
            tui.child.send("account")
            tui.wait(lambda: "⌕ account" in tui.text() and "DeepSeek · API key" not in tui.text(),
                     "account filter")
            tui.child.send(ENTER)
            tui.shows("DeepSeek · Account")
            tui.shows("Current: 5,000 ms · Default")
            tui.child.send(DOWN * 3 + ENTER)
            tui.shows("Updated DeepSeek · Account · 750 ms · Custom")
            account_set = patch.read_text()
            assert re.search(r"id:\s*llm-deepseek-account\b", account_set), account_set
            assert re.search(r"modelsTimeoutMs:\s*750\b", account_set), account_set
            assert "llm-deepseek\n" not in account_set or "modelsTimeoutMs" not in account_set.split("llm-deepseek-account")[0], account_set

            tui.child.send(ENTER)
            tui.shows("Current: 750 ms · Custom")
            tui.child.send(UP * 3 + ENTER)
            tui.shows("Updated DeepSeek · Account · 5,000 ms · Default")
            account_reset = patch.read_text()
            assert "modelsTimeoutMs" not in account_reset, account_reset
            tui.child.send(ESC)
            tui.hides("Model discovery timeout")
            child.send("\x04\x04")
            child.expect(pexpect.EOF)
            child.close()
            assert child.exitstatus == 0, child.exitstatus
        finally:
            try:
                child.close(force=True)
            except Exception:
                pass


if __name__ == "__main__":
    run(sys.argv[1])
    print("PASS: pinned Harness /settings shows both routes, sets and unsets each route "
          "independently, and preserves profile isolation")
