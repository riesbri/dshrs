# 0007: Report agent state to Herdr

**Status:** Accepted.

## Context

[Herdr](https://herdr.dev) is a terminal host for agents. It shows an agent's name, state and resume command only if the program [reports them](https://herdr.dev/docs/add-herdr-support).

## Decision

- Report only inside Herdr, detected once at startup from its environment variables. Elsewhere no worker starts and the output is byte for byte the same.
- Derive one state from what the app already knows: **blocked** for a lost Harness, an approval, plan review, a question or sign-in; **working** while connecting, running or holding live Work; otherwise **idle**. A lost connection outranks the rest, because nothing else can be answered then.
- Report changes only, never per frame, from a background worker with a short timeout. The UI never waits for Herdr.
- Send the same state as OSC 7501. A lost connection is `blocked` there too, because Herdr reads `error` as idle.
- Build the resume command and the printed resume hint in one place. Leave the command out when Herdr would reject it, for example when `dshrs` is not on `PATH`; the state is still reported.
- Release the pane on every normal exit, after the terminal is restored and with a bounded wait. A lost Harness is not an exit: the pane stays blocked, with its resume command, until the user quits.

## Alternatives

Screen scraping, a reporting daemon, and changes to Herdr or Harness.

## Consequences

- A panic or SIGKILL can skip the release. Herdr's own cleanup of dead panes covers that.
- Resume needs Herdr 0.9.2 or later.
