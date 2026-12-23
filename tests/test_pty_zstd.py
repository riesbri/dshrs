#!/usr/bin/env python3
"""Regression: decode a session log made of concatenated Zstandard frames."""

import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import pty_sessions
import pty_zstd


FIXTURE = Path(__file__).with_name("fixtures") / "concatenated-session.v4.jsonl.zstd"
EXPECTED_TYPES = ["session", "user/message", "assistant/message", "user/message"]


def rows(raw):
    return [json.loads(line) for line in raw.splitlines()]


class ConcatenatedZstdLogTest(unittest.TestCase):
    def write_log(self, data):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        path = Path(directory.name) / "session.v4.jsonl.zstd"
        path.write_bytes(data)
        return path

    def test_decodes_every_frame(self):
        decoded = pty_zstd.decompress_concatenated(FIXTURE)
        self.assertEqual([row["type"] for row in rows(decoded)], EXPECTED_TYPES)
        self.assertEqual(rows(decoded)[0]["version"], 4)
        self.assertEqual(rows(decoded)[0]["id"], "zstd-fixture")

    def test_live_read_omits_a_torn_final_append(self):
        path = self.write_log(FIXTURE.read_bytes() + b"\x28\xb5")
        decoded = pty_zstd.decompress_concatenated(path, allow_torn=True)
        self.assertEqual([row["type"] for row in rows(decoded)], EXPECTED_TYPES)

    def test_live_read_omits_output_from_a_torn_frame(self):
        # The final frame's checksum is missing. The library can expose its
        # plaintext, but a live reader must still discard that uncommitted frame.
        path = self.write_log(FIXTURE.read_bytes()[:-1])
        decoded = pty_zstd.decompress_concatenated(path, allow_torn=True)
        self.assertEqual([row["type"] for row in rows(decoded)], EXPECTED_TYPES[:-1])

    def test_settled_read_rejects_a_torn_final_append(self):
        path = self.write_log(FIXTURE.read_bytes() + b"\x28\xb5")
        with self.assertRaisesRegex(ValueError, "truncated Zstandard session log"):
            pty_zstd.decompress_concatenated(path)

    def test_corrupt_frame_fails_even_for_a_live_read(self):
        data = bytearray(FIXTURE.read_bytes())
        data[-1] ^= 0xFF
        with self.assertRaisesRegex(ValueError, "corrupt Zstandard session log"):
            pty_zstd.decompress_concatenated(self.write_log(bytes(data)), allow_torn=True)

    def test_persisted_sessions_reads_the_concatenated_log(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = root / "dsh/sessions/project/session.v4.jsonl.zstd"
            path.parent.mkdir(parents=True)
            path.write_bytes(FIXTURE.read_bytes())
            live = pty_sessions.persisted_sessions(root)
            settled = pty_sessions.persisted_sessions(root, settled=True)
        self.assertEqual(list(live), ["zstd-fixture"])
        self.assertEqual([row["type"] for row in live["zstd-fixture"]], EXPECTED_TYPES[1:])
        self.assertEqual(settled, live)

    def test_persisted_sessions_distinguishes_live_and_settled_torn_reads(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = root / "dsh/sessions/project/session.v4.jsonl.zstd"
            path.parent.mkdir(parents=True)
            path.write_bytes(FIXTURE.read_bytes() + b"\x28\xb5")
            live = pty_sessions.persisted_sessions(root)
            self.assertEqual(len(live["zstd-fixture"]), len(EXPECTED_TYPES) - 1)
            with self.assertRaisesRegex(ValueError, "truncated Zstandard session log"):
                pty_sessions.persisted_sessions(root, settled=True)


if __name__ == "__main__":
    unittest.main()
