"""Imported by every PTY suite: puts stand-ins for the clipboard tools first on
PATH, so a run never reads or overwrites the user's clipboard. dshrs finds
these tools through PATH only. TEXT holds what was copied, or what to paste."""
import atexit
import os
from pathlib import Path
import shutil
import tempfile

_ROOT = Path(tempfile.mkdtemp(prefix="fake-clipboard-"))
atexit.register(shutil.rmtree, _ROOT, ignore_errors=True)
TEXT = _ROOT / "text"
BIN = _ROOT / "bin"
BIN.mkdir()

_WRITE = f'cat > "{TEXT}.$$" && mv "{TEXT}.$$" "{TEXT}"'
_READ = f'cat "{TEXT}" 2>/dev/null'
# No stand-in has an image.
for _name, _script in {
    "osascript": "exit 1",
    "pbcopy": _WRITE,
    "pbpaste": _READ,
    "wl-copy": _WRITE,
    "wl-paste": f'case "$*" in *image/*) exit 1;; esac\n{_READ}',
    "xclip": f'case "$*" in *image/*) exit 1;; *-in*) {_WRITE};; *) {_READ};; esac',
}.items():
    _tool = BIN / _name
    _tool.write_text(f"#!/bin/sh\n{_script}\n")
    _tool.chmod(0o755)
os.environ["PATH"] = f"{BIN}{os.pathsep}{os.environ.get('PATH', os.defpath)}"
