# 0035: The view is about the subagent on screen

**Status:** Accepted. 2026-12-28. Replaces the refusal of skills and of commands about the main agent in [ADR 0028](0028-subagents-in-the-chat-and-work.md) (2), for those named here.

## Context

With a subagent open, the conversation and the prompt were its own, but the footer still showed the main agent's directory, tokens, cache and context. Its model could not be changed, although Harness lets the user do so.

## Decision

1. **The title, the footer and the dialogs are about the agent on screen.** That covers `/model`, `/reasoning`, Shift+Tab, `/context`, `/cache`, `/usage`, `/todos`, `/session` and skills. Until Harness has answered, a value stays empty: the main agent's never stands in for it.
2. **What concerns the main agent stays with it:** `/permission`, `/compact`, `/plan`, `/goal`, the shell and images. A subagent keeps the access it was started with, which the footer says.
3. **A subagent's facts are one snapshot in its view,** read when it is opened and after each step. The main agent's own state is not swapped: it follows events, goes on underneath, and is there on return.
4. **A choice for a subagent is a Work call with its own pending state.** It never uses the main agent's selection, whose pending and unconfirmed states hold the main prompt. It keeps the route and effort asked for, and counts once a new read shows them. A message to that subagent waits from the key until then, as it does in the main conversation. The confirming read belongs to the change and not to the open view: leaving and reopening the conversation neither ends it nor lets a message through. An answer that a newer one overtook chooses and confirms nothing, also when the conversation is no longer open. Leaving while Shift+Tab still reads which effort is next drops it: nothing was asked of Harness yet. When the confirming read fails, dshrs says so and lets messages go. No effort means the model's default, as in Harness.
5. **Reads, choices and dialogs name their subagent.** An answer can come after the user has left, and a change of the main agent's model closes only its own dialogs.
6. **The bridge gives this only for subagents of the session.** A finished one is read from its log without being started again, and a choice for it holds from its next turn. Tokens are left out when it began as a copy of its parent's history, as in [ADR 0005](0005-work-dashboard.md).

## Alternatives

- **Swapping the main agent's fields like the rest of the page:** answers arrive while the page is not swapped in, and would land in the wrong agent.
- **Reading on every event or frame:** the values change with a step, not with a word.

## Consequences

- A new value in the title or the footer needs a source for both agents, in `App::shown`.
- Harness records a context window with each request. After a change of model the meter is hidden until the next one.
- A model with a smaller context makes Harness compact before the next turn, which can fail; the subagent then keeps the model it had. dshrs warns, comparing it with the window of the last request: that is the context to take over, whatever was chosen in between.
- Subagents that do one task, and those that run outside Harness, refuse another model.
