# 0036: Plugin commands run without asking the model

**Status:** Accepted. 2026-12-29. Extends the operations of [ADR 0003](0003-sdk-with-bridge-plugin.md).

## Context

A Harness plugin can register slash commands, which Harness runs itself. Its SDK does that only for four built-in ones and sends any other line to the model as a prompt. In dshrs a plugin's switch then cost a model reply, and during a turn it was steered into it.

## Decision

- The bridge tells dshrs which commands plugins offer in `bridge/ready` and whenever the list changes (`commands/changed`). dshrs must know them before Enter, because Enter would otherwise steer or queue the text.
- These methods are bridge protocol version 6.
- `session/command/run` runs one through Harness's own command service, which records it in the session. `session/command/stop` ends the wait and signals the plugin. There is no time limit.
- **It runs at once, also during a turn,** as `/plan` and `/goal` do. The plugin decides what that means.
- Harness's own commands are not on the list and are refused, so `/permission` keeps its checks. dshrs's own names win over a plugin's, and a plugin's over a skill's.
- Only text on screen can run, after a key press: a command given as the launch prompt waits in the composer, as `!` does. A launch prompt that starts with `/` waits for the bridge, which knows the names, unless there is none or it does not connect within 10 seconds of Harness being ready. The argument goes to Harness as typed, and it goes to the main agent, never to a subagent on screen.

## Alternatives

- **A `/settings` row per plugin:** needs code in dshrs for each plugin, and Harness settings apply to the whole profile, not to one repository.
- **Asking the bridge on Enter whether a name is a command:** a wait before each such prompt, and Enter could not say what it will do.
- **Letting each plugin catch its own text before the model sees it:** every plugin repeats it, and a model step still follows.

## Consequences

- Without the bridge, a plugin's command goes to the model as a prompt, as before.
- Commands that a plugin registers for one agent only are not listed, one that replaces a listed command there is refused, and attachments are not passed on.
- The session cannot be changed while a command runs. During a turn, the first Esc stops the turn and the next one the command, as with a shell command.
- Pin upgrades must run `tests/plugin-commands-harness.mjs`.
