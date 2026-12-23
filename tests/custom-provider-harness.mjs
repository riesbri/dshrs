// Opt-in pinned-Harness contract suite for custom (hand-declared) providers.
//
//   DSHRS_PINNED_RUNTIME=target/pinned node --test tests/custom-provider-harness.mjs
//
// Each case gets fresh isolated directories, a deterministic loopback endpoint
// and synthetic keys; see tests/pinned-harness.mjs.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { startMockLlm, TOOL_TODOS } from './mock-llm-endpoint.mjs'
import { openHarness, profileDocument, scratch, seedInheritedBundle, seedProfile, skip, turn } from './pinned-harness.mjs'

const KEY = 'sk-synthetic-gateway-0001'
const route = (url, extra = {}) => ({
  displayName: 'Mock Gateway',
  api: 'openai-completions',
  baseURL: `${url}/v1`,
  apiKeyEnv: 'MOCK_GW_API_KEY',
  models: [{ id: 'mock/alpha', contextWindow: 200000, maxTokens: 4096, reasoningEfforts: { high: 'high' } }],
  ...extra,
})
const assistantText = events => events.filter(event => event.type === 'assistant/message')
  .flatMap(event => event.data.message.content).filter(part => part.type === 'text').map(part => part.text).join('')
const turnError = events => JSON.stringify(events.filter(event => /error|turn\/end/.test(event.type)).map(event => event.data))

test('a hand-declared route streams reasoning, a tool call and usage, and survives resume', { skip }, async t => {
  const mock = await startMockLlm({ key: KEY })
  const root = scratch()
  seedProfile(root, { 'mock-gw': route(mock.url) })
  t.after(() => mock.close())
  let harness = await openHarness(root, { provider: 'mock-gw', model: 'mock/alpha', env: { MOCK_GW_API_KEY: KEY } })
  try {
    const rows = await harness.bridge.request('providers/list')
    const row = rows.rows.find(entry => entry.provider === 'mock-gw')
    assert.ok(row, 'the declared route is a configurable provider')
    assert.equal(row.credentialRef, 'MOCK_GW_API_KEY')
    assert.equal(JSON.stringify(rows).includes(KEY), false, 'no secret in the provider listing')
    const models = await harness.bridge.request('models/list')
    assert.deepEqual(models.providers.find(entry => entry.provider === 'mock-gw').models.map(entry => entry.id), ['mock/alpha'])

    const events = await turn(harness, 's-custom-1', 'MOCK_TOOL please')
    const call = events.find(event => event.type === 'tool/call')
    assert.equal(call?.data.name, 'todo_write')
    assert.deepEqual(events.find(event => event.type === 'todo/write')?.data.todos, TOOL_TODOS)
    assert.ok(events.some(event => event.type === 'tool/result'))
    assert.match(assistantText(events), /MOCK_REPLY mock\/alpha/)
    const reasoning = events.filter(event => event.type === 'assistant/message')
      .flatMap(event => event.data.message.content).filter(part => part.type === 'reasoning')
    assert.ok(reasoning.length > 0, 'reasoning deltas reach the committed message')
    assert.ok(harness.bridge.notes.some(frame => frame.method === 'session/stream' && frame.params.kind === 'text'),
      'the bridge forwards provisional text deltas')
    assert.equal(events.find(event => event.type === 'turn/end')?.data.reason.kind, 'completed')
    const header = events.find(event => event.type === 'request/header')
    // An explicitly configured maxTokens becomes the per-request default.
    assert.deepEqual(header?.data.header.config, { provider: 'mock-gw', model: 'mock/alpha', maxTokens: 4096 })
    const chats = mock.requests.filter(request => request.path === '/v1/chat/completions')
    assert.equal(chats.length, 2)
    assert.ok(chats.every(request => request.authorization === `Bearer ${KEY}` && request.body.model === 'mock/alpha'))
    assert.equal(harness.stderr().includes(KEY), false, 'no secret in Harness diagnostics')
  } finally {
    await harness.close()
  }
  // A new process resumes the session and keeps its custom route.
  harness = await openHarness(root, { provider: 'mock-gw', model: 'mock/alpha', env: { MOCK_GW_API_KEY: KEY } })
  try {
    await harness.sdk.request('session/resume', { sessionId: 's-custom-1' }, 60_000)
    const events = await turn(harness, 's-custom-1', 'again')
    assert.match(assistantText(events), /MOCK_REPLY mock\/alpha/)
  } finally {
    await harness.close()
  }
})

