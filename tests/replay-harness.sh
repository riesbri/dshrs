#!/bin/sh
# Launches the pinned Harness with a keyless replay provider `fixture/fixture`.
#   DSHRS_RUNTIME  directory with node_modules/.bin/dsh and @deepseek-ai/dsh-llm-replay (the manifest-pinned version)
#   DSHRS_FIXTURE  a session.v4.jsonl from snapshots/sdk/<name>/ at the pinned Harness commit
#   DSHRS_PATCH    optional extra Cordis patch (for example a scenario's test plugin)
#   DSHRS_PACE     optional milliseconds between replayed stream chunks
#   DSHRS_OVERRIDE optional llm-replay override sidecar, e.g. {"patches":[{"at":0,"entry":{"kind":"hang"}}]}
# Use as the dsh binary: dshrs --dsh tests/replay-harness.sh --home <home> --model fixture/fixture
set -eu
: "${DSHRS_RUNTIME:?set DSHRS_RUNTIME}" "${DSHRS_FIXTURE:?set DSHRS_FIXTURE}"
patch="$(mktemp "${TMPDIR:-/tmp}/dshrs-replay.XXXXXX.yml")"
cat >"$patch" <<YAML
- insert:
  - id: llm-replay
    name: '$DSHRS_RUNTIME/node_modules/@deepseek-ai/dsh-llm-replay/lib/index.js'
    config:
      file: '$DSHRS_FIXTURE'
${DSHRS_OVERRIDE:+      overrideFile: '$DSHRS_OVERRIDE'
}${DSHRS_PACE:+      paceMs: $DSHRS_PACE
}      providers:
        - id: fixture
          name: Fixture
          models:
            - id: fixture
              contextWindow: 128000
YAML
if [ -n "${DSHRS_PATCH:-}" ]; then
  exec "$DSHRS_RUNTIME/node_modules/.bin/dsh" "$@" --patch "$patch" --patch "$DSHRS_PATCH"
fi
exec "$DSHRS_RUNTIME/node_modules/.bin/dsh" "$@" --patch "$patch"
