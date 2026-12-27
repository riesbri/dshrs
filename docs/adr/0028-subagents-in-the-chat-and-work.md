# 0028: Subagents in the chat, and Work as a control room

**Status:** Accepted. 2026-12-27. Replaces:

- [ADR 0005](0005-work-dashboard.md): the second `k`, and "workflows cannot be cancelled".
- [ADR 0021](0021-subagent-conversations.md): the read-only view in Work (1, 5, 7), its own folding of reasoning (6), and "subagents cannot be messaged". The bridge's side (2, 3, 4) stands.
- [ADR 0027](0027-running-subagents-under-the-prompt.md): "up to four rows" (1), "without marks" (2), Esc from the list with a subagent open (3), opening and stopping (4), the menu (5), and subagents of subagents.

## Context

Opening a subagent from the list under the prompt led into `/work`, a dialog over the chat, where it could be read but not answered. The list and the dashboard each read Harness for themselves, and finished work vanished from both.

## Decision

1. **A subagent's conversation takes the place of the main one.** The prompt and the list stay. `main` is the first row of the list; it and Esc, also from the list, return to the main prompt. Scrolling, find, selection, copy and folding are the chat's own.
2. **The prompt belongs to the conversation on screen.** Enter sends to the subagent the composer names, and each one keeps its own draft. Shell commands, skills and commands about the main agent are refused there, with the draft kept.
3. **A message goes through Harness's own subagent messaging.** One that runs reads it at its next step; one that finished continues. The message waits above the prompt until its log shows it was read. One that is refused returns to that subagent's prompt. One that Harness never answered may have arrived, so it is not put back: it stays marked until the log is read again.
4. **Harness still reports to the agent that started it.** When a subagent the user messaged finishes, dshrs says so and does not suppress the turn that may follow.
5. **The main agent's page stays in `App`,** where updates apply. The subagent's page is a second set of the same fields, swapped in only while a key, a mouse report or a frame is handled. An approval or question shows the main page until it is answered.
6. **`/work` opens at once** and shows everything by state: running, finished and scheduled, with nested subagents and workflow agents under what started them. A panel shows the selected item. Enter opens a subagent in the chat: there is one conversation screen. The switch for the list is in `/settings`.
7. **`x` twice stops** a subagent, a job or a background workflow, and deletes a schedule. In the chat it works only while the list has the keyboard. Without key releases from the terminal, the presses must be a second apart.
8. **One store** reads the roster for the list and the dashboard. What running subagents have used costs Harness more to read, so only the dashboard asks.

9. **A dot says how each listed one is doing.** It pulses like a running turn's while the subagent works, and is hollow while it waits; `✓`, `⊘` and `✕` say how it ended. Without colour nothing pulses. The conversation on screen has its name in the accent, as has its prompt's border.

## Alternatives

- **A second transcript type for subagents:** what ADR 0021 did; every feature of the chat had to be written twice or left out.
- **Routing a message through the main agent:** costs a turn and may be reworded.
- **Esc stops the subagent on screen:** the same key leaves it, and a stopped subagent wakes the main agent.

## Consequences

- A field of `App` that belongs to one conversation must be added to the `page!` list in `agent_view.rs`, or both conversations share it.
- What finished is kept by the bridge, within limits, while Harness runs. After a restart, a finished subagent is listed without its result, but its conversation can still be opened.
- While a listed subagent works, the screen is drawn every 0.6 s for its dot.
- A subagent started by another subagent can be read and messaged, but not stopped.
- A workflow the main agent waits for cannot be stopped by itself: stop the main agent.
