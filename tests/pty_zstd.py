#!/usr/bin/env python3
"""Decode the concatenated Zstandard frames used by pinned Harness session logs.

The pinned JSONL persistence backend appends one independently decodable frame
per batch. The ``zstandard`` package exposes the end of each frame through
``ZstdDecompressionObj.eof`` and the remaining bytes through ``unused_data``, so
the helper can decode one frame at a time without maintaining a frame-format
parser.

A live reader can observe an incomplete final append. With ``allow_torn=True``
that uncommitted tail is omitted; a settled reader passes ``allow_torn=False``
so a truncated journal fails instead of silently losing its last events.
"""

from pathlib import Path

import zstandard as zstd


def decompress_concatenated(path, *, allow_torn=False):
    """Decode every complete frame in ``path``; optionally omit a torn tail."""
    data = Path(path).read_bytes()
    if not data:
        return b""
    decompressor = zstd.ZstdDecompressor()
    remaining = data
    chunks = []
    while remaining:
        frame = decompressor.decompressobj()
        try:
            plaintext = frame.decompress(remaining)
        except zstd.ZstdError as error:
            raise ValueError(f"corrupt Zstandard session log {path}: {error}") from error
        if not frame.eof:
            if allow_torn:
                break
            raise ValueError(f"truncated Zstandard session log {path}")
        chunks.append(plaintext)
        remaining = frame.unused_data
    return b"".join(chunks)
