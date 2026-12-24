"""PTY regression: pending steers stay next to the composer and only
Harness's authoritative confirmation enters the transcript.

Drives the debug frontend over a scripted SDK + bridge in four scenarios:
- confirm: submitting -> pending -> receipt -> old-stream deltas/commit ->
  claimed -> authoritative user/message. Before the receipt the composer shows
  no duplicate draft, the pending row shows the text once, and the old stream is
  never mistaken for consumption. Claiming is not consumption: it shows a
  text-labeled claimed row with no transcript copy until the durable
  user/message, which is published exactly once.
- rewrite: the durable user/message has rewritten identity and content; only
  the authoritative text enters the transcript, never the original pending text.
- reject: claim then durable turn/end blocked with no user/message; no false
  transcript copy appears and the hidden draft is restored in the composer.
- order: external prepend and middle inserts keep pending rows in Harness
  next-step order through claim and confirmation, each transcript copy once.

Run: /tmp/dshrs-pty-venv/bin/python tests/pty-steer-pending.py target/debug/dshrs
Requires pexpect + pyte. Uses an isolated temporary HOME and DSH_HOME.
"""
import json
import os
from pathlib import Path
import sys
import tempfile
import time

import fake_clipboard  # noqa: F401
import pexpect
import pyte

MOCK = Path(__file__).with_name("mock-steer-pending-sdk.py").resolve()
COLS, ROWS = 80, 30
FRAME_END = b"\x1b[?2026l"
LOCAL_TEXT = {
    "confirm": "PLEASE-STEER",
    "rewrite": "ORIGINAL-STEER",
    "reject": "REJECT-ME",
    "order": "FIRST-ORDER",
}
DURABLE_STEERS = {"confirm": 1, "rewrite": 1, "reject": 0, "order": 3}

screen = pyte.Screen(COLS, ROWS)
stream = pyte.ByteStream(screen)
raw = bytearray()


def reset_screen():
    global screen, stream, raw
    screen = pyte.Screen(COLS, ROWS)
    stream = pyte.ByteStream(screen)
    raw = bytearray()


def pump(child, timeout=0.05):
    try:
        data = child.read_nonblocking(65536, timeout=timeout)
    except pexpect.TIMEOUT:
        return
    except pexpect.EOF as error:
        raise AssertionError(
            f"frontend exited during the fixture:\n{text()}\n{bytes(raw[-500:])!r}"
        ) from error
    raw.extend(data)
    stream.feed(data)


def cells(y):
    return [screen.buffer[y][x].data for x in range(COLS)]


def text():
    return "\n".join("".join(cells(y)).rstrip() for y in range(ROWS))


def wait(child, predicate, what, timeout=15):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        pump(child)
        if raw.endswith(FRAME_END) and predicate():
            return
    raise AssertionError(f"timed out waiting for {what}:\n{text()}")


def shows(child, needle):
    wait(child, lambda: needle in text(), repr(needle))


def hides(child, needle):
    wait(child, lambda: needle not in text(), f"no {needle!r}")


def drain(child, seconds=0.4):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        pump(child)


def row_of(needle):
    for y, row in enumerate(screen.display):
        if needle in row:
            return y
    raise AssertionError(f"{needle!r} not on screen:\n{text()}")


def composer_top():
    for y, row in enumerate(screen.display):
        if row.startswith("╭"):
            return y
    raise AssertionError(f"composer not on screen:\n{text()}")


def touch(home, gate):
    (Path(home) / f"steer-{gate}").touch()


def has_draft(label):
    return any(f"│ › {label}" in row for _, row in enumerate(screen.display))


def assert_no_draft(label):
    assert not has_draft(label), f"composer still shows duplicate draft:\n{text()}"


