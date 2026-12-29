# Pinned Harness PTY gate

`tests/pty-harness.py` runs dshrs in an emulated terminal on Linux against the real, pinned Harness with a recorded model. It checks the screen and what Harness wrote to disk.

## Run it

Install the runtime as described in [Testing](../docs/testing.md#against-the-pinned-harness), and clone [DeepSeek Harness](https://github.com/deepseek-ai/deepseek-harness) with the commit named in [`compatibility.json`](../distribution/compatibility.json). The gate reads its recordings from that commit, not from the working tree. Python needs `pexpect`, `pyte` and `zstandard`.

```sh
cargo build --locked
python3 tests/pty-harness.py target/debug/dshrs \
  --runtime target/pinned --upstream ../deepseek-harness
```

- `--case NAME` runs one case and can be repeated.
- `--timing-samples N` measures the time from Enter to the rendered result of a few commands instead. Use a release build.
- Each case gets its own home, working and temporary directories, without your credentials.
- If `/tmp` is not writable, set `TMPDIR` to a short path: the bridge's socket path has a length limit.

Every case also checks that the terminal is restored and that Harness is gone.

## Cases

| Case | What it verifies |
| --- | --- |
| `missing-resume` | A failed `--resume` sends nothing until `/new` |
| `resume-interrupt` | Resume restores the earlier reply once; Esc interrupts a streaming turn, Ctrl+C another without losing the draft, and the next prompt works in the same session |
| `compact-cancel` | Esc cancels a running `/compact` without touching the history |
| `compact-manual` | A failed `/compact` reports one error, and a later one succeeds. A draft typed meanwhile is kept and sent afterwards |
| `compact-auto` | Harness compacts inside a turn under context pressure, once, and the turn completes |
| `ownership-conflict` | Two processes want one session; the second gets it after the first exits |
| `ownership-conflict-after-new` | A session stays owned after its window moves on with `/new` |
| `ownership-clean-exit-after-new` | A clean exit releases every session, so no retry is needed |
| `session-picker-toggle` | `/sessions` then Enter switches back and forth between two sessions |
| `session-picker-cache` | Enter on a stale list waits for the refresh instead of opening the wrong session |
| `session-picker-current-cache` | The same when only the current session was listed |
| `approval` | Buffered keys, pastes and removed shortcuts cannot decide. One fresh Enter allows one write; No rejects |
| `approval-keys` | The same with the Kitty keyboard protocol. Esc cancels |
| `approval-loop` | A burst of keys that arrives with the request never answers it |
| `approval-withdraw` | A withdrawn request disappears, and the next prompt works |
| `sigterm` | SIGTERM ends dshrs during a provider call |
| `sdk-death` | The death of Harness shows as a lost connection |
| `turn-review` | `/turns` shows the files and diff of a turn, with the [example patch](../examples/turn-review.patch.yml) |
| `history-navigation` | `/older` and `/sessions <text>` find a saved message, with the [example patch](../examples/session-search.patch.yml) |
| `empty-review` | `/older` and `/turns` work before the first prompt and create no session |
| `invalid-local-suffixes` | Commands with invalid arguments show their usage and change nothing |
| `grammar-dispatch` | Case, localized aliases and pasted commands. A hidden multiline paste never runs as a command. An unknown command is sent only at the second Enter |
| `model-selection` | `/model` and `/reasoning` choices reach Harness; invalid ones change nothing |
| `native-command-contracts` | Each Harness command matches its recorded outcome |
| `plan-toggle` | Alt+G and its fallback toggle plan mode and keep the draft |
| `thinking-presentation` | `/thinking` hides and expands reasoning |
| `steering-admission` | A steer joins the running turn exactly once |
| `live-permission` | Alt+P during a turn applies to later tools of that turn |
| `durable-file-staging` | `/cd` then `/attach` stores the exact file content |
| `inline-image-admission` | Only a valid staged image is sent, byte for byte |
| `context-usage` | `/context` and `/usage` report Harness's values and invent none |
| `y-todos` | `/todos` follows Harness's list |
| `cwd-transition` | `/cd` accepts valid directories and rejects others without a change |
| `skills-scope` | Skills follow the session's directory |
| `work` | `/work` shows a job, follows its output and stops it on the second `x` |
| `custom-provider` | The [provider editor](../docs/custom-providers.md) end to end. The key never reaches the screen or a log |
| `session-state` | `/status` and `/clear` keep the session and what is staged |
| `early-local` | Typing and local commands work while connecting; Enter waits |
| `completion` | `/` and `@` completion, and ↑ takes back queued prompts and steers |
| `relaunch` | A prompt on the command line, `--continue` and `--resume` |

## Compaction

`tests/compaction-harness.mjs` checks compaction through the bridge, without a terminal: manual and automatic compaction, failure, recovery from a context overflow, refusal during a turn, and cancellation. Harness makes every decision; a local endpoint (`tests/mock-llm-endpoint.mjs`) only answers.

```sh
DSHRS_PINNED_RUNTIME=target/pinned node --test tests/compaction-harness.mjs
```

`DSHRS_COMPACTION_EVIDENCE=<file>` appends one JSON line per case, without conversation text.
