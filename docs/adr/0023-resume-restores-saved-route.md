# 0023: Resume restores the session's saved model

**Status:** Accepted.

## Context

Harness's `session/resume` records the route it was initialized with as the resumed session's model. dshrs always initializes it with a concrete launch model, so reopening a session replaced its model and dropped its reasoning effort. Harness still has the saved selection before the resume and can be asked for it without opening the session.

## Decision

1. Before resuming, dshrs reads the saved provider, model and effort through the bridge (`session/route`, read-only).
2. If they differ from the launch route, dshrs applies them after the resume with `session/model`, before any prompt can be sent. Harness validates and records the change.
3. A failed or late read resumes on the launch route. A failed restore warns and opens the session on the route Harness kept.
4. **A reopened session keeps its own model**, even over `--model` and `DSHRS_MODEL`. Those choose the model of new sessions; `/model` changes an existing one. A restored model does not become the choice that `/new` keeps.

## Alternatives

- **Show the saved model without restoring it:** the next request would still use the launch model.
- **Work it out from replayed history:** the history is bounded, and Rust would repeat Harness's rules.
- **Initialize Harness with the saved model:** happens once per process, so it cannot cover later switches.
- **Let `--model` win:** the printed resume command carries the launch model, so using it would overwrite the session's.

## Consequences

- Harness may record an extra model selection in the session's log.
- `--no-bridge` cannot restore the model.
