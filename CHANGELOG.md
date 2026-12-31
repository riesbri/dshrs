# Changelog

This file follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

## [0.1.1] - 2026-12-31

### Added

- **Times:** thoughts and tool calls that take a second or longer show how long they took, and count while they run. Waiting for your approval does not count.
- **Copy and paste around a selection:** Ctrl+C copies selected text, and typing, pasting, Backspace, Delete and Ctrl+X act on a selection in the prompt. Ctrl+V pastes text when the clipboard has no image. Copies also reach the desktop's clipboard outside SSH.
- **More editing keys:** redo, Alt+Y to swap in an earlier deletion, and ⌘ shortcuts on terminals that pass them on. See the [key bindings](docs/keybindings.md#editing).
- **Edit a pasted block:** Ctrl+P opens it in a panel with the prompt's editing keys. Ctrl+P and Ctrl+N also step through prompt history.
- **Prompt history across sessions:** ↑ and Ctrl+R also bring back prompts and commands sent from the same directory before. They are saved as plain text in files only you can read; the [guide](docs/guide.md#prompts) says how to forget them.
- **Shell mode:** start a prompt with `!` to run a shell command. The output appears in the transcript, and the model sees it with your next prompt.
- **Plugin commands:** slash commands from Harness plugins appear in the `/` menu and run at once, without asking the model. Esc or Ctrl+C stops one.
- **Running subagents under the prompt:** they form a tree below the main agent, and a dot pulses beside each one that is doing something. Finished ones leave after a few seconds. Press ↓ to enter the list and Enter, or click, to open a conversation in place of the main one. Esc returns. `/settings` → **Interface** turns the list off.
- **Message a subagent:** with its conversation open, the prompt goes to it, whether it is running or has finished. What the main agent told it is shown under **From main**.
- **The view follows the subagent:** with one open, the title, the footer, `/context`, `/cache`, `/usage` and `/todos` show its values. Shift+Tab, `/reasoning`, `/model` and skills apply to it. Esc brings the main agent's back.
- **Subagent limit:** `/settings` → **Subagents** → **Active at once** sets how many subagents a session may run at the same time.

### Changed

- **Mistyped commands:** Enter on a `/name` that nobody knows, such as `/modle`, keeps it in the prompt and suggests the nearest one. Enter again sends it to the model.
- **Faster `/sessions`:** the session list prefetches in the background once startup is idle, so opening the picker shows rows immediately. Visible titles load on demand (and as you scroll or filter) instead of reading every session's log up front, and repeated opens share an in-flight refresh.
- **Recalled prompts** come back as they looked, with pasted blocks still collapsed. Your draft and any edits to a recalled prompt survive moving through history, and ↑ and ↓ keep browsing when a recalled prompt is a command.
- **Live line:** the last line of a running tool run stays below its diffs, and follows a thought while it is written instead of showing its first line.
- **Pastes** of at most three lines and 800 characters stay inline. Tabs and line endings are sent exactly as pasted, and Ctrl+G leaves blocks you do not touch collapsed.
- A `/command` given as the launch prompt waits in the prompt for Enter, as `!` does.
- Commands that cannot run yet, such as `/new` during a turn, stay in the prompt.
- **Ctrl+C** stops a running turn first and keeps the draft, then clears it, then quits. Esc closes the slash menu before it stops a turn, and quitting warns while a turn runs.
- **`/work`** shows running, finished and scheduled work in one list, with nested subagents under the one that started them and the selected item beside it. It keeps results and job exit codes, stops background workflows, and opens a subagent in the chat. It is only as tall as what it shows.
- `x` twice, instead of `k`, stops a subagent or job and deletes a schedule.
- **Subagents in the chat:** those started together share one block, and one that ends is named as in the list.
- Interrupting the main agent says how many subagents keep running.
- Supports DeepSeek Harness 0.3.0-rc.5, up from 0.3.0-rc.4.

### Fixed

- **Catalog update safety:** cancelling `/update-catalog` or a timeout now kills only the updater's process group through libc, instead of starting an external `kill` that procps-ng could misread as signalling every process you own.
- **Answering permission and question panels:** new approvals, questions and plan reviews wait for 500 ms of quiet input after they are shown before accepting an answer, so typing a follow-up cannot approve or answer one. Input during the wait restarts it and is discarded; Esc and Ctrl+C still cancel.
- Pressing Ctrl, Alt or Shift alone no longer counts as a key on terminals with the Kitty protocol, and ⌘ shortcuts no longer act on dialogs and approvals.
- Running a command or switching sessions while a recalled prompt is shown no longer loses the draft behind it.
- Enter right after Ctrl+V waits for the clipboard instead of sending without the paste. A paste right after a copy never brings back older text or lands in another session, and quitting ends a clipboard tool that hangs.
- Subagent approvals show the full command or edit, and approvals without call details warn, preselect **No**, and reject on Enter.
- A workflow with more agents than the subagent limit no longer fails as soon as it starts. It runs as many as the limit allows and the rest wait.
- `/providers` names every provider that reads a key before it sets or clears one, so a new key no longer reaches another endpoint unnoticed.
- `/providers` no longer reports success when a key is still set in the environment or a provider is inherited, says when a key was not stored, and activating a provider never erases settings another window wrote.
- Clearing a field of an inherited custom model leaves it empty instead of taking another model's value.
- A prompt sent while a turn is stopping becomes the next turn instead of a steer that stays pending.
- Sign-in errors no longer quote the provider's reply, which could contain tokens.
- One slow provider no longer makes the whole `/model` list time out, and a history page too large to send no longer ends Harness.

## [0.1.0] - 2026-12-23

The first release. It supports DeepSeek Harness 0.3.0-rc.4 on macOS (Apple silicon) and Linux (x86_64 and ARM64).

### Added

- **Terminal UI** for DeepSeek Harness with live streaming, Markdown, summarized tool runs, inline diffs, local search, four color themes and mouse support.
- **Prompts** with `@` file and `/` command completion, history, images, file attachments and an external editor. Enter during a turn steers it or queues the next one.
- **Sessions:** browse, resume, switch and search them, and page through older history. `dshrs -c` continues the latest one.
- **Permissions:** approvals that show the whole command or edit, and quick switching between Harness's presets.
- **`/work`**, a live view of subagents, workflows, background jobs and schedules. Enter on a subagent opens its conversation, also after it has finished. Open a schedule to pause, resume or delete it from its session.
- **Models and providers:** sign-in, API keys, custom providers, reasoning effort, and `/update-catalog` for newer models.
- **Subagent models:** `/settings` → **Subagents** chooses allowed models and a default. Stale or overridden selections are rejected without changing the profile.
- **DeepSeek Harness desktop app** support on macOS: dshrs uses its Harness and shares its sessions, credentials and models. Without the app, `dshrs setup` installs a managed Harness.
- **Voice dictation** (experimental) through Deepgram.
- **Warm start:** one idle Harness is kept ready so the next window in the same directory opens sooner. `DSHRS_WARM_START=off` turns it off.
- **Welcome whale:** the DeepSeek Harness whale breaches once on an empty launch or `/new`. Turn it off in `/settings` → **Interface**.
- **One-command install**, `dshrs update`, `dshrs rollback` and `dshrs doctor`. Release archives are checked by SHA-256 and carry build-provenance attestations.
