# Startup report

If dshrs starts slowly, set `DSHRS_STARTUP_REPORT` to a new file path to get a timing summary of that launch. Without the variable nothing is collected.

```sh
report_dir=$(mktemp -d "${TMPDIR:-/tmp}/dshrs-startup.XXXXXX")
DSHRS_STARTUP_REPORT="$report_dir/report.txt" dshrs
# Wait for `● ready`, optionally send a harmless prompt and wait for its reply,
# then press Ctrl+D twice.
cat "$report_dir/report.txt"
```

The report is written on exit, also after a failed start. If startup hangs, end dshrs from another terminal with `kill -TERM <pid>`; `kill -9` leaves no report. An existing file is never overwritten.

## Reading it

The **critical path** shows where the time went (illustrative values):

```text
critical path (ms)
  child_spawn_call             0.6
  harness_boot_to_bridge    1251.2
  bridge_to_initialize_ack    71.4
  initialize_ack_to_ready      1.1
  total_to_ready            1324.9
```

- `harness_boot_to_bridge`: Node.js starts and Harness loads its plugins.
- `bridge_to_initialize_ack`: Harness finishes loading and checks the model. A second or more here can be the wait for DeepSeek's model list, which [`/settings`](settings.md#model-discovery-timeout) can shorten.
- `result=stopped_before_ready` or `initialize_failed` means the launch did not get as far as ready.
- If you sent a prompt, a second section times it up to the first reply.

## Sharing it

The report holds only event names, times and fixed flags, so it is safe to attach to an issue. Say whether the delay came before `● ready` or after the first prompt.

Do not share `dshrs-<pid>.log` files, `cordis.patch.yml`, session logs or environment dumps. They can contain private paths or content.
