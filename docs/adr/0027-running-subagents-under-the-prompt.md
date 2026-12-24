# 0027: Running subagents under the prompt

**Status:** Accepted. 2026-12-24. Extends the Work dashboard of [ADR 0005](0005-work-dashboard.md).

## Context

The footer counts running subagents, but seeing what they do meant opening the dashboard, which hides the chat.

## Decision

1. **A list under the footer, at the bottom of the screen,** shows the subagents and workflows running now, up to four rows, and scrolls beyond that. It takes no space when nothing runs or the terminal is short.
2. **Each fact is shown once.** The footer hint that enters the list also counts it, so `◆` counts only what is not listed, such as jobs. Rows are columns without marks: name, elapsed time, activity. A waiting subagent is dim.
3. **It is below the prompt so that ↓ can enter it.** ↓ did nothing there on the last line of a draft; prompt history still comes first. ↑ from the first row, Esc or typing returns to the prompt.
4. **Enter or a click opens the conversation** of [ADR 0021](0021-subagent-conversations.md), or a workflow's members. Esc there returns to the chat, not to the dashboard. Nothing can be interrupted from the list itself.
5. **`/work` opens a menu**, like `/context`: turn the list on or off, or open the dashboard. The choice is saved. The footer count still opens the dashboard.
6. **It reads what the dashboard reads.** Harness follows live activity only while the dashboard or the list shows it. The list reads at most once a second for activity, and sooner when a subagent starts or ends.
7. **Stopping stays Harness's.** Esc cancels only the main agent's turn; subagents go on, and each end wakes the main agent. dshrs says so after Esc and does not change it.

## Alternatives

- **Above the prompt:** the prompt would not move when subagents start, but ↑ is prompt history, so the list would need a key of its own.
- **Background jobs in the list:** Harness offers them and the dashboard shows them. Left out to keep the list to subagents; they would be another kind of row.
- **Between the prompt and the footer:** separates the status line from the prompt it describes.
- **A second Esc that stops every subagent:** each one stopped wakes the main agent, so dshrs would have to cancel turns Harness means to start.

## Consequences

- The prompt moves up by a few rows when subagents start.
- While subagents run, the bridge follows their activity even with the dashboard closed, and the screen is drawn whenever a time in the list changes: each second, or each minute once all have run for an hour.
- Subagents started by other subagents are not listed: the bridge follows only the runs this session started itself.
