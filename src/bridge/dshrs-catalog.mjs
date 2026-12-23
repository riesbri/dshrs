// Newer pi-ai model data for the running Harness (docs/adr/0018).
//
// Harness's `llm-pi-ai` adapter reads models from pi-ai's in-memory built-in
// catalog once, when it starts. This plugin adds models from a newer pi-ai
// release to that catalog first; the patch that loads it makes the adapter
// wait for the `dshrsCatalog` service. pi-ai's code and files are untouched.
//
// The data is newer than the code that reads it, so only what that code
// already handles is taken: a new model must use an API, endpoint and
// compatibility flags its provider or API already uses, and an existing model
// only has facts corrected. Nothing is removed, and no field that changes how
// a request is built (compat, thinkingLevelMap, api, baseUrl) is altered.
//
// `apply` must provide the service whatever happens: without it the adapter
// never starts and every pi-ai provider disappears.
import { existsSync, readFileSync, realpathSync } from 'node:fs'
import { createRequire } from 'node:module'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'
import { isDeepStrictEqual } from 'node:util'

export const name = 'dshrs-catalog'

const PI = '@earendil-works/pi-ai'
const json = file => JSON.parse(readFileSync(file, 'utf8'))
const count = value => Number.isSafeInteger(value) && value > 0

/** The pi-ai that the Harness reachable from the file `anchor` loads. */
function locate(anchor) {
  const root = createRequire(anchor)
  let adapter
  try {
    adapter = root.resolve('@deepseek-ai/dsh-llm-pi-ai/package.json')
  } catch {
    const bundles = createRequire(root.resolve('@deepseek-ai/dsh-official-bundles/package.json'))
    adapter = bundles.resolve('@deepseek-ai/dsh-llm-pi-ai/package.json')
  }
  const dir = createRequire(adapter).resolve.paths(PI)
    .map(base => join(base, PI)).find(base => existsSync(join(base, 'package.json')))
  if (dir === undefined) throw new Error(`${PI} is not installed`)
  // The real path, so importing from it reaches the adapter's module instance.
  return { adapter: json(adapter), dir: realpathSync(dir) }
}

/** What an update has to match: versions, the accepted range and data schema. */
export function probe(anchor) {
  const { adapter, dir } = locate(anchor)
  return {
    adapter: adapter.version,
    range: adapter.dependencies[PI],
    catalog: json(join(dir, 'package.json')).version,
    schema: json(join(dir, 'dist/providers/data/.manifest.json')).schemaVersion,
  }
}

/** Facts to take from `next`; each is checked so bad data keeps the old value. */
function corrections(next) {
  const facts = {}
  if (typeof next.name === 'string' && next.name !== '') facts.name = next.name
  if (count(next.contextWindow)) facts.contextWindow = next.contextWindow
  if (count(next.maxTokens)) facts.maxTokens = next.maxTokens
  if (next.cost !== null && typeof next.cost === 'object') facts.cost = next.cost
  if (Array.isArray(next.input) && next.input.includes('text')) {
    // Image support and its limits only make sense together.
    facts.input = next.input
    facts.inputLimits = next.inputLimits
  }
  return facts
}

/** Merges `providers` ({provider: [model]}) into pi-ai's live `models`. */
export function merge(models, providers) {
  const report = { added: 0, corrected: 0, skipped: 0 }
  const flags = new Map()
  for (const live of Object.values(models)) {
    for (const model of Object.values(live)) {
      if (!flags.has(model.api)) flags.set(model.api, new Set())
      for (const flag of Object.keys(model.compat ?? {})) flags.get(model.api).add(flag)
    }
  }
  for (const [provider, incoming] of Object.entries(providers)) {
    if (!Object.hasOwn(models, provider)) {
      report.skipped += incoming.length
      continue
    }
    const live = models[provider]
    // Taken before adding, so one new model cannot vouch for another.
    const routes = new Set(Object.values(live).map(model => `${model.api} ${model.baseUrl}`))
    for (const next of incoming) {
      const known = Object.hasOwn(live, next.id) ? live[next.id] : undefined
      if (known === undefined) {
        const usable = typeof next.id === 'string' && next.id !== '' && next.id !== '__proto__'
          && next.provider === provider && routes.has(`${next.api} ${next.baseUrl}`)
          && Object.keys(next.compat ?? {}).every(flag => flags.get(next.api).has(flag))
          && ['name', 'contextWindow', 'maxTokens', 'cost', 'input'].every(field => field in corrections(next))
        if (usable) live[next.id] = next
        report[usable ? 'added' : 'skipped'] += 1
      } else if (known.api === next.api && known.baseUrl === next.baseUrl) {
        const facts = corrections(next)
        const changed = Object.keys(facts).filter(field => !isDeepStrictEqual(known[field], facts[field]))
        for (const field of changed) {
          if (facts[field] === undefined) delete known[field]
          else known[field] = facts[field]
        }
        if (changed.length > 0) report.corrected += 1
      } else report.skipped += 1
    }
  }
  return report
}

/** Applies the catalog `file` to the pi-ai loaded in this process. */
export async function overlay({ anchor, file }) {
  const data = json(file)
  const { dir } = locate(anchor)
  const installed = json(join(dir, 'package.json')).version
  if (installed !== data.base) throw new Error(`it was prepared for Pi AI ${data.base}, not ${installed}`)
  const { MODELS } = await import(pathToFileURL(join(dir, 'dist/models.generated.js')).href)
  return merge(MODELS, data.providers)
}

export async function apply(ctx, config) {
  try {
    await overlay(config)
  } catch (error) {
    // stderr is dshrs's Harness log; the bundled catalog stays in use.
    console.error(`dshrs: model catalog update not applied: ${error?.message ?? error}`)
  } finally {
    ctx.provide('dshrsCatalog', true)
  }
}
