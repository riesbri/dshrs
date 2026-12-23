// Opt-in pinned-Harness contract suite for newer model data (docs/adr/0018).
//
//   DSHRS_PINNED_RUNTIME=target/pinned node --test tests/model-catalog-harness.mjs
//
// The catalog is synthetic, derived from the runtime's own Pi AI, so nothing is
// downloaded; see tests/pinned-harness.mjs for the isolation.
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { startMockLlm } from './mock-llm-endpoint.mjs'
import { openHarness, profileDocument, scratch, seedProfile, skip, turn } from './pinned-harness.mjs'
import { probe } from '../src/bridge/dshrs-catalog.mjs'

const KEY = 'sk-synthetic-openai-0001'
const PLUGIN = new URL('../src/bridge/dshrs-catalog.mjs', import.meta.url).pathname

async function setup(t, base) {
  const mock = await startMockLlm({ key: KEY })
  t.after(() => mock.close())
  const root = scratch()
  t.after(() => fs.rmSync(root, { recursive: true, force: true }))
  seedProfile(root, { openai: { apiKeyEnv: 'OPENAI_API_KEY', baseURL: `${mock.url}/v1` } })
  const anchor = fs.realpathSync(path.resolve(process.env.DSHRS_PINNED_RUNTIME, 'node_modules/@deepseek-ai/dsh/package.json'))
  const pi = path.resolve(process.env.DSHRS_PINNED_RUNTIME, 'node_modules/@earendil-works/pi-ai/dist/providers/data/openai.json')
  const existing = Object.values(JSON.parse(fs.readFileSync(pi, 'utf8'))).flatMap(Object.values)
    .find(model => model.type === 'chat' && model.api === 'openai-responses')
  const file = path.join(root, 'run/catalog.json')
  fs.writeFileSync(file, JSON.stringify({
    version: '999.0.0', base: base ?? probe(anchor).catalog,
    providers: { openai: [{ ...existing, id: 'gpt-synthetic', name: 'Synthetic' }, { ...existing, contextWindow: 123456 }] },
  }))
  // The rows `Selected::rows` writes in src/catalog/overlay.rs.
  const patch = path.join(root, 'run/catalog.yml')
  fs.writeFileSync(patch, JSON.stringify([
    { insert: [{ id: 'dshrs-catalog', name: PLUGIN, config: { anchor, file } }] },
    { id: 'llm-pi-ai', inject: ['dshrsCatalog'] },
  ]))
  const harness = await openHarness(root, {
    provider: 'openai', model: existing.id, env: { OPENAI_API_KEY: KEY }, patches: [patch],
  })
  t.after(() => harness.close())
  const { providers } = await harness.bridge.request('models/list')
  return { harness, mock, root, existing, ids: providers.find(entry => entry.provider === 'openai').models.map(entry => entry.id) }
}

test('an added model is listed and used, a corrected one reports its new window, and settings stay editable', { skip }, async t => {
  const { harness, mock, root, ids, existing } = await setup(t)
  assert.ok(ids.includes('gpt-synthetic') && ids.includes(existing.id))
  await turn(harness, 's-catalog', 'hello')
  const info = await harness.bridge.request('session/info', { sessionId: 's-catalog', includeModel: true })
  assert.match(JSON.stringify(info), /"contextWindow":123456/)
  await harness.bridge.request('session/model', { sessionId: 's-catalog', provider: 'openai', model: 'gpt-synthetic' })
  const events = await turn(harness, 's-catalog', 'again')
  assert.equal(events.find(event => event.type === 'turn/end').data.reason.kind, 'completed')
  assert.equal(mock.requests.filter(request => request.method === 'POST').at(-1).body.model, 'gpt-synthetic')
  await harness.bridge.request('providers/activate', { provider: 'mistral' })
  assert.match(profileDocument(root), /mistral/)
})

test('data prepared for another Pi AI is ignored and providers still load', { skip }, async t => {
  const { harness, ids, existing } = await setup(t, '0.0.1')
  assert.ok(ids.includes(existing.id) && !ids.includes('gpt-synthetic'))
  assert.match(harness.stderr(), /model catalog update not applied: it was prepared for Pi AI 0\.0\.1/)
})
