# 0004: Model and session pickers are transient projections

**Status:** Accepted. [ADR 0033](0033-lazy-session-titles.md) replaces the title-batching rule with lazy visible-row title hydration.

## Context

Opening a picker used to wait for every provider, or every session title, one after another, and threw away the rows it already had.

## Decision

- Query providers concurrently, show each result as it arrives, bound how long a slow one can delay the rest, and show failures next to the successes.
- Show up to 200 root sessions as soon as Harness lists them, then fill in the titles in a batch. Subagent sessions have their own limit of 200, so they never displace roots. The title says when a limit cut the list.
- Keep the latest rows in memory, show them on reopen and refresh them in the background. Never store credentials, transcripts or an authoritative copy of either list.

Harness still validates every action.

## Alternatives

- **A SQLite index in dshrs:** would not speed up the first fetch or make cached rows authoritative, and adds migrations and a second owner. Consider a disposable one only if Harness's own search cannot meet a measured need.

## Consequences

Nothing is cached across restarts, and a row can briefly outlive the session or route it names.
