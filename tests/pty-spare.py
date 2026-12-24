"""Warm start (docs/adr/0020): python3 tests/pty-spare.py /absolute/path/to/dshrs.

Drives the real binary against a scripted Harness installed as a stand-in
desktop app. A window must get either the waiting Harness or its own, never a
broken one, and no process may outlive its purpose. Cases have separate homes
and run in parallel.
"""
import json
import os
import select
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import fake_clipboard  # noqa: F401
import pexpect
import pyte

HERE = Path(__file__).resolve().parent
PLIST = "<dict><key>CFBundleShortVersionString</key><string>0.3.0-rc.4</string></dict>"


def alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return "Z" not in subprocess.run(["ps", "-o", "stat=", "-p", str(pid)], capture_output=True, text=True).stdout


def until(check, what, timeout=15):
    end = time.time() + timeout
    while time.time() < end:
        value = check()
        if value:
            return value
        time.sleep(0.02)
    raise AssertionError(f"timed out waiting for {what}")


class World:
    """One isolated home with its stand-in app."""

    def __init__(self, binary, root, **env):
        self.binary, self.root = binary, root
        for name in ("home", "dsh", "work", "other", "log", "data", "run", "tmp"):
            (root / name).mkdir()
        app = root / "app.app/Contents"
        for name, text in {
            "Info.plist": PLIST,
            "MacOS/DeepSeek Harness": "#!/bin/sh\nexit 1\n",
            "Resources/runtime/cli/bin/dsh": f'#!/bin/sh\nexec "{sys.executable}" "{HERE}/mock-spare-sdk.py" "$@"\n',
        }.items():
            (app / name).parent.mkdir(parents=True, exist_ok=True)
            (app / name).write_text(text)
            (app / name).chmod(0o755)
        # Already shared with Desktop, so dshrs has nothing to add to it.
        (root / "dsh/cordis.patch.yml").write_text("- id: llm-pi-ai\n")
        self.env = {
            "PATH": os.environ["PATH"], "HOME": str(root / "home"), "DSH_HOME": str(root / "dsh"),
            "XDG_DATA_HOME": str(root / "data"), "XDG_STATE_HOME": str(root / "data"),
            "XDG_RUNTIME_DIR": str(root / "run"), "TMPDIR": str(root / "tmp"), "TERM": "xterm-256color",
            "DSHRS_DESKTOP_APP": str(root / "app.app"), "DSHRS_MODEL": "fixture/fixture",
            "SPARE_LOG": str(root / "log"), "HERDR_PANE_ID": "first", "TERM_SESSION_ID": "first", **env}
        self.windows = []

    def rows(self, name):
        path = self.root / "log" / name
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def file(self, name):
        found = [path for path in self.root.glob(f"data/dshrs/**/spare/{name}")]
        return found[0] if found else None

    def last(self):
        return self.file("last").read_text()

    def spare(self):
        """The PID of the Harness that is waiting, once its holder listens."""
        until(lambda: self.file("socket"), "a spare")
        return self.rows("boots")[-1]

    def window(self, cwd="work", without=(), **env):
        env = {name: value for name, value in {**self.env, **env}.items() if name not in without}
        window = Window(self, env, self.root / cwd)
        self.windows.append(window)
        return window

    def doctor(self):
        out = subprocess.run([self.binary, "doctor"], env=self.env, capture_output=True, text=True).stdout
        return next(line for line in out.splitlines() if line.startswith("Warm start:"))

    def close(self):
        for window in self.windows:
            window.child.close(force=True)
        # A waiting spare is meant to outlive every window; end it here.
        for pid in self.rows("boots"):
            if alive(pid):
                holder = int(subprocess.run(["ps", "-o", "ppid=", "-p", str(pid)], capture_output=True, text=True).stdout or 0)
                for owned in (holder, pid):
                    if owned > 1:
                        try:
                            os.kill(owned, signal.SIGKILL)
                        except ProcessLookupError:
                            pass


