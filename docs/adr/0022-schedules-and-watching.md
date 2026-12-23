# 0022: Schedules in Work, and watching with a script

**Status:** Accepted. 2026-12-23. Extends the Work dashboard of [ADR 0005](0005-work-dashboard.md).

## Context

Harness gives the model `schedule_create`, but dshrs showed neither the schedule nor its runs. Asked to watch two pull requests, a model scheduled a turn every five minutes; the user concluded that nothing had been set up, and could not stop it without asking the model.

It was also the expensive way to watch: every run is a whole turn that sends the conversation again, even when nothing changed. Harness has no tool that wakes the model for each line a command prints, but a background command that ends does wake an idle session.

Checked on 0.3.0-rc.4: a Harness process reads the schedules once, keeps them in memory and rewrites the whole file on every change. Two processes do not see each other's changes, and the last to write wins.

## Decision

1. **Work lists schedules** that have not ended, from Harness's `schedule.catalog()`, read again on `schedule/changed` for the watched session only, also while Work is closed, and when a session is watched again. This session's come first, then other sessions'.
2. **They can be paused, resumed and deleted** through `schedule.edit()`, only from a session they belong to: one that made or changed them, or that they run in. Another process may hold any other schedule in memory and would write it back. Every change names the revision the user saw (`expectedUpdatedAt`), so Harness refuses it if the schedule has changed since, also through a run; Work then says so and shows the new one. Deleting takes two presses of `k`, like stopping a job, and both must see the same revision.
3. **The transcript says** when a schedule is created and when one starts a turn. A result that names no task is not announced.
4. **A schedule counts in the footer, but is not running work:** Herdr sees an idle agent between runs.
5. **The bridge adds a system prompt section** to the main agent when it has `bash`, `job_output` and `schedule_create`: watch with a background script that exits on a change, and keep schedules for times, intervals and anything that must outlast the session.

dshrs starts no timer or poll of its own. Harness still owns both mechanisms.

## Alternatives

- **A scheduler or watcher in dshrs:** a second owner of agent work, against [ADR 0001](0001-harness-ownership.md).
- **Feed pull request events into `schedule.submit()`:** wakes the model only for real events, but depends on Harness's experimental forge packages. Better proposed upstream.
- **Hide other sessions' schedules:** they also keep [warm start](0020-spare-harness.md) off and run unseen, so leaving them out would hide the reason.

## Consequences

- The guidance is advice. A model may still schedule, and the prompt grows by about 250 tokens.
- A watching script ends with the session, and only one that exits wakes the model, so it is started again after each change.
- A schedule another process added or changed after this Harness started is missing or outdated here. Revisions do not help: Harness compares them with its own memory, so two processes can still overwrite each other's file.