def assert_pending_geometry(base_composer, label, ongoing):
    """Pending row is directly above activity and below ongoing output."""
    assert composer_top() == base_composer, text()
    activity = base_composer - 1
    pending = row_of(label)
    assert pending == base_composer - 2, (
        f"pending row {pending} != activity-1 ({base_composer - 2}):\n{text()}"
    )
    assert pending + 1 == activity
    assert row_of(ongoing) < pending, text()
    return pending


def run_confirm(child, home):
    child.send("PLEASE-STEER\r")
    shows(child, "↳ steer · submitting  PLEASE-STEER")
    # The pending row is the single visible copy before the receipt: the
    # composer hides the recoverable draft instead of duplicating it.
    assert_no_draft("PLEASE-STEER")
    assert text().count("PLEASE-STEER") == 1, text()
    base_composer = composer_top()
    assert_pending_geometry(base_composer, "↳ steer · submitting", "LIVE-PARAGRAPH-THREE")
    assert "PLEASE-STEER ↳ steer" not in text(), text()

    # Durable insertion -> accepted/pending, still waiting for the receipt and
    # still showing the text once outside the composer.
    touch(home, "insert")
    shows(child, "↳ steer · pending  PLEASE-STEER")
    assert "↳ steer · submitting" not in text(), text()
    assert_no_draft("PLEASE-STEER")
    assert text().count("PLEASE-STEER") == 1, text()
    assert_pending_geometry(base_composer, "↳ steer · pending", "LIVE-PARAGRAPH-THREE")

    # Bridge receipt clears the hidden recovery; the pending row remains once
    # and the composer stays clear.
    touch(home, "receipt")
    drain(child, 0.3)
    assert_no_draft("PLEASE-STEER")
    assert "↳ steer · pending  PLEASE-STEER" in text(), text()
    assert text().count("PLEASE-STEER") == 1, text()
    assert_pending_geometry(base_composer, "↳ steer · pending", "LIVE-PARAGRAPH-THREE")

    # More old-stream deltas arrive while the steer is pending: anchored, clean.
    touch(home, "deltas")
    shows(child, "OLD-STREAM-DELTA-2")
    assert text().count("PLEASE-STEER") == 1, text()
    assert "PLEASE-STEER ↳ steer" not in text(), text()
    assert_pending_geometry(base_composer, "↳ steer · pending", "OLD-STREAM-DELTA-2")

    # Old stream commits: still pending, never consumed by a reply/stream end.
    touch(home, "commit")
    wait(
        child,
        lambda: "COMMITTED-STREAM-ONE" in text()
        and "LIVE-PARAGRAPH-ONE" not in text()
        and "OLD-STREAM-DELTA-2" not in text(),
        "old stream committed",
    )
    assert "↳ steer · pending  PLEASE-STEER" in text(), text()
    assert text().count("PLEASE-STEER") == 1, text()
    assert "PLEASE-STEER ↳ steer" not in text(), text()
    assert_pending_geometry(base_composer, "↳ steer · pending", "COMMITTED-STREAM-ONE")

    # Claim splice marks claimed; it does NOT commit the original text.
    touch(home, "claim")
    shows(child, "↳ steer · claimed  PLEASE-STEER")
    assert "PLEASE-STEER ↳ steer" not in text(), text()
    assert text().count("PLEASE-STEER") == 1, text()
    assert_no_draft("PLEASE-STEER")
    assert_pending_geometry(base_composer, "↳ steer · claimed", "COMMITTED-STREAM-ONE")

    # Authoritative user/message confirms once and removes the claimed row.
    touch(home, "confirm")
    wait(
        child,
        lambda: "PLEASE-STEER ↳ steer" in text()
        and "↳ steer · claimed" not in text(),
        "confirmed steer in transcript",
    )
    drain(child)
    final = text()
    assert final.count("PLEASE-STEER ↳ steer") == 1, final
    assert final.count("PLEASE-STEER") == 1, final
    assert "↳ steer · submitting" not in final, final
    assert "↳ steer · pending" not in final, final
    assert "↳ steer · claimed" not in final, final
    assert composer_top() == base_composer, final
    final_row = row_of("PLEASE-STEER ↳ steer")
    assert row_of("COMMITTED-STREAM-ONE") < final_row < base_composer - 1, final
    assert row_of("FIRST-REPLY") < final_row, final