class Window:
    def __init__(self, world, env, cwd):
        self.world, self.screen = world, pyte.Screen(100, 30)
        self.stream, self.raw = pyte.ByteStream(self.screen), bytearray()
        self.started = time.time()
        self.child = pexpect.spawn(world.binary, [], env=env, cwd=str(cwd), timeout=15, dimensions=(30, 100))

    def pump(self):
        try:
            data = self.child.read_nonblocking(65536, timeout=0.02)
            self.raw.extend(data)
            self.stream.feed(data)
        except pexpect.TIMEOUT:
            pass

    def shows(self, text):
        def check():
            self.pump()
            return any(text in line for line in self.screen.display)
        try:
            until(check, repr(text))
        except (AssertionError, pexpect.EOF) as error:
            raise AssertionError(f"{error}\n" + "\n".join(self.screen.display)) from None

    def ready(self):
        """Waits for a session and returns the row its Harness recorded."""
        before = self.started
        self.shows("Type a message")
        self.elapsed = time.time() - before
        return self

    def ask(self):
        """Sends a prompt; the reply names the Harness that answered."""
        self.child.send("hello\r")
        self.shows("reply from ")
        line = next(line for line in self.screen.display if "reply from " in line)
        return int(line.split("reply from ")[1].split()[0])

    def quit(self):
        self.child.send("/quit\r")
        self.child.expect(pexpect.EOF)
        self.raw.extend(self.child.before or b"")
        self.child.close()
        assert self.child.exitstatus == 0, self.child.exitstatus
        raw = bytes(self.raw)
        assert 0 <= raw.rfind(b"\x1b[?1049h") < raw.rfind(b"\x1b[?1049l"), "terminal not restored"


def gone(pid, role, timeout=5):
    try:
        until(lambda: not alive(pid), f"{role} {pid} to exit", timeout)
    except AssertionError as error:
        state = subprocess.run(["ps", "-o", "pid,ppid,pgid,stat,etime,command", "-p", str(pid)],
                               capture_output=True, text=True).stdout
        raise AssertionError(f"{error}\n{state}") from None


def holder_of(pid):
    return int(subprocess.run(["ps", "-o", "ppid=", "-p", str(pid)], capture_output=True, text=True).stdout)


def case_handover(world):
    first = world.window().ready()
    cold = first.ask()
    assert world.last().startswith("cold: no spare was waiting"), world.last()
    spare = world.spare()
    assert spare != cold
    # A second window takes it, with its own terminal identity.
    second = world.window(without=["TERM_SESSION_ID"], HERDR_PANE_ID="second").ready()
    assert second.ask() == spare
    assert world.last() == "warm", world.last()
    row = world.rows("sessions")[-1]
    assert (row["pid"], row["pane"], row["gone"]) == (spare, "second", None), row
    assert Path(row["cwd"]).samefile(world.root / "work"), row
    assert row["actual"] == row["cwd"], row
    holder = holder_of(spare)
    assert holder != second.child.pid
    until(lambda: len(world.rows("boots")) == 3, "the next spare")
    assert "ready or starting; last launch warm" in world.doctor(), world.doctor()
    second.quit()
    gone(spare, "spare Harness")
    gone(holder, "holder")
    first.quit()
    gone(cold, "cold Harness")
    # The third one still waits, privately, and serves a later window.
    third = world.spare()
    directory = world.file("socket").parent
    assert directory.stat().st_mode & 0o777 == 0o700
    window = world.window().ready()
    assert window.ask() == third
    window.quit()


def expect_cold(world, reason, change=lambda: None, **launch):
    spare = world.spare()
    change()
    window = world.window(**launch).ready()
    assert reason in world.last(), world.last()
    assert window.ask() != spare
    gone(spare, "spare Harness")
    # The next one fits this launch, so repeating it is warm.
    fresh = until(lambda: world.file("socket") and world.rows("boots")[-1], "the next spare")
    assert fresh != spare
    window.quit()


def case_changes(world):
    world.window().ready().quit()
    expect_cold(world, "another directory", cwd="other")
    expect_cold(world, "another directory")
    expect_cold(world, "variable DEEPSEEK_API_KEY changed", DEEPSEEK_API_KEY="secret-value")
    assert "secret-value" not in world.last()
    expect_cold(world, "variable DEEPSEEK_API_KEY changed")


