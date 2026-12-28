# 0034: The session list prefetches after idle

**Status:** Accepted. 2026-12-28. Adds to [ADR 0004](0004-catalog-projections.md) and [ADR 0033](0033-lazy-session-titles.md).

## Context

The first `/sessions` open in a new process waits for Harness to list the
complete persisted session corpus: a directory walk, one stat per session, and
on the first listing in a Harness process a header read per session. Isolated
measurements were about 27 ms for 100 sessions, 95 ms for 500, 173 ms for 1,000
and 428 ms for 3,000. Later opens in the same process already show cached rows
immediately, but a new window has no client cache.

## Decision

1. **Prefetch once after the app is idle.** Once the first frame has been
   submitted, the bridge is connected and the session is Ready, dshrs arms a
   one-second quiet timer. It starts the ordinary `sessions/list` request in
   the background if there is no launch step, prompt, modal, interaction,
   replay, compaction or shell work, and no completed or in-flight listing.
2. **Never block startup.** The prefetch is not part of the boot path: the
   first frame and Ready do not wait for it. The timer is included in the event
   loop's deadline so there is no polling, and resets after input or applied
   updates. A lost eligibility cancels a pending timer.
3. **One attempt per process and silent failures.** Once sent, the attempt is
   done for that process even if it fails or is retired by an attachment
   change; a failed background read does not show a toast or retry.
4. **Reuse the normal listing path.** The prefetch sends `Control::Sessions`
   and its reply populates the same in-memory catalog as a picker open. It adds
   no bridge operation, no persisted cache and no title reads. An open during
   an in-flight prefetch joins that request; an open after it shows cached rows
   immediately while refreshing in the background.

The prefetch runs only in a window, not in the [spare Harness](0020-spare-harness.md):
a spare can wait for hours, so a listing cached there could be stale by the
time it is claimed.

## Alternatives

- **Prefetch during boot:** would add the full listing cost to startup, which
  dshrs avoids for the projection cache too.
- **Prefetch in the spare Harness:** saves no boot work on the new window unless
  the listing is cached across handover, and stale rows could omit sessions
  created while the spare waited.
- **A bridge-side listing cache:** duplicates the client's transient catalog
  and still needs revalidation for sessions changed by another window.
- **Harness-side index or pagination:** the right long-term owner, but outside
  this frontend change.

## Consequences

Every new window performs at most one background corpus scan after it is idle,
even if `/sessions` is never opened. In exchange, opening `/sessions` after
that idle window shows rows immediately instead of waiting for the scan; an
open before the timer or while it is still running waits only for the
remaining work, and repeated opens share it.
