# 0003: Stdio SDK plus a narrow bridge plugin

**Status:** Accepted.

## Context

Harness's stdio SDK covers prompts, commands, queueing, approvals, questions, images, resume and working directories. It cannot interrupt a turn, does not replay history on resume, and sends a reply only once a step has settled. Its methods are a closed set, so a plugin cannot add to them, but a plugin loaded with `--patch` can open its own channel and call the same in-process services.

## Decision

Keep the stdio SDK as the transport and add `dshrs-bridge`, a small plugin embedded in the binary (`src/bridge/dshrs-bridge.mjs`). Rust writes it to a private directory, listens on a Unix socket there and launches Harness with `--patch`.

- The bridge has named operations, listed at the top of its source. Each calls the Harness service that owns the fact. There is no generic proxy, no direct access to the session store and no second runtime.
- Live text and reasoning are provisional. The SDK's committed messages always replace them.
- History is a bounded tail (at most 5,000 events), replayed through the same translator as live traffic and deduplicated by sequence number.
- Interrupting keeps queued input.
- `--no-bridge` turns the plugin off, and a bridge that fails to start never prevents a launch. dshrs then works without what the bridge adds.

## Alternatives

- **Harness's Remote/Web API:** covers everything, but needs loopback HTTP and WebSockets, a token read from stdout, unpublished endpoint shapes and the web presets instead of the user's profile. Never attach it and the SDK to the same session at once.
- **ACP:** can cancel, but has no history replay, questions, slash commands, steering or queue.

## Consequences

The plugin depends on Harness internals, so every pin upgrade must rerun the [pinned suites](../testing.md#against-the-pinned-harness).