test('pinned pi-ai refuses inference without a key or Authorization header on every protocol', { skip }, async t => {
  const mock = await startMockLlm()
  t.after(() => mock.close())
  const root = scratch()
  const keyless = route(mock.url)
  delete keyless.apiKeyEnv
  seedProfile(root, {
    keyless,
    header: { ...keyless, headers: { Authorization: 'Bearer local-placeholder' } },
    gemini: { ...keyless, api: 'google-generative-ai', baseURL: `${mock.url}/v1beta`, headers: { Authorization: 'Bearer x' } },
  })
  const harness = await openHarness(root, { provider: 'keyless', model: 'mock/alpha' })
  try {
    const refused = await turn(harness, 's-keyless', 'hello')
    assert.match(turnError(refused), /No API key for provider: keyless/)
    assert.equal(mock.requests.filter(request => request.method === 'POST').length, 0, 'nothing was sent')

    await harness.bridge.request('session/model', { sessionId: 's-keyless', provider: 'header', model: 'mock/alpha' })
    const viaHeader = await turn(harness, 's-keyless', 'hello')
    assert.match(assistantText(viaHeader), /MOCK_REPLY/)
    assert.equal(mock.requests.at(-1).authorization, 'Bearer local-placeholder')

    // Gemini has no header escape: the pinned client insists on apiKey.
    await harness.bridge.request('session/model', { sessionId: 's-keyless', provider: 'gemini', model: 'mock/alpha' })
    const gemini = await turn(harness, 's-keyless', 'hello')
    assert.match(turnError(gemini), /No API key for provider: gemini/)
  } finally {
    await harness.close()
  }
})

test('an openai-responses route streams reasoning, a tool call and usage', { skip }, async t => {
  const mock = await startMockLlm({ key: KEY })
  t.after(() => mock.close())
  const root = scratch()
  seedProfile(root, { responses: route(mock.url, { api: 'openai-responses' }) })
  const harness = await openHarness(root, { provider: 'responses', model: 'mock/alpha', env: { MOCK_GW_API_KEY: KEY } })
  try {
    const events = await turn(harness, 's-responses', 'MOCK_TOOL please')
    assert.equal(events.find(event => event.type === 'turn/end')?.data.reason.kind, 'completed', turnError(events))
    assert.equal(events.find(event => event.type === 'tool/call')?.data.name, 'todo_write')
    assert.deepEqual(events.find(event => event.type === 'todo/write')?.data.todos, TOOL_TODOS)
    assert.match(assistantText(events), /MOCK_REPLY mock\/alpha/)
    assert.ok(events.filter(event => event.type === 'assistant/message')
      .flatMap(event => event.data.message.content).some(part => part.type === 'reasoning'), 'reasoning summary kept')
    const calls = mock.requests.filter(request => request.path === '/v1/responses')
    assert.equal(calls.length, 2)
    assert.ok(calls.every(request => request.authorization === `Bearer ${KEY}` && request.body.model === 'mock/alpha'))
    assert.ok(calls[1].body.input.some(item => item.type === 'function_call_output'), 'the tool result is replayed')
    const listed = await harness.bridge.request('providers/custom/discover', {
      generation: 1, provider: 'responses', useSaved: true, baseURL: `${mock.url}/v1`, api: 'openai-responses',
    })
    assert.deepEqual(listed.candidates.map(model => model.id), ['mock/alpha', 'mock/beta'])
  } finally {
    await harness.close()
  }
})

