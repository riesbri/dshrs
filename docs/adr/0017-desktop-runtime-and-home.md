# 0017: Run on DeepSeek Harness Desktop's runtime and home

**Status:** Accepted. 2026-12-22.

## Context

Most people are expected to install the official DeepSeek Harness Desktop app and add dshrs to it. A separate managed Harness with its own home gives them two sets of sessions, credentials and models, and needs Node.js and npm that Desktop users do not otherwise need.

Checked against Desktop 0.3.0-rc.4 on macOS ARM64, with isolated homes:

- The app bundles the complete `dsh` CLI at `Contents/Resources/runtime/cli/bin/dsh`. It runs `--profile sdk` with no Node.js on `PATH`. The app and its dsh always carry the same version.
- Sessions, credentials and workspaces belong to the Harness home. Several Harness processes can use one home; a session has one writer at a time, and a second one is refused until the first closes it.
- The `desktop` profile cannot be booted from outside the app, and each app launch authenticates only its own window, so dshrs cannot attach to the running app.
- Custom providers live in the active profile's `cordis.patch.yml`, so `desktop` and `sdk` do not see each other's. A home-level row outranks every profile, and Harness saves later edits to it.

## Decision

- Without `--dsh`, use Desktop's bundled CLI when the app is installed and the managed runtime otherwise. `DSHRS_HARNESS=desktop|managed` forces one; `DSHRS_DESKTOP_APP` names an app outside the Applications folders.
- Keep the `sdk` profile. With Desktop, use Harness's default home (`DSH_HOME`, else `~/.dsh`). The managed runtime keeps its separate `harness-home`.
- When the home patch has no `llm-pi-ai` row, create one from the providers the `desktop` and `sdk` profiles declare, Desktop winning a name clash. Do it on Desktop's runtime with Harness's own YAML and lock packages, never touch an existing row, and say so once in the transcript. Rows hold credential references, not secrets.
- With no saved model, start on Desktop's default model.
- The app updates itself. On a version other than the pinned one, start and show a warning rather than refuse.

## Consequences

- A Mac with the app needs no setup, Node.js or npm.
- An app update can reach users before dshrs has been tested with it. The pinned gate still defines what is supported.
- Someone who used the managed runtime and then installs Desktop switches homes. The first such launch says so once in the transcript, `dshrs doctor` keeps listing the earlier home, and `DSHRS_HARNESS=managed` returns to those sessions. Session import is not implemented.
- Desktop on Linux and Windows is not detected; pass its command with `--dsh`.
