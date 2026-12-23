# 0019: Claude Code's input conventions on Harness services

**Status:** Accepted. Extends the operations of [ADR 0003](0003-sdk-with-bridge-plugin.md).

## Context

People move between dshrs and Claude Code, and differing keys cost them drafts and time. Harness already has a file search, a skill registry and an Inbox that can remove a message by identity, but the SDK profile exposes none of them over stdio.

## Decision

- Follow Claude Code's composer conventions where Harness has the capability. Do not add what Harness lacks, such as rejecting an approval with a reason.
- Enter steers a running turn. A message with attachments is queued, because Harness steers with text only. If steer tracking is out of sync, Enter refuses rather than queue silently.
- **Queued prompts are removed by identity** through the live Inbox, both to clear them (`session/queue/clear`) and to edit them again (`session/queue/recall`):
  - Each is checked against the live Inbox first, so one that has started is never also returned.
  - Steers and injected context stay, except the steers that a recall names.
  - The first failure stops the operation and reports what was done.
  - Recall leaves prompts with attachments queued. A prompt from Harness's Remote API is removed only if its uploads can be retired too.
- `@` completion uses Harness's file search and inserts text only.
- Before the first prompt, the slash menu lists the launch directory's skills without opening a session, which would leave an empty one behind.
- Display preferences live in dshrs's `config.json`.
- `--continue` uses Harness's session list. Harness records creation, not last use, so dshrs also keeps the last session of each directory (`last-sessions.json`: IDs and times, no content).

## Alternatives

- **`Inbox.clear()`:** also discards steers and injected context.
- **Clearing only the rows on screen:** hides prompts that would still run.
- **Loading Harness's session controller in the SDK profile:** a second Remote surface. If Harness does so itself, use its `updateQueue` instead.
- **Searching files or reading skill directories in Rust:** a second implementation of Harness's rules.

## Consequences

- The first `@` opens the session, because the search belongs to a live agent. Quitting then leaves an empty session, as `/attach` and `/model` do.
- Pin upgrades must rerun `tests/queue-harness.mjs` and the `completion` case of `tests/pty-harness.py`.
