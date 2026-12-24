# 0025: Workflows follow the subagent limit

**Status:** Accepted. 2026-12-24.

## Context

Harness limits how many subagents one session may have active (`maxActiveSubagents`, 8 by default). Its workflow engine has a separate width, by default the CPU count minus two, up to 16. A workflow agent that starts over the limit is refused, and that ends the whole run. On a machine with 11 or more cores, a default Harness 0.3.0-rc.5 therefore fails any workflow of 9 agents before one does any work.

`/settings` can edit the limit, but not the width: Harness offers only live fields there, and changing the width restarts the engine.

## Decision

The bridge wraps the engine's `start` and adjusts the run it returns, before that run has started any agent:

- The run is as wide as the limit is at that moment. A width set in the profile stays.
- When other subagents hold the slots, an agent waits for one instead of failing. The wait ends with the run's own cancellation.
- One run stops at 120 agents at once. Harness ends a script with more than 128 calls pending, and each running agent holds one.
- A workflow started by a subagent gets the slots free at that moment and never waits. Its parent holds a slot too, so a full tree could otherwise wait for itself.
- If the run does not look as expected, it is left as Harness made it.

Harness still owns the limit and refuses starts over it. Nothing is written to the profile except the limit the user chose.

## Alternatives

- **Save the width next to the limit:** two rows that can disagree, an engine restart on each change, and still a failed run when another subagent holds a slot or two workflows run at once.
- **A fixed width in the launch overlay:** ignores the user's limit, and replaces a width they set.
- **Leave it to the user:** the default setup keeps failing.

## Consequences

- The bridge relies on two private fields of a run, `init.limits` and `subagents`. Pin upgrades must run `tests/workflow-limit-harness.mjs`. Should Harness do this itself, remove the wrapper.
- Every session Harness hosts for dshrs behaves this way; other Harness frontends do not.
