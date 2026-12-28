# 0030: Subagents as a tree, and who wrote a message

**Status:** Accepted. 2026-12-27. Replaces the mark of `main` in [ADR 0029](0029-subagent-state-and-unconfirmed-messages.md) (1), and in [ADR 0027](0027-running-subagents-under-the-prompt.md) that subagents of subagents are not listed.

## Context

The list under the prompt was flat, so it did not say who started whom, and `main` pulsed although the line above the prompt already shows that it works. In a subagent's conversation, its task looked as if the user had typed it. Harness records who sent each message.

## Decision

1. **The list is a tree below `main`.** `(+n)` counts the running subagents one started. They are listed while it, or one of them, is on screen.
2. **`main` has no mark.** It says "Working" only while a subagent is on screen.
3. **What finished stays for 10 seconds** with the start of its result; what failed or was stopped stays for 30.
4. **A message from another agent is shown under its sender's name,** "From main", in full. `›` marks only what the user wrote. The text Harness adds around it for the model is left out.
5. **The prompt's border says where one is:** `main › scout`. The model is there too, so the heading leaves it out.
6. **`/work` is as tall as what it shows,** over the dimmed chat. While open it grows but never shrinks.
