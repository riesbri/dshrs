# 0037: An unknown command is asked about once

**Status:** Accepted. 2026-12-29. Builds on [ADR 0036](0036-plugin-commands.md).

## Context

Harness sends a `/name` it does not know to the model as a prompt, and so did dshrs. A typo such as `/modle` then cost a turn, or steered the running one.

## Decision

- Enter on a prompt that starts with an unknown command keeps it in the composer, says so and names the nearest command or skill. Enter again, without an edit, sends it unchanged.
- **dshrs asks, with Harness's names.** Harness owns which commands and skills exist; what Enter does with a draft is the composer's. Only dshrs also knows its own commands.
- It asks only when it can be sure: the bridge is connected and Harness has listed the skills. Otherwise the prompt goes out as before.
- Only a word shaped like a command counts, so `/tmp/x` is sent at once. `/tmp is full` is asked about. Text inside a collapsed paste is not.
- A launch prompt is sent without the question, since a script may have written it.
- With a subagent open the same question protects its messages.

## Alternatives

- **Refusing it:** a prompt may start with a directory such as `/tmp`.
- **A Harness plugin that rejects the step:** the message has already left the composer, and the plugin does not know dshrs's commands.
- **An answer from Harness's SDK:** would serve every frontend, but it does not exist, and the draft still has to be kept here.

## Consequences

- A prompt that starts with `/word` needs a second Enter, also when recalled from history.
