# Custom providers

Add a gateway or a local model server from inside dshrs. Harness validates and stores the configuration, keeps the key and makes the requests; dshrs never writes configuration files itself.

## Add a provider

1. Run `/providers` and choose **+ Add custom provider**.
2. Fill in the provider ID (lowercase words joined by hyphens, fixed once saved), the base URL and the protocol.
3. Type the API key, if the server uses one. It is masked and goes only to Harness's credential store, as `<ID>_API_KEY`.
4. Choose **Fetch available models** and select the ones you want, or add models by hand.
5. Press Ctrl+S to save, then pick a model with `/model`.

Harness offers these protocols: `openai-completions`, `openai-responses`, `anthropic-messages` and `google-generative-ai`.

For each model you can set the ID, name, context window, maximum output, input types and reasoning levels. For reasoning, choose Inherit, Disabled or the levels the model supports. If the server expects other names, type them as `level=name`, separated by commas.

To change a provider later, open it in `/providers` and choose **Edit provider**. Only the fields you changed are saved. Saving waits until a running turn finishes, and never changes the model in use.

## Keys

| Key | Action |
| --- | --- |
| Tab, Shift+Tab, ↑ / ↓ | Move between rows |
| ← / → | Change the protocol or key choice |
| Enter | Act on the row; in the model list, select or clear it |
| Backspace or Delete on a model | Remove it |
| Ctrl+D in the fetched list | Select or clear every match |
| Ctrl+S | Save; in the fetched list, confirm the selection |
| F5 | Reload from Harness, discarding your changes |
| Esc | Close, asking first if there are changes |

## Confirmations

dshrs asks before a save or a fetch would:

- send a saved key, or saved headers, to an address they were not used with;
- replace a key that other providers share;
- use an existing `<ID>_API_KEY` for a new provider.

The question shows addresses and names, never secret values, and the default answer is no.

## Remove a provider

**Remove provider** keeps its key; **Delete saved key…** removes that separately. If you remove the provider or model in use, sending is blocked, with your draft kept, until you choose another with `/model`.

## Limits

- **A key is always needed.** Harness refuses to send a request without one. For a local server that ignores keys, enter any placeholder.
- **Small context windows** can make a model impossible to select during a session, because Harness reserves room for the answer and for compaction.
- **The fetched list** shows at most 2,000 models.
- **If the settings changed elsewhere** while you were editing, nothing is saved and your draft is kept. F5 reloads.
- **If the settings were saved but the key was not**, the editor stays open and Ctrl+S retries the key.