def case_files(world):
    world.window().ready().quit()
    for name in ("work/.env", "dsh/.env", "dsh/cordis.patch.yml", "dsh/storages/schedule.json",
                 "dsh/profiles/sdk/cordis.patch.yml", "app.app/Contents/Resources/runtime/cli/bin/dsh"):
        path = world.root / name

        def write():
            path.parent.mkdir(parents=True, exist_ok=True)
            with path.open("a") as file:
                file.write("\n")

        expect_cold(world, f"{path.name} changed", write)
    # A directory replaced by another of the same name is not the same one.
    def replace():
        (world.root / "work").rename(world.root / "moved")
        (world.root / "work").mkdir()

    expect_cold(world, "the folder was moved or replaced", replace)


def case_frozen(world):
    world.window().ready().quit()
    spare = world.spare()
    os.kill(spare, signal.SIGSTOP)
    window = world.window().ready()
    assert "did not answer in time" in world.last(), world.last()
    assert window.elapsed < 3, window.elapsed
    assert window.ask() != spare
    gone(spare, "spare Harness")
    window.quit()
    # The holder itself can be the one that hangs.
    spare = world.spare()
    holder = holder_of(spare)
    os.kill(holder, signal.SIGSTOP)
    window = world.window().ready()
    assert "did not answer in time" in world.last(), world.last()
    assert window.ask() != spare
    os.kill(holder, signal.SIGCONT)
    gone(spare, "spare Harness")
    gone(holder, "holder")
    window.quit()


def case_crashes(world):
    world.window().ready().quit()
    # Harness dies while waiting, then its holder does.
    for victim in (lambda pid: pid, holder_of):
        spare = world.spare()
        holder = holder_of(spare)
        os.kill(victim(spare), signal.SIGKILL)
        gone(spare, "spare Harness")
        gone(holder, "holder")
        window = world.window().ready()
        assert world.last().startswith("cold: no spare was waiting"), world.last()
        assert window.ask() != spare
        window.quit()
    # The window dies while using it.
    spare = world.spare()
    holder = holder_of(spare)
    window = world.window().ready()
    assert window.ask() == spare
    os.kill(window.child.pid, signal.SIGKILL)
    gone(spare, "spare Harness")
    gone(holder, "holder")
    # The holder dies while a window uses its Harness: the session goes on.
    spare = world.spare()
    window = world.window().ready()
    assert window.ask() == spare
    os.kill(holder_of(spare), signal.SIGKILL)
    window.child.send("again\r")
    time.sleep(0.5)
    window.pump()
    assert alive(spare)
    window.quit()
    gone(spare, "spare Harness")


def case_stubborn(world):
    world.window().ready().quit()
    spare = world.spare()
    holder = holder_of(spare)
    window = world.window().ready()
    assert window.ask() == spare
    started = time.time()
    window.quit()
    assert time.time() - started < 5
    assert not alive(spare), "Harness outlived the window that quit"
    gone(holder, "holder")


def case_race(world):
    world.window().ready().quit()
    spare = world.spare()
    windows = [world.window() for _ in range(5)]
    served = [window.ready().ask() for window in windows]
    assert served.count(spare) == 1, (spare, served)
    assert len(set(served)) == 5, served
    for window in windows:
        window.quit()
    for pid in served:
        gone(pid, "Harness")


def case_refused(world):
    window = world.window().ready()
    pid = window.ask()
    until(lambda: world.file("refused"), "the refusal")
    assert "no spare; reminders are scheduled" in world.doctor(), world.doctor()
    window.quit()
    until(lambda: len(world.rows("boots")) == 3, "the attempt on quitting")
    for pid in world.rows("boots"):
        gone(pid, "Harness")
    assert world.file("socket") is None


def case_off(world):
    window = world.window().ready()
    window.quit()
    assert len(world.rows("boots")) == 1 and world.file("socket") is None
    assert "off (DSHRS_WARM_START)" in world.doctor()


