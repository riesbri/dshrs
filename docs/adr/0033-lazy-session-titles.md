# 0033: Session titles hydrate lazily for what the picker shows

**Status:** Accepted. 2026-12-28. Amends [ADR 0004](0004-catalog-projections.md).

## Context

`/sessions` showed rows as soon as Harness listed them, then read every
displayed session's full stored log to fill titles: up to 400 full-log reads for
a picker that draws about a dozen rows. A complete refresh also replaced the
catalog, so cached titles were discarded when an incoming row carried no title.
Harness has no cheap cold-title source in this profile: its persisted projection
cache is disabled because loading every cached record at boot costs more than
the picker saves, and old sessions have no cache record anyway.

## Decision

1. **`sessions/list` only lists.** It returns rows, lineage, ordering, totals
   and cheap live or cached title hints. It reads no full session logs and
   sends no title progress frames.
2. **Exact titles are a narrow bridge operation.** `sessions/titles {ids}`
   observes each requested session through Harness's advertised
   `sessionQuery.observeSession` and reads only its `title` projection, for at
   most 100 ids and without a corpus listing preflight. The frontend asks in
   batches of at most 20 for rows the active picker has drawn, or for every
   unloaded row in the active list while a filter is active. Subagent rows are
   requested only inside their own child view.
3. **Title state is explicit and transient.** A row is loaded once it has a
   hint or an exact answer, and otherwise shows loading copy until looked up.
   An exact failure marks only that batch unavailable. A complete refresh keeps
   cached titles by session ID while taking membership, order and totals from
   the new listing. Another window can retitle a session, so each open that
   starts a refresh keeps showing cached titles but reads the visible ones
   again; a failed reread keeps the cached title. Live `session/title` updates
   patch the cached row for the attached session. Cached rows may request their
   visible titles while a refresh runs, and the refresh preserves those titles
   when it completes.
4. **Title requests belong to an attachment.** An attachment change retires
   pending title calls and queued replies, like the listing itself. A new
   listing does not: the frontend matches replies by request ID. A repeated
   picker open while a listing is already in flight joins that listing instead
   of starting another scan, keeping its pending title batch.

The persisted projection cache stays disabled, and dshrs keeps no persistent
session index or second session store.

## Alternatives

- **Hydrate the first 20 rows in `sessions/list`:** still reads logs the first
  screen may not draw and blocks the listing reply on disk work.
- **Enable the persisted projection cache:** measured boot cost scales with
  every cached session record, passes 30 ms around 600–750 records warm, and
  does not backfill existing sessions.
- **Read the session store or cache files directly:** violates
  [ADR 0001](0001-harness-ownership.md) and
  [ADR 0003](0003-sdk-with-bridge-plugin.md).

## Consequences

Opening `/sessions` waits only for the corpus header listing. Visible titles
arrive from one small batch, scrolling and filtering load more on demand, and a
title-less old row can appear briefly as loading. A filter over many cold rows
still reads their titles in successive small batches, so matches fill in
progress instead of blocking the picker.
