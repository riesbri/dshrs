#!/usr/bin/env bash
# Full native validation for one target (default: the host target).
#
# CI runs this on every supported platform, and .githooks/pre-push on macOS.
set -euo pipefail
cd "$(dirname "$0")/.."

target="${1:-$(rustc -vV | sed -n 's/^host: //p')}"
bin="$PWD/target/$target/release/dshrs"

step() {
  if [[ -n "${GITHUB_ACTIONS:-}" ]]; then echo "::group::$*"; else printf '\n==> %s\n' "$*"; fi
  "$@"
  if [[ -n "${GITHUB_ACTIONS:-}" ]]; then echo "::endgroup::"; fi
}

step python3 -c 'import json,sys; m=json.load(open(sys.argv[1])); sys.exit(0 if sys.argv[2] in m["supported_platforms"] else 1)' \
  distribution/compatibility.json "$target"
step cargo fmt --check
step scripts/check-structure.sh
step cargo clippy --locked --all-targets -- -D warnings
step cargo test --locked
step cargo clippy --locked --all-targets --all-features -- -D warnings
step cargo test --locked --all-features
step cargo build --locked --all-features --release --target "$target"
# Fails when a dependency has no licence text to ship.
step sh -c 'scripts/third-party-licenses.py "$1" >/dev/null' sh "$target"
step node --check tests/work-fixture.mjs
step node --test tests/*-bridge.mjs
for file in tests/*-harness.mjs tests/harness-gate.mjs tests/share-providers.mjs src/bridge/share-providers.cjs; do
  step node --check "$file"
done

if [[ "$(uname -s)" == Linux ]]; then
  for t in smoke exit mouse mouse-clicks selection composer-selection chrome-selection plan reasoning permission subagent-approval paste editing evict idle theme sdk-stdin compaction transcript runs steer-pending find input-safety inspection settings claude-keys spare; do
    step /usr/bin/python3 "tests/pty-$t.py" "$bin"
  done
fi
step python3 tests/release-workflow.py
step python3 tests/fixture-release.py "$bin"
step "$bin" --version
