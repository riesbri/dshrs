"""Shared helpers for scripted SDK fixtures; mirrors the pinned Harness event order (recorded from 0.2.2-rc.5, unchanged in 0.3.0-rc.5)."""
import json
import sys
import threading

LOCK = threading.Lock()


class Session:
    def __init__(self):
        self.seq = 0

    def send(self, frame):
        with LOCK:
            print(json.dumps({"jsonrpc": "2.0", **frame}), flush=True)

    def event(self, session, kind, data):
        with LOCK:
            self.seq += 1
        self.send({"method": "session.event", "params": {
            "sessionId": session, "event": {"type": kind, "seq": self.seq, "time": 0, "data": data}}})

    def status(self, session, status):
        self.send({"method": "session.status", "params": {"sessionId": session, "status": status}})

    def admit(self, session, text):
        """What Harness emits before answering session/query with a prompt receipt."""
        content = [{"type": "text", "text": text}]
        self.event(session, "agent/inbox/spliced", {"target": "next-turn", "start": 0, "inserted": [{"content": content}]})
        self.status(session, "running")
        self.event(session, "turn/start", {"turn": 1})
        self.event(session, "agent/inbox/spliced", {"target": "next-turn", "start": 0, "removedCount": 1, "inserted": []})

    def reply(self, session, blocks, usage=None):
        data = {"message": {"role": "assistant", "content": blocks}}
        if usage:
            data["usage"] = usage
        self.event(session, "assistant/message", data)

    def finish(self, session):
        self.event(session, "turn/end", {"turn": 1, "reason": {"kind": "completed"}})
        self.status(session, "idle")


class Bridge:
    """The bridge plugin's end of the private socket, for scripted fixtures.

    Rust passes its generated patch to Harness as the final `--patch PATH` and
    listens on `bridge.sock` beside it. Live stream deltas (`session/stream`)
    reach the frontend only through this socket; on SDK stdout they are not
    part of the protocol and are ignored, so a fixture that streams must use
    this. Requests from the frontend are answered on a daemon thread: scripted
    `handlers` first, then Work's watch is accepted with an empty dashboard
    and every other method gets a
    JSON-RPC "method not found" error, which the frontend reports as an
    unavailable feature.
    """

    def __init__(self, argv, handlers=None):
        if argv[-2:-1] != ["--patch"]:
            raise SystemExit(f"this fixture needs the dshrs bridge; no --patch in {argv[1:]}")
        import socket
        from pathlib import Path

        self.lock = threading.Lock()
        self.attempts = {}
        self.handlers = handlers or {}
        self.socket = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.socket.connect(str(Path(argv[-1]).with_name("bridge.sock")))
        self.send({"method": "bridge/ready", "params": {"version": 6, "commands": []}})
        threading.Thread(target=self._serve, daemon=True).start()

    def send(self, frame):
        line = json.dumps({"jsonrpc": "2.0", **frame}) + "\n"
        with self.lock:
            self.socket.sendall(line.encode())

    def stream(self, session, kind, text=None, *, seq=None):
        """Start takes the next append offset, End takes the committed message seq."""
        params = {"sessionId": session, "kind": kind}
        if kind == "start":
            assert seq is not None
            self.attempts[session] = f"{session}:{seq}"
            params["startOffset"] = seq
        if kind == "end":
            assert seq is not None
            params["outcome"] = {"kind": "committed", "eventType": "assistant/message", "seq": seq}
        params["attemptId"] = self.attempts[session]
        if text is not None:
            params["text"] = text
        self.send({"method": "session/stream", "params": params})
        if kind == "end":
            del self.attempts[session]

    def _serve(self):
        with self.socket.makefile("rb") as frames:
            for line in frames:
                request = json.loads(line)
                method, ident = request.get("method"), request.get("id")
                if method is None or ident is None:
                    continue
                if method in self.handlers:
                    self.send({"id": ident, "result": self.handlers[method](request.get("params") or {})})
                elif method == "work/watch":
                    self.send({"id": ident, "result": {
                        "sessionId": request["params"]["sessionId"], "available": True,
                        "revision": 0, "counts": {}}})
                else:
                    self.send({"id": ident, "error": {
                        "code": -32601, "message": f"{method} is not scripted in this fixture"}})


def requests():
    for line in sys.stdin:
        request = json.loads(line)
        yield request["method"], request["id"], request.get("params") or {}
