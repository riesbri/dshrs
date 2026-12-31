# Event loop

One UI thread applies Harness updates and terminal input to `App`, then draws. This page records how it wakes and the rules a change must keep.

## Wakeups

Everything except timers arrives from another thread, which sends its data on a channel and then rings a coalescing doorbell (`src/wake.rs`).

| Source | Thread | Delivery | Rings when |
| --- | --- | --- | --- |
| Terminal input | `terminal-input` (`src/input.rs`) | `Wake::Input` in order, bounded, blocking | every event, and `Wake::InputEnd` when input ends |
| Harness SDK stdout | SDK reader | 256 frames | every frame, and on close |
| SDK writer | `sdk-writer` | one terminal failure | a write fails |
| Bridge | bridge reader | 256 frames | on connect, every frame, on close |
| Bridge writer | bridge writer | the bridge reader's channel | a write fails or stalls |
| Catalog job | `catalog-update` | one result | the job ends |
| Voice | capture callback and Deepgram worker | 32 events | levels at most every 50 ms, and every transcription event |
| Signals | `signals` | sets `stopping` | SIGTERM, SIGHUP, SIGINT |

**Publish, then ring.** A producer makes its result visible before it rings. The loop reads only channels, never thread state such as `JoinHandle::is_finished`, which can still be false when the ring arrives.

## Deadlines

Timers are deadlines, computed each turn and passed to the wait. With none active and nothing arriving, the loop blocks without a timeout.

| Deadline | Active while |
| --- | --- |
| Activity shimmer, elapsed time and status-dot pulse (`view::render_at`) | something animated is visible and Harness is working |
| New-session whale (24 fps) | the empty page is visible during the single breach; one final redraw clears the spray |
| Time of a streaming thought or a running call, each second (`App::next_second`) | its row is in view and wide enough to show it, and no dialog or decision is open |
| Page glide or wheel burst (8 ms), token count catch-up (16 ms) | the view is still moving |
| Work spinner (120 ms) and clocks (1 s) | `/work` shows one |
| Dots (0.6 s) and times (each second, or each minute from an hour on) in the subagent list (`AgentList::render`) | no dialog or decision is open, and for dots a subagent in view does something, for times one in view runs |
| Toasts and confirmations (`App::deadline`) | one is visible or pending |
| Work refresh and retry (`WorkStore::deadline`), the selected item's details (`WorkUi::deadline`) | a read is due |
| Leaving the subagent list, 5 s after finishing or 30 s after failing or being stopped (`AgentList::deadline`) | such a row is listed |
| Voice hold (350 ms) | Space is held |
| Selection auto-scroll (60 ms) | a drag is at the edge |
| Decision panel input idle (500 ms) | an approval, question or plan review is visible but not armed |
| History replay (5 s), bridge calls and SDK requests (`Transport::deadline`) | one is outstanding |
| Redraw retry (20 ms) | a frame could not be written |

Animation phases come from one monotonic clock. An overdue phase is drawn once, and missed ones are skipped. The dot pulse and the live line are painted over cached rows, so they never invalidate the transcript's render cache. Page glides use `Wakeups::wait_precisely`, because macOS can stretch a normal timed wait by several milliseconds.

## Why input has its own thread

The loop must wake for Harness, voice and catalog data as well as keys, which Crossterm's `event::poll` cannot watch. A timed poll also spins through the last fraction of a millisecond before it returns, which costs CPU when idle. One thread therefore owns terminal reads and forwards events. It polls with a one-second timeout, because on a hung-up terminal an endless read might never return.

## Invariants

1. **Harness changes are drawn before the next key is applied.** A turn handles at most one input event, then drains updates, then draws. A key typed after an approval arrived can never reach it unseen.
2. **Input is never dropped or reordered.** The channel holds 1,024 events and the input thread blocks when it is full. Only a doorbell may be dropped, and only when the channel is full, which wakes the loop anyway.
3. **No wakeup is lost.** The loop clears the doorbell after it wakes and before it drains any queue.
4. **Fairness.** A turn applies at most 64 updates and translates at most 128 raw frames, with at most eight bridge frames before the SDK gets a chance. When a limit is reached, the loop still handles timers, drawing and input, then continues without sleeping. A history replay is applied in one turn, so no frame shows part of it.
5. **Releases are ignored**, except those of Escape and `x` (`takes_key`): the second press of `x` stops something.
6. **One frame per input.** Input is not coalesced.
7. **Every deadline is explicit.** Nothing may rely on a periodic wakeup.
8. **Shutdown.** The input thread stops before the terminal is restored, so it cannot take keys meant for the shell. Harness then gets two seconds to shut down before it is killed and reaped. The UI never joins a writer.
9. **Backpressure.** Queues are bounded. A full one blocks its reader thread or refuses the request; it never blocks the loop.

