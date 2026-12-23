#!/usr/bin/env python3
"""Read pinned Harness session logs from a case-local DSH_HOME."""

import json

from pty_zstd import decompress_concatenated


def persisted_sessions(root, *, settled=False):
    """Read JSONL in this case's scratch DSH_HOME; never the user's logs.

    ``settled`` means the Harness process has exited, so a truncated Zstd
    journal is an error rather than a live append that may still be flushing.
    """
    sessions = {}
    for path in (root / "dsh/sessions").rglob("*.jsonl*"):
        if path.name.endswith(".jsonl.zstd"):
            # The published SDK profile writes concatenated Zstd frames by default.
            raw = decompress_concatenated(path, allow_torn=not settled)
        elif path.name.endswith(".jsonl"):
            raw = path.read_bytes()
        else:
            continue
        rows = [json.loads(line) for line in raw.splitlines()]
        if rows and rows[0].get("type") == "session" and rows[0].get("version") == 4:
            sessions[rows[0]["id"]] = rows[1:]
    return sessions
