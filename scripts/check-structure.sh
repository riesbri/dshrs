#!/usr/bin/env bash
# Keeps Rust sources reviewable: production code per file stays under a limit
# and large test modules live in child files (src/foo/tests.rs).
# Lower MAX_PRODUCTION when the largest file shrinks; do not raise it to fit.
set -euo pipefail
cd "$(dirname "$0")/.."

MAX_PRODUCTION=2500
MAX_INLINE_TESTS=300

find src -name '*.rs' ! -name '*tests.rs' -exec awk \
  -v max="$MAX_PRODUCTION" -v inline="$MAX_INLINE_TESTS" '
  function report() {
    if (production > max) {
      printf "%s: %d production lines (limit %d): split it by responsibility\n", file, production, max
      failed = 1
    }
    if (tests > inline) {
      printf "%s: %d lines of inline tests (limit %d): move them to a child file\n", file, tests, inline
      failed = 1
    }
  }
  FNR == 1 { if (file) report(); file = FILENAME; production = tests = inside = 0; previous = "" }
  previous == "#[cfg(test)]" && /^(pub(\([a-z]+\))? )?mod [a-z_]+ \{/ { inside = 1 }
  { if (inside) tests++; else production++; previous = $0 }
  /^}/ { inside = 0 }
  END { report(); exit failed }
' {} +
