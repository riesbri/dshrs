// Runs once on DeepSeek Harness Desktop's own runtime (ELECTRON_RUN_AS_NODE).
//
//   share-providers.cjs CLI_JS DSH_HOME
//
// Harness keeps custom providers in the active profile's patch, so a route added
// in Desktop is invisible to the `sdk` profile and the reverse. A home-level
// `llm-pi-ai` row outranks both, and Harness then saves later edits from either
// profile to that row. Create it once from the providers the two profiles
// already declare; an existing row is never touched. No credential is read:
// provider rows hold references to $DSH_HOME/.credentials.yaml.
//
// Prints {"shared": bool, "providers": [ids], "route": "provider/model" | null}.
const { createRequire } = require('node:module')
const { existsSync, mkdirSync, readFileSync, realpathSync } = require('node:fs')
const { join } = require('node:path')
const { pathToFileURL } = require('node:url')

const [cli, home] = process.argv.slice(-2)
const harness = createRequire(cli)
const YAML = harness('yaml')
const ROW = 'llm-pi-ai'

function open(file) {
  if (!existsSync(file)) return undefined
  // Harness expressions (`!!js`) stay opaque nodes; only their warning is dropped.
  const document = YAML.parseDocument(readFileSync(file, 'utf8'), { logLevel: 'error' })
  if (document.errors.length > 0) throw new Error(`${file}: ${document.errors[0].message}`)
  return document
}
const rows = document => YAML.isSeq(document?.contents) ? document.contents.items.filter(YAML.isMap) : []
/** The last override wins, as it does in Harness. */
const config = (document, id) => rows(document).filter(row => row.get('id') === id && YAML.isMap(row.get('config'))).at(-1)?.get('config')

function route(document) {
  const chosen = config(document, 'agent-default-model')
  const [provider, model] = [chosen?.get('provider'), chosen?.get('model')]
  return typeof provider === 'string' && typeof model === 'string' ? `${provider}/${model}` : undefined
}

async function main() {
  const { withFileLock, writeFileAtomic } = await import(pathToFileURL(harness.resolve('@deepseek-ai/dsh-atomic-write')).href)
  mkdirSync(home, { recursive: true, mode: 0o700 })
  const target = join(home, 'cordis.patch.yml')
  const desktop = open(join(home, 'profiles/desktop/cordis.patch.yml'))
  const sdk = open(join(home, 'profiles/sdk/cordis.patch.yml'))
  const result = await withFileLock(target, async () => {
    const document = open(target) ?? new YAML.Document([])
    if (document.contents === null) document.contents = new YAML.YAMLSeq()
    if (!YAML.isSeq(document.contents)) throw new Error(`${target} is not a list of patch rows`)
    const existing = config(document, ROW)
    if (existing !== undefined) return { shared: false, config: existing }
    const merged = new YAML.YAMLMap()
    const providers = new YAML.YAMLMap()
    // Desktop last: on a name clash its definition wins.
    for (const source of [config(sdk, ROW), config(desktop, ROW)]) {
      for (const { key, value } of source?.items ?? []) {
        const name = YAML.isScalar(key) ? key.value : key
        if (name !== 'providers') merged.set(name, value)
        else if (YAML.isMap(value)) for (const entry of value.items) providers.set(YAML.isScalar(entry.key) ? entry.key.value : entry.key, entry.value)
        else throw new Error('the profile declares its providers with an expression; add them to the home patch by hand')
      }
    }
    merged.set('providers', providers)
    const row = new YAML.YAMLMap()
    row.set('id', ROW)
    row.set('config', merged)
    row.commentBefore = ' Model providers shared by every Harness profile (Desktop and dshrs).'
    document.contents.flow = false
    document.contents.add(row)
    // A home patch may be a symlink into a dotfiles checkout.
    await writeFileAtomic(existsSync(target) ? realpathSync(target) : target, document.toString(), { mode: 0o600 })
    return { shared: true, config: merged }
  })
  const base = open(harness.resolve('@deepseek-ai/dsh-base/cordis.patch.yml'))
  const inserted = rows(base).flatMap(row => row.get('insert')?.items ?? []).filter(YAML.isMap)
  const fallback = { contents: Object.assign(new YAML.YAMLSeq(), { items: inserted }) }
  console.log(JSON.stringify({
    shared: result.shared,
    providers: (result.config.get('providers')?.items ?? []).map(entry => String(entry.key)),
    route: route(open(target)) ?? route(desktop) ?? route(fallback) ?? null,
  }))
}
main().catch(error => { console.error(error.message); process.exitCode = 1 })
