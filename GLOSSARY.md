# Glossary

- **Harness**: DeepSeek Harness, the agent runtime. It owns sessions, history, tools, credentials and policy.
- **Frontend**: dshrs, the terminal UI. It owns input, focus, scroll position and what is on screen.
- **Bridge**: the `dshrs-bridge` plugin, embedded in the binary and loaded into Harness for what its SDK does not offer.
- **Pin**: the one Harness version dshrs supports, with its source commit, Node.js range and compatibility ID, in `distribution/compatibility.json`.
- **Managed Harness**: the Harness that `dshrs setup` installs, used when the desktop app is not.
- **Harness home**: the directory where Harness keeps sessions, settings and credentials (`DSH_HOME`).
- **Profile**: a Harness configuration. dshrs uses the official `sdk` profile with a small embedded overlay.
- **Patch**: a file that changes a profile for one launch (`--patch`).
- **Release channel**: which releases the installer and `dshrs update` consider. `preview` includes prereleases, `stable` does not.
- **Spare**: the idle Harness that [warm start](docs/guide.md#warm-start) keeps for the next window.
- **Shell mode**: a prompt that starts with `!` runs as the user's own shell command. The model is not asked.
- **Steer**: a prompt that joins the running turn at its next step. It is *pending* until Harness records it.
- **Run**: consecutive tool calls of one turn, shown as one summary.
- **Schedule**: a task Harness keeps that starts a turn at set times. A job, by contrast, is one running command.
- **Display mode**: how much tool activity `/view` shows: `focus`, `normal` or `detailed`.
- **Applied diff**: the change Harness records for a successful edit, as opposed to the one the model asked for.
- **Provisional cell**: live text on screen until the completed message replaces it.
- **Follow tail**: keep the newest content visible until the reader scrolls up.
