# 0014: Harness settings through an allowlist

**Status:** Accepted.

## Context

A few Harness settings are worth changing from the terminal, such as how long startup waits for DeepSeek's model list. Harness owns their meaning, defaults, layers and storage.

## Decision

- `/settings` reaches Harness through an allowlist on both sides of the bridge. A reviewed ID maps to one path and its valid values. Schemas, credentials, unrelated fields and raw errors never cross.
- A write carries the revision that was read, and Harness decides whether it applies. Reset removes the override instead of writing a default.
- Settings are read only when `/settings` opens.
- **Interface** settings (mouse mode and scroll speed) are presentation state. They live in dshrs's `config.json` and never cross the bridge.

### Subagent models

Harness's `sdk` profile does not load the row that holds these, so the bridge adds and edits it with `ctx.configEditor`. A save can touch two rows, which Harness writes one at a time:

- Both edits are checked first under Harness's profile lock. A stale revision or a higher layer leaves the profile as it was.
- If the second write fails, the first is taken back, unless another window has saved since. A row that was just added can only be switched off, not removed. A crash between the writes can leave only the first.
- A higher layer is found by reading the layers, not by comparing values: an overlay may repeat the profile's value and still win.

The bridge also adds the allowed models to the main agent's context, because an agent asked for one by name otherwise searched the workspace for it. It reports the model each subagent really runs on, which Harness's start event leaves out.

## Alternatives

- **One command per setting:** repeats loading, revisions, errors and reset each time.
- **A generic settings proxy or a form built from the schema:** exposes secrets and copies Harness's rules into Rust.
- **Editing `cordis.patch.yml` directly:** duplicates Harness's locking, validation and YAML handling.
- **Setting values from the launch overlay:** replaces the user's own row, which Harness then refuses to edit.

## Consequences

- [Adding a setting](../architecture.md#adding-a-harness-setting-to-settings) needs a row on each side and tests, but no new command or protocol.
- A value that differs from the profile file is shown as **External** and read-only. dshrs cannot tell an overlay from another window's change until a write is refused.
