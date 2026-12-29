# 0038: Changing a shared key names everyone who reads it

**Status:** Accepted. 2026-12-29. Extends the shared-key guard of [ADR 0006](0006-custom-providers.md) to `/providers`, and replaces its limit to `llm-pi-ai` providers.

## Context

Several providers can read one key. The custom provider editor asked before replacing such a key, but **Set API key** and **Clear API key** in `/providers` did not, so a new key could reach another provider's address unnoticed.

## Decision

- A provider reads a key if its profile names it, or if it is set up without naming one and the key is among those pi-ai looks up for it by itself (`groq` reads `GROQ_API_KEY`).
- `/providers` puts every such provider in the action's name, and choosing it is the consent. The bridge refuses the change if the list it was sent is not the current one.
- The custom provider editor uses the same rule.

## Consequences

- A provider signed in with an account is named too if it could fall back to the key.
- Keys that other Harness features read are not known here.
