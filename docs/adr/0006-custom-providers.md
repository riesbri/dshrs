# 0006: Custom providers through typed bridge operations

**Status:** Accepted.

## Context

People need to add a gateway or local server without editing Harness configuration by hand. Harness already validates and writes settings, stores credentials and discovers models. It does not guard against three things an editor can cause: a stored key or header reaching a newly typed address, a settings write that succeeds when its credential write fails, and a discovery that never ends.

## Decision

The bridge gets purpose-specific `providers/custom/*` operations, not a generic settings write.

- **Schema:** protocols, reasoning levels and input types come from Harness's live schema.
- **Saves** change only the edited fields, at the revision the editor loaded. Settings are written first, then the credential. If the credential fails, the reply says so and only the key is retried; nothing is rolled back.
- **Endpoint guard:** the bridge asks for confirmation before
  - a stored key or saved headers could reach an address they were not used with;
  - a typed key replaces one that other providers share;
  - a new provider adopts a key that already exists.

  It works this out again on every call, and accepts an answer only if everything the user was shown still matches. Typing a new key does not skip the question, because the old one would serve the new address until the new one is stored. A key it cannot inspect counts as set.
- **"No key"** is refused when an inherited layer declares the key, because Harness would keep sending it.
- **Discovery** ends after 20 seconds or when cancelled, returns at most 2,000 models and stores nothing. A configured list too large to edit is refused, never cut.
- **Secrets** and header values never cross the bridge towards the frontend, and errors are scrubbed of typed keys.
- **Removal** keeps the credential. A provider declared by an inherited layer cannot be removed.

## Consequences

- The guard is in the bridge, so no path through the UI can bypass it. It cannot see a credential that changes outside Harness's settings after the check, such as one from the environment.
- Harness refuses requests without a key.
- Warnings about shared keys cover only `llm-pi-ai` providers.
- Any save copies the composed configuration into the profile, as Harness's own editor does.
