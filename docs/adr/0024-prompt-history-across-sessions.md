# 0024: Prompt history across sessions

**Status:** Accepted. The one exception to [ADR 0001](0001-harness-ownership.md)'s rule that dshrs keeps no second durable history: the prompts that ↑ recalls.

## Context

↑ and Ctrl+R reached the current session's prompts only. People expect earlier ones too, as in a shell or Claude Code. Harness has no prompt history. It logs sent prompts per session, but not which part was pasted.

## Decision

dshrs saves sent prompts in its own state directory, one file per launch directory.

- **Saved:** prompts and commands that Harness accepted or dshrs ran, with their pasted blocks. Not saved: cleared drafts, refused commands, `/quit`, and prompts over 1 MiB as stored, where a control character takes six bytes.
- **Order:** this session's prompts come first on ↑, then earlier ones from the same launch directory. Other directories' prompts never appear.
- **Private:** the folder is `0700` and the files `0600`. Prompts never reach logs or diagnostics.
- **Bounded:** history shows 100 prompts. A file over 4 MiB is replaced by its newest 100 lines, at most 2 MiB. A crash leaves the old file.
- **Shared:** windows append under a file lock. A window sees what others sent when it starts, not while it runs.
- **A convenience:** a file that cannot be read or written never blocks a prompt.

## Alternatives

- **Read recent sessions from Harness:** stores nothing new, but reads several session logs through a new bridge operation, and loses the blocks.
- **A Harness prompt history service:** the best owner. Move to it if Harness adds one.

## Consequences

- Prompts and pastes can hold secrets, and they are now also in this file, as plain text. Deleting a session in Harness does not remove them; deleting the `prompts` folder does.
- Sessions resumed elsewhere add their prompts to the directory dshrs was started in.
