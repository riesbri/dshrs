# Install, update and troubleshooting

The [README](../README.md#install) has the install command and requirements. This page covers where things live, how updates work and what to do when something fails.

## Which Harness dshrs uses

1. `--dsh PATH` or `DSHRS_DSH`, if given. This is for development: no version check, no warm start, and Harness's usual home unless you pass `--home`.
2. On macOS, the DeepSeek Harness desktop app in `/Applications` or `~/Applications`. `DSHRS_DESKTOP_APP` names an app elsewhere.
3. The managed Harness that `dshrs setup` installs from npm.

`DSHRS_HARNESS=managed` or `DSHRS_HARNESS=desktop` forces one of the last two.

| | Desktop app | Managed |
| --- | --- | --- |
| Needs | The app | Node.js and npm |
| Sessions, credentials, settings | Shared with the app in `~/.dsh` (or `DSH_HOME`) | Separate, in dshrs's data directory |
| Default model for new sessions | The app's, unless you save one | The one you enter in `dshrs setup`, or `--model` / `DSHRS_MODEL` |
| Harness updates | The app updates itself | `dshrs update` |

Both the app and dshrs can be open at once, but a session can be open in only one of them at a time. If the app moves to a Harness version dshrs was not tested with, dshrs starts and shows a warning.

If you used the managed Harness before installing the app, your earlier sessions are kept but not listed with the app's. `DSHRS_HARNESS=managed dshrs` opens them.

## Files

| What | macOS | Linux |
| --- | --- | --- |
| Command | `~/.local/bin/dshrs` | `~/.local/bin/dshrs` |
| Data: versions, managed Harness, its sessions and credentials (`harness-home`), model updates | `~/Library/Application Support/dshrs` | `~/.local/share/dshrs` |
| State: preferences, saved model, warm start | `state` in the data directory | `~/.local/state/dshrs` |
| Harness diagnostics | `$TMPDIR/dshrs-<pid>.log` | `${TMPDIR:-/tmp}/dshrs-<pid>.log` |

`XDG_DATA_HOME` moves the data directory on both systems, and `XDG_STATE_HOME` the state directory on Linux.

## Update and roll back

`dshrs update --check` reports whether there is a newer release. `dshrs update` installs it:

1. It downloads the archive for your platform and checks its SHA-256.
2. Without the desktop app, it installs the Harness version the new release needs, next to the current one.
3. It switches to the new version. If anything fails before this point, nothing changes.

Open windows keep running the version they started with. `dshrs rollback` returns to the previous dshrs, which runs the Harness version it was released with. Neither command changes sessions or credentials.

Release archives carry GitHub build-provenance attestations, which you can check with the GitHub CLI:

```sh
gh attestation verify dshrs-0.1.0-aarch64-apple-darwin.tar.gz --repo riesbri/dshrs
```

`/update-catalog` is separate: it updates the list of models, not dshrs or Harness. See [new models](guide.md#models-and-providers).

## macOS blocks dshrs

The install command is not affected. If you downloaded an archive with a browser, macOS blocks the program because Apple has not notarized it. Allow it with:

```sh
xattr -d com.apple.quarantine dshrs
```

## Uninstall

Close dshrs, then remove the command and its files:

```sh
rm ~/.local/bin/dshrs
rm -r ~/Library/Application\ Support/dshrs              # macOS
rm -r ~/.local/share/dshrs ~/.local/state/dshrs         # Linux
```

**This deletes the sessions and credentials of the managed Harness.** To keep them, leave `harness-home` in the data directory. Sessions shared with the desktop app are in `~/.dsh` and are not touched.

## Troubleshooting

Start with `dshrs doctor`. It shows the versions, paths, Harness and Node.js in use, and what is missing.

- **`dshrs: command not found`.** Add `~/.local/bin` to your `PATH`.
- **No Harness was found.** Install the desktop app, or run `dshrs setup`.
- **`--model PROVIDER/MODEL is required`.** Run `dshrs setup` in a terminal and enter a default, or pass `--model`.
- **An incomplete managed Harness directory exists.** Move the directory it names aside and run `dshrs setup` again.
- **A missing native module.** Recent npm versions skip the install scripts of dependencies. Run `npm install-scripts approve --all && npm rebuild` in `runtimes/harness-<version>` in the data directory.
- **`libasound` is missing (Linux).** Install `libasound2` or `libasound2t64` (Debian, Ubuntu) or `alsa-lib` (Fedora).
- **A model or sign-in fails.** Check the provider's state in `/providers` and the model in `/model`. Keys from the environment must be set in the shell that starts dshrs.
- **A session is open elsewhere.** Harness allows one writer per session, and a window holds every session it has opened until it quits. Quit the other window and retry. Never delete the lock file: that can corrupt the session.
- **Slow start.** On a slow network, Harness may wait for DeepSeek's model list, for up to 5 seconds by default. `/settings` → **Model discovery timeout** shortens the wait. A [startup report](startup-report.md) shows where the time goes.
- **Something else.** The log named above has Harness's own messages. It can contain private paths and content, so redact it before you share it.