def case_not_private(world):
    world.window().ready().quit()
    spare = world.spare()
    world.file("socket").parent.chmod(0o755)
    window = world.window().ready()
    assert window.ask() != spare
    window.quit()


def case_replaced(world):
    """A window whose directory was renamed must not leave a spare for the new one of that name."""
    window = world.window().ready()
    old = world.spare()
    os.kill(old, signal.SIGKILL)
    gone(old, "spare Harness")
    until(lambda: not world.file("socket"), "the holder to leave")
    (world.root / "work").rename(world.root / "moved")
    (world.root / "work").mkdir()
    window.quit()
    before = world.rows("boots")
    try:
        until(lambda: world.file("socket"), "a spare that should not exist", 2)
    except AssertionError:
        pass
    fresh = world.window().ready()
    served = fresh.ask()
    row = world.rows("sessions")[-1]
    assert row["pid"] == served and served not in before, (row, before)
    assert row["actual"] == row["cwd"], row
    assert world.last().startswith("cold"), world.last()
    # The new directory gets a spare of its own.
    spare = world.spare()
    second = world.window().ready()
    assert second.ask() == spare
    row = world.rows("sessions")[-1]
    assert row["actual"] == row["cwd"], row
    for one in (second, fresh):
        one.quit()


def case_log_rotated(world):
    """Diagnostics may be rotated or cleaned while a spare waits; a window must still start."""
    world.window().ready().quit()
    for change in (lambda log: log.rename(log.with_suffix(".1")), Path.unlink):
        spare = world.spare()
        holder = holder_of(spare)
        change(world.root / f"tmp/dshrs-{holder}.log")
        sessions = len(world.rows("sessions"))
        window = world.window().ready()
        served = window.ask()
        rows = world.rows("sessions")[sessions:]
        assert [row["pid"] for row in rows] == [served], (rows, served)
        window.quit()
        gone(spare, "spare Harness")
        gone(holder, "holder")


def usurp(world, backlog=5):
    """Replaces the waiting spare with a socket the test answers itself."""
    spare = world.spare()
    holder = holder_of(spare)
    path = world.file("socket")
    os.kill(holder, signal.SIGKILL)
    gone(holder, "holder")
    gone(spare, "spare Harness")
    path.unlink(missing_ok=True)
    server = socket.socket(socket.AF_UNIX)
    server.bind(str(path))
    server.listen(backlog)
    return server, path


def case_reminder(world):
    """A reminder added while a spare waits ends the spare, which leaves the reminder alone."""
    world.window().ready().quit()
    spare = world.spare()
    holder = holder_of(spare)
    path = world.root / "dsh/storages/schedule.json"
    path.parent.mkdir(parents=True)
    path.write_text('{"a new": "reminder"}')
    before = (path.read_bytes(), path.stat().st_mtime_ns)
    gone(spare, "spare Harness", 10)
    gone(holder, "holder")
    assert (path.read_bytes(), path.stat().st_mtime_ns) == before
    assert not world.file("socket")
    assert "no spare; " in world.doctor() and "schedule.json changed" in world.doctor(), world.doctor()
    window = world.window().ready()
    assert window.ask() != spare
    assert world.last().startswith("cold: no spare was waiting; "), world.last()
    window.quit()


