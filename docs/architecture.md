# Architecture

## Boundary

dshrs is a terminal frontend with a narrow Harness adapter. It has no agent loop of its own ([ADR 0001](adr/0001-harness-ownership.md)).

- **Harness** owns prompt admission, sessions, persistence, permissions, tools, providers, credentials and settings.
- **Rust** owns the keyboard, the composer, the transcript view and the status area. What it shows is a bounded cache, not a second session store.
- **Transport** is an owned Harness SDK subprocess that speaks newline-delimited JSON-RPC on stdio. The embedded `dshrs-bridge` plugin adds what the SDK lacks over a private Unix socket: interrupt, history, live text, shell commands, plugin commands, Work, catalogs and settings ([ADR 0003](adr/0003-sdk-with-bridge-plugin.md)). Protocol traffic never mixes with terminal output or diagnostics.

A prompt receipt from the [SDK protocol](https://github.com/deepseek-ai/deepseek-harness/blob/42235f1263a2e7bd2e07617d27f498dcbb77a261/packages/sdk/protocol/README.md) acknowledges queueing, not completion. Resume restores Harness's history but does not replay it, so the bridge reads a bounded part of it. Before Harness's `session/resume` records the launch route over a session, the bridge reads the session's saved model selection so dshrs can restore it through Harness's own `session/model` ([ADR 0023](adr/0023-resume-restores-saved-route.md)). Interrupt goes through the bridge, never by killing Harness.

The UI uses the alternate screen ([ADR 0002](adr/0002-fullscreen-terminal.md)).

## Source map

`main.rs` runs the [event loop](event-loop.md) between the terminal, `App` and a `Transport`. Dependencies point from the terminal towards `transport.rs`, whose types are the only contract between the frontend and the SDK adapter.

| Area | Owner | Child modules |
| --- | --- | --- |
| Frontend state | `app.rs` holds `App`, its effects and timers | `updates` dispatches transport updates and `keys` dispatches input; `command`, `submission`, `sessions` (picker, title demand, idle prefetch and stashes), `providers`, `routing` (model and effort), `permissions`, `session_info` (context, cache, inspection), `live` (streaming), `activity`, `agent_list` (subagents under the prompt), `agent_view` (a subagent's conversation in place of the main one), `agent_facts` (what that subagent runs on and has used, and choosing its model), `pointer`, `clipboard` (copy, cut and paste), `paste_editor` (the Ctrl+P panel's place in the app), `find_bar`, `tool_inspector`, `shell` (shell mode), `plugin_commands`, `unknown_command` (asks before a mistyped `/name` is sent) and `dictation` own the rest |
| SDK adapter | `sdk.rs` holds `SdkSession` | `process` (child process), `attachment` (resume, saved-route restore and replay), `operations` (the `Transport` impl), `controls`, `calls` and `bridge_frames` (bridge requests and replies), `events`, `requests` (approvals and questions), `next_step` (steers), `provisional`, `decode` |
| Subagents and Work | `work/model.rs` parses what the bridge reports and builds its calls; `work/store.rs` holds the one roster both views read | `tree` puts each subagent below the one that started it, with its state; `list` is the list under the prompt (`rows` chooses what it lists), `ui` the `/work` dashboard (`roster` orders its rows, `render` and `panel` draw them), `conversation` the updates of a subagent's log, `job_output` a job's tail, `confirm` the two presses of `x` |
| Streaming output | `live.rs` holds what the model writes before Harness commits it | |
| Transcript | `transcript.rs` stores cells, layout caches and anchors | `cells`, `tools`, `shell` and `runs` render; `search` defines find fields; `text` fits columns |
| Prompt history | `prompt_history.rs` defines an entry and how it comes back to the composer; `app/submission.rs` stores and browses them; `prompt_store.rs` saves sent prompts per directory ([ADR 0024](adr/0024-prompt-history-across-sessions.md)) | |
| Composer | `composer.rs` holds the draft, its layout and undo | `blocks` decides when a paste collapses and edits blocks in place; `keys` edits a draft from the keyboard; `kill` keeps deleted text for Ctrl+Y. `paste_editor.rs` is the Ctrl+P panel, with a draft of its own; `app/paste_editor.rs` opens it and puts its text back |
| Drawing | `view.rs` draws the frame; `modal.rs`, `picker.rs`, `dialog.rs` and the `*_ui.rs` files draw dialogs | `picker.rs` filters and draws lists and records the rows drawn for lazy details; `markdown.rs`, `syntax.rs`, `wrap.rs`, `highlight.rs` and `theme.rs` are shared; `stopwatch.rs` counts elapsed time and formats it. `mouse.rs` collects the clickable areas of each frame, and `links.rs` finds web links; `app/pointer.rs` turns a click into the action its key has. `whale.rs` owns the new-session whale's playback, scaling and packed frames |
| Desktop tools | `external.rs` runs the editor and link opener; `clipboard.rs` reads and writes the system clipboard | |
| Install and launch | `managed.rs` installs and selects versions; `desktop.rs` finds the desktop app; `catalog.rs` updates model data; `cli.rs` parses options | `catalog/overlay` holds model data for desktop and npm installs |
| Warm start | `spare.rs` boots, holds and hands over the next window's Harness ([ADR 0020](adr/0020-spare-harness.md)) | |

Child modules see their parent's private fields, so splitting an owner widens nothing outside it. Tests sit next to the code as `<module>/tests.rs`.

## Extending it

Prefer capabilities Harness advertises, and add a narrow bridge operation only for a demonstrated gap. Do not read or write the session store directly, expose arbitrary Harness services, or add another agent runtime.

### Adding a Harness setting to `/settings`

Settings go through an allowlist on both sides of the bridge ([ADR 0014](adr/0014-native-settings-bridge.md)):

1. Add a `SETTINGS_TABLE` row in `src/bridge/dshrs-bridge.mjs` with a stable ID, the namespace, path and value range. Extend validation for a new kind of value.
2. Add the `SettingId` variant and `SettingDef` in `src/settings.rs`.
3. Extend the choices in `src/settings_ui.rs` if the kind of value is new.
4. Add cases to `tests/settings-bridge.mjs`, `tests/settings-harness.mjs` and the Rust tests, and describe the setting in [settings.md](settings.md).

## Session ownership

Harness holds a write lease on each session for as long as it has it open. The SDK keeps every session it has opened until it shuts down and cannot release one, so a window that shows session B may still own session A. The lease error does not say who holds it.

dshrs therefore explains the conflict and never takes a session over or ends another process. Quitting the owner releases the lease, and so does its crash. Deleting the lock file can corrupt the session.
