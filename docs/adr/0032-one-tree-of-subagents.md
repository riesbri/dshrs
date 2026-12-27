# 0032: One tree of subagents for the list and `/work`

**Status:** Accepted. 2026-12-27. Adds to [ADR 0030](0030-subagent-tree-and-senders.md) and [ADR 0031](0031-when-a-subagent-pulses-and-goes.md).

## Context

The list under the prompt and `/work` each worked out who started whom and what state each subagent was in, and disagreed: `/work` counted running work in two ways, and did not say what a nested subagent does. In the chat, subagents had other names than in both views, and each one that started took a block of its own.

## Decision

1. **`work/tree.rs` builds the one tree,** with every subagent below the one that started it, and gives each its mark and what it does. The list and `/work` only choose which of it they show. An agent of a workflow stays with its workflow in `/work` after it finished, but is not counted as running.
2. **Only one that works has the accent colour.** One that waits is muted, whether its mark is filled or hollow.
3. **The bridge reports when a nested run started,** so that it shows its time like any other.
4. **The chat names a subagent as the list does.** Harness's own sentence stays when it is worded in a way dshrs does not know, or is about a subagent it was not told of.
5. **Subagents started together are one block.** It goes right below the tool calls if those only started subagents. The calls keep their line: for a subagent that runs outside Harness, it is the only sign in the chat that it finished.
