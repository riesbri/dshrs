# Testing

No suite needs credentials. Every suite that starts a real Harness uses scratch home, state and temporary directories; never point a test at your own Harness home.

## Without Harness

| Command | Covers |
| --- | --- |
| `cargo test --locked --all-features` | Rust: wrapping, Markdown, composer, commands, state, wire codecs and rendered screens |
| `node --test tests/*-bridge.mjs` | The embedded bridge against fake Harness services |
| `python3 tests/pty-<name>.py "$PWD/target/debug/dshrs"` | The real binary in an emulated terminal, over a scripted SDK (`tests/mock-*-sdk.py`) |
| `python3 tests/fixture-release.py target/release/dshrs` | The installer and `setup`, `update` and `rollback`, with synthetic releases |
| `python3 tests/release-workflow.py` | That only a pushed tag can publish, and only after every gate |

`scripts/check-native.sh` runs the full native check: formatting, Clippy, tests, a release build, the bridge suites and, on Linux, the PTY suites. Most PTY suites are Linux-only.

Requirements for the PTY suites: Python 3 with `pexpect` and `pyte`, plus `zstandard` for the pinned gate. Each imports `tests/fake_clipboard.py` first, so none reaches your own clipboard; a new suite must too.

`tests/demo-sdk.py` plays a turn with reasoning, a tool call, todos and Markdown, for looking at the UI without a model.

## Against the pinned Harness

These suites run the exact version in [`distribution/compatibility.json`](../distribution/compatibility.json). Install it into an isolated directory:

```sh
scripts/install-pinned-harness.sh target/pinned
export DSHRS_PINNED_RUNTIME="$PWD/target/pinned"
```

| Command | Covers |
| --- | --- |
| `node --test tests/*-harness.mjs` | The bridge against real Harness services: settings, subagent models, limits, conversations and messages, schedules, custom providers, provider keys, compaction, queue, shell mode, plugin commands, context, saved-route restore and model data |
| `node --test tests/share-providers.mjs` | Sharing custom providers with the desktop app's profile |
| `python3 tests/pty-settings-pinned.py target/debug/dshrs` | `/settings` end to end |
| `python3 tests/pty-subagent-view.py target/debug/dshrs` | Opening, messaging and stopping subagents in the chat, and `/work`, end to end |
| `python3 tests/pty-shell.py target/debug/dshrs` | Shell mode end to end, with no model request |
| `python3 tests/pty-schedules.py target/debug/dshrs` | Schedules in the transcript and `/work` end to end |
| `python3 tests/pty-resume-model.py target/debug/dshrs` | Resume restores the saved model and effort in the UI and provider requests |
| `python3 tests/pty-harness.py target/debug/dshrs --runtime "$DSHRS_PINNED_RUNTIME" --upstream ../deepseek-harness` | The [PTY gate](../tests/pty-harness.md) |
| `python3 tests/spare-harness.py target/release/dshrs "$DSHRS_PINNED_RUNTIME/node_modules/.bin/dsh"` | Warm start: a spare behaves like a cold launch, and reminders rule it out |
| `node tests/harness-gate.mjs --runtime "$DSHRS_PINNED_RUNTIME" --binary target/release/dshrs --runs 3 --out target/harness-gate.json` | The upgrade gate |

The **upgrade gate** compares Harness with the reviewed contract in [`distribution/harness-gate.json`](../distribution/harness-gate.json): tools, providers, permissions, approvals, resume, cancellation and cleanup. It also records startup time, first-prompt latency and memory against generous limits; `--strict-perf` compares them more closely. See [Harness version bumps](../CONTRIBUTING.md#harness-version-bumps).

`tests/replay-harness.sh` starts the pinned Harness with a recorded model, for trying things by hand. The script lists its variables.
