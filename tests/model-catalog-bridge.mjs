// The embedded model catalog plugin against a synthetic pi-ai package: what it
// takes from newer data, and that Harness's pi-ai adapter always gets to start.
import assert from 'node:assert/strict'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { test } from 'node:test'
import { apply, merge, overlay, probe } from '../src/bridge/dshrs-catalog.mjs'

const model = (id, extra = {}) => ({
  id, name: id, type: 'chat', provider: 'lab', api: 'responses', baseUrl: 'https://lab.test/v1',
  contextWindow: 1000, maxTokens: 100, cost: { input: 1 }, input: ['text'], ...extra,
})
const live = () => ({ lab: { old: model('old', { compat: { strict: true }, thinkingLevelMap: { off: null } }) } })

test('new models are added only when the installed code already handles them', () => {
  const models = live()
  const report = merge(models, {
    lab: [
      model('new', { compat: { strict: false } }),
      model('flag', { compat: { brandNew: true } }),
      model('api', { api: 'other' }),
      model('host', { baseUrl: 'https://elsewhere.test' }),
      model('host-2', { baseUrl: 'https://elsewhere.test' }),
      model('owner', { provider: 'someone' }),
      model('broken', { contextWindow: 'big' }),
      model('__proto__'),
    ],
    unknown: [model('x')],
  })
  assert.deepEqual(Object.keys(models.lab), ['old', 'new'])
  assert.deepEqual(Object.keys(models), ['lab'])
  assert.deepEqual(report, { added: 1, corrected: 0, skipped: 8 })
})

test('existing models get facts corrected, never request behaviour, and are never removed', () => {
  const models = live()
  models.lab.kept = model('kept')
  const report = merge(models, {
    lab: [model('old', {
      name: 'Old', contextWindow: 500, maxTokens: 50, cost: { input: 2 }, input: ['text', 'image'],
      inputLimits: { images: 1 }, compat: { strict: false }, thinkingLevelMap: {}, reasoning: true,
    })],
  })
  assert.deepEqual(report, { added: 0, corrected: 1, skipped: 0 })
  assert.deepEqual(models.lab.old, model('old', {
    name: 'Old', contextWindow: 500, maxTokens: 50, cost: { input: 2 }, input: ['text', 'image'],
    inputLimits: { images: 1 }, compat: { strict: true }, thinkingLevelMap: { off: null },
  }))
  assert.ok(models.lab.kept)

  models.lab.priced = model('priced', { cost: { input: 1, output: 2 } })
  assert.equal(merge(models, { lab: [model('priced', { cost: { output: 2, input: 1 } })] }).corrected, 0,
    'key order is not a change')

  const before = structuredClone(models)
  merge(models, { lab: [model('old', { ...before.lab.old, contextWindow: 0, maxTokens: null, input: [] })] })
  assert.deepEqual(models, before, 'invalid facts keep the old values')
  const moved = merge(models, { lab: [model('old', { api: 'other', contextWindow: 7 })] })
  assert.deepEqual([moved.skipped, models], [1, before], 'facts about another route do not apply')
})

function install(t, version = '1.9.0') {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'model-catalog-')))
  t.after(() => fs.rmSync(root, { recursive: true, force: true }))
  const write = (file, text) => {
    fs.mkdirSync(path.dirname(path.join(root, file)), { recursive: true })
    fs.writeFileSync(path.join(root, file), text)
  }
  const pi = 'store/node_modules/@earendil-works/pi-ai'
  const adapter = 'store/node_modules/@deepseek-ai/dsh-llm-pi-ai'
  write('dsh/package.json', '{}')
  write(`${adapter}/package.json`, JSON.stringify({ version: 'a1', dependencies: { '@earendil-works/pi-ai': '^1.9.0' } }))
  write(`${pi}/package.json`, JSON.stringify({ type: 'module', version }))
  write(`${pi}/dist/providers/data/.manifest.json`, '{"schemaVersion":6}')
  write(`${pi}/dist/models.generated.js`, `export const MODELS = ${JSON.stringify(live())}`)
  // Linked, as package managers do: the plugin must reach the real module.
  fs.mkdirSync(path.join(root, 'dsh/node_modules/@deepseek-ai'), { recursive: true })
  fs.symlinkSync(path.join(root, adapter), path.join(root, 'dsh/node_modules/@deepseek-ai/dsh-llm-pi-ai'))
  const file = path.join(root, 'catalog.json')
  fs.writeFileSync(file, JSON.stringify({ version: '1.10.0', base: '1.9.0', providers: { lab: [model('new')] } }))
  return { anchor: path.join(root, 'dsh/package.json'), file, module: path.join(root, pi, 'dist/models.generated.js') }
}

test('the overlay reaches the module instance the adapter imports', async t => {
  const { anchor, file, module } = install(t)
  assert.deepEqual(probe(anchor), { adapter: 'a1', range: '^1.9.0', catalog: '1.9.0', schema: 6 })
  assert.deepEqual(await overlay({ anchor, file }), { added: 1, corrected: 0, skipped: 0 })
  assert.ok((await import(module)).MODELS.lab.new)
})

test('the adapter is released even when the update cannot be applied', async t => {
  const logged = []
  t.mock.method(console, 'error', line => logged.push(line))
  const started = async config => {
    const provided = []
    await apply({ provide: name => provided.push(name) }, config)
    assert.deepEqual(provided, ['dshrsCatalog'])
  }
  const other = install(t, '1.9.1')
  await started(other)
  assert.match(logged.at(-1), /prepared for Pi AI 1\.9\.0, not 1\.9\.1/)
  assert.equal((await import(other.module)).MODELS.lab.new, undefined)
  const good = install(t)
  await started({ ...good, file: `${good.file}.missing` })
  fs.writeFileSync(good.file, '{')
  await started(good)
  await started({ anchor: '/nowhere/package.json', file: good.file })
  await started(undefined)
  assert.equal(logged.length, 5)
})
