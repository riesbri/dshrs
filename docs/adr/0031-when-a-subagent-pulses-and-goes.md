# 0031: When a listed subagent pulses, and when it goes

**Status:** Accepted. 2026-12-27. Replaces when a mark pulses in [ADR 0029](0029-subagent-state-and-unconfirmed-messages.md) (1) and how long one that finished stays in [ADR 0030](0030-subagent-tree-and-senders.md) (3), and the number of rows in [ADR 0027](0027-running-subagents-under-the-prompt.md) (1).

## Context

Subagents started together all pulsed at once before any had done something. Harness lists a subagent as running for as long as it is loaded, so one could pulse after its end. Finished ones moved to the end of the list and stayed there for 10 seconds.

## Decision

1. **A mark pulses only while the subagent thinks, writes or uses a tool.** It rests while the subagent waits for the model or is being stopped.
2. **A subagent run that ended is over,** whatever Harness has loaded. Without a known end, a subagent runs while its run is open or its agent works.
3. **One that finished keeps its place for 5 seconds.** One that failed or was stopped still has 30. `x` removes either at once; if its conversation is open, the main agent's takes its place. An open one stays until it is left. One that another subagent started is listed only beside that one.
4. **A folded workflow counts what its agents started** as `(+n)`; its agents themselves are in its own count.
5. **The list shows up to six rows,** so that five subagents fit below `main`. More scroll, as before.
6. **`/work` keeps one row for notices.** Once nothing is left to list, a small message takes its place.
