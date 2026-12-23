// The helper that shares model providers between Desktop and dshrs, against pinned Harness.
//
//   DSHRS_PINNED_RUNTIME=target/pinned node --test tests/share-providers.mjs
//
// In production it runs on Desktop's Electron; the pinned npm install carries
// the same dsh, YAML and lock packages. Isolated directories and synthetic keys.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'
import { createRequire } from 'node:module'
import { openHarness, scratch, seedProfile, skip } from './pinned-harness.mjs'

const HELPER = fs.readFileSync(new URL('../src/bridge/share-providers.cjs', import.meta.url), 'utf8')
const RUNTIME = process.env.DSHRS_PINNED_RUNTIME ?? ''
const CLI = path.resolve(RUNTIME, 'node_modules/@deepseek-ai/dsh/lib/bin.js')
const YAML = skip ? undefined : createRequire(CLI)('js-yaml')
const route = (id, extra = {}) => ({
  api: 'openai-completions', baseURL: 'http://127.0.0.1:9/v1', apiKeyEnv: 'MOCK_KEY', models: [{ id }], ...extra,
})
const run = home => spawnSync(process.execPath, ['-e', HELPER, '--', CLI, home], { encoding: 'utf8' })
const share = home => {
  const result = run(home)
  assert.equal(result.status, 0, result.stderr)
  return JSON.parse(result.stdout)
}
const homePatch = home => path.join(home, 'cordis.patch.yml')
const seedDesktop = (home, rows) => {
  fs.mkdirSync(path.join(home, 'profiles/desktop'), { recursive: true })
  fs.writeFileSync(path.join(home, 'profiles/desktop/cordis.patch.yml'), JSON.stringify(rows))
}

test('an empty home gets an empty shared row and Harness’s default model', { skip }, () => {
  const home = path.join(scratch(), 'dsh')
  assert.deepEqual(share(home), { shared: true, providers: [], route: 'deepseek-official/deepseek-flash' })
  assert.equal(fs.statSync(homePatch(home)).mode & 0o777, 0o600)
  assert.equal(share(home).shared, false, 'the second run changes nothing')
})

test('both profiles merge, Desktop wins, and existing rows and comments stay', { skip }, () => {
  const root = scratch()
  const home = path.join(root, 'dsh')
  seedProfile(root, { mine: route('a'), both: route('sdk') })
  seedDesktop(home, [
    { id: 'llm-pi-ai', config: { providers: { both: route('desktop') } } },
    { id: 'agent-default-model', config: { provider: 'both', model: 'desktop' } },
  ])
  fs.writeFileSync(homePatch(home), '# keep me\n- id: other\n  config:\n    a: !!js foo()\n')
  assert.deepEqual(share(home), { shared: true, providers: ['mine', 'both'], route: 'both/desktop' })
  const text = fs.readFileSync(homePatch(home), 'utf8')
  assert.ok(text.startsWith('# keep me\n- id: other\n  config:\n    a: !!js foo()\n'), text)
  assert.match(text, /"id": "desktop"/)
  assert.doesNotMatch(text, /"id": "sdk"/)
})

test('a home patch it cannot understand is reported and left alone', { skip }, () => {
  const home = path.join(scratch(), 'dsh')
  for (const text of ['a: map\n', '- [unclosed\n']) {
    fs.writeFileSync(homePatch(home), text)
    const result = run(home)
    assert.equal(result.status, 1)
    assert.notEqual(result.stderr.trim(), '')
    assert.equal(fs.readFileSync(homePatch(home), 'utf8'), text)
  }
})

test('a provider added in dshrs lands in the shared row, where every profile sees it', { skip }, async t => {
  const root = scratch()
  const home = path.join(root, 'dsh')
  seedDesktop(home, [{ id: 'llm-pi-ai', config: { providers: { desk: route('m1') } } }])
  share(home)
  const harness = await openHarness(root, { provider: 'desk', model: 'm1', env: { MOCK_KEY: 'sk-synthetic' } })
  t.after(() => harness.close())
  const { revision } = await harness.bridge.request('providers/custom/describe', { provider: 'desk' })
  const saved = await harness.bridge.request('providers/custom/save', {
    mode: 'create', provider: 'added', revision,
    fields: { displayName: 'Added', api: 'openai-completions', baseURL: 'http://127.0.0.1:9/v1' },
    models: [{ id: 'm2', patch: {} }], key: 'sk-synthetic-added',
  })
  assert.equal(saved.settings, 'applied', JSON.stringify(saved))
  const providers = YAML.load(fs.readFileSync(homePatch(home), 'utf8')).find(row => row.id === 'llm-pi-ai').config.providers
  assert.deepEqual(Object.keys(providers), ['desk', 'added'])
  const sdk = path.join(home, 'profiles/sdk/cordis.patch.yml')
  assert.ok(!fs.existsSync(sdk) || !fs.readFileSync(sdk, 'utf8').includes('added'), 'not in the sdk profile')
  const dump = execFileSync(process.execPath, [CLI, '--profile', 'web', '--dump-config'], {
    encoding: 'utf8', env: { PATH: process.env.PATH, HOME: path.join(root, 'home'), DSH_HOME: home },
  })
  assert.match(dump, /added:/)
})
