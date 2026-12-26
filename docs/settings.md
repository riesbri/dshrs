# Settings

`/settings` has dshrs's own interface settings and a few Harness settings. Type to filter, and press Enter to change a row; the change applies at once. F5 refreshes and Esc goes back.

Some settings have their own commands: `/theme`, `/view`, `/thinking`, `/diffs`, `/enter`, `/model`, `/reasoning`, `/permissions` and `/providers`.

## Interface

| Setting | Values |
| --- | --- |
| Mouse | **On** (default): click, hover, drag to copy, scroll. **Scroll only**: just the wheel. **Off**: the terminal keeps the mouse |
| Subagent list | **On** (default): running subagents and workflows are listed under the prompt. **Off**: only `/work` shows them |
| Scroll speed | 1 (default), 2 or 3 rows per wheel report. Most terminals send several reports per notch |

dshrs saves these in its own `config.json`.

## Subagents

Choose which models the main agent may give a subagent. Then ask for one by its name or part of it: "spawn a flash subagent to run the tests".

- **Allowed models:** a searchable checklist of every model Harness lists. Enter allows or removes the highlighted one. With none allowed, subagents run on the session's model.
- **Default model:** what a subagent runs on when you name no model.
- **Active at once:** how many subagents a session may run at the same time. Harness's default is 8. Pick a number or type one, up to 999. More than 32 shows a warning: many agents at once can hit your provider's rate limits, and their cost adds up quickly.

A `workflow` runs as many agents at once as this limit allows, and the rest wait their turn; one workflow stops at 120. If you set `maxConcurrentAgents` on the `workflow-ptc` row of your Harness profile, workflows keep that number instead.

Changes apply to the next subagent, in running sessions too. A lower limit stops nothing that is already running. The transcript names the model each subagent really runs on.

- Only the `subagent` tool follows the model settings. A forked subagent always runs on the session's model, and so does a `workflow` unless its script names another.
- The list of allowed models becomes part of the main agent's prompt.
- The first change adds a row to your Harness profile. Rows set by `--patch`, added by the shared home patch, switched off or written with `!!js` are read-only here.
- If another window changed the selection or a higher layer controls it, a refused save leaves your profile unchanged. If a first save fails halfway, Harness may keep a disabled row that the next save reuses. If undoing the change also fails, reopen `/settings` to check the current selection.

## Model discovery timeout

When it starts, Harness asks DeepSeek for its list of models and waits up to 5 seconds. On a slow network, a shorter wait makes dshrs ready sooner. If the request times out, Harness uses its built-in list, so the newest models may be missing until a later refresh succeeds.

The setting exists separately for the **API key** and **Account** providers. It does not limit requests to the model, and it takes effect at the next launch.

Each row shows where its value comes from:

| Source | Meaning |
| --- | --- |
| Default | Harness's default |
| Inherited | A lower configuration layer sets it |
| Custom | You set it. Choose **Default** to reset it |
| External | Another window or a `--patch` file set it; read-only here. Restarting dshrs loads a change made in another window |
| Unknown | dshrs could not find out |

If the value changed elsewhere in the meantime, nothing is written and the row is refreshed.

For a value that is not in the list, edit `modelsTimeoutMs` in the provider's row of the profile's `cordis.patch.yml` in your Harness home, and keep the other fields of that row.