def run_rewrite(child, home):
    child.send("ORIGINAL-STEER\r")
    shows(child, "↳ steer · submitting  ORIGINAL-STEER")
    assert_no_draft("ORIGINAL-STEER")
    assert text().count("ORIGINAL-STEER") == 1, text()
    base_composer = composer_top()
    touch(home, "insert")
    shows(child, "↳ steer · pending  ORIGINAL-STEER")
    assert_no_draft("ORIGINAL-STEER")
    assert text().count("ORIGINAL-STEER") == 1, text()
    touch(home, "receipt")
    drain(child, 0.3)
    touch(home, "claim")
    shows(child, "↳ steer · claimed  ORIGINAL-STEER")
    assert "ORIGINAL-STEER ↳ steer" not in text(), text()
    assert text().count("ORIGINAL-STEER") == 1, text()
    touch(home, "confirm")
    wait(
        child,
        lambda: "REWRITTEN-STEER ↳ steer" in text()
        and "↳ steer · claimed" not in text(),
        "rewritten authoritative steer in transcript",
    )
    drain(child)
    final = text()
    assert "ORIGINAL-STEER" not in final, final
    assert final.count("REWRITTEN-STEER ↳ steer") == 1, final
    assert "↳ steer · pending" not in final and "↳ steer · claimed" not in final, final
    assert composer_top() == base_composer, final
    assert row_of("FIRST-REPLY") < row_of("REWRITTEN-STEER ↳ steer") < base_composer - 1, final


def run_reject(child, home):
    child.send("REJECT-ME\r")
    shows(child, "↳ steer · submitting  REJECT-ME")
    assert_no_draft("REJECT-ME")
    assert text().count("REJECT-ME") == 1, text()
    base_composer = composer_top()
    touch(home, "insert")
    shows(child, "↳ steer · pending  REJECT-ME")
    assert_no_draft("REJECT-ME")
    assert text().count("REJECT-ME") == 1, text()
    touch(home, "receipt")
    drain(child, 0.3)
    touch(home, "claim")
    shows(child, "↳ steer · claimed  REJECT-ME")
    assert "REJECT-ME ↳ steer" not in text(), text()
    assert text().count("REJECT-ME") == 1, text()
    # Pre-step rejection ends the turn blocked with no durable user/message.
    touch(home, "reject")
    wait(
        child,
        lambda: "│ › REJECT-ME" in text() and "↳ steer · claimed" not in text(),
        "hidden draft restored after rejection",
    )
    drain(child)
    final = text()
    assert "REJECT-ME ↳ steer" not in final, final
    assert "↳ steer · pending" not in final and "↳ steer · claimed" not in final, final
    assert "│ › REJECT-ME" in final, final
    assert final.count("REJECT-ME") == 1, final
    assert composer_top() == base_composer, final


