# 0029: Subagent state in the list, and messages nobody confirmed

**Status:** Accepted. 2026-12-27. Extends [ADR 0028](0028-subagents-in-the-chat-and-work.md).

## Context

Rows of plain text did not show which subagents work. Esc in the list, with a subagent open, led to that subagent's prompt instead of the main one. A message whose answer never came was treated as refused, so sending it again could deliver it twice.

## Decision

1. **A mark says how each listed subagent is doing.** It pulses while the subagent works and is hollow while it waits; other marks say how it ended. Without colour nothing pulses.
2. **Esc in the list returns to the main agent's prompt,** also with a subagent open.
3. **A refused message returns only to the subagent it was for.** One that Harness never answered may have arrived: it is not put back, and stays marked as unconfirmed until the log shows it or is read again.
4. **The id says which message was read.** Text decides only for an unconfirmed message, which never gets an id.
5. **State comes before nesting in `/work`.** A finished subagent is under Finished even while the one that started it runs.

This also replaces what ADR 0028 left standing: the second `k` of [ADR 0005](0005-work-dashboard.md), the separate folding of reasoning in [ADR 0021](0021-subagent-conversations.md) (6), and rows without marks and Esc from the list in [ADR 0027](0027-running-subagents-under-the-prompt.md) (2, 3).

## Consequences

- While a listed subagent works, the screen is drawn every 0.6 s for its mark.
- An earlier message with the same text can settle an unconfirmed one. Both are in the log, so nothing is lost.
