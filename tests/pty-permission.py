"""Drive permission selection in a real PTY against a test-only Harness policy."""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

MOCK = Path(__file__).with_name("mock-permission-sdk.py").resolve()
PICKER = "Permission presets"
CONCEALED_REFUSED = "Slash commands must be visible, single-line text"
ESC, DOWN, ENTER = "\x1b", "\x1b[B", "\r"
ALT_P = "\x1bp"
ALT_P_KITTY = "\x1b[112;3u"
CTRL_SHIFT_P = "\x1b[112;6u"
CTRL_G = "\x07"
FORBIDDEN = ("Enable ", "This removes Harness sandbox restrictions", "Ctrl+Y", "Confirm allow")


class Terminal:
    def __init__(self, child, home):
        self.child = child
        self.home = home
        self.screen = pyte.Screen(116, 40)
        self.stream = pyte.ByteStream(self.screen)
        self.raw = bytearray()

    def text(self):
        return "\n".join(line.rstrip() for line in self.screen.display)

    def pump(self, timeout):
        try:
            data = self.child.read_nonblocking(65536, timeout=timeout)
        except pexpect.TIMEOUT:
            return False
        self.raw.extend(data)
        self.stream.feed(data)
        return True

    def wait(self, predicate, what):
        deadline = time.monotonic() + 12
        while not predicate():
            remaining = deadline - time.monotonic()
            assert remaining > 0, (
                f"waiting for {what}:\n{self.text()}\n"
                f"applications: {self.records('applications')}\n"
                f"native mutations: {self.records('mutations')}\n"
                f"refreshes: {self.records('refreshes')}\nSDK queries: {self.records('queries')}"
            )
            self.pump(min(remaining, 0.05))

    def shows(self, text):
        self.wait(lambda: text in self.text(), repr(text))

    def hides(self, text):
        self.wait(lambda: text not in self.text(), f"{text!r} to close")

    def quiet(self):
        # Wait for a complete frame and an idle poll between deliberate taps.
        deadline = time.monotonic() + 4
        while self.pump(0.15):
            assert time.monotonic() < deadline, self.text()

    def send(self, text):
        payload = text.encode()
        assert self.child.send(payload) == len(payload), repr(text)

    def line(self, text):
        self.send(text + ENTER)

    def records(self, name):
        log = self.home / f"{name}.jsonl"
        return [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []

    def applications(self):
        return [request["value"] for request in self.records("applications")]

    def assert_permission_io(self, requested, *, dispatched=None):
        if dispatched is None:
            dispatched = requested
        assert self.applications() == requested, self.records("applications")
        assert self.records("mutations") == dispatched, self.records("mutations")
        assert self.records("refreshes") == requested, self.records("refreshes")
        assert not self.records("queries"), self.records("queries")

    def check_permission_io(self, requested, *, dispatched=None):
        self.quiet()
        self.assert_permission_io(requested, dispatched=dispatched)

    def has_badge(self, value):
        # Match the right-aligned badge, not a value mentioned in the toast.
        return re.search(rf"(?<=  ){re.escape(value)}(?: • |$)", self.screen.display[-1].rstrip()) is not None

    def ready_with_badge(self, value):
        self.wait(lambda: "● ready" in self.screen.display[-1] and self.has_badge(value),
                  f"authoritative permission badge {value!r}")

    def no_badge(self, *values):
        assert not any(self.has_badge(value) for value in values), self.text()

    def ready(self):
        self.shows("● ready")

    def open_picker(self, current, command="/permissions"):
        self.line(command)
        self.shows(PICKER)
        self.wait(lambda: any("▌" in line and current in line and "✓ current" in line
                              for line in self.screen.display), f"{current!r} focused/current")

    def expect_change(self, value):
        self.ready_with_badge(value)
        self.no_confirmation()

    def no_confirmation(self):
        text = self.text()
        for marker in FORBIDDEN:
            assert marker not in text, f"unexpected confirmation UI {marker!r}:\n{text}"

    def clear_draft(self, *, staged=False):
        self.send("\x03")
        self.shows("Enter to send" if staged else "Type a message")

    def command_consumed(self):
        self.wait(lambda: "Type a message" in self.text() or "Enter steer" in self.text(),
                  "permission command consumed")


@contextmanager
def launch(binary, *, profile="sdk", no_bridge=False, scenario=""):
    # Do not inherit any DSH/XDG variables, credentials, or model settings. The
    # mock executable is explicit and every file it uses is in this scratch root.
    with tempfile.TemporaryDirectory(prefix="perm-", dir="/tmp") as scratch:
        root = Path(scratch)
        for name in ("home", "dsh", "work", "run", "tmp"):
            (root / name).mkdir()
        home = root / "home"
        args = ["--dsh", str(MOCK), "--profile", profile, "--home", str(root / "dsh"),
                "--model", "fixture/fixture"]
        if no_bridge:
            args.append("--no-bridge")
        child = pexpect.spawn(binary, args, cwd=root / "work", dimensions=(40, 116), env={
            "PATH": os.environ["PATH"], "TERM": "xterm-kitty", "VISUAL": "true", "DSHRS_WHALE": "off", "LC_ALL": "C.UTF-8", "HOME": str(home),
            "XDG_CONFIG_HOME": str(home / "config"), "XDG_DATA_HOME": str(home / "data"),
            "XDG_CACHE_HOME": str(home / "cache"), "XDG_STATE_HOME": str(home / "state"),
            "XDG_RUNTIME_DIR": str(root / "run"), "TMPDIR": str(root / "tmp"),
            "PTY_PERMISSION_PROFILE": profile, "PTY_PERMISSION_SCENARIO": scenario,
        }, timeout=10)
        term = Terminal(child, home)
        child.delaybeforesend = None
        try:
            term.ready()
            term.shows("Type a message")
            assert b"\x1b[>15u" in term.raw, "keyboard event types were not requested"
            yield term
            child.send("\x03\x04\x04")
            child.expect(pexpect.EOF)
            term.raw.extend(child.before)
            child.close()
            assert child.exitstatus == 0, child.exitstatus
            assert (home / "clean-shutdown").is_file(), "mock never received Harness shutdown"
            assert not term.records("queries"), "permissions used the SDK query route"
            for enable, disable in ((b"\x1b[?1049h", b"\x1b[?1049l"), (b"\x1b[?2004h", b"\x1b[?2004l"),
                                    (b"\x1b[>15u", b"\x1b[<1u")):
                assert 0 <= term.raw.rfind(enable) < term.raw.rfind(disable), (enable, disable)
        except Exception:
            for log in (root / "tmp").glob("dshrs-*.log"):
                print(log.read_text(), file=sys.stderr)
            raise
        finally:
            child.close(force=True)


def hold_list(tui, token, command):
    (tui.home / "hold-next-list").write_text(token)
    tui.line(command)
    tui.wait((tui.home / f"list-{token}-started").exists, "pending Harness preset read")
    tui.quiet()
    return tui.home / f"list-{token}-release"


def exercise(binary):
    with launch(binary) as tui:
        expected = []

        def unchanged():
            tui.check_permission_io(expected)

        def changed(value):
            expected.append(value)
            tui.expect_change(value)
            unchanged()

        # The advertised plural and both compatibility aliases open one live
        # catalog with the current row marked.
        for command in ("/permissions", "/permission", "/权限"):
            tui.open_picker("Workspace write", command=command)
            for label in ("Read-only", "Full access", "Audit profile", "Custom open", "Unattended"):
                tui.shows(label)
            tui.send(ESC)
            tui.hides(PICKER)
            tui.clear_draft()
            unchanged()

        # Choosing the current row is a no-op; a direct command naming it does
        # not send a mutation either.
        tui.open_picker("Workspace write")
        tui.send(ENTER)
        tui.hides(PICKER)
        tui.shows("Permissions: workspace-write")
        tui.command_consumed()
        unchanged()
        tui.line("/permissions workspace-write")
        tui.shows("Permissions: workspace-write")
        tui.command_consumed()
        unchanged()

        # One Enter applies an unrestricted row; there is no second dialog.
        tui.open_picker("Workspace write")
        tui.send(DOWN + ENTER)
        tui.hides(PICKER)
        changed("danger-full-access")
        tui.no_confirmation()
        tui.command_consumed()

        # An exact alias applies directly through the same read/apply path.
        tui.line("/权限 custom-open")
        changed("custom-open")
        tui.command_consumed()

        # Alt+P applies the next live preset in configured order and wraps.
        tui.send(ALT_P)
        changed("unattended")
        tui.line("/permissions workspace-write")
        changed("workspace-write")
        tui.command_consumed()

        # Repeated presses while the live read is outstanding are ignored, not
        # queued; one release applies exactly one next preset.
        (tui.home / "hold-next-list").write_text("cycle")
        tui.send(ALT_P)
        tui.wait((tui.home / "list-cycle-started").exists, "cycle catalog read")
        tui.send(ALT_P + ALT_P)
        tui.quiet()
        (tui.home / "list-cycle-release").touch()
        changed("danger-full-access")
        tui.send(CTRL_G)  # Ctrl+G opens $EDITOR and must not cycle permissions.
        tui.quiet()
        unchanged()

        # An unfinished prompt and staged attachment survive a live change.
        (tui.home.parent / "work" / "staged.gif").write_bytes(b"GIF89a")
        tui.line("/image staged.gif")
        tui.shows("staged.gif")
        tui.send("PTY_KEEP_DRAFT")
        tui.send(ALT_P_KITTY)  # danger-full-access -> audit
        changed("audit")
        tui.shows("PTY_KEEP_DRAFT")
        tui.shows("staged.gif")
        tui.send("\x15")  # Remove the draft line, keep the staged chip.
        tui.wait(lambda: "PTY_KEEP_DRAFT" not in tui.text(), "unfinished draft cleared")
        tui.line("/detach")
        tui.shows("Removed 1 staged attachment(s)")
        unchanged()

        # Invalid names leave policy and draft alone.
        for suffix in ("not-configured", "read-only extra"):
            command = f"/permissions {suffix}"
            tui.line(command)
            tui.shows(f"Unknown permission preset: {suffix}")
            tui.shows(f"› {command}")
            tui.send("\x03")
            tui.hides(f"› {command}")
            unchanged()

        # A deliberately submitted single-line paste uses the same validated
        # read/apply path and consumes only its own draft.
        tui.send(f"\x1b[200~{'/permissions danger-full-access'}\x1b[201~\r")
        changed("danger-full-access")
        tui.command_consumed()
        tui.line("/permissions audit")
        changed("audit")
        tui.command_consumed()

        # Concealed or multiline paste content never dispatches a command.
        tui.send("\x1b[200~\n\n\n/permissions danger-full-access\x1b[201~\r")
        tui.shows(CONCEALED_REFUSED)
        tui.quiet()
        unchanged()
        tui.send("\x03")
        tui.wait(lambda: "Type a message" in tui.text(), "concealed draft cleared")

        # A read that is dismissed before its reply cannot apply later.
        release = hold_list(tui, "abandoned", "/permissions read-only")
        tui.send("\x1b[27;1:1u\x1b[27;1:3u")
        tui.clear_draft()
        release.touch()
        tui.open_picker("Audit profile")
        tui.send(ESC)
        tui.hides(PICKER)
        tui.clear_draft()
        tui.ready_with_badge("audit")
        tui.no_badge("workspace-write", "read-only")
        unchanged()


def authoritative_status(binary):
    with launch(binary, scenario="status-hold") as tui:
        tui.open_picker("Workspace write")
        tui.send(ESC)
        tui.hides(PICKER)
        tui.clear_draft()
        tui.ready_with_badge("workspace-write")
        release = hold_list(tui, "direct", "/permissions read-only")
        assert PICKER not in tui.text(), tui.text()
        tui.check_permission_io([])
        release.touch()
        tui.shows("fixture/intent-barrier")
        tui.no_badge("workspace-write", "read-only")
        assert "Permissions: read-only" not in tui.text(), tui.text()
        (tui.home / "release-read-only").touch()
        tui.wait((tui.home / "read-only-status-started").exists, "session/info after native success")
        tui.quiet()
        tui.no_badge("workspace-write", "read-only")
        assert "Permissions: read-only" not in tui.text(), tui.text()
        (tui.home / "release-status").touch()
        tui.ready_with_badge("read-only")
        tui.shows("Permissions: read-only")
        tui.check_permission_io(["read-only"])


def running_turn(binary):
    with launch(binary, scenario="running") as tui:
        tui.open_picker("Workspace write")
        tui.shows("Working")
        tui.send(ESC)
        tui.hides(PICKER)
        tui.send("\x15")  # Ctrl+C would interrupt the turn.
        tui.shows("Enter steer")
        tui.line("/permissions read-only")
        tui.wait(lambda: tui.has_badge("read-only"), "effective read-only during the turn")
        tui.shows("Working")
        tui.send(CTRL_SHIFT_P)  # Ctrl+Shift+P fallback for non-U.S. Option layouts.
        tui.wait(lambda: tui.has_badge("workspace-write"), "effective workspace-write during the turn")
        tui.shows("Working")
        tui.assert_permission_io(["read-only", "workspace-write"])


def stale_metadata(binary):
    with launch(binary) as tui:
        tui.open_picker("Workspace write")
        tui.ready_with_badge("workspace-write")
        # The visible Audit row was ordinary when listed. Change the live row
        # without notifying the UI, then apply; the bridge must reject it.
        (tui.home / "widen-audit").touch()
        tui.send(DOWN + DOWN + ENTER)
        tui.shows("change not confirmed")
        tui.ready_with_badge("workspace-write")
        tui.check_permission_io(["audit"], dispatched=[])
        apply, = tui.records("applications")
        assert {key: value for key, value in apply.items() if key != "sessionId"} == {
            "revision": "fixture-ordinary", "value": "audit", "sandbox": "read-only", "approval": "ask",
        }, apply
        tui.no_confirmation()
        tui.clear_draft()

        # A fresh direct read sees the widened bundle and one Enter applies it.
        tui.line("/permissions audit")
        tui.ready_with_badge("audit")
        tui.check_permission_io(["audit", "audit"], dispatched=["audit"])
        tui.command_consumed()
        tui.line("/permissions workspace-write")
        tui.ready_with_badge("workspace-write")
        tui.check_permission_io(
            ["audit", "audit", "workspace-write"], dispatched=["audit", "workspace-write"]
        )


def uncertain_status(binary, scenario, *, effective=None, status_message=None):
    with launch(binary, scenario=scenario) as tui:
        tui.open_picker("Workspace write")
        tui.send(ESC)
        tui.hides(PICKER)
        tui.clear_draft()
        tui.ready_with_badge("workspace-write")
        tui.line("/permissions audit")
        tui.shows("fixture/late-intent")  # Delivered only after the apply reply and refresh request.
        tui.no_badge("workspace-write", "audit", "read-only")
        assert "Permissions: audit" not in tui.text(), tui.text()
        (tui.home / "release-status").touch()
        if status_message is not None:
            tui.shows(status_message)
        if effective is not None:
            tui.ready_with_badge(effective)
        else:
            tui.ready()
            tui.no_badge("workspace-write", "audit", "read-only")
        assert "Permissions: audit" not in tui.text(), tui.text()
        # A trailing SDK intent still must not override a verified value or
        # make an unavailable projection look verified after settlement.
        (tui.home / "send-post-status-intent").touch()
        tui.shows("fixture/post-status-intent")
        tui.check_permission_io(["audit"])
        if effective is not None:
            tui.ready_with_badge(effective)
            tui.no_badge("workspace-write", "audit")
        else:
            tui.no_badge("workspace-write", "audit", "read-only")


def unsupported(binary, **options):
    with launch(binary, **options) as tui:
        for command in ("/permissions", "/permission read-only", "/permissions danger-full-access"):
            tui.line(command)
            tui.shows("Permission presets need the Harness bridge" if options.get("no_bridge")
                      else "Could not read permission presets:")
            tui.quiet()
            # The no-bridge toast contains the picker title, but a quiet PTY
            # no longer implies the toast has expired. Escape here would clear
            # the very draft this case checks, rather than closing a picker.
            if command == "/permissions" and not options.get("no_bridge") and PICKER in tui.text():
                tui.send(ESC)
                tui.hides(PICKER)
            tui.shows(f"› {command}")
            tui.no_confirmation()
            tui.check_permission_io([])
            tui.clear_draft()


if __name__ == "__main__":
    executable = str(Path(sys.argv[1]).resolve(strict=True))
    exercise(executable)
    authoritative_status(executable)
    running_turn(executable)
    stale_metadata(executable)
    uncertain_status(
        executable,
        "partial-known",
        effective="read-only",
        status_message="Permissions: read-only · change not confirmed",
    )
    uncertain_status(
        executable,
        "partial-unavailable",
        status_message="Permission status unavailable",
    )
    uncertain_status(
        executable,
        "success-unknown",
        status_message="Effective permissions not verified",
    )
    unsupported(executable, profile="unsupported")
    unsupported(executable, no_bridge=True)
    print("PASS: permission picker, aliases, one-Enter unrestricted selection, running-turn switching, "
          "stale metadata rejected, uncertain outcomes refreshed without trusting SDK intent, "
          "Alt+P draft/staging preserved and successful commands consumed, "
          "unsupported Harness policy fails closed")