def run_order(child, home):
    child.send("FIRST-ORDER\r")
    shows(child, "↳ steer · pending  FIRST-ORDER")
    assert_no_draft("FIRST-ORDER")
    assert text().count("FIRST-ORDER") == 1, text()
    base_composer = composer_top()
    touch(home, "prepend")
    shows(child, "↳ steer · pending  PREPEND-STEER")
    touch(home, "middle")
    shows(child, "↳ steer · pending  MIDDLE-STEER")
    wait(
        child,
        lambda: all(
            f"↳ steer · pending  {label}" in text()
            for label in ["PREPEND-STEER", "MIDDLE-STEER", "FIRST-ORDER"]
        )
        and row_of("PREPEND-STEER") < row_of("MIDDLE-STEER") < row_of("FIRST-ORDER"),
        "pending rows in Harness next-step order",
    )
    for label in ["PREPEND-STEER", "MIDDLE-STEER", "FIRST-ORDER"]:
        assert text().count(label) == 1, text()
    assert row_of("FIRST-ORDER") < base_composer - 1, text()
    assert composer_top() == base_composer, text()
    assert_no_draft("FIRST-ORDER")

    touch(home, "claim")
    wait(
        child,
        lambda: text().count("↳ steer · claimed") == 3
        and "↳ steer · pending" not in text(),
        "claimed rows in order",
    )
    assert row_of("PREPEND-STEER") < row_of("MIDDLE-STEER") < row_of("FIRST-ORDER"), text()
    assert "PREPEND-STEER ↳ steer" not in text(), text()
    assert "MIDDLE-STEER ↳ steer" not in text(), text()
    assert "FIRST-ORDER ↳ steer" not in text(), text()

    touch(home, "confirm")
    wait(
        child,
        lambda: "FIRST-ORDER ↳ steer" in text()
        and "↳ steer · claimed" not in text(),
        "confirmed ordered steers in transcript",
    )
    drain(child)
    final = text()
    for label in ["PREPEND-STEER", "MIDDLE-STEER", "FIRST-ORDER"]:
        assert final.count(f"{label} ↳ steer") == 1, final
        assert final.count(label) == 1, final
    assert (
        row_of("PREPEND-STEER ↳ steer")
        < row_of("MIDDLE-STEER ↳ steer")
        < row_of("FIRST-ORDER ↳ steer")
        < base_composer - 1
    ), final
    assert composer_top() == base_composer, final


RUNNERS = {
    "confirm": run_confirm,
    "rewrite": run_rewrite,
    "reject": run_reject,
    "order": run_order,
}


def run_scenario(binary, scenario):
    reset_screen()
    with tempfile.TemporaryDirectory(prefix=f"dshrs-steer-{scenario}-") as home:
        env = {
            "PATH": os.environ["PATH"],
            "HOME": home,
            "DSH_HOME": home,
            "TERM": "xterm-256color",
            "LC_ALL": "C.UTF-8",
            "PYTHONDONTWRITEBYTECODE": "1",
            "STEER_SCENARIO": scenario,
        }
        child = pexpect.spawn(
            binary,
            ["--dsh", str(MOCK), "--profile", "sdk", "--home", home, "--model", "fixture/fixture"],
            dimensions=(ROWS, COLS),
            env=env,
            timeout=10,
        )
        child.delaybeforesend = None
        try:
            wait(child, lambda: "Type a message" in text(), "composer ready")
            child.send("/enter steer\r")
            shows(child, "Enter steers the running turn")
            child.send("PTY_STEER_HOLD\r")
            if scenario == "confirm":
                wait(
                    child,
                    lambda: "FIRST-REPLY" in text() and "LIVE-PARAGRAPH-THREE" in text(),
                    "committed reply and live stream",
                )
            else:
                wait(child, lambda: "FIRST-REPLY" in text(), "committed reply")
            RUNNERS[scenario](child, home)

            child.send("\x03\x04\x04")
            child.expect(pexpect.EOF, timeout=10)
            child.close()
            assert child.exitstatus == 0, child.exitstatus
        finally:
            if child.isalive():
                child.close(force=True)
        outbound = json.loads((Path(home) / "steer-outbound.json").read_text())
        assert outbound["queries"] == 1, outbound
        assert outbound["steers"] == 1, outbound
        assert outbound["durable_steers"] == DURABLE_STEERS[scenario], outbound
        assert outbound["steer_params"]["text"] == LOCAL_TEXT[scenario], outbound
        assert outbound["steer_params"]["sessionId"], outbound


for name in ["confirm", "rewrite", "reject", "order"]:
    run_scenario(sys.argv[1], name)
    print(f"PASS[{name}]")
print(
    "PASS: pending steer stays single-copy and anchored, tracks Harness order, "
    "confirms only authoritative content, and restores a rejected draft"
)
