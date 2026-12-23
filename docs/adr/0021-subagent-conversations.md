# 0021: Subagent conversations in Work

**Status:** Accepted. 2026-12-23. Extends the Work dashboard of [ADR 0005](0005-work-dashboard.md).

## Context

`/work` showed what a subagent was doing as one word and the end of its latest reply. Its reasoning, tool calls and results were not visible anywhere, and a subagent that finished disappeared. Harness persists every local subagent as a session of its own, and the bridge already receives its live output.

## Decision

1. **Work shows the conversation.** Enter on a local subagent, a workflow member or a finished subagent opens it read-only: what it was told, its reasoning, replies and tool calls. `i` shows the facts Enter used to show. Esc goes back and never interrupts.
2. **One ordered channel.** `work/conversation {sessionId, childId, active}` follows one subagent. The bridge sends the log so far and the unfinished step in the same synchronous block in which it starts forwarding, then every later event and delta, all on its one socket. The frontend needs no sequence numbers and no merge with the SDK's own copy of these events, which it still ignores.
3. **Only this session's subagents.** The bridge opens a child only if Harness's `subagents.listDescendants` lists it under the watched session. This is not a general session reader. A finished child is read through `sessionQuery.observeSession`; it is never resumed and no lease is taken.
4. **Bounded.** At most 1,000 events when it opens, in one bridge message of at most 2 MiB as written, unfinished step included. An event over 256 KiB, and unfinished reasoning or text over 256 KiB each, keep their end and say that the rest was left out. At most 512 cells on screen; a notice above them says when older messages are missing. Only what is shown is sent. Closing the view drops it all. The bridge keeps the unfinished step of each running subagent, at most 256 Ki characters each of reasoning and text.
5. **Separate from the attached session.** The conversation has its own transcript and stream state inside Work. Its updates are Work events, which cannot carry an approval, usage, a route or a running state.
6. **Reasoning starts in full** here, whatever `/thinking` says, because it is the reason to open the view. `t` folds it.
7. **An approval or question closes Work**, as before. The conversation reopens when the last one is answered, if the session is still the same.

A forked subagent's log starts with a copy of its parent's. That part is left out, and the view says so.

## Alternatives

- **Attach to the subagent like a session:** resets the main session's state and takes a write lease.
- **Use the SDK's copy of the events:** needs no forwarding, but must then be joined with bridge history and deltas across two channels.
- **Longer output tails in the Work rows:** still no reasoning or tool results, and rendering would be written twice.

## Consequences

- Reasoning is what the provider returns: some send summaries, and some none.
- Subagents that run outside Harness have no conversation to show. Enter keeps showing their facts.
- A finished subagent's whole log is loaded to show its end, so a very long one can take a moment, or fail after 12 seconds.
- Older messages cannot be paged in yet, and subagents cannot be messaged from here.
