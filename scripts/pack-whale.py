"""Regenerate the terminal whale from the pinned Harness package (requires dwebp).

Run from the repo root after scripts/install-pinned-harness.sh. The input is
MIT-licensed, copyright (c) 2026 DeepSeek; see NOTICE for the original source.
"""

import hashlib
import itertools
from pathlib import Path
import struct
import subprocess


ATLAS = Path('target/pinned/node_modules/@deepseek-ai/dsh-client-ui-brand-official/src/client/assets/breach-atlas.webp')
SHA256 = '6ab7c778b7085b0248525bd5640933eee2891c836ba33129a1bd6bbae80eaf63'
WIDTH, HEIGHT, COLUMNS = 192, 108, 12


def dots(rgb, frame):
    row, col = divmod(frame, COLUMNS)
    for y in range(HEIGHT):
        start = ((row * HEIGHT + y) * COLUMNS + col) * WIDTH * 3
        for i in range(start, start + WIDTH * 3, 3):
            # Red is the dot radius, green its opacity. Keep fine spray
            # visible at terminal resolutions, saturating the brightest foam.
            yield min(15, (rgb[i] * rgb[i + 1] + 600) // 1200)


def pack(samples):
    # One byte per run: 0nnnnnnn skips 1..128 transparent dots;
    # 1nnnvvvv draws 1..8 dots of intensity v. Runs may cross scanlines.
    for level, run in itertools.groupby(samples):
        length = sum(1 for _ in run)
        limit = 8 if level else 128
        while length:
            n = min(length, limit)
            yield (0x80 | ((n - 1) << 4) | level) if level else n - 1
            length -= n


if hashlib.sha256(ATLAS.read_bytes()).hexdigest() != SHA256:
    raise SystemExit('Unexpected whale atlas; check the pinned version and NOTICE')
ppm = subprocess.check_output(['dwebp', ATLAS, '-ppm', '-o', '-'])
header = b'P6\n2304 1296\n255\n'
if not ppm.startswith(header):
    raise SystemExit('Unexpected atlas dimensions or pixel format')
pixels = ppm[len(header):]
data = bytearray()
offsets = [0]
# Drop the transparent lead-in and tail. Frame 9 is the first visible ripple.
for frame in range(9, 111):
    data.extend(pack(dots(pixels, frame)))
    offsets.append(len(data))
index = struct.pack(f'<{len(offsets)}I', *offsets)
Path('src/whale/breach.bin').write_bytes(index + data)
