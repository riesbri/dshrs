# dshrs

A native terminal UI for [DeepSeek Harness](https://github.com/deepseek-ai/deepseek-harness), written in Rust.

Harness is the agent: it runs the models and tools and owns your sessions, credentials and permissions. dshrs is the terminal in front of it, with live streaming, session history, inline diffs, a view of subagents and background jobs, provider and model management, mouse support and voice dictation.

> Unofficial community project, not affiliated with DeepSeek.

![A dshrs session: a prompt, the file edit it led to as an inline diff, and the composer](docs/screenshot.png)

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/riesbri/dshrs/main/scripts/install.sh | sh
```

The script downloads the latest [release](https://github.com/riesbri/dshrs/releases), checks its SHA-256 and installs it for your user, without root. It needs `curl`, `tar` and `shasum` or `sha256sum`.

| Platform | Requirements |
| --- | --- |
| macOS, Apple silicon | The [DeepSeek Harness desktop app](https://www.deepseek.com/en/download/), **or** Node.js and npm |
| Linux, x86_64 or ARM64 | Node.js and npm, glibc 2.35 or newer, the ALSA library (`libasound2`, `libasound2t64` or `alsa-lib`) |

Node.js must be 24.22.3 or newer within 24.x, or 26.13.1 or newer within 26.x. Intel Macs and Windows are not supported.

**With the desktop app**, dshrs runs on the Harness inside it and shares its sessions, credentials, custom providers and default model. There is nothing else to set up.

**Without it**, the installer adds a private copy of the Harness version dshrs is tested with. It has its own sessions and credentials.

## Quick start

With the desktop app, open a project and run `dshrs`.

Without it, choose a default model first:

```sh
dshrs setup                      # asks for a PROVIDER/MODEL, e.g. deepseek-official/deepseek-flash
export DEEPSEEK_API_KEY=...      # or add a key or sign in later with /providers
cd my-project
dshrs
```

Then type a request and press Enter. Some other ways to start:

```sh
dshrs "fix the failing test"     # start with a prompt
dshrs -c                         # continue this directory's latest session
dshrs --resume                   # choose a session
```

[`.env.example`](.env.example) lists the environment variables. dshrs does not read `.env` files itself; copy it to `.env`, fill it in and load it with `set -a; . ./.env; set +a`.

| Key | Action |
| --- | --- |
| Enter | Send. While a turn runs, steer it |
| Shift+Enter or Ctrl+J | New line |
| Esc | Interrupt the turn |
| `/` | Commands and skills: `/model`, `/sessions`, `/permissions`, `/settings`, … |
| `@` | Complete a file path |
| `?` on an empty prompt | Show shortcuts |
| Ctrl+D twice on an empty prompt | Quit |

## Voice

Set `DEEPGRAM_API_KEY` ([Deepgram](https://deepgram.com)), start dshrs and run `/voice on`. Hold Space to talk; the text lands in the prompt for you to edit and send. If your terminal does not report key releases, `/voice tap` starts and stops with one press each.

Voice is experimental, and off until you turn it on.

## Privacy

dshrs has no telemetry, and it switches off Harness's feedback telemetry in its default profile. What leaves your machine:

- **Prompts and context** go from Harness to the model provider you choose. Harness also asks providers for their model lists. MCP servers and tools you enable may make requests of their own.
- **Audio** goes to Deepgram while you dictate, and only then.
- **Downloads** come from GitHub (`install.sh`, `dshrs update`) and npm (`dshrs setup`, `dshrs update`, `/update-catalog`), when you run them.

Provider keys you enter in dshrs are stored by Harness, not by dshrs. The Deepgram key is only read from the environment.

To open quickly, dshrs keeps one idle Harness ready for the next window: about 240 MB of memory, for up to four hours. `DSHRS_WARM_START=off` turns this off. [Details](docs/guide.md#warm-start).

## Update, roll back, uninstall

```sh
dshrs update      # install the latest release and the Harness it needs
dshrs rollback    # return to the previous version
dshrs doctor      # show versions, paths and problems
```

To uninstall, see [removing dshrs](docs/install.md#uninstall).

## Build from source

You need Rust 1.95 or newer, and on Linux `pkg-config` and the ALSA headers (`libasound2-dev`).

```sh
git clone https://github.com/riesbri/dshrs
cd dshrs
cargo build --locked --release --features voice
./target/release/dshrs setup
./target/release/dshrs
```

## Documentation

- [Guide](docs/guide.md), [keyboard and mouse](docs/keybindings.md), [custom providers](docs/custom-providers.md) and [settings](docs/settings.md)
- [Install, update and troubleshooting](docs/install.md)
- [Contributing](CONTRIBUTING.md), [architecture](docs/architecture.md) and [all documentation](docs/README.md)
- [Changelog](CHANGELOG.md) and [security policy](SECURITY.md)

## License

[MIT](LICENSE). [NOTICE](NOTICE) covers material adapted from [dshline](https://github.com/riesbri/dshline), the author's earlier TypeScript frontend. Release archives also carry the licences of the libraries they include, in `THIRD-PARTY-LICENSES`.
