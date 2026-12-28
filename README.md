<p align="center">
  <img src="docs/dshrs.svg" width="290" alt="dshrs">
</p>

<p align="center">
  A native terminal UI for <a href="https://github.com/deepseek-ai/deepseek-harness">DeepSeek Harness</a>, written in Rust.
</p>

<p align="center">
  <a href="#install"><strong>Install</strong></a> &nbsp;·&nbsp;
  <a href="#quick-start">Quick start</a> &nbsp;·&nbsp;
  <a href="docs/guide.md">Guide</a> &nbsp;·&nbsp;
  <a href="docs/keybindings.md">Shortcuts</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: reduce)" srcset="docs/midnight.png">
    <img src="docs/midnight.gif" alt="Scripted dshrs session: next_hour wraps at 24, midnight reads 00:00, and all three Rust tests pass.">
  </picture>
</p>

Review edits as inline diffs, send a correction mid-turn, or open a subagent’s conversation without leaving the terminal. Harness runs the models and tools and manages your sessions, credentials and permissions.

dshrs is an independent community project, not affiliated with DeepSeek.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/riesbri/dshrs/main/scripts/install.sh | sh
```

The installer downloads the latest [release](https://github.com/riesbri/dshrs/releases), verifies its SHA-256 checksum and installs it for your user without root. It needs `curl`, `tar` and either `shasum` or `sha256sum`.

| Platform | Requirements |
| --- | --- |
| macOS · Apple silicon | [DeepSeek Harness desktop app](https://www.deepseek.com/en/download/) or Node.js and npm |
| Linux · x86_64 or ARM64 | Node.js and npm, glibc 2.35+, ALSA (`libasound2`, `libasound2t64` or `alsa-lib`) |

Supported Node.js versions: **24.x** from 24.22.3 or **26.x** from 26.13.1. Intel Macs and Windows are not supported.

## Quick start

**Already using the Mac app?** Run `dshrs` in your project directory. It shares the app’s sessions, credentials, custom providers and default model.

**No desktop app?** The installer adds a private copy of the tested Harness version with separate sessions and credentials. Choose a default model, then start dshrs in your project:

```sh
dshrs setup                  # e.g. deepseek-official/deepseek-flash
cd my-project
dshrs
```

Use `/providers` to add a key or sign in. For DeepSeek, you can also set `DEEPSEEK_API_KEY` before starting dshrs. See [`.env.example`](.env.example) for other variables. To load a local `.env`, run `set -a; . ./.env; set +a` in your shell. dshrs does not load it automatically.

Type a request and press **Enter**, or start from the command line:

```sh
dshrs "fix the failing test"    # start with a prompt
dshrs -c                        # continue this directory’s latest session
dshrs --resume                  # choose a session
```

### In a session

| Key | Action |
| --- | --- |
| `Enter` | Send a prompt or steer the current turn |
| `Shift+Enter` or `Ctrl+J` | Insert a line break |
| `Esc` | Interrupt the turn |
| `/` | Browse commands and skills, including `/model`, `/sessions` and `/settings` |
| `@` | Complete a file path |
| `?` on an empty prompt | Show shortcuts |
| `Ctrl+D` twice on an empty prompt | Quit |

Use `/work` to check on [subagents and background jobs](docs/guide.md#subagents-and-jobs). To run a shell command yourself, start the prompt with `!`. [Shell mode](docs/guide.md#shell-commands) runs outside the agent’s sandbox and permissions.

## Voice

Set `DEEPGRAM_API_KEY` ([Deepgram](https://deepgram.com)), start dshrs and run `/voice on`. Hold **Space** to dictate, then edit the text before sending. If your terminal doesn’t report key releases, use `/voice tap` and press **Space** once to start and again to stop.

Voice is experimental and off by default.

## Privacy

dshrs has no telemetry and disables Harness feedback telemetry in its default profile. Here’s what leaves your machine:

- **Prompts and context** go from Harness to your model provider. Harness also requests model lists from providers. MCP servers and tools you enable may make requests of their own.
- **Audio** goes to Deepgram only while you dictate.
- **Downloads** come from GitHub (`install.sh`, `dshrs update`) and npm (`dshrs setup`, `dshrs update`, `/update-catalog`) when you run those commands.

Harness stores provider keys you enter in dshrs. The Deepgram key is read only from the environment.

By default, dshrs keeps one idle Harness ready for the next window. It uses about 240 MB of memory for up to four hours. Set `DSHRS_WARM_START=off` to disable [warm start](docs/guide.md#warm-start).

## Update, roll back, uninstall

```sh
dshrs update      # install the latest release and the Harness it needs
dshrs rollback    # return to the previous version
dshrs doctor      # show versions, paths and problems
```

See [uninstall instructions](docs/install.md#uninstall) for how to remove dshrs and keep your sessions.

## Build from source

You need Rust 1.95 or newer. On Linux, also install `pkg-config` and the ALSA headers (`libasound2-dev`).

```sh
git clone https://github.com/riesbri/dshrs
cd dshrs
cargo build --locked --release --features voice
./target/release/dshrs setup
./target/release/dshrs
```

## Documentation

- **Using dshrs:** [Guide](docs/guide.md) · [Keyboard and mouse](docs/keybindings.md) · [Custom providers](docs/custom-providers.md) · [Settings](docs/settings.md)
- **Setup and support:** [Install and troubleshoot](docs/install.md) · [Changelog](CHANGELOG.md) · [Security policy](SECURITY.md)
- **Development:** [Contributing](CONTRIBUTING.md) · [Architecture](docs/architecture.md) · [All documentation](docs/README.md)

## License

[MIT](LICENSE). [NOTICE](NOTICE) covers material adapted from [dshline](https://github.com/riesbri/dshline), the author’s earlier TypeScript frontend. Release archives also carry the licences of the libraries they include, in `THIRD-PARTY-LICENSES`.
