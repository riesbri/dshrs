# Contributing

Bug reports, ideas and pull requests are welcome. For anything larger than a small fix, open an issue first so we can agree on the approach. Report vulnerabilities through the [security policy](SECURITY.md), not in public issues.

[AGENTS.md](AGENTS.md) has the project's rules, for people and coding agents alike. Read it and the [architecture](docs/architecture.md) before you change code.

## Set up

You need Rust 1.95 or newer with rustfmt and Clippy, Node.js 24.22.3+ (24.x) or 26.13.1+ (26.x) with npm, and Python 3. On Linux, install `pkg-config` and `libasound2-dev` too. The terminal suites need the Python packages `pexpect` and `pyte`.

```sh
cargo build --locked
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-targets --all-features
scripts/check-structure.sh
node --test tests/*-bridge.mjs
```

`scripts/check-native.sh` runs everything that does not need a real Harness. On macOS, `git config core.hooksPath .githooks` runs it before each push. [Testing](docs/testing.md) describes every suite.

**Never test against your own Harness home.** Use a disposable directory: `dshrs --dsh PATH --home DIR --model PROVIDER/MODEL`.

## Pull requests

- Keep each one to a single concern, with a regression test for changed behaviour.
- Say what changes for users, which checks you ran and on which platform.
- For terminal or subprocess changes, check cancellation, terminal restoration and child-process cleanup.
- Update the docs and the `Unreleased` section of the [changelog](CHANGELOG.md) when behaviour changes.
- Back performance claims with measurements of a real workload.
- Record the source and license of anything you import ([provenance](docs/provenance.md)).

Record a decision as an [ADR](docs/adr/README.md) when it is durable, not obvious and expensive to reverse.

## Harness version bumps

dshrs supports one Harness version at a time. Changing it is a reviewed upgrade.

1. Update the Harness version, source commit, Node.js range and compatibility ID in [`distribution/compatibility.json`](distribution/compatibility.json), and `COMPATIBILITY_ID` in `src/bridge.rs`. Tests and workflows read the version from the manifest.
2. [Install that version](docs/testing.md#against-the-pinned-harness) in an isolated directory.
3. Run the upgrade gate and every pinned suite. Review any change to [`distribution/harness-gate.json`](distribution/harness-gate.json) in the same pull request.
4. Update the docs that name the version, and the changelog.

## Releases

Maintainers set the same version in `Cargo.toml` and `distribution/compatibility.json`, date the changelog entry and push a `v*` tag. The release workflow checks the versions, builds and tests every platform, runs the pinned Harness gate, and publishes the archives with checksums and attestations.
