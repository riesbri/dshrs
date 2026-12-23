# 0011: Transcript presentation modes and tool runs

**Status:** Accepted. Presentation only, as in [ADR 0001](0001-harness-ownership.md).

## Context

Drawn one by one with their output, the tool calls of a long session bury the conversation. One toggle for both tool output and reasoning could not serve both.

## Decision

1. **Two independent settings.** `/thinking` owns reasoning, `/view` owns tool activity.
2. **Modes choose defaults, not data.** No mode adds, removes or reorders cells. What the user opened or closed overrides the mode.
3. **Runs.** Consecutive tool calls of one turn, with the reasoning between them, form a run with one summary row. Any other cell or a new turn ends it. Focus also folds interim replies and todos into it.
4. **Nothing moves while reading.** New calls only change the words of a summary, new content never scrolls the page, and the row at the top keeps its place through mode changes, toggles and eviction.
5. **Click targets avoid text people copy.** Only icons, gutters, summaries and `+N lines` rows toggle, and only on a stationary click. Derived rows are left out of copied text.
6. **Diffs are the ones Harness recorded** on the result, so live and resumed sessions agree. A failed call shows none. Every line has a marker, so it is readable without color.
7. **Live work is visible.** While the model writes a call's arguments, the bridge reports the tool's name and their size, never their text.

## Alternatives

- **A renderer per mode:** duplicated layout code that would drift apart.
- **Grouping in Harness or the bridge:** Harness owns history, and grouping is only a view of it.
- **Diffs from call arguments:** show what the model asked for, not what was applied.
- **Streaming the argument text:** it can be large and private, and the committed call has it anyway.
- **Ending a run at each thought:** models think between most calls, so runs would hardly form.
