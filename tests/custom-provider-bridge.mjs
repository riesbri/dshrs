// Custom-provider bridge contract with fake Harness services: the paths a real
// pinned Harness cannot be made to take on demand (a write racing inside the
// settings lock, a credential store failure, an inherited route, a missing
// service). tests/custom-provider-harness.mjs covers the same operations
// against the pinned services themselves.
import assert from 'node:assert/strict'
import { once } from 'node:events'
import { mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { test } from 'node:test'
import { apply } from '../src/bridge/dshrs-bridge.mjs'

// A serialized schemastery graph shaped like llm-pi-ai's volatile form.
const SCHEMA = {
  uid: 0,
  refs: {
    0: { type: 'object', dict: { providers: 1 } },
    1: { type: 'dict', inner: 2 },
    2: { type: 'object', dict: { api: 3, baseURL: 6, models: 7, apiKeyEnv: 13, headers: 14 } },
    3: { type: 'union', list: [4, 5] },
    4: { type: 'const', value: 'openai-completions' },
    5: { type: 'const', value: 'anthropic-messages' },
    6: { type: 'string' },
    7: { type: 'array', inner: 8 },
    8: { type: 'object', dict: { id: 6, input: 9, reasoningEfforts: 15 } },
    9: { type: 'array', inner: 10 },
    10: { type: 'union', list: [11, 12] },
    11: { type: 'const', value: 'text' },
    12: { type: 'const', value: 'image' },
    13: { type: 'string', meta: { role: 'credential-ref' } },
    14: { type: 'dict', inner: 6 },
    15: { type: 'union', list: [16, 17] },
    16: { type: 'const', value: false },
    17: { type: 'dict', inner: 6, sKey: 18 },
    18: { type: 'union', list: [19, 20] },
    19: { type: 'const', value: 'low' },
    20: { type: 'const', value: 'high' },
  },
}

function setPath(root, path, value) {
  const [head, ...rest] = path
  const node = Array.isArray(root) ? [...root] : { ...root }
  if (rest.length === 0) {
    if (value === undefined) {
      if (Array.isArray(node)) node.splice(Number(head), 1)
      else delete node[head]
    } else node[head] = value
    return node
  }
  node[head] = setPath(root?.[head] ?? {}, rest, value)
  return node
}

function harness({ user = {}, base = {}, refs = {}, failSet, raceOnWrite, describeFails } = {}) {
  const state = { user: structuredClone(user), base: structuredClone(base), revision: 1, writes: [] }
  const value = () => ({ providers: { ...base.providers ?? {}, ...state.user.providers ?? {} } })
  const store = new Map(Object.entries(refs))
  const services = {
    settings: {
      describe: () => [{ ns: 'llm-pi-ai', schema: SCHEMA, value: value(), base: state.base, user: state.user, revision: state.revision }],
      async mutate(ns, ops, expected) {
        if (raceOnWrite) {
          raceOnWrite = false
          state.revision += 1
        }
        if (expected !== undefined && expected !== state.revision) {
          throw Object.assign(new Error('settings changed'), { code: 'SETTINGS_CONFLICT', expected, actual: state.revision })
        }
        state.writes.push(ops)
        let next = { providers: value().providers }
        for (const op of ops) next = setPath(next, op.path, op.op === 'set' ? op.value : undefined)
        state.user = next
        state.revision += 1
      },
    },
    credentials: {
      async describe(ref) {
        if (describeFails) throw new Error('credential store unreadable')
        return { configured: store.has(ref), source: store.has(ref) ? 'stored' : undefined, writable: true }
      },
      async set(ref, secret) {
        state.writes.push(['credential', ref])
        if (failSet) throw new Error(`disk full while writing ${secret}`)
        store.set(ref, secret)
      },
      async unset(ref) { store.delete(ref) },
    },
    llm: {
      listProviders: () => [{ id: 'openai' }, ...Object.keys(value().providers).map(id => ({ id }))],
      listConfigurableProviders: () => [
        { provider: 'openai', displayName: 'OpenAI', settingsNs: 'llm-pi-ai', settingsPath: ['providers', 'openai'], declared: false },
        ...Object.keys(value().providers).map(id => ({
          provider: id, displayName: id, settingsNs: 'llm-pi-ai', settingsPath: ['providers', id], declared: true,
        })),
      ],
      listModels: () => [],
      async discoverModels(ns, request, signal) {
        state.discovery = request
        return [{ id: 'm1' }, { id: 'm2', name: 'Two' }]
      },
    },
  }
  return { state, store, services }
}

async function openBridge(t, services) {
  const dir = await mkdtemp(join(tmpdir(), 'dsh-custom-'))
  const socket = join(dir, 'bridge.sock')
  const server = createServer()
  let peer
  t.after(async () => {
    peer?.destroy()
    if (server.listening) await new Promise(resolve => server.close(resolve))
    await rm(dir, { recursive: true, force: true })
  })
  server.listen(socket)
  await once(server, 'listening')
  const connected = once(server, 'connection')
  apply({ get: name => services[name], effect() {}, on() {} }, { socket })
  ;[peer] = await connected
  const lines = createInterface({ input: peer })[Symbol.asyncIterator]()
  const ready = JSON.parse((await lines.next()).value)
  assert.deepEqual(ready.params, { version: 6, commands: [] })
  let id = 0
  return async (method, params) => {
    peer.write(JSON.stringify({ id: ++id, method, params }) + '\n')
    for (;;) {
      const frame = JSON.parse((await lines.next()).value)
      if (frame.id !== id) continue
      if (frame.error) throw new Error(frame.error.message)
      return frame.result
    }
  }
}

const route = (extra = {}) => ({
  api: 'openai-completions', baseURL: 'http://gw/v1', apiKeyEnv: 'GW_API_KEY', models: [{ id: 'a' }], ...extra,
})

test('capabilities come from the schema; a missing service is an explicit reason', async t => {
  const { services } = harness({ user: { providers: { gw: route() } } })
  const call = await openBridge(t, services)
  const caps = await call('providers/custom/describe', {})
  assert.deepEqual(caps.protocols, ['openai-completions', 'anthropic-messages'])
  assert.deepEqual(caps.levels, ['low', 'high'])
  assert.deepEqual(caps.modalities, ['text', 'image'])
  const without = await openBridge(t, { ...services, settings: undefined })
  assert.deepEqual(await without('providers/custom/describe', {}), {
    capable: false, reason: 'this Harness profile mounts no settings service',
  })
  await assert.rejects(call('providers/custom/describe', { provider: 'openai' }), /not a custom provider/)
})

test('a write racing inside the settings lock is a conflict, not an overwrite', async t => {
  const { services, state } = harness({ user: { providers: { gw: route() } }, raceOnWrite: true })
  const call = await openBridge(t, services)
  const result = await call('providers/custom/save', {
    mode: 'edit', provider: 'gw', revision: 1, fields: { displayName: 'X' },
  })
  assert.deepEqual(result, { outcome: 'conflict', revision: 2 })
  assert.equal(state.writes.length, 0)
})

test('a credential failure after the settings write is partial, scrubbed and retryable by identity', async t => {
  const { services, state, store } = harness({ user: { providers: { gw: route({ apiKeyEnv: undefined }) } }, failSet: true })
  // The derived reference is new to this route and unset: nothing to approve.
  const call = await openBridge(t, services)
  const partial = await call('providers/custom/save', {
    mode: 'edit', provider: 'gw', revision: 1, fields: {}, key: 'sk-synthetic-secret-1',
  })
  assert.equal(partial.outcome, 'partial')
  assert.equal(partial.settings, 'applied')
  assert.equal(partial.credential, 'failed')
  assert.equal(partial.error, 'disk full while writing [redacted]')
  assert.equal(JSON.stringify(partial).includes('sk-synthetic-secret-1'), false)
  assert.equal(state.user.providers.gw.apiKeyEnv, 'GW_API_KEY', 'the reference was recorded first')
  assert.equal(partial.route.keyRef, 'GW_API_KEY')
  // Key-only retry is bound to the reference the editor showed.
  services.credentials.set = async (ref, secret) => { store.set(ref, secret) }
  await assert.rejects(call('providers/custom/save', {
    mode: 'edit', provider: 'gw', revision: partial.revision, fields: {}, key: 'sk-synthetic-secret-1', expectRef: 'OTHER',
  }), /reference changed/)
  const retried = await call('providers/custom/save', {
    mode: 'edit', provider: 'gw', revision: partial.revision, fields: {}, key: 'sk-synthetic-secret-1', expectRef: 'GW_API_KEY',
  })
  assert.equal(retried.outcome, 'saved')
  assert.equal(retried.settings, 'unchanged')
  assert.equal(store.get('GW_API_KEY'), 'sk-synthetic-secret-1')
})

test('typing a key for a shared reference asks before changing it for other routes', async t => {
  const { services, store } = harness({
    user: { providers: { gw: route(), twin: route({ baseURL: 'http://twin/v1' }) } }, refs: { GW_API_KEY: 'old' },
  })
  const call = await openBridge(t, services)
  const ask = await call('providers/custom/save', { mode: 'edit', provider: 'gw', revision: 1, fields: {}, key: 'sk-new' })
  assert.equal(ask.outcome, 'needs-confirmation')
  assert.deepEqual(ask.confirm.sharedWith, ['twin'])
  assert.equal(ask.confirm.overwrite, 'GW_API_KEY')
  assert.equal(store.get('GW_API_KEY'), 'old')
  const done = await call('providers/custom/save', {
    mode: 'edit', provider: 'gw', revision: 1, fields: {}, key: 'sk-new', confirmed: ask.confirm,
  })
  assert.equal(done.outcome, 'saved')
  assert.equal(store.get('GW_API_KEY'), 'sk-new')
  const shown = await call('providers/custom/describe', { provider: 'gw' })
  assert.deepEqual(shown.route.sharedWith, ['twin'])
})

test('an inherited route is edited by path and never removed into the profile', async t => {
  const { services, state } = harness({ base: { providers: { gw: route({ headers: { 'X-Org': 'secret-org' } }) } } })
  const call = await openBridge(t, services)
  const shown = await call('providers/custom/describe', { provider: 'gw' })
  assert.equal(shown.route.inherited, true)
  assert.equal(shown.route.origins.baseURL, 'inherited')
  assert.equal(JSON.stringify(shown).includes('secret-org'), false)
  await assert.rejects(call('providers/custom/remove', { provider: 'gw', revision: 1 }), /inherited configuration layer/)
  // A typed key does not waive the guard for an inherited header.
  const moved = await call('providers/custom/save', {
    mode: 'edit', provider: 'gw', revision: 1, fields: { baseURL: 'http://new/v1' }, key: 'sk-typed',
  })
  assert.equal(moved.outcome, 'needs-confirmation')
  assert.deepEqual(moved.confirm.headers, ['X-Org'])
  const renamed = await call('providers/custom/save', { mode: 'edit', provider: 'gw', revision: 1, fields: { displayName: 'Org GW' } })
  assert.equal(renamed.outcome, 'saved')
  assert.deepEqual(state.writes.at(-1), [{ op: 'set', path: ['providers', 'gw', 'displayName'], value: 'Org GW' }])
  assert.equal(moved.confirm.exposeRef, false, 'GW_API_KEY is unset: no stored key to expose')
})

test('model edits become index ops on the composed list; unknown entries are refused', async t => {
  const { services, state } = harness({ user: { providers: { gw: route({ models: [{ id: 'a', compat: { x: 1 } }, { id: 'b' }, { id: 'c', name: 'Cee', compat: { y: 2 } }] }) } } })
  const call = await openBridge(t, services)
  const saved = await call('providers/custom/save', {
    mode: 'edit', provider: 'gw', revision: 1, fields: {},
    models: [{ from: 'c', id: 'c2', patch: { name: null } }, { from: 'a', id: 'a' }, { id: 'd', patch: { input: ['text'] } }],
  })
  assert.equal(saved.outcome, 'saved')
  assert.deepEqual(state.writes.at(-1), [
    // Whole, with what the editor does not show: an unset could bring back another model's value.
    { op: 'set', path: ['providers', 'gw', 'models', '2'], value: { id: 'c2', compat: { y: 2 } } },
    { op: 'set', path: ['providers', 'gw', 'models', '3'], value: { id: 'd', input: ['text'] } },
    { op: 'unset', path: ['providers', 'gw', 'models', '1'] },
  ])
  assert.deepEqual(state.user.providers.gw.models, [{ id: 'a', compat: { x: 1 } }, { id: 'c2', compat: { y: 2 } }, { id: 'd', input: ['text'] }])
  assert.deepEqual(saved.removedRoutes, ['gw/b', 'gw/c'])
  await assert.rejects(call('providers/custom/save', {
    mode: 'edit', provider: 'gw', revision: saved.revision, fields: {}, models: [{ from: 'zzz', id: 'zzz' }],
  }), /no longer configured/)
  await assert.rejects(call('providers/custom/save', {
    mode: 'edit', provider: 'gw', revision: saved.revision, fields: {}, models: [{ id: 'x', patch: { compat: {} } }],
  }), /not editable here/)
})

test('discovery names the saved route only when it has something to add', async t => {
  const { services, state } = harness({ user: { providers: { gw: route({ apiKeyEnv: undefined }) } } })
  const call = await openBridge(t, services)
  const found = await call('providers/custom/discover', { generation: 1, provider: 'gw', useSaved: true, baseURL: 'http://other/v1' })
  assert.equal(found.outcome, 'ok')
  assert.deepEqual(found.candidates, [{ id: 'm1' }, { id: 'm2', name: 'Two' }])
  assert.deepEqual(state.discovery, { baseURL: 'http://other/v1' }, 'no stored key or header: nothing to guard, nothing to add')
})

test('a typed key does not waive the stored-key guard, and overlapping approvals come as one', async t => {
  const { services, state, store } = harness({
    user: { providers: {
      gw: route({ headers: { 'X-Tenant': 'tenant-secret' } }),
      twin: route({ baseURL: 'http://twin/v1' }),
    } },
    refs: { GW_API_KEY: 'sk-old' },
  })
  const call = await openBridge(t, services)
  const save = confirmed => call('providers/custom/save', {
    mode: 'edit', provider: 'gw', revision: 1, fields: { baseURL: 'http://new/v1' }, key: 'sk-new',
    ...confirmed === undefined ? {} : { confirmed },
  })
  const ask = await save()
  assert.equal(ask.outcome, 'needs-confirmation')
  assert.deepEqual(ask.confirm, {
    provider: 'gw', baseURL: 'http://new/v1', api: 'openai-completions', revision: 1,
    previousURL: 'http://gw/v1', ref: 'GW_API_KEY', exposeRef: true, interim: true, source: 'stored',
    headers: ['X-Tenant'], overwrite: 'GW_API_KEY', sharedWith: ['twin'],
  })
  assert.equal(JSON.stringify(ask).includes('tenant-secret'), false)
  assert.equal(state.writes.length, 0, 'nothing written before approval')
  // A partial approval (endpoint only) is not the whole operation's.
  const partial = await save({ ...ask.confirm, overwrite: undefined })
  assert.equal(partial.outcome, 'needs-confirmation')
  assert.deepEqual(partial.confirm, ask.confirm)
  // One echo of the combined approval completes in one round.
  const done = await save(ask.confirm)
  assert.equal(done.outcome, 'saved', JSON.stringify(done))
  assert.deepEqual(state.writes.map(write => Array.isArray(write[0]) ? 'settings' : write[0] === 'credential' ? 'credential' : 'settings'),
    ['settings', 'credential'], 'upstream order: settings, then the key')
  assert.equal(store.get('GW_API_KEY'), 'sk-new')
})

test('a credential that cannot be inspected is treated as possibly set', async t => {
  const { services, state } = harness({ user: { providers: { gw: route() } }, describeFails: true })
  const call = await openBridge(t, services)
  const moved = await call('providers/custom/save', { mode: 'edit', provider: 'gw', revision: 1, fields: { baseURL: 'http://new/v1' } })
  assert.equal(moved.outcome, 'needs-confirmation')
  assert.equal(moved.confirm.exposeRef, true)
  assert.equal(moved.confirm.unknown, true)
  assert.equal(state.writes.length, 0)
  const probe = await call('providers/custom/discover', { generation: 1, provider: 'gw', useSaved: true, baseURL: 'http://new/v1' })
  assert.equal(probe.outcome, 'needs-confirmation')
  assert.equal(state.discovery, undefined, 'nothing sent while the stored key is unknown')
  const shown = await call('providers/custom/describe', { provider: 'gw' })
  assert.deepEqual(shown.route.key, { configured: false, unknown: true })
  const created = await call('providers/custom/save', {
    mode: 'create', provider: 'fresh', revision: 1, fields: { baseURL: 'http://f/v1', api: 'openai-completions' },
    models: [{ id: 'm' }],
  })
  assert.equal(created.outcome, 'needs-confirmation', 'an uninspectable derived reference is offered, not ignored')
  assert.equal(created.confirm.reuse, 'FRESH_API_KEY')
})

test('a typed key for a reference newly attached to a route asks if that reference is already set', async t => {
  const { services, state } = harness({ refs: { NEW_GW_API_KEY: 'sk-env' } })
  const call = await openBridge(t, services)
  const params = {
    mode: 'create', provider: 'new-gw', revision: 1, key: 'sk-typed',
    fields: { baseURL: 'http://n/v1', api: 'openai-completions' }, models: [{ id: 'm' }],
  }
  const ask = await call('providers/custom/save', params)
  assert.equal(ask.outcome, 'needs-confirmation')
  assert.equal(ask.confirm.ref, 'NEW_GW_API_KEY')
  assert.equal(ask.confirm.exposeRef, true)
  assert.equal(ask.confirm.interim, true)
  assert.equal(state.writes.length, 0)
  assert.equal((await call('providers/custom/save', { ...params, confirmed: ask.confirm })).outcome, 'saved')
})

test('a key whose clearing cannot be checked is not reported as cleared', async t => {
  const { services, store } = harness({ user: { providers: { gw: route() } }, refs: { GW_API_KEY: 'old' }, describeFails: true })
  const call = await openBridge(t, services)
  await assert.rejects(call('providers/clear-key', { provider: 'gw', expectRef: 'GW_API_KEY' }), /could not check whether GW_API_KEY was cleared/)
  assert.equal(store.has('GW_API_KEY'), false)
})
