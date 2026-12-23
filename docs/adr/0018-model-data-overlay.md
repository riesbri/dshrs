# 0018: Overlay newer Pi AI model data in the Harness process

**Status:** Accepted. 2026-12-22.

## Context

Harness's `llm-pi-ai` adapter offers the models built into its copy of Pi AI. New models reach Pi AI days or weeks before a Harness release does. `/update-catalog` could only stage a copy of a standalone pnpm install, so it failed on both default runtimes: Desktop's bundled CLI, which lives in a signed archive, and the npm install `dshrs setup` makes.

Checked on Desktop 0.3.0-rc.4 (Pi AI 1.9.0) with Pi AI 1.11.0:

- Pi AI's catalog is JSON in `dist/providers/data`, with a `schemaVersion`. The adapter reads it from a mutable in-memory object once, when it starts.
- A Harness patch may add `inject` to an existing row. This makes the adapter wait for a service without touching its `config`, so its settings stay editable.
- Without that wait, a plugin loses the race and has no effect.
- Moving to 1.11.0 completely would also remove 96 chat models.

## Decision

- For Desktop and npm installs, `/update-catalog` downloads the newest stable Pi AI in the adapter's range from the npm registry, verifies its SHA-512, requires the same `schemaVersion`, and keeps only its chat models. The next launch loads them through an embedded plugin, `dshrs-catalog`. Pi AI's code and every installed file stay as they are.
- The data is newer than the code reading it, so the plugin takes only what that code handles:
  - **Add** a model when its provider already uses its API and endpoint, and its API already uses its compatibility flags. The endpoint rule also keeps data from sending a key to a new host.
  - **Correct** name, context window, output limit, price, and image support together with its limits.
  - **Never** remove a model, or change `compat`, `thinkingLevelMap`, `api` or `baseUrl` of an existing one.
- The plugin always provides the service the adapter waits for. If the data cannot be applied, it logs why and the bundled models are used.
- State is kept per Harness version, and data applies only to the Pi AI version it was prepared for.
- With no update selected, the launch is unchanged.
- The pnpm path keeps its full staged copy.

## Alternatives

- **Redirect Pi AI imports with a Node loader hook.** A real upgrade, but it needs a copy of Desktop's private launch command, about 107 MB per generation, and runs new code under an adapter not tested with it.
- **A second, standalone Harness.** Hundreds of megabytes and another runtime to keep in step.
- **`models` entries in configuration.** Replaces a provider's whole list and loses metadata.
- **Put the overlay in the shared home patch**, so Desktop's window loads it too. If dshrs is then moved or removed, every Pi AI provider stops loading in the app.

## Consequences

- The plugin relies on Pi AI internals (`dist/models.generated.js` and the data layout). Pin upgrades must run `tests/model-catalog-harness.mjs`.
- Fixes in newer Pi AI code do not arrive this way, and neither do new providers.
- Desktop's window does not show the new models. It runs its own Harness process.
- Starting on an added model fails after a rollback or a Harness update that lacks it; the error says what to do.
- Remove this once Harness offers a supported way to update its catalog.
