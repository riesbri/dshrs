# 0020: Keep one spare Harness for the next window

**Status:** Accepted. 2026-12-22.

## Context

Nearly all of a launch is Harness loading its plugins, plus DeepSeek's model listing. Harness learns the folder, model and options only from `initialize`, so one that has booted but not been initialized can wait for a window. Turning plugins off or a compile cache gained little or nothing.

Checked on 0.3.0-rc.4, with isolated homes:

- What boot freezes: the environment, the directory (the sandbox's fallback root, relative file paths and MCP servers use it), both `.env` files, both `cordis.patch.yml` files, the profile's `package.json` and `compatibility.json`, and the reminder store. Credentials are watched.
- Harness exits when its input closes.
- An idle Harness is not harmless when reminders exist. It held a due one until exit, and its reminder store rewrites the whole file from memory: it erased a reminder another process had added. One that booted without active reminders has nothing to deliver or write: a reminder added by another process stayed untouched when it fell due and when that Harness exited.

## Decision

- Once a window is ready, and again when it closes, dshrs starts a holder: itself in a hidden mode, which boots one Harness the way a cold launch does and waits. The next window takes over its pipes and bridge socket by descriptor passing, then sends `initialize` as usual. Nothing is relayed.
- A spare stands in only for the launch it is identical to: same dshrs, Harness, home, model data, directory, umask, environment and frozen files. Only variables that name a terminal window may differ; the plugin sets those before the handover. An unknown difference means a cold launch. The directory is compared by device and inode, as the holder and the window are really in it, because a path can come to name another folder.
- No spare is kept once Harness has loaded an active reminder, or if the profile loads a plugin from a local file, which could be edited unnoticed. A waiting spare checks its frozen files every five seconds and ends when one has changed, so one can be there for that long after a reminder is added, or a second longer if a claim stalls just then. It writes nothing meanwhile, and cannot be claimed because the claim checks again.
- Any miss, refusal or silence means a cold launch. One deadline of a second covers the whole claim, from connecting to holding the descriptors. If Harness has let go of its pipes by then, or taking it over fails, the window also launches its own, as long as it has not sent `initialize`; from then on nothing is retried. So nothing can be lost or sent twice.
- The open log is handed over with the pipes, so diagnostics can be rotated or cleaned while a spare waits.
- One spare per user, held under a file lock, for at most four hours. The latest launch decides what it is for.
- The holder stays Harness's parent for the session. It ends Harness if the window dies and reports its exit, so there are no orphans and no signals to a reused PID.
- The socket is in a directory only the user can open. Environments are compared in memory; files record outcomes and variable names, never values.
- Off for `--dsh`, `--patch`, other profiles and `DSHRS_WARM_START=off`. `dshrs doctor` reports the spare and why the last launch was cold.

## Alternatives

- One spare for any folder: tools behaved the same, but the sandbox's fallback root would name another project, and `.env` and MCP servers would be the wrong ones.
- A shared server (Harness's Web host, or a broker): a second transport and session owner. The Web host also used more memory and started more slowly.
- Starting at login: more to install and remove, to save one launch a day.

## Consequences

- A spare costs about 240 MB of resident memory while it waits, and a 3 MB holder during a session. Its MCP servers run, and Harness refreshes the model listing every ten minutes, as in any open window.
- The first launch, a change of folder and a home with active reminders stay cold.
- Pin upgrades must recheck what boot freezes and rerun `tests/spare-harness.py`.
