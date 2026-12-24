# 0024: Prompt history across sessions

**Status:** Proposed. 2026-12-24. Not implemented.

## Context

↑ and Ctrl+R reach the prompts of the current session only: at most 100, in memory, refilled from Harness's replay on resume. A new session starts empty. Claude Code keeps prompts per directory and shows this session's first.

[ADR 0001](0001-harness-ownership.md) forbids a second durable history in Rust, so this needs a decision.

What Harness offers, read from the types of 0.2.0-rc.1 and to be checked again on the pinned release:

- No prompt history as such.
- Every sent prompt is a `user/message` in its session's log.
- `sessionQuery`, which the bridge already uses for `/sessions <text>`, filters sessions by `cwd`, `parent` and creation time, and events by type. Its search needs a query, so listing recent prompts means reading a bounded tail of recent sessions.

Harness does not record prompts that were cleared and never sent, nor which part of a prompt was pasted.

## Options

1. **Read them from Harness.** One read-only bridge operation returns the latest prompts typed in this directory's other root sessions, newest first, capped by sessions, events, bytes and time. Nothing new is stored, and a session deleted in Harness takes its prompts with it.
2. **A history file in dshrs.** Fast, and keeps blocks and cleared drafts. It is a second copy of user content with its own retention, locking and deletion, against ADR 0001.
3. **Ask Harness for a prompt history service.** The cleanest owner, but on its schedule.
4. **Leave it per session.**

## Privacy

Prompts and pastes can hold secrets. Option 1 shows only what Harness already stores, though in more places: a prompt from one session appears in another of the same directory. Option 2 would also write text that was never sent. Either way, prompts from other directories must not appear without an explicit choice, and the log or diagnostics must never contain them.

## Recommendation

Option 1, and propose option 3 upstream.

- Read on the first ↑ past this session's oldest prompt, or when Ctrl+R opens, never at startup.
- List this session's prompts first and label the others in Ctrl+R.
- Skip subagent sessions, injected context and commands.
- Pastes come back by the rule for resumed prompts: in full when short and drawable, otherwise as a block.
- Keep the results in memory within the existing history bounds.

Cleared drafts stay in memory only.

## Consequences

- One more bridge operation, tested against the pinned Harness.
- Reading several session logs may be slow. Measure it with many large sessions before accepting this record.
- ↑ must not wait for Harness: until the answer arrives it stays on the oldest prompt.