def case_dies_claimed(world):
    """A spare that ends between its claim and `initialize` is replaced, and was sent nothing."""
    world.window().ready().quit()
    server, path = usurp(world)
    log = world.root / "tmp/usurped.log"
    log.touch()
    outcome = []

    def serve():
        peer, _ = server.accept()
        request = b""
        while not request.endswith(b"\n"):
            request += peer.recv(65536)
        path.unlink()
        input_read, input_write = os.pipe()
        output_read, output_write = os.pipe()
        ours, plugin = socket.socketpair(socket.AF_UNIX)
        with log.open("ab") as noise:
            offer = json.dumps({"received": "", "log": str(log)}).encode() + b"\n"
            passed = [input_write, output_read, plugin.fileno(), noise.fileno()]
            socket.send_fds(peer, [offer], passed)
            peer.shutdown(socket.SHUT_WR)  # What the window sees when Harness has exited.
            outcome.append(peer.recv(64))
        for one in (input_write, output_read, output_write):
            os.close(one)
        plugin.close()
        outcome.append(os.read(input_read, 65536))
        os.close(input_read)
        ours.close()
        peer.close()

    thread = threading.Thread(target=serve, daemon=True)
    thread.start()
    sessions = len(world.rows("sessions"))
    window = world.window().ready()
    served = window.ask()
    thread.join(5)
    server.close()
    assert outcome == [b'"taken"\n', b""], outcome
    assert [row["pid"] for row in world.rows("sessions")[sessions:]] == [served]
    assert world.last() == "cold: the spare ended", world.last()
    window.quit()


def case_dead_pipes(world):
    """Harness can let go of its pipes before its holder notices: nothing is sent, and it is ended."""
    world.window().ready().quit()
    for closed in ("both", "input", "output"):
        server, path = usurp(world)
        log = world.root / "tmp/usurped.log"
        log.touch()
        outcome = []

        def serve():
            peer, _ = server.accept()
            request = b""
            while not request.endswith(b"\n"):
                request += peer.recv(65536)
            path.unlink()
            input_read, input_write = os.pipe()
            output_read, output_write = os.pipe()
            ours, plugin = socket.socketpair(socket.AF_UNIX)
            if closed != "output":
                os.close(input_read)
            if closed != "input":
                os.close(output_write)
            # A process another case is starting may still hold copies.
            for end, dead in ((input_write, closed != "output"), (output_read, closed != "input")):
                poll = select.poll()
                poll.register(end, select.POLLIN)
                until(lambda: not dead or poll.poll(0), "the pipe to be dead")
            with log.open("ab") as noise:
                offer = json.dumps({"received": "", "log": str(log)}).encode() + b"\n"
                socket.send_fds(peer, [offer], [input_write, output_read, plugin.fileno(), noise.fileno()])
                outcome.append(peer.recv(64))
            for one in (input_write, output_read):
                os.close(one)
            plugin.close()
            # The holder is still connected; the window must be what lets go.
            peer.settimeout(3)
            outcome.append(peer.recv(64))
            if closed == "output":
                outcome.append(os.read(input_read, 65536))
                os.close(input_read)
            if closed == "input":
                os.close(output_write)
            ours.close()
            peer.close()

        thread = threading.Thread(target=serve, daemon=True)
        thread.start()
        sessions = len(world.rows("sessions"))
        window = world.window().ready()
        served = window.ask()
        thread.join(5)
        server.close()
        assert outcome[0] == b'"taken"\n' and not any(outcome[1:]), (closed, outcome)
        assert [row["pid"] for row in world.rows("sessions")[sessions:]] == [served], closed
        assert world.last() == "cold: the spare ended", world.last()
        window.quit()


def case_drops_pipes(world):
    """The same with a real holder, whose Harness would go on running without its pipes."""
    world.window().ready().quit()
    spare = world.spare()
    holder = holder_of(spare)
    (world.root / "log/hang-up").touch()
    sessions = len(world.rows("sessions"))
    window = world.window().ready()
    served = window.ask()
    assert served != spare
    assert [row["pid"] for row in world.rows("sessions")[sessions:]] == [served]
    gone(spare, "rejected Harness")
    gone(holder, "holder")
    window.quit()


