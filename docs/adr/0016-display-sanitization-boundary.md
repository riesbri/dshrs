# 0016: Sanitize text where it is displayed

**Status:** Accepted.

## Context

Text from Harness reaches the terminal through many surfaces. Each had its own cleaning helper with its own character set, and some had none. Cleaning it once on arrival would corrupt data that is sent back or compared, such as model routes, recalled prompts and diffs.

## Decision

- Data stays raw in the transport and in models used for identity, filtering or computation. Text is cleaned only when a display string, title or terminal sequence is built.
- `src/display.rs` owns the unsafe characters and one preset per kind of surface. Truncation and storage limits are separate.
- Control characters, bidi controls, zero-width space, BOM and line or paragraph separators are unsafe. ZWJ and ZWNJ are kept, because emoji and some scripts need them.
- Transcripts, notices and panels use a narrower set, control characters and bidi embeddings, overrides and isolates, so that model and tool text copies as written.

## Consequences

Every new display surface must go through a preset.
