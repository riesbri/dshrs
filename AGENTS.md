# Project instructions

- Harness owns sessions, persistence, credentials, model routing, tools and policy. Rust owns input, terminal output and transient presentation state.
- Prefer existing advertised Harness capabilities. Add a narrow adapter only for a demonstrated gap. Do not introduce an alternative agent runtime.
- Keep stdout protocol traffic separate from the terminal and diagnostics. Verify cancellation, terminal restoration and owned child-process cleanup before claiming integration works.
- Develop against the pinned upstream release with isolated state. Never run integration tests against the user's active profile or sessions.
- Record provenance and applicable license notices before importing upstream material. Do not copy release credentials, CI publish workflows, or native build artifacts from dshline.
- Do not claim performance from microbenchmarks alone; measure input/redraw latency, startup and memory under a comparable workload.

## Code structure

- Minimize complexity, not just lines. Prefer deep modules with small interfaces and explicit imports; challenge every new abstraction, dependency and module.
- Put code in the module that owns the state it changes; the [source map](docs/architecture.md#source-map) lists them. `App::apply_update` and `App::handle_key` only dispatch: add a handler to the owning module instead of growing the match.
- Keep one concern per change. Move code verbatim in one commit and change behaviour in another, with a regression test.
- Large test modules live in child files (`src/foo/tests.rs`). `scripts/check-structure.sh` enforces this and a production-size limit per file; split a file rather than raising the limit.
- Tests that assert rendered styles or render counts run inside `theme::with_test_palette`: the palette is process-global.

Before handing over, run:

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-targets --all-features
scripts/check-structure.sh
cargo machete   # after dependency changes; also inspect cargo tree -e features
```

## Decisions

Use the terms in the [glossary](GLOSSARY.md), and read the relevant [ADRs](docs/adr/README.md) before changing ownership or behaviour. Replace an accepted ADR with a new one instead of rewriting it.
