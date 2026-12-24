# 0026: Shell mode runs commands without asking the model

**Status:** Accepted. 2026-12-24. Extends the operations of [ADR 0003](0003-sdk-with-bridge-plugin.md) and [ADR 0019](0019-claude-code-input.md).

## Context

In Claude Code, a prompt that starts with `!` is a shell command. dshrs wants the same, except for the reply Claude Code now gives by default: the command runs, and that is all. Harness has no such mode, but it has a shell service and an Inbox that takes context without starting a turn.

## Decision

- The bridge runs the command through Harness's `shell` service, in the session's directory (`session/shell/run`, `session/shell/stop`). It has no time limit; Esc stops it.
- **It runs outside the agent's sandbox and approvals.** The user typed it, as in the terminals of Harness's own API and in Claude Code.
- The result joins the session through `agent.inject`, which does not wake the agent. The model reads it with the next prompt. The entry's source, `user-shell`, holds the command and outcome, so a resumed session shows it again.
- **Commands wait for the running turn**, one at a time. Harness gives a running turn whatever joins its session, and that costs another model step. If something else starts a turn meanwhile, the bridge holds the result until it ends.
- A prompt entered after a command waits in dshrs for it, or it would start without the output. Harness's queue cannot hold it: an idle Harness starts at once. Steers still go to the running turn.
- Only text on screen can run, and only on Enter. A collapsed paste never does, and a `!` prompt from the command line waits in the composer.
- A command joins the saved prompt history ([ADR 0024](0024-prompt-history-across-sessions.md)) when it runs, and comes back as a command.

## Alternatives

- **Spawning the shell in Rust:** a second execution path, and the session would not know what happened.
- **A Harness job:** its completion notice wakes the model.
- **Keeping the result on screen only:** the next question is often about it.

## Consequences

- Commands get what Harness's shell offers: `bash` without aliases, no terminal and no input. `cd` does not last, and variables named like credentials are removed.
- A command line can hold a secret, and the saved history then does too, as plain text. Its output is only in the session.
- Closing the window or changing session stops the command.
- Pin upgrades must run `tests/shell-harness.mjs` and `tests/pty-shell.py`.
