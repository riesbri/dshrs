# Keyboard and mouse

Press `?` on an empty prompt for a short version.

## Composer

| Key | Action |
| --- | --- |
| Enter | Send. While a turn runs, steer or queue it ([`/enter`](guide.md#while-a-turn-runs)) |
| Shift+Enter, Alt+Enter, Ctrl+Enter, Ctrl+J | New line |
| ↑ / ↓ | Move between lines, then through [prompt history](guide.md#prompts). ↑ first brings back queued prompts and pending steers |
| `@` | Complete a file or directory: ↑/↓ choose, Tab or Enter inserts, Esc closes |
| `!` on an empty prompt | Shell command: Enter runs it, Tab completes from history or a path, Esc or Backspace leaves |
| `/` | Complete a command or skill: Tab completes, Enter runs |
| Ctrl+G | Edit the prompt in `$VISUAL`, `$EDITOR` or `vi` |
| Ctrl+V | Attach the clipboard image, or paste its text (on Linux with `wl-paste` or `xclip`). Over SSH this is the remote machine's clipboard: paste text with your terminal's own key. Enter waits while the clipboard is being read; Esc after it gives up the paste |
| Backspace on an empty prompt | Remove the last attachment |
| Ctrl+P | [Edit the collapsed paste](#pasted-text) nearest the cursor. Without one, or while stepping through history with it, same as ↑ |
| Ctrl+N | Same as ↓ |
| Ctrl+S | Put the prompt aside; on an empty prompt, bring it back |
| Ctrl+R | Search prompt history, also inside pasted blocks. Enter or Tab recalls |

### Editing

| Key | Action |
| --- | --- |
| Home / End, Ctrl+A / Ctrl+E | Start or end of the line |
| Ctrl+← / →, Alt+← / →, Alt+B / Alt+F | Move by word |
| Alt+Backspace, Ctrl+Backspace | Delete the previous word |
| Alt+D, Alt+Delete, Ctrl+Delete | Delete the next word |
| Ctrl+W | Delete back to the previous space |
| Ctrl+U / Ctrl+K | Delete to the start or end of the line |
| Ctrl+D | Delete the next character |
| Ctrl+Y | Put back what the word and line keys last deleted; deletions in a row come back together |
| Alt+Y after Ctrl+Y | Swap it for the deletion before |
| Ctrl+_, Ctrl+/, Ctrl+Shift+- | Undo, also a recall that replaced your prompt |
| Alt+/, Ctrl+Shift+Z | Redo |
| With text selected in the prompt | Typing or pasting replaces it, Backspace or Delete removes it, Ctrl+X cuts it. Moving the cursor or Esc drops the selection |

A word is a run of letters and digits, so `src/utils/foo.ts` is four; a collapsed paste is one word. Ctrl+Shift+Z needs a terminal with the Kitty keyboard protocol; others send Ctrl+Z, which suspends.

On macOS, terminals that pass ⌘ on also get ⌘← / ⌘→ (start or end of the line), ⌘Backspace (delete to the start), ⌘Z (undo) and ⌘⇧Z (redo), and ⌘X and ⌘C on selected text. Other ⌘ keys do nothing, and in dialogs, approvals and find only ⌘C does.

### Pasted text

Ctrl+P opens a collapsed paste in a panel. The [editing keys](#editing), the mouse, Ctrl+V and pasting work as in the prompt, and also:

| Key | Action |
| --- | --- |
| Esc | Save and close. The paste stays collapsed; one undo in the prompt reverts the edit. An emptied paste is removed |
| Ctrl+C | With nothing selected, close without saving. After changes it asks for a second press right after |
| Enter / Tab | New line / tab |
| PgUp / PgDn, Ctrl+Home / Ctrl+End | Move by page, or to the start or end |
| Ctrl+G | Edit only this paste in your editor |

Text with characters the prompt cannot show, such as terminal escapes, and text over 512 KiB is read-only there: use Ctrl+G. Such text cannot be pasted or put back into the panel either.

## Session

| Key | Action |
| --- | --- |
| Esc | Close the `/` or `@` menu, else interrupt the running turn, or stop the shell command, the plugin's command or `/compact`; subagents keep running. When idle, twice clears the prompt, which stays in history |
| Ctrl+C | With text selected anywhere, copy it and nothing else. Otherwise each press takes one step back: close the dialog, interrupt the turn or stop the shell or plugin's command (the prompt stays), clear the prompt, then twice to quit |
| Ctrl+D twice on an empty prompt | Quit. This ends a running turn or command, and dshrs says so first |
| Ctrl+Z | Suspend to the shell; `fg` returns. A running turn continues |
| Shift+Tab | Next reasoning effort |
| Alt+G | Toggle plan mode |
| Alt+P | Next permission preset |

Alt+G and Alt+P need a terminal that sends Option as Alt. If yours does not, try Ctrl+Shift+G and Ctrl+Shift+P, set `macos-option-as-alt` in Ghostty, or use `/plan` and `/permissions`.

## Transcript

| Key | Action |
| --- | --- |
| PgUp / PgDn, Shift+↑ / ↓ | Scroll |
| Ctrl+Home / Ctrl+End | Top, or back to the live end |
| Esc | Back to the live end |
| Ctrl+F | Find. Enter or Ctrl+N goes to the next match, Shift+Enter or Ctrl+P to the previous one |
| Ctrl+O | Toggle the detailed view |
| Ctrl+T | Choose a tool call to expand; again for the list of tool runs |

## Dialogs

| Where | Keys |
| --- | --- |
| Everywhere | ↑/↓ and PgUp/PgDn move, Enter chooses, Esc goes back. Typing filters lists |
| Tool approval | ↑/↓ choose Yes or No, Enter confirms, Esc cancels, PgUp/PgDn scroll a long command |
| Questions | `1`–`9` pick an option, Space toggles when several are allowed, Esc dismisses |
| `/sessions` | Ctrl+S or → shows a session's subagents; Ctrl+S, ← or Esc goes back |
| `/older` | `[` and `]` change the page, `L` jumps to the latest events |
| Subagents under the prompt | ↓ on the prompt's last line enters the list, ↑/↓ or Ctrl+P/Ctrl+N move, Enter opens one, `x` twice stops it, `x` removes one that has ended. Esc returns to the main agent's prompt; typing, or ↑ on the first row, to the prompt on screen |
| A subagent's conversation | The keys of the main one. Enter sends it a message, and Shift+Tab cycles its reasoning effort. Esc returns to the main agent and stops nothing; Ctrl+C clears the draft, then returns |
| `/work` | ↑/↓ select, PgUp/PgDn scroll the details, Enter or `m` opens a subagent in the chat, Enter on a workflow lists all its agents, `x` twice stops the selected item. In a narrow terminal `i` shows the details |
| A schedule in `/work` | `p` pauses or resumes it, `x` twice deletes it. Other sessions' schedules are read-only |
| `/settings`, `/providers`, `/sessions <text>`, `/turns`, `/older` | F5 refreshes |

Where a terminal does not report key releases, wait a second between the two presses of `x`. The second must come within three seconds of the first.

The provider editor has [its own keys](custom-providers.md#keys).

## Mouse

| Action | Effect |
| --- | --- |
| Click | Choose a row, press a key hint, place the cursor, or open what the title and footer show |
| Click a tool summary, a call's icon, a `+N lines` row or a thought's `✻` | Open or close it |
| Click a link | Open it in the browser; over SSH, copy it |
| Drag | Select text and copy it on release. Ctrl+C copies it again (also Cmd+C, where the terminal passes it on) |
| Double-click | Copy a word |
| Shift+drag | Your terminal's own selection |
| Wheel | Scroll what is under the pointer |

`/settings` → **Interface** limits the mouse to the wheel or turns it off. An approval ignores clicks until it has armed after 500 ms of quiet input, and for 200 ms after its view settles, so a click meant for something else cannot answer it.
