# 0005: Work dashboard projected by the bridge

**Status:** Accepted. [ADR 0021](0021-subagent-conversations.md) adds conversations and [ADR 0022](0022-schedules-and-watching.md) schedules.

## Context

`/work` shows running subagents, workflows and background jobs. The SDK reports only fragments of this; Harness's own services have the facts.

## Decision

- The bridge projects Work for one watched session at a time, and Rust only renders it. Up to eight inactive projections are kept for returning to a session, with their observers and timers stopped.
- A cheap `work/changed` notification carries the counts for the footer. Rows, details and job output are requested only while they are on screen.
- Reading a job's output never consumes it: the bridge reads from its own cursor and keeps at most 32 KiB.
- Workflows belong to a session only through that session's durable records, and their members are matched by child ID, never by label.
- Unknown facts are left out, not guessed: tokens when a child inherited its parent's history, activity for subagents that run outside Harness.
- Controls go through Harness: interrupt a subagent, stop a job. Stopping needs a second `k` between one and three seconds after the first, so a held key cannot confirm it. If a refresh replaces the selected row, it must be selected again first. Workflows cannot be cancelled from here.
- **The transport owns the only request deadline.** The dashboard knows just which request is pending. Every request ends exactly once, with a reply, an expiry, a refusal or a disconnect that resets the dashboard. Controls are never retried. Two uncoordinated timers used to race, and the winner decided what the user saw.

## Consequences

- Opening the dashboard scans no history. Work left by a process that died is not brought back.
- Every Harness service used here is optional; a missing one turns off its part, not the launch.
- New code that forgets a Work call without reporting it must also reset the dashboard.