test('anthropic-messages and google-generative-ai routes complete keyed turns; a wrong key fails loudly', { skip }, async t => {
  const mock = await startMockLlm({ key: KEY })
  t.after(() => mock.close())
  const root = scratch()
  seedProfile(root, {
    claude: route(mock.url, { api: 'anthropic-messages', baseURL: mock.url }),
    gemini: route(mock.url, { api: 'google-generative-ai', baseURL: `${mock.url}/v1beta` }),
    wrong: route(mock.url, { apiKeyEnv: 'WRONG_API_KEY' }),
  })
  const harness = await openHarness(root, {
    provider: 'claude', model: 'mock/alpha', env: { MOCK_GW_API_KEY: KEY, WRONG_API_KEY: 'sk-synthetic-wrong' },
  })
  try {
    const claude = await turn(harness, 's-proto', 'hello')
    assert.match(assistantText(claude), /MOCK_REPLY mock\/alpha/, turnError(claude))
    assert.equal(mock.requests.at(-1).apiKey, KEY)
    await harness.bridge.request('session/model', { sessionId: 's-proto', provider: 'gemini', model: 'mock/alpha' })
    const gemini = await turn(harness, 's-proto', 'hello')
    assert.match(assistantText(gemini), /MOCK_REPLY mock\/alpha/, turnError(gemini))
    assert.equal(mock.requests.at(-1).apiKey, KEY)
    await harness.bridge.request('session/model', { sessionId: 's-proto', provider: 'wrong', model: 'mock/alpha' })
    const wrong = await turn(harness, 's-proto', 'hello')
    assert.match(turnError(wrong), /401|invalid api key/i)
    assert.equal(turnError(wrong).includes('sk-synthetic-wrong'), false, 'the rejected key is not echoed')
  } finally {
    await harness.close()
  }
})

// ---------------------------------------------------------------------------
// Bridge custom-provider operations against the pinned settings, credentials
// and discovery services.
// ---------------------------------------------------------------------------
const yaml = await (async () => {
  if (skip) return undefined
  const { createRequire } = await import('node:module')
  const require = createRequire(path.resolve(process.env.DSHRS_PINNED_RUNTIME, 'package.json'))
  return require('yaml')
})()
const profileRoutes = root => yaml.parse(profileDocument(root))?.find(row => row.id === 'llm-pi-ai')?.config?.providers ?? {}
const seeded = url => ({
  displayName: 'Seeded',
  api: 'openai-completions',
  baseURL: `${url}/v1`,
  apiKeyEnv: 'SEEDED_API_KEY',
  headers: { 'X-Tenant': 'tenant-1' },
  compat: { supportsStore: false },
  retryPolicy: { mode: 'normal', maxRetries: 2 },
  defaultContextWindow: 300000,
  models: [
    { id: 'ns/kept', contextWindow: 200000, compat: { supportsDeveloperRole: false } },
    { id: 'ns/renamed', name: 'Old name', contextWindow: 200000 },
    { id: 'ns/dropped', contextWindow: 200000 },
  ],
})
const other = url => ({ api: 'openai-completions', baseURL: `${url}/v1`, models: [{ id: 'z', contextWindow: 200000 }] })

