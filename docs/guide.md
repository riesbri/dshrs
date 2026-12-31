# Guide

How to use dshrs day to day. For keys see [keyboard and mouse](keybindings.md), and for setup and problems [install, update and troubleshooting](install.md).

## Start

| Command | Effect |
| --- | --- |
| `dshrs` | New session in the current directory |
| `dshrs "prompt"` | New session that starts with this prompt. A `/command` or `!command` waits for Enter |
| `dshrs -c`, `--continue` | Continue the latest session of this directory; add a prompt to send it there |
| `dshrs --resume [SESSION]` | Reopen a session by ID with its saved model and effort, or choose one from the list |
| `dshrs --model PROVIDER/MODEL` | Use this model for new sessions (a reopened session keeps its saved model) |
| `dshrs --help` | All options |

A prompt that begins with `-` goes after `--`.

On an empty launch or after `/new`, the Harness whale scales to the terminal, breaches once and disappears. You can type immediately. Sending a prompt clears it early. It never appears on resume. Toggle it in **`/settings` → Interface → Welcome whale**; turning it on in an empty session plays it when you close the menu. Small windows, High contrast and Plain (`NO_COLOR`) omit it.

### Environment variables

| Variable | Effect |
| --- | --- |
| `DEEPGRAM_API_KEY` | Enables [voice](#voice) |
| `DSHRS_MODEL` | Default model for new sessions, over the one saved by `dshrs setup` |
| `DSHRS_HARNESS`, `DSHRS_DESKTOP_APP`, `DSHRS_DSH` | [Which Harness to use](install.md#which-harness-dshrs-uses) |
| `DSHRS_WARM_START=off` | No [warm start](#warm-start) |
| `DSHRS_THEME` | `tide`, `ember`, `paper` or `contrast`, over the saved `/theme` |
| `NO_COLOR` | Start without color |
| `DSHRS_SMOOTH_SCROLL=0` | PageUp and PageDown jump instead of gliding |
| `DSHRS_WHALE` | `static` for the still without motion, `off` or `0` to hide the whale |
| `DSHRS_VOICE_MODEL` | Deepgram model (default `nova-3`) |
| `DSHRS_STARTUP_REPORT` | Write a [startup report](startup-report.md) to this new file |
| `VISUAL`, `EDITOR` | Editor for Ctrl+G (default `vi`) |

Provider keys such as `DEEPSEEK_API_KEY` are passed on to Harness. dshrs does not load `.env` files itself; [`.env.example`](../.env.example) is a template for `set -a; . ./.env; set +a`.

## Prompts

- **`@`** completes files and directories of the session's directory. The path is inserted as text.
- **`/`** completes commands, those of your Harness plugins, and the skills you can invoke. `/skills` browses the skills. A plugin's command runs at once, also during a turn, and the model is not asked; Esc or Ctrl+C stops it, after the turn if there is one. A `/name` that nobody knows, such as `/modle`, stays in the prompt with the nearest name; Enter again sends it to the model.
- **History:** ↑ and Ctrl+R bring back the last 100 prompts and commands (except `/quit`) as they looked, blocks included: this session's first, then those sent from the same directory in earlier sessions. Edits to a recalled prompt are kept while you move through history, and ↓ past the newest one, or undo with no edits left to take back, returns to the prompt you were writing. So does running a command typed over one; switching sessions keeps that prompt with its session. After resuming a session, long prompts come back as a block, except single-line commands, which stay readable.
  Sent prompts and commands, pasted text included, are saved as plain text in files only you can read. Delete the `prompts` folder in dshrs's state directory (macOS: `~/Library/Application Support/dshrs/state`, Linux: `~/.local/state/dshrs`) to forget them.
- **Copying** sends the text to the terminal (OSC 52) and, unless you are on SSH, to the desktop's clipboard with `pbcopy`, or on Linux `wl-copy` or `xclip`. On Linux without a display only the terminal gets it, and Ctrl+V has nothing to read.
- **Images:** Ctrl+V attaches the one on the clipboard, or pastes the clipboard's text if there is none; `/image <path>` one from disk (PNG, JPEG, WebP or GIF, up to 50 MiB each and 20 per message).
- **Pastes** of more than three lines or 800 characters collapse into a block, as do shorter ones with characters the composer cannot show, such as terminal escapes. The exact text is sent either way. Ctrl+P [edits](keybindings.md#pasted-text) the block nearest the cursor; pasting the same text again right after its block opens it in the prompt.
- **Ctrl+G** edits the whole prompt in your editor. Blocks you leave alone stay collapsed.
- **Files:** `/attach <path>` attaches any file as it is. `/detach` removes what is staged.

### Shell commands

Start the prompt with `!` to run a shell command yourself, such as `!git status`. The composer turns red. It runs in the session's directory, outside the agent's sandbox and permissions, and its output appears in the transcript.

**The model is not asked.** It sees the command and its output with your next prompt.

- Esc or Ctrl+C stops the command; there is no time limit. If a turn is running too, the first press stops the turn.
- During a turn, commands wait above the composer and run when it ends. A prompt entered after a command waits for it and then sends itself, so the model sees the output. ↑ brings the last one back.
- Text pasted into a command stays readable, up to 4 KiB. A collapsed paste cannot run.
- Tab completes from earlier commands, or else a path in the session's directory.
- A long output shows its first and last lines, or only the last ones if the command failed. Click it, or press Ctrl+O, to see more. Ctrl+F searches it too.
- Commands run in `bash`, without your aliases, and cannot ask for input. `cd` lasts for one command (`/cd` changes the session's directory), and variables that look like credentials are removed.
- A program left running with `&` runs on, out of reach of Esc, until you quit dshrs. One that detaches itself fully, as a daemon does, outlives that too.

### While a turn runs

Enter **steers**: Harness adds your message to the running turn at its next step. `/enter queue` makes Enter queue a new turn instead. A message with attachments is always queued. The footer says which will happen.

A steer or queued prompt stays above the composer until Harness takes it. ↑ on the first line brings waiting text prompts back for editing, and `/queue clear` withdraws the queued ones.

Esc or Ctrl+C interrupts the turn and keeps what you have typed. Queued prompts stay queued. If the turn does not stop, Ctrl+C twice more quits. `/compact` shortens the context, `/plan` enters plan mode, and `/goal <objective>` sets a goal; these are Harness's own commands.

## Permissions

When a tool needs your approval, a panel shows the whole command or edit, including a subagent's call when its arguments are available. Enter allows it once, ↓ then Enter rejects it, and Esc cancels. The panel takes answers only after half a second of quiet input, so typing a follow-up or clicking before then cannot approve it. If the call's details are unavailable, the panel says so, selects **No**, and Enter rejects.

`/permissions` chooses among Harness's presets, and Alt+P cycles through them, also during a turn. The footer shows the preset in effect.

## Reading the transcript

Consecutive tool calls fold into one summary row, such as `● Searched for 2 patterns, read 3 files · 1 failed`. Click the summary to open it, or a call's icon to see its arguments and output.

While a turn runs, the last line of the run says what is happening now, below any diffs: the thought being written, the call being prepared or the command running. Thoughts and calls that take a second or longer show their time if the row has room for it. The time a call waited for your approval does not count.

| Command | Choices |
| --- | --- |
| `/view` | `normal` summarizes tool runs, `focus` also folds interim replies, `detailed` opens everything. Ctrl+O toggles `detailed` |
| `/thinking` | `collapsed` shows one line of each thought, the latest while it streams and then the first, `full` all of it, `hidden` none |
| `/diffs` | `on` shows the change each edit applied, `off` hides it |
| `/theme` | Tide, Ember, Paper (for light terminals) or High contrast |

These choices, and `/enter`, are remembered.

`/find` or Ctrl+F searches the recent transcript. New output never moves the page while you read back; Esc returns to the live end.

## Sessions

- **`/sessions`** lists past sessions, latest first. Type to filter by title, directory or ID, and press Enter to open one. The previous session is selected, so `/sessions` then Enter switches back and forth. Ctrl+S or → shows a session's subagents.
- **`/new`** starts a session, and **`/resume <id>`** reopens one with the model and reasoning effort saved for it.
- **`/clear`** clears only the screen. Harness keeps the session.
- **`/cd <path>`** changes the session's directory.
- **`/older`** pages through saved events that are no longer in the transcript.
- **`/session`**, **`/usage`**, **`/context`** and **`/cache`** show the session's details, tokens, context window and prompt cache. **`/todos`** shows the agent's task list.

Unsent drafts stay with their session until you quit.

Two features need an optional Harness plugin, which you load with `--patch FILE`:

- [`turn-review.patch.yml`](../examples/turn-review.patch.yml) enables `/turns`, a list of turns with the files and diffs of each.
- [`session-search.patch.yml`](../examples/session-search.patch.yml) enables `/sessions <text>`, which searches the content of sessions.

## Subagents and jobs

While subagents or workflows run, they are listed under the prompt, as a tree below `main`. `(+2)` after a name counts the running subagents it started itself, or for a workflow those its agents started; open it to list them. A dot pulses in colour while a subagent thinks, writes or uses a tool. It is grey while it waits for the model, and hollow while it waits for its own subagents. One that finished leaves the list after 5 seconds, one that failed or was stopped after 30; `x` removes it at once. Press ↓ to enter the list and Enter to open one, or click it. Its conversation takes the place of the main one and is followed live, while the prompt and the list stay. It begins with the task the main agent gave it, under **From main**; `›` marks what you wrote. Esc, or `main` in the list, returns to the main agent. Enter on a workflow lists its agents.

With a subagent open, the prompt goes to it. If it is running, it reads the message at its next step; if it has finished, it continues. Each subagent keeps its own draft. The title, the footer and `/context`, `/cache`, `/usage`, `/todos` and `/session` are about it too. Shift+Tab, `/reasoning` and `/model` change what it runs on from its next step, and skills work as usual. The main agent keeps its own model. `/permission`, `/compact`, `/plan`, `/goal` and `!` stay with the main agent: Esc first.

Harness still reports its result to the agent that started it, so the main agent may start a turn when it ends.

To stop a subagent, select it in the list and press `x` twice. Subagents it started itself keep running. Esc in the main conversation stops only the main agent: its subagents go on, and each one that ends starts a new turn with its result.

`/work`, or a click on the count in the footer, shows everything Harness does beside the main agent: what is running, what has finished and what is scheduled. The selected item's task, activity, result or output is beside the list; in a narrow terminal, press `i` for it. Enter, or `m`, opens a subagent in the chat. `x` twice stops a subagent, a background job or a background workflow.

[`/settings` → **Interface** → **Subagent list**](settings.md) turns the list under the prompt off.

[`/settings` → **Subagents**](settings.md#subagents) chooses the models subagents may run on.

### Schedules and watching

`/work` lists schedules that have not ended, with this session's first, and shows the next run and the prompt of the selected one. From a session the schedule belongs to, press `p` to pause or resume it, or `x` twice to delete it. The transcript shows when a schedule is created and when it starts a turn.

Schedules run only while Harness is open. Separate windows do not see each other's changes, so manage a schedule from one window. For a watch without a set interval, the agent is encouraged to use a background job that wakes it only when something changes. The job ends with the session. See [ADR 0022](adr/0022-schedules-and-watching.md).

## Models and providers

`/model` lists the models of every active provider; `/model PROVIDER/MODEL [effort]` selects one directly. It changes the current session, and `/new` keeps the choice. Reopening a session restores the model and reasoning effort saved with that session rather than the launch route; `/reasoning` or Shift+Tab changes the reasoning effort.

`/providers` lists the providers Harness supports. There you can sign in, set or clear an API key, and activate or remove a provider. If several providers read the same key, the action names them all. On a remote machine, choose the device-code sign-in, or open the link elsewhere and paste the redirect address back. For a gateway or local server see [custom providers](custom-providers.md).

`/update-catalog` adds models published after your Harness was built. It downloads model data from npm for the next launch and changes neither Harness nor the desktop app. `/update-catalog rollback` undoes it. After a Harness update, run it again if you need to.

## Voice

Voice transcribes speech with [Deepgram](https://deepgram.com) and puts the text at the cursor. It never sends the prompt for you. It is experimental.

1. Set `DEEPGRAM_API_KEY` in the environment that starts dshrs.
2. `/voice on`, then hold Space to talk. With `/voice tap`, Space starts and stops.
3. `/voice off` turns it off, and `/voice status` shows its state.

Holding Space needs a terminal that reports key releases (the Kitty keyboard protocol); otherwise use `/voice tap`. dshrs records from the default microphone of the machine it runs on, so over SSH that is the remote machine's.

Release builds include voice. When you build from source, add `--features voice`.

## Warm start

When a window is ready, dshrs starts one more Harness for the next window, so that opening dshrs again in the same directory skips most of the startup.

The spare uses about 240 MB of memory and ends after four hours. While it waits, its MCP servers run and it refreshes the model list, as in an open window. If the directory, environment, settings, dshrs or Harness differ, it is not used and dshrs starts normally. None is kept while Harness has active reminders, or for launches with `--dsh`, `--patch`, `--no-bridge` or another `--profile`.

`dshrs doctor` shows whether a spare is waiting and why the last launch did not use one. `DSHRS_WARM_START=off` turns warm start off. The design is in [ADR 0020](adr/0020-spare-harness.md).