## SDK requests

The `sdk-writer` thread owns Harness's stdin and writes frames in order. The loop only queues them, with limits on count and size (`src/sdk_writer.rs`).

- A request that has not started can be withdrawn, by its owner or at its deadline, and was then certainly not sent.
- Once its first byte is written, a timeout only ends the local wait. The outcome is uncertain, and only Harness's reply settles it.
- Nothing is retried automatically.

| Request | Deadline | If it expires after it started |
| --- | --- | --- |
| `initialize` | 120 s | Startup fails |
| `session/query` with a prompt | 60 s | Prompts and `/cd` are blocked until a late reply or a session change |
| `session/query` with a Harness command | 300 s | The same |
| `session/resume` | 120 s | Resume fails |
| `session/working-directory/set` | 30 s | Disconnect, because the directory may have changed |
| `session/working-directory/get` | 5 s | Only that operation fails |
| `session/wait` | none | It lasts as long as the turn |

A session is ready after a resume only when both its history and its directory have been read. Until then the directory shows as unconfirmed. Before `session/resume`, the bridge reads the session's saved model selection (bounded to 6 seconds; a failed or late read falls back to the launch route); when that saved route differs from the launch route, dshrs applies it through the bridge's `session/model` before attaching, warning and opening on the launch route if the restore fails. Both stages block prompts and another switch until they settle.

## Bridge requests

The bridge writer works the same way: a request is queued, then either started or cancelled, and exactly one of the two wins.

| Event | Not started | Started |
| --- | --- | --- |
| No bridge, queue full or frame too large | refused | |
| Deadline | reported as not sent | uncertain |
| Bridge closed, failed or stalled | reported as not sent | uncertain, and the bridge is retired |
| Late or duplicate reply | ignored | ignored |

Forgetting a call cancels its frame, so a queued change for one session can never begin after a switch to another. A plugin that takes no bytes for 30 seconds counts as stalled. A line that is not UTF-8, or longer than the plugin could write, retires the bridge.

## Live text

Live text comes from the bridge, and committed messages from the SDK. The two can arrive in either order. The transport (`src/sdk/provisional.rs`), not `App`, decides whether live text is current:

- Each attempt starts with the sequence number the session's next event will have. If a finished message or turn already has that number or a later one, the attempt is stale and ignored.
- Text applies only to the active attempt.
- An abandoned attempt is cleared at once. A committed one stays visible until the SDK's message replaces it.
- Only the transport emits `Stream::Clear`. `Stream::Owned` and `Stream::Commit` say which message a preview became, so a thought expanded while streaming stays expanded.
- After a failed replay, previews stay off until a new turn starts.

## Approvals and questions

An approval preselects **Yes** when its call details are shown and **No** when they are missing, so a fresh Enter never allows a call blind. A subagent's call arguments are carried by the SDK when available, because child calls are not in the root transcript; if they are unavailable or were evicted, the panel warns that details are missing and preselects **No**. Approvals, questions and plan reviews accept no answer until the loop has seen input go idle, so that typing a follow-up or an Enter or paste already on its way cannot approve or answer one. A new panel, and the next question of a multi-question ask, arms when:

- there are no more updates or input to process;
- the frame that shows the request has been written;
- no key is held;
- 500 ms have passed since the last input and since that frame.

Input during the wait restarts it and is discarded, including paste, and is not replayed as an answer afterwards. Escape and Ctrl+C still cancel or dismiss the panel while it is unarmed. Once armed, one unmodified Enter decides an approval; repeats, releases, modified Enter, paste and text never do.

A click cannot bypass the gate: it only answers an armed panel and also needs the panel to have looked the same, in the same place, for 200 ms (`mouse::GUARD`). A resize, another choice or scrolling restarts that wait.

If a frame cannot be written while a decision panel is visible, keys wait until one is, and are dropped if the request is gone by then. Mouse input is ignored in the meantime.