def case_abandoned_claims(world):
    """Windows that connect and give up, or stall, do not put off looking for changes."""
    path = world.root / "dsh/storages/schedule.json"
    path.parent.mkdir(parents=True)
    for claim in (None, b'{"launch"'):
        path.unlink(missing_ok=True)
        world.window().ready().quit()
        spare = world.spare()
        holder = holder_of(spare)
        address = str(world.file("socket"))
        path.write_text('{"a new": "reminder"}')
        before = (path.read_bytes(), path.stat().st_mtime_ns)
        started = time.time()
        clients = []
        while alive(spare) and time.time() - started < 12:
            client = socket.socket(socket.AF_UNIX)
            clients.append(client)
            try:
                client.connect(address)
                if claim:
                    client.sendall(claim)  # Never finished, nor closed until the end.
                else:
                    client.close()
            except OSError:
                break  # It has gone.
            time.sleep(1.5)
        took = time.time() - started
        for client in clients:
            client.close()
        # Five seconds, one claim's limit and the test's own step.
        assert took < 9, f"still waiting after {took:.0f} s of claims {claim}"
        gone(spare, "spare Harness")
        gone(holder, "holder")
        assert (path.read_bytes(), path.stat().st_mtime_ns) == before
        assert "schedule.json changed" in world.doctor(), world.doctor()


def case_slow_holder(world):
    """The bound on waiting for a spare covers the whole claim, not each read."""
    world.env["DSHRS_WARM_START"] = "off"
    window = world.window().ready()
    baseline = window.elapsed
    window.quit()
    del world.env["DSHRS_WARM_START"]
    world.window().ready().quit()
    for behaviour in ("drips", "full"):
        server, path = usurp(world, 0 if behaviour == "full" else 5)
        done = threading.Event()
        clients = []

        def drip():
            peer, _ = server.accept()
            try:
                peer.sendall(b'{"received": "')
                while not done.wait(0.2):
                    peer.sendall(b"x")
            except OSError:
                pass

        if behaviour == "drips":
            threading.Thread(target=drip, daemon=True).start()
        else:
            for _ in range(8):
                client = socket.socket(socket.AF_UNIX)
                client.setblocking(False)
                clients.append(client)
                client.connect_ex(str(path))
        try:
            window = world.window().ready()
            assert world.last().startswith("cold"), world.last()
            assert window.elapsed < baseline + 2, (behaviour, window.elapsed, baseline)
            window.ask()
        finally:
            done.set()
            for one in (server, *clients):
                one.close()  # The next holder replaces the socket file.
        window.quit()


def case_doctor_text(world):
    """Notes hold file names, which may hold anything; doctor prints one plain line."""
    world.window().ready().quit()
    world.spare()
    world.file("last").write_text("cold: /tmp/a\x1b[31m\nWarm start: forged\u202e changed")
    out = subprocess.run([world.binary, "doctor"], env=world.env, capture_output=True, text=True).stdout
    line = world.doctor()
    assert "cold: /tmp/a" in line and "forged" in line, repr(line)
    assert not set("\x1b\u202e") & set(out), repr(line)


CASES = {
    case_handover: {}, case_changes: {}, case_files: {}, case_frozen: {}, case_crashes: {}, case_race: {},
    case_stubborn: {"SPARE_STUBBORN": "1"}, case_refused: {"SPARE_REFUSE": "1"},
    case_off: {"DSHRS_WARM_START": "off"}, case_not_private: {}, case_replaced: {}, case_log_rotated: {}, case_dies_claimed: {}, case_reminder: {},
    case_dead_pipes: {}, case_drops_pipes: {}, case_abandoned_claims: {}, case_slow_holder: {}, case_doctor_text: {},
}


def run(binary, case, env):
    # Short: the sockets below it must fit a sockaddr path.
    with tempfile.TemporaryDirectory(prefix="ds-", dir="/tmp", ignore_cleanup_errors=True) as root:
        world = World(binary, Path(root).resolve(), **env)
        try:
            case(world)
            return None
        except Exception as error:  # Report every case, not only the first.
            return f"{case.__name__}: {type(error).__name__}: {error}"
        finally:
            world.close()


if __name__ == "__main__":
    chosen = {case: env for case, env in CASES.items() if len(sys.argv) < 3 or case.__name__ in sys.argv[2:]}
    with ThreadPoolExecutor(4) as pool:
        failures = [f for f in pool.map(lambda item: run(sys.argv[1], *item), chosen.items()) if f]
    print("\n\n".join(failures) or f"warm start: {len(chosen)} cases passed")
    sys.exit(bool(failures))
