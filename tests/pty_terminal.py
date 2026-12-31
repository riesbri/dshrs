"""One emulated terminal around a dshrs child, shared by the PTY suites."""
import json
import time

import pexpect
import pyte


class Terminal:
    """`child` is a pexpect spawn; its mock SDK logs JSON lines to home/sdk.log."""

    def __init__(self, child, home, cols, rows):
        self.child = child
        self.home = home
        self.screen = pyte.Screen(cols, rows)
        self.stream = pyte.ByteStream(self.screen)
        self.raw = bytearray()

    def text(self):
        return "\n".join(line.rstrip() for line in self.screen.display)

    def pump(self, timeout=0.05):
        try:
            data = self.child.read_nonblocking(65536, timeout=timeout)
        except pexpect.TIMEOUT:
            return False
        self.raw.extend(data)
        self.stream.feed(data)
        return True

    def wait(self, predicate, what, timeout=12):
        deadline = time.monotonic() + timeout
        while not predicate():
            remaining = deadline - time.monotonic()
            assert remaining > 0, f"timed out waiting for {what}:\n{self.text()}\nlog: {self.log()}"
            self.pump(min(remaining, 0.05))

    def shows(self, text):
        self.wait(lambda: text in self.text(), repr(text))

    def quiet(self):
        # Let a decision panel arm after 500 ms of quiet following its frame.
        deadline = time.monotonic() + 4
        while self.pump(0.6):
            assert time.monotonic() < deadline, self.text()

    def send(self, text):
        payload = text.encode()
        assert self.child.send(payload) == len(payload), repr(text)

    def log(self):
        path = self.home / "sdk.log"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def answers(self):
        return [entry["answer"] for entry in self.log() if "answer" in entry]