test('custom provider describe/create/edit/remove preserve untouched configuration', { skip }, async t => {
  const mock = await startMockLlm({ key: KEY })
  t.after(() => mock.close())
  const root = scratch()
  seedProfile(root, { seeded: seeded(mock.url), other: other(mock.url) })
  const before = profileRoutes(root)
  const harness = await openHarness(root, {
    provider: 'seeded', model: 'ns/kept', env: { SEEDED_API_KEY: KEY, ROUTE_ENV_API_KEY: 'sk-synthetic-env' },
  })
  t.after(() => harness.close())
  const call = (method, params) => harness.bridge.request(`providers/custom/${method}`, params)

  const caps = await call('describe', {})
  assert.equal(caps.capable, true)
  assert.deepEqual(caps.protocols, ['openai-completions', 'openai-responses', 'anthropic-messages', 'google-generative-ai'])
  assert.deepEqual(caps.levels, ['off', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max'])
  assert.deepEqual(caps.modalities, ['text', 'image'])
  const route = (await call('describe', { provider: 'seeded' })).route
  assert.deepEqual(route.headers, ['X-Tenant'], 'header names only')
  assert.equal(JSON.stringify(route).includes('tenant-1'), false, 'header values never cross the bridge')
  assert.deepEqual(route.models.map(model => [model.id, model.extra]), [['ns/kept', ['compat']], ['ns/renamed', []], ['ns/dropped', []]])
  assert.equal(route.key.configured, true)
  assert.equal(JSON.stringify(route).includes(KEY), false)

  // Edit: rename one model, drop one, add one, change the display name.
  const saved = await call('save', {
    mode: 'edit', provider: 'seeded', revision: caps.revision, expectRef: 'SEEDED_API_KEY',
    fields: { displayName: 'Seeded Gateway' },
    models: [
      { from: 'ns/kept', id: 'ns/kept' },
      { from: 'ns/renamed', id: 'ns/renamed', patch: { name: 'New name', maxTokens: 8192 } },
      { id: 'ns/added', patch: { contextWindow: 250000, input: ['text', 'image'], reasoningEfforts: { high: 'high' } } },
    ],
  })
  assert.equal(saved.outcome, 'saved', JSON.stringify(saved))
  assert.equal(saved.settings, 'applied')
  assert.deepEqual(saved.removedRoutes, ['seeded/ns/dropped'])
  const after = profileRoutes(root)
  assert.deepEqual(after.other, before.other, 'other routes untouched')
  const expected = structuredClone(before.seeded)
  expected.displayName = 'Seeded Gateway'
  expected.models = [
    before.seeded.models[0],
    { ...before.seeded.models[1], name: 'New name', maxTokens: 8192 },
    { id: 'ns/added', contextWindow: 250000, input: ['text', 'image'], reasoningEfforts: { high: 'high' } },
  ]
  assert.deepEqual(after.seeded, expected, 'only edited fields changed; headers, compat, retry, defaults kept')

  // A no-op save writes nothing.
  const noop = await call('save', { mode: 'edit', provider: 'seeded', revision: saved.revision, fields: {} })
  assert.equal(noop.settings, 'unchanged')
  assert.equal(noop.revision, saved.revision)

  // Stale revision is rejected without a write.
  const stale = await call('save', { mode: 'edit', provider: 'seeded', revision: caps.revision, fields: { displayName: 'X' } })
  assert.equal(stale.outcome, 'conflict')
  assert.equal(profileRoutes(root).seeded.displayName, 'Seeded Gateway')

  // Moving the endpoint would send the stored key and the saved header: confirm first.
  const moved = `${mock.url}/moved/v1`
  const ask = await call('save', { mode: 'edit', provider: 'seeded', revision: saved.revision, fields: { baseURL: moved } })
  assert.equal(ask.outcome, 'needs-confirmation')
  assert.equal(ask.confirm.ref, 'SEEDED_API_KEY')
  assert.equal(ask.confirm.exposeRef, true)
  assert.deepEqual(ask.confirm.headers, ['X-Tenant'])
  assert.equal(ask.confirm.previousURL, `${mock.url}/v1`)
  // A typed key is stored only after settings: the old key would serve the
  // new endpoint meanwhile (or for good if storing fails), and headers travel.
  const typed = await call('save', {
    mode: 'edit', provider: 'seeded', revision: saved.revision, fields: { baseURL: moved }, key: 'sk-synthetic-new',
  })
  assert.equal(typed.outcome, 'needs-confirmation')
  assert.equal(typed.confirm.ref, 'SEEDED_API_KEY')
  assert.equal(typed.confirm.exposeRef, true)
  assert.equal(typed.confirm.interim, true)
  assert.deepEqual(typed.confirm.headers, ['X-Tenant'])
  // A confirmation bound to another endpoint does not carry over.
  const elsewhere = await call('save', {
    mode: 'edit', provider: 'seeded', revision: saved.revision, fields: { baseURL: `${moved}/2` }, confirmed: ask.confirm,
  })
  assert.equal(elsewhere.outcome, 'needs-confirmation')
  assert.equal(profileRoutes(root).seeded.baseURL, `${mock.url}/v1`)
  const confirmed = await call('save', {
    mode: 'edit', provider: 'seeded', revision: saved.revision, fields: { baseURL: moved }, confirmed: ask.confirm,
  })
  assert.equal(confirmed.outcome, 'saved')
  assert.equal(profileRoutes(root).seeded.baseURL, moved)

  // Create: invalid and duplicate IDs are refused, never normalized.
  await assert.rejects(call('save', { mode: 'create', provider: 'Route_1', revision: confirmed.revision,
    fields: { baseURL: `${mock.url}/v1`, api: 'openai-completions' }, models: [{ id: 'm' }] }), /lowercase letters/)
  await assert.rejects(call('save', { mode: 'create', provider: 'other', revision: confirmed.revision,
    fields: { baseURL: `${mock.url}/v1`, api: 'openai-completions' }, models: [{ id: 'm' }] }), /already a provider ID/)
  await assert.rejects(call('save', { mode: 'create', provider: 'openai', revision: confirmed.revision,
    fields: { baseURL: `${mock.url}/v1`, api: 'openai-completions' }, models: [{ id: 'm' }] }), /already a provider ID/)
  // Harness validation stays authoritative (no models).
  await assert.rejects(call('save', { mode: 'create', provider: 'empty', revision: confirmed.revision,
    fields: { baseURL: `${mock.url}/v1`, api: 'openai-completions' }, models: [] }))

  const created = await call('save', {
    mode: 'create', provider: 'route-new', revision: confirmed.revision, key: 'sk-synthetic-created',
    fields: { displayName: 'Route New', baseURL: `${mock.url}/v1`, api: 'openai-completions' },
    models: [{ id: 'vendor/model-a', patch: { contextWindow: 200000 } }],
  })
  assert.equal(created.outcome, 'saved', JSON.stringify(created))
  assert.equal(created.credential, 'applied')
  assert.deepEqual(profileRoutes(root)['route-new'], {
    api: 'openai-completions', baseURL: `${mock.url}/v1`, displayName: 'Route New', apiKeyEnv: 'ROUTE_NEW_API_KEY',
    models: [{ id: 'vendor/model-a', contextWindow: 200000 }],
  })
  assert.equal(profileDocument(root).includes('sk-synthetic-created'), false, 'no secret in settings YAML')
  const rows = (await harness.bridge.request('providers/list')).rows
  assert.equal(rows.find(row => row.provider === 'route-new')?.custom, true)
  assert.equal(rows.find(row => row.provider === 'openai')?.custom, false)
  const models = await harness.bridge.request('models/list')
  assert.deepEqual(models.providers.find(entry => entry.provider === 'route-new')?.models.map(model => model.id), ['vendor/model-a'])

  // Create without a key would silently adopt an already-set reference: ask.
  const reuse = await call('save', {
    mode: 'create', provider: 'route-env', revision: created.revision,
    fields: { baseURL: `${mock.url}/v1`, api: 'openai-completions' }, models: [{ id: 'm', patch: { contextWindow: 200000 } }],
  })
  assert.equal(reuse.outcome, 'needs-confirmation')
  assert.equal(reuse.confirm.reuse, 'ROUTE_ENV_API_KEY')
  assert.equal(reuse.confirm.source, 'env')
  const adopted = await call('save', {
    mode: 'create', provider: 'route-env', revision: created.revision, credential: 'ref',
    fields: { baseURL: `${mock.url}/v1`, api: 'openai-completions' }, models: [{ id: 'm', patch: { contextWindow: 200000 } }],
    confirmed: reuse.confirm,
  })
  assert.equal(adopted.outcome, 'saved', JSON.stringify(adopted))
  assert.equal(profileRoutes(root)['route-env'].apiKeyEnv, 'ROUTE_ENV_API_KEY')

  // Remove keeps the credential; deleting it is a separate, identity-checked step.
  const removed = await call('remove', { provider: 'route-new', revision: adopted.revision })
  assert.equal(removed.outcome, 'removed')
  assert.deepEqual(removed.removedRoutes, ['route-new/vendor/model-a'])
  assert.equal(profileRoutes(root)['route-new'], undefined)
  const credentials = fs.readFileSync(path.join(root, 'dsh/.credentials.yaml'), 'utf8')
  assert.match(credentials, /ROUTE_NEW_API_KEY/, 'removing a route does not delete its credential')
  await assert.rejects(harness.bridge.request('providers/clear-key', { provider: 'seeded', expectRef: 'OTHER_REF' }), /reload/)
})

test('custom discovery honours the endpoint guard, typed keys, cancellation and bounds', { skip }, async t => {
  const mock = await startMockLlm({ key: KEY, models: Array.from({ length: 2100 }, (_, index) => `ns/model-${index}`) })
  t.after(() => mock.close())
  const root = scratch()
  seedProfile(root, { seeded: seeded(mock.url) })
  const harness = await openHarness(root, { provider: 'seeded', model: 'ns/kept', env: { SEEDED_API_KEY: KEY } })
  t.after(() => harness.close())
  const call = (method, params) => harness.bridge.request(`providers/custom/${method}`, params)
  const listings = () => mock.requests.filter(request => request.method === 'GET')

  // Same endpoint: the saved route's key and header go to their own endpoint.
  const same = await call('discover', { generation: 1, provider: 'seeded', useSaved: true, baseURL: `${mock.url}/v1`, api: 'openai-completions' })
  assert.equal(same.outcome, 'ok')
  assert.equal(same.candidates.length, 2000)
  assert.equal(same.truncated, true)
  assert.equal(same.total, 2100)
  assert.equal(listings().at(-1).authorization, `Bearer ${KEY}`)
  assert.equal(listings().at(-1).headers['x-tenant'], 'tenant-1')

  // Draft endpoint differs: nothing is sent until confirmed.
  const draft = `${mock.url}/elsewhere/v1`
  const count = listings().length
  const ask = await call('discover', { generation: 2, provider: 'seeded', useSaved: true, baseURL: draft, api: 'openai-completions' })
  assert.equal(ask.outcome, 'needs-confirmation')
  assert.deepEqual(ask.confirm.headers, ['X-Tenant'])
  assert.equal(listings().length, count, 'no request before confirmation')
  // Refusing means probing without saved material: no key, no header (and a 401 here).
  await assert.rejects(call('discover', { generation: 3, provider: 'seeded', baseURL: draft, api: 'openai-completions' }), /401/)
  assert.equal(listings().at(-1).authorization, undefined)
  assert.equal(listings().at(-1).headers['x-tenant'], undefined)
  // A typed key goes alone.
  const typed = await call('discover', { generation: 4, provider: 'seeded', baseURL: draft, api: 'openai-completions', key: KEY })
  assert.equal(typed.outcome, 'ok')
  assert.equal(listings().at(-1).headers['x-tenant'], undefined)
  const confirmed = await call('discover', {
    generation: 5, provider: 'seeded', useSaved: true, baseURL: draft, api: 'openai-completions', confirmed: ask.confirm,
  })
  assert.equal(confirmed.outcome, 'ok')
  assert.equal(listings().at(-1).headers['x-tenant'], 'tenant-1')

  // Errors never echo a typed key.
  mock.set({ key: 'sk-synthetic-other' })
  await assert.rejects(call('discover', { generation: 6, baseURL: `${mock.url}/v1`, key: 'sk-synthetic-typed-9' }),
    error => !error.message.includes('sk-synthetic-typed-9') && /401/.test(error.message))
  mock.set({ key: undefined })

  // Cancellation aborts the in-flight listing promptly.
  mock.set({ listDelayMs: 10_000 })
  const started = Date.now()
  const pending = call('discover', { generation: 7, baseURL: `${mock.url}/v1` })
  await new Promise(resolve => setTimeout(resolve, 300))
  await call('cancel', { generation: 7 })
  assert.equal((await pending).outcome, 'cancelled')
  assert.ok(Date.now() - started < 5000)
  mock.set({ listDelayMs: 0, models: [] })
  const empty = await call('discover', { generation: 8, baseURL: `${mock.url}/v1` })
  assert.equal(empty.outcome, 'ok')
  assert.deepEqual(empty.candidates, [], 'an empty listing is not an error')
})

test('an inherited key reference cannot be dropped to move an endpoint without approval', { skip }, async t => {
  const mock = await startMockLlm({ key: KEY })
  t.after(() => mock.close())
  const root = scratch()
  seedInheritedBundle(root, { inh: route(mock.url, { apiKeyEnv: 'INH_API_KEY', headers: { 'X-Org': 'org-secret' } }) })
  const harness = await openHarness(root, { provider: 'inh', model: 'mock/alpha', env: { INH_API_KEY: KEY } })
  t.after(() => harness.close())
  const call = (method, params) => harness.bridge.request(`providers/custom/${method}`, params)
  const { revision, route: shown } = await call('describe', { provider: 'inh' })
  assert.equal(shown.inherited, true, 'declared by the bundle layer')
  assert.equal(shown.keyRefInherited, true)
  assert.equal(shown.origins.apiKeyEnv, 'inherited')
  assert.equal(JSON.stringify(shown).includes('org-secret'), false)
  const moved = `${mock.url}/elsewhere/v1`
  const before = profileDocument(root)

  // "No key" cannot drop an inherited reference: Harness would write it back
  // and the route would send it to the new endpoint with nothing approved.
  await assert.rejects(call('save', {
    mode: 'edit', provider: 'inh', revision, fields: { baseURL: moved }, credential: 'none',
  }), /INH_API_KEY is named by an inherited configuration layer/)
  assert.equal(profileDocument(root), before, 'nothing written')

  // Keeping it moves only with one approval naming the key and the header.
  const ask = await call('save', { mode: 'edit', provider: 'inh', revision, fields: { baseURL: moved } })
  assert.equal(ask.outcome, 'needs-confirmation')
  assert.equal(ask.confirm.ref, 'INH_API_KEY')
  assert.equal(ask.confirm.exposeRef, true)
  assert.deepEqual(ask.confirm.headers, ['X-Org'])
  // An answer differing in any displayed field does not count.
  for (const tampered of [{ previousURL: 'http://other/v1' }, { source: 'stored' }, { headers: [] }]) {
    const retry = await call('save', {
      mode: 'edit', provider: 'inh', revision, fields: { baseURL: moved }, confirmed: { ...ask.confirm, ...tampered },
    })
    assert.equal(retry.outcome, 'needs-confirmation', JSON.stringify(tampered))
  }
  assert.equal(profileDocument(root), before)
  const probe = await call('discover', { generation: 1, provider: 'inh', useSaved: true, baseURL: moved, api: 'openai-completions' })
  assert.equal(probe.outcome, 'needs-confirmation')
  await assert.rejects(call('remove', { provider: 'inh', revision }), /inherited configuration layer/)
  const saved = await call('save', {
    mode: 'edit', provider: 'inh', revision, fields: { baseURL: moved }, confirmed: ask.confirm,
  })
  assert.equal(saved.outcome, 'saved', JSON.stringify(saved))
  assert.equal(saved.route.baseURL, moved)
  assert.equal(saved.route.keyRef, 'INH_API_KEY')
})
