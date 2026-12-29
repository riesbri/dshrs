// Reviewed Harness settings bridge contract with fake settings services.
// The fake services carry synthetic canaries in unrelated configuration to
// prove the allowlist projects only modelsTimeoutMs and never leaks raw
// descriptors, layers, credentials or Harness error text.
import assert from 'node:assert/strict'
import { once } from 'node:events'
import { mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { test } from 'node:test'
import { setTimeout as delay } from 'node:timers/promises'
import { apply } from '../src/bridge/dshrs-bridge.mjs'

const MAX_MS = 2147483647
const API = 'deepseek-official.modelsTimeoutMs'
const ACCOUNT = 'deepseek-account.modelsTimeoutMs'
const CANARIES = [
  'sk-CANARY-SECRET-0001',
  'CANARY-UNRELATED-FIELD-0002',
  'Bearer CANARY-HEADER-0003',
  'CANARY-CREDENTIAL-REF-0004',
  'CANARY-RAW-ERROR-0005',
  'CANARY-DESCRIPTOR-FIELD-0006',
  'CANARY-DESCRIPTOR-GETTER-0007',
  'CANARY-SERVICE-GETTER-0008',
  'CANARY-DESCRIBE-THROW-0009',
  'CANARY-CONFIG-EDITOR-0010',
  'CANARY-LLM-THROW-0011',
  'CANARY-MUTATE-THROW-0012',
  'CANARY-MUTATE-GETTER-0013',
]

function harness({
  user = {},
  base = {},
  inherited = {},
  external,
  disabled = [],
  missingNamespaces = [],
  missingSettings = false,
  missingConfigEditor = false,
  failDescribe = false,
  raceOnWrite = false,
  failMutate,
} = {}) {
  const namespaces = [
    { ns: 'llm-deepseek', provider: 'deepseek-official' },
    { ns: 'llm-deepseek-account', provider: 'deepseek-account' },
  ].filter(entry => !missingNamespaces.includes(entry.ns))
  const state = {
    revision: Object.fromEntries(namespaces.map(({ ns }) => [ns, 0])),
    user: structuredClone(user),
    base: structuredClone(base),
    calls: [],
  }
  for (const { ns } of namespaces) {
    state.user[ns] ??= {}
    state.base[ns] ??= { modelsTimeoutMs: 5000 }
  }
  const settings = {
    describe() {
      if (failDescribe) throw new Error(`describe failed with ${CANARIES[4]}`)
      return namespaces.map(({ ns }) => {
        const effective = { ...state.base[ns], ...state.user[ns] }
        if (effective.modelsTimeoutMs === null) effective.modelsTimeoutMs = 5000
        if (external?.ns === ns) effective.modelsTimeoutMs = external.value
        return {
          ns,
          revision: state.revision[ns],
          schema: { uid: 0, refs: { 0: { type: 'object', dict: { modelsTimeoutMs: 1 } }, 1: { type: 'number', meta: { default: 5000 } } } },
          value: {
            ...effective,
            baseURL: 'http://127.0.0.1:9/anthropic/v1',
            apiKeyEnv: 'CANARY_API_KEY',
            headers: { 'X-Canary': CANARIES[2] },
            unrelated: CANARIES[1],
          },
          base: {
            ...state.base[ns],
            apiKeyEnv: 'CANARY_API_KEY',
            models: [{ id: 'probe-model', contextWindow: 8192 }],
            unrelated: CANARIES[1],
          },
          user: {
            ...state.user[ns],
            unrelated: CANARIES[1],
            headers: { 'X-Canary': CANARIES[2] },
          },
          secrets: [{ path: ['apiKey'], set: true }],
          note: CANARIES[5],
        }
      })
    },
    async mutate(ns, ops, revision) {
      state.calls.push({ ns, ops, revision })
      if (raceOnWrite) {
        raceOnWrite = false
        state.revision[ns] += 1
      }
      if (revision !== undefined && revision !== state.revision[ns]) {
        throw Object.assign(
          new Error(`settings namespace "${ns}" changed since it was read (expected revision ${revision}, now ${state.revision[ns]})`),
          { code: 'SETTINGS_CONFLICT', expected: revision, actual: state.revision[ns] },
        )
      }
      if (external?.ns === ns) {
        throw new Error(`Configuration for "${ns}" is overridden by a home patch or command-line overlay`)
      }
      if (failMutate !== undefined) throw failMutate
      for (const op of ops) {
        assert.equal(op.path.length, 1)
        assert.equal(op.path[0], 'modelsTimeoutMs')
        if (op.op === 'set') state.user[ns].modelsTimeoutMs = op.value
        else delete state.user[ns].modelsTimeoutMs
        state.revision[ns] += 1
      }
    },
  }
  const services = {
    settings: missingSettings ? undefined : settings,
    configEditor: missingConfigEditor ? undefined : {
      configuration: () => namespaces.map(({ ns }) => ({
        entry: { options: { id: ns } },
        inherited: structuredClone(inherited[ns] ?? {}),
        override: structuredClone(state.user[ns] ?? {}),
      })),
    },
    llm: {
      listProviders: () => [
        ...(disabled.includes('deepseek-official') ? [] : [{ id: 'deepseek-official' }]),
        ...(disabled.includes('deepseek-account') ? [] : [{ id: 'deepseek-account' }]),
      ],
      listConfigurableProviders: () => [
        {
          provider: 'deepseek-official', displayName: 'DeepSeek',
          settingsNs: 'llm-deepseek', settingsPath: [],
        },
        {
          provider: 'deepseek-account', displayName: 'DeepSeek Account',
          settingsNs: 'llm-deepseek-account', settingsPath: [],
        },
      ],
    },
  }
  return { services, state }
}

async function openBridge(t, services, env = {}) {
  const dir = await mkdtemp(join(tmpdir(), 'dsh-settings-'))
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
  apply({ get: name => services[name], effect() {}, on() {}, ...env }, { socket })
  ;[peer] = await connected
  const lines = createInterface({ input: peer })[Symbol.asyncIterator]()
  const ready = JSON.parse((await lines.next()).value)
  assert.deepEqual(ready.params, { version: 6, commands: [] })
  let id = 0
  const queued = new Map()
  const waiters = new Map()
  let pumping = false
  const pump = async () => {
    if (pumping) return
    pumping = true
    try {
      for (;;) {
        const { value, done } = await lines.next()
        if (done) break
        const frame = JSON.parse(value)
        const waiter = waiters.get(frame.id)
        if (waiter !== undefined) {
          waiters.delete(frame.id)
          waiter(frame)
        } else {
          queued.set(frame.id, frame)
        }
      }
    } finally {
      pumping = false
    }
  }
  return async (method, params) => {
    const requestId = ++id
    peer.write(JSON.stringify({ id: requestId, method, params }) + '\n')
    let frame = queued.get(requestId)
    queued.delete(requestId)
    if (frame === undefined) {
      frame = await new Promise(resolve => {
        waiters.set(requestId, resolve)
        void pump()
      })
    }
    if (frame.error) throw new Error(frame.error.message)
    return frame.result
  }
}

function assertNoCanary(value) {
  const encoded = JSON.stringify(value)
  for (const canary of CANARIES) assert.equal(encoded.includes(canary), false, `leaked ${canary}: ${encoded}`)
}

test('describe projects only the allowlisted timeout fields and never raw descriptors', async t => {
  const { services } = harness({
    user: { 'llm-deepseek': { modelsTimeoutMs: 500 }, 'llm-deepseek-account': { modelsTimeoutMs: 1234.5 } },
    base: { 'llm-deepseek': { modelsTimeoutMs: 5000 }, 'llm-deepseek-account': { modelsTimeoutMs: 5000 } },
  })
  const call = await openBridge(t, services)
  const snapshot = await call('settings/describe', {})
  assert.equal(snapshot.capable, true)
  assert.deepEqual(snapshot.settings, [
    {
      id: API,
      value: 500,
      baseValue: 5000,
      baseSource: 'default',
      source: 'user',
      revision: 0,
      editable: true,
    },
    {
      id: ACCOUNT,
      value: 1234.5,
      baseValue: 5000,
      baseSource: 'default',
      source: 'user',
      revision: 0,
      editable: true,
    },
  ])
  assert.deepEqual(Object.keys(snapshot.settings[0]).sort(), [
    'baseSource', 'baseValue', 'editable', 'id', 'revision', 'source', 'value',
  ])
  assertNoCanary(snapshot)
  assert.equal(JSON.stringify(snapshot).includes('apiKeyEnv'), false)
  assert.equal(JSON.stringify(snapshot).includes('responseHeaders'), false)
  assert.equal(JSON.stringify(snapshot).includes('schema'), false)
})

test('descriptor revision is captured once before validation and projection', async t => {
  const { services } = harness({ user: { 'llm-deepseek': { modelsTimeoutMs: 750 } } })
  let revisionReads = 0
  const describeOriginal = services.settings.describe
  services.settings.describe = (...args) => describeOriginal(...args).map(descriptor => {
    if (descriptor.ns === 'llm-deepseek') {
      const revision = descriptor.revision
      Object.defineProperty(descriptor, 'revision', {
        configurable: true,
        enumerable: true,
        get() {
          revisionReads += 1
          if (revisionReads > 1) throw new Error(`second revision read ${CANARIES[6]}`)
          return revision
        },
      })
    }
    return descriptor
  })
  const call = await openBridge(t, services)
  const snapshot = await call('settings/describe', {})
  assert.equal(revisionReads, 1)
  assert.equal(snapshot.settings[0].revision, 0)
  assert.equal(snapshot.settings[0].value, 750)
  assert.equal(snapshot.settings[0].baseSource, 'default')
  assertNoCanary(snapshot)
})

test('describe distinguishes default, inherited, external overlay and unavailable services', async t => {
  const inherited = harness({
    inherited: { 'llm-deepseek-account': { modelsTimeoutMs: 4000 } },
    base: { 'llm-deepseek-account': { modelsTimeoutMs: 4000 } },
  })
  const call = await openBridge(t, inherited.services)
  const snapshot = await call('settings/describe', {})
  assert.equal(snapshot.settings[0].source, 'default')
  assert.equal(snapshot.settings[0].baseSource, 'default')
  assert.equal(snapshot.settings[1].source, 'inherited')
  assert.equal(snapshot.settings[1].baseSource, 'inherited')
  assert.equal(snapshot.settings[1].value, 4000)
  assertNoCanary(snapshot)

  const external = harness({
    user: { 'llm-deepseek': { modelsTimeoutMs: 2500 } },
    external: { ns: 'llm-deepseek', value: 777 },
  })
  const locked = await openBridge(t, external.services)
  const lockedSnapshot = await locked('settings/describe', {})
  const api = lockedSnapshot.settings.find(setting => setting.id === API)
  assert.equal(api.value, 777)
  assert.equal(api.source, 'external')
  assert.equal(api.editable, false)
  assert.equal(api.reason, 'Profile changed externally or overridden by a home patch/command-line overlay; reopening the window may be required')
  assertNoCanary(lockedSnapshot)

  const missing = await openBridge(t, harness({ missingSettings: true }).services)
  const missingSnapshot = await missing('settings/describe', {})
  assert.deepEqual(missingSnapshot, {
    capable: false,
    reason: 'Harness settings are unavailable in this Harness profile',
    settings: [],
  })
  assertNoCanary(missingSnapshot)

  const failing = await openBridge(t, harness({ failDescribe: true }).services)
  await assert.rejects(failing('settings/describe', {}), error => {
    assert.equal(error.message, 'Harness settings could not be read')
    assertNoCanary(error.message)
    return true
  })

  const disabled = harness({ disabled: ['deepseek-account'] })
  const one = await openBridge(t, disabled.services)
  const oneSnapshot = await one('settings/describe', {})
  assert.deepEqual(oneSnapshot.settings.map(setting => setting.id), [API])

  const none = harness({ disabled: ['deepseek-official', 'deepseek-account'] })
  const noneCall = await openBridge(t, none.services)
  const noneSnapshot = await noneCall('settings/describe', {})
  assert.equal(noneSnapshot.capable, true)
  assert.deepEqual(noneSnapshot.settings, [])
  assert.match(noneSnapshot.reason, /No reviewed settings are active/)

  const missingEditor = await openBridge(t, harness({ missingConfigEditor: true }).services)
  const editorSnapshot = await missingEditor('settings/describe', {})
  assert.equal(editorSnapshot.capable, true)
  // Without configEditor the inherited/default source cannot be inspected.
  assert.equal(editorSnapshot.settings[0].baseSource, 'unknown')
  assert.equal(editorSnapshot.settings[0].source, 'unknown')
  assert.equal(editorSnapshot.settings[0].editable, true)
})

test('set and reset use revisioned Harness mutate and return fresh authoritative values', async t => {
  const { services, state } = harness()
  const call = await openBridge(t, services)
  const updated = await call('settings/update', {
    id: ACCOUNT, action: 'set', value: 300, revision: 0,
  })
  assert.deepEqual(state.calls.at(-1), {
    ns: 'llm-deepseek-account',
    ops: [{ op: 'set', path: ['modelsTimeoutMs'], value: 300 }],
    revision: 0,
  })
  assert.equal(updated.outcome, 'updated')
  assert.equal(updated.id, ACCOUNT)
  assert.equal(updated.setting.value, 300)
  assert.equal(updated.setting.source, 'user')
  assert.equal(updated.setting.revision, 1)
  assertNoCanary(updated)
  // The other route is independent.
  assert.equal(state.user['llm-deepseek'].modelsTimeoutMs, undefined)

  const reset = await call('settings/update', {
    id: ACCOUNT, action: 'reset', revision: 1,
  })
  assert.deepEqual(state.calls.at(-1), {
    ns: 'llm-deepseek-account',
    ops: [{ op: 'unset', path: ['modelsTimeoutMs'] }],
    revision: 1,
  })
  assert.equal(reset.outcome, 'updated')
  assert.equal(reset.setting.value, 5000)
  assert.equal(reset.setting.source, 'default')
  assert.equal(reset.setting.revision, 2)
  assert.equal(Object.hasOwn(state.user['llm-deepseek-account'], 'modelsTimeoutMs'), false)
  assertNoCanary(reset)

  const apiSet = await call('settings/update', {
    id: API, action: 'set', value: 750, revision: 0,
  })
  assert.equal(apiSet.outcome, 'updated')
  assert.equal(state.user['llm-deepseek'].modelsTimeoutMs, 750)
  assert.equal(apiSet.setting.value, 750)
  assertNoCanary(apiSet)
})

test('no-op writes and unavailable settings never reach Harness', async t => {
  const { services, state } = harness({
    user: { 'llm-deepseek': { modelsTimeoutMs: 500 } },
  })
  const call = await openBridge(t, services)
  const same = await call('settings/update', { id: API, action: 'set', value: 500, revision: 0 })
  assert.equal(same.outcome, 'unchanged')
  assert.equal(same.setting.value, 500)
  const defaultReset = await call('settings/update', { id: ACCOUNT, action: 'reset', revision: 0 })
  assert.equal(defaultReset.outcome, 'unchanged')
  assert.equal(defaultReset.setting.source, 'default')
  const inherited = harness({ inherited: { 'llm-deepseek': { modelsTimeoutMs: 4000 } } })
  const inheritedCall = await openBridge(t, inherited.services)
  const inheritedReset = await inheritedCall('settings/update', { id: API, action: 'reset', revision: 0 })
  assert.equal(inheritedReset.outcome, 'unchanged')
  assert.equal(inheritedReset.setting.source, 'inherited')
  assert.equal(inherited.state.calls.length, 0)
  assert.equal(state.calls.length, 0)

  const disabled = harness({ disabled: ['deepseek-account'] })
  const disabledCall = await openBridge(t, disabled.services)
  assert.deepEqual(await disabledCall('settings/update', { id: ACCOUNT, action: 'set', value: 300, revision: 0 }), {
    outcome: 'unavailable',
    id: ACCOUNT,
    reason: 'This setting is not active in this Harness profile',
  })
  assert.equal(disabled.state.calls.length, 0)

  const missing = harness({ missingSettings: true })
  const missingCall = await openBridge(t, missing.services)
  const unavailable = await missingCall('settings/update', { id: API, action: 'reset', revision: 0 })
  assert.equal(unavailable.outcome, 'unavailable')
  assert.match(unavailable.reason, /Harness settings are unavailable/)
})

test('invalid identifiers, values, actions and revisions are rejected before Harness', async t => {
  const { services, state } = harness()
  const call = await openBridge(t, services)
  const invalid = [
    {},
    { id: 'unknown.modelsTimeoutMs', action: 'set', value: 300, revision: 0 },
    { id: '__proto__', action: 'set', value: 300, revision: 0 },
    { id: API, action: 'delete', value: 300, revision: 0 },
    { id: API, action: 'set', value: 300 },
    { id: API, action: 'set', value: 300, revision: -1 },
    { id: API, action: 'set', value: 300, revision: 1.5 },
    { id: API, action: 'set', value: 300, revision: '0' },
    { id: API, action: 'set', revision: 0 },
    { id: API, action: 'set', value: null, revision: 0 },
    { id: API, action: 'set', value: '300', revision: 0 },
    { id: API, action: 'set', value: 0, revision: 0 },
    { id: API, action: 'set', value: -1, revision: 0 },
    { id: API, action: 'set', value: MAX_MS + 1, revision: 0 },
    { id: API, action: 'set', value: { value: 300 }, revision: 0 },
    { id: API, action: 'set', value: [300], revision: 0 },
    { id: API, action: 'reset', value: 300, revision: 0 },
  ]
  for (const params of invalid) {
    await assert.rejects(call('settings/update', params), error => {
      for (const canary of CANARIES) assert.equal(error.message.includes(canary), false)
      assert.match(error.message, /invalid settings|unknown or unreviewed|invalid setting value/)
      return true
    })
  }
  assert.equal(state.calls.length, 0)
})

test('stale revisions, races and overlay refusals become structured outcomes without leaking', async t => {
  const { services, state } = harness({ user: { 'llm-deepseek': { modelsTimeoutMs: 500 } } })
  const call = await openBridge(t, services)
  const stale = await call('settings/update', { id: API, action: 'set', value: 750, revision: 99 })
  assert.equal(stale.outcome, 'conflict')
  assert.equal(stale.revision, 0)
  assert.equal(stale.setting.value, 500)
  assert.equal(stale.setting.revision, 0)
  assert.equal(state.calls.length, 0)

  const race = harness({ raceOnWrite: true })
  const raceCall = await openBridge(t, race.services)
  const conflicted = await raceCall('settings/update', { id: API, action: 'set', value: 300, revision: 0 })
  assert.equal(conflicted.outcome, 'conflict')
  assert.equal(conflicted.revision, 1)
  assert.equal(conflicted.setting.value, 5000)
  assert.equal(race.state.user['llm-deepseek'].modelsTimeoutMs, undefined)
  assertNoCanary(conflicted)

  const external = harness({
    user: { 'llm-deepseek': { modelsTimeoutMs: 2500 } },
    external: { ns: 'llm-deepseek', value: 777 },
  })
  const locked = await openBridge(t, external.services)
  const readOnly = await locked('settings/update', { id: API, action: 'set', value: 500, revision: 0 })
  assert.equal(readOnly.outcome, 'read-only')
  assert.equal(readOnly.setting.source, 'external')
  // The write reaches Harness once so its authoritative overlay check refuses
  // it; the profile value stays untouched.
  assert.equal(external.state.calls.length, 1)
  assert.equal(external.state.user['llm-deepseek'].modelsTimeoutMs, 2500)
  assertNoCanary(readOnly)

  // Overlay whose value equals the profile override is only detectable on write refusal.
  const hidden = harness({
    user: { 'llm-deepseek': { modelsTimeoutMs: 500 } },
    external: { ns: 'llm-deepseek', value: 500 },
  })
  const hiddenCall = await openBridge(t, hidden.services)
  const hiddenBefore = await hiddenCall('settings/describe', {})
  assert.equal(hiddenBefore.settings[0].source, 'user')
  const refused = await hiddenCall('settings/update', { id: API, action: 'set', value: 500, revision: 0 })
  assert.equal(refused.outcome, 'unchanged')
  const refusedSet = await hiddenCall('settings/update', { id: API, action: 'set', value: 300, revision: 0 })
  assert.equal(refusedSet.outcome, 'read-only')
  assert.equal(refusedSet.reason, 'Overridden by a home patch or command-line overlay')
  assert.equal(refusedSet.setting.source, 'external')
  assert.equal(refusedSet.setting.editable, false)
  assert.equal(hidden.state.user['llm-deepseek'].modelsTimeoutMs, 500)
  assertNoCanary(refusedSet)
})

test('raw Harness errors and synthetic canaries never cross the bridge boundary', async t => {
  const failMutate = Object.assign(new Error(`disk failed for ${CANARIES[0]} ${CANARIES[4]}`), { code: 'EIO' })
  const { services, state } = harness({ failMutate })
  const call = await openBridge(t, services)
  await assert.rejects(call('settings/update', { id: API, action: 'set', value: 300, revision: 0 }), error => {
    assert.equal(error.message, 'Harness could not update this setting')
    assertNoCanary(error.message)
    return true
  })
  assert.equal(state.calls.length, 1)
  assert.equal(JSON.stringify(state.calls).includes(CANARIES[0]), false)
})

test('throwing services, descriptors and error getters never leak raw Harness text', async t => {
  const expectReadFailure = async services => {
    const call = await openBridge(t, services)
    for (const [method, params] of [
      ['settings/describe', {}],
      ['settings/update', { id: API, action: 'set', value: 300, revision: 0 }],
    ]) {
      await assert.rejects(call(method, params), error => {
        assert.equal(error.message, 'Harness settings could not be read', method)
        assertNoCanary(error.message)
        return true
      })
    }
  }

  // Service lookup itself throws a canary: settings and llm are read failures;
  // configEditor is optional metadata and falls back safely.
  for (const name of ['settings', 'llm']) {
    const { services } = harness()
    Object.defineProperty(services, name, {
      configurable: true,
      get() { throw new Error(`${CANARIES[7]} lookup ${name}`) },
    })
    await expectReadFailure(services)
  }
  {
    const { services } = harness()
    Object.defineProperty(services, 'configEditor', {
      configurable: true,
      get() { throw new Error(`${CANARIES[7]} lookup configEditor`) },
    })
    const call = await openBridge(t, services)
    const snapshot = await call('settings/describe', {})
    assert.equal(snapshot.capable, true)
    assert.deepEqual(snapshot.settings.map(setting => setting.id), [API, ACCOUNT])
    assert.deepEqual(snapshot.settings.map(setting => setting.baseSource), ['unknown', 'unknown'])
    assert.deepEqual(snapshot.settings.map(setting => setting.source), ['unknown', 'unknown'])
    assertNoCanary(snapshot)
    const updated = await call('settings/update', { id: API, action: 'set', value: 300, revision: 0 })
    assert.equal(updated.outcome, 'updated')
    assert.equal(updated.setting.baseSource, 'unknown')
    assertNoCanary(updated)
  }

  // describe throws, llm provider listings throw, and list entries have throwing getters.
  await expectReadFailure(harness({ failDescribe: true }).services)
  for (const method of ['listProviders', 'listConfigurableProviders']) {
    const { services } = harness()
    services.llm[method] = () => { throw new Error(`${CANARIES[10]} ${method}`) }
    await expectReadFailure(services)
  }
  {
    const { services } = harness()
    services.llm.listProviders = () => [{
      get id() { throw new Error(`${CANARIES[10]} provider id`) },
    }]
    await expectReadFailure(services)
  }

  // Descriptor getters throw canaries: the snapshot is a read failure, not a
  // partial projection or a false unavailable capability.
  for (const field of ['value', 'base', 'user', 'revision', 'ns']) {
    const { services } = harness()
    const describeOriginal = services.settings.describe
    services.settings.describe = (...args) => describeOriginal(...args).map(descriptor => {
      if (descriptor.ns === 'llm-deepseek') {
        Object.defineProperty(descriptor, field, {
          configurable: true,
          enumerable: true,
          get() { throw new Error(`${field} getter ${CANARIES[6]}`) },
        })
      }
      return descriptor
    })
    await expectReadFailure(services)
  }

  // A read failure after Harness applied a write reports an updated outcome
  // without a setting (UI refreshes); raw canaries still never cross.
  {
    const { services } = harness()
    const describeOriginal = services.settings.describe
    let calls = 0
    services.settings.describe = (...args) => {
      calls += 1
      if (calls > 1) throw new Error(`post-update describe ${CANARIES[9]}`)
      return describeOriginal(...args)
    }
    const call = await openBridge(t, services)
    const updated = await call('settings/update', { id: API, action: 'set', value: 300, revision: 0 })
    assert.deepEqual(updated, { outcome: 'updated', id: API })
    assertNoCanary(updated)
  }

  // configEditor.configuration throws: inherited detection fails closed but the
  // setting still projects and updates without leaking.
  {
    const { services } = harness()
    services.configEditor.configuration = () => { throw new Error(`configuration ${CANARIES[8]}`) }
    const call = await openBridge(t, services)
    const snapshot = await call('settings/describe', {})
    assert.equal(snapshot.capable, true)
    assert.deepEqual(snapshot.settings.map(setting => setting.id), [API, ACCOUNT])
    assert.deepEqual(snapshot.settings.map(setting => setting.baseSource), ['unknown', 'unknown'])
    assert.deepEqual(snapshot.settings.map(setting => setting.source), ['unknown', 'unknown'])
    assertNoCanary(snapshot)
    const updated = await call('settings/update', { id: API, action: 'set', value: 300, revision: 0 })
    assert.equal(updated.outcome, 'updated')
    assert.equal(updated.setting.baseSource, 'unknown')
    assertNoCanary(updated)
  }

  // Mutate throws canaries (including throwing error getters and a throwing
  // mutate accessor): only the fixed safe error crosses the bridge.
  {
    const { services } = harness()
    services.settings.mutate = async () => {
      const error = new Error(`mutate failed ${CANARIES[11]}`)
      Object.defineProperty(error, 'code', { get() { throw new Error(`code getter ${CANARIES[12]}`) } })
      throw error
    }
    const call = await openBridge(t, services)
    await assert.rejects(call('settings/update', { id: API, action: 'set', value: 300, revision: 0 }), error => {
      assert.equal(error.message, 'Harness could not update this setting')
      assertNoCanary(error.message)
      return true
    })
  }
  {
    const { services } = harness()
    services.settings.mutate = async () => {
      throw {
        get code() { throw new Error(CANARIES[12]) },
        get message() { throw new Error(CANARIES[11]) },
        get actual() { throw new Error(CANARIES[12]) },
      }
    }
    const call = await openBridge(t, services)
    await assert.rejects(call('settings/update', { id: API, action: 'set', value: 300, revision: 0 }), error => {
      assert.equal(error.message, 'Harness could not update this setting')
      assertNoCanary(error.message)
      return true
    })
  }
  {
    const { services } = harness()
    const settings = services.settings
    services.settings = {
      describe: (...args) => settings.describe(...args),
      get mutate() { throw new Error(`mutate accessor ${CANARIES[11]}`) },
    }
    const call = await openBridge(t, services)
    await assert.rejects(call('settings/update', { id: API, action: 'set', value: 300, revision: 0 }), error => {
      assert.equal(error.message, 'Harness could not update this setting')
      assertNoCanary(error.message)
      return true
    })
  }
})

test('concurrent writes with one revision let one win and report the other as conflict', async t => {
  const { services, state } = harness()
  const call = await openBridge(t, services)
  const results = await Promise.all([
    call('settings/update', { id: API, action: 'set', value: 300, revision: 0 }),
    call('settings/update', { id: API, action: 'set', value: 500, revision: 0 }),
  ])
  assert.equal(results.filter(result => result.outcome === 'updated').length, 1)
  assert.equal(results.filter(result => result.outcome === 'conflict').length, 1)
  assert.equal(state.calls.length, 1, 'the conflict is rejected before a second write')
  assert.ok([300, 500].includes(state.user['llm-deepseek'].modelsTimeoutMs))
  assertNoCanary(results)
})

// A profile's rows as configEditor holds them; `edit` and `insert` apply at once.
// `lock` runs as Harness takes its profile lock: what another window saved before
// that is what the edit sees.
async function subagentBridge(t, entries, { fail, lock } = {}) {
  const calls = []
  const editor = {
    configuration: () => [],
    entries: () => entries,
    // Like Harness: a callback that throws leaves the row, and nothing written.
    async edit(entry, change) {
      await lock?.(entry)
      const next = change(structuredClone(entry.options.config ?? {}))
      await fail?.(entry.options.id)
      calls.push(entry.options.id)
      entry.options.config = next
    },
    async insert({ id, name, config }) {
      calls.push(`insert ${id}`)
      entries.push({ options: { id, name, config }, fiber: {} })
    },
    async remove(entry) {
      await lock?.(entry)
      calls.push(`remove ${entry.options.id}`)
      entries.splice(entries.indexOf(entry), 1)
    },
  }
  const call = await openBridge(t, {
    settings: { describe: () => [] }, configEditor: editor,
    llm: { listProviders: () => [], listConfigurableProviders: () => [] },
  })
  return { call, calls, read: async () => (await call('settings/describe', {})).subagents }
}

const SUBAGENT_TOOL = () => ({ options: { id: 'tool-subagent', config: { provider: 'spawn', maxDepth: 2 } }, fiber: {} })
const SUBAGENT_ROW = config => ({ options: { id: 'subagent-model-selection-settings', config }, fiber: {} })
const FLASH = { provider: 'cheap', model: 'flash' }

test('subagent models are offered only where the tool can use them', async t => {
  assert.equal(await (await subagentBridge(t, [])).read(), undefined)
  // Agent presets own the tool there: its host row is switched off.
  assert.equal(await (await subagentBridge(t, [{ ...SUBAGENT_TOOL(), fiber: undefined }])).read(), undefined)
  // Harness keeps a list it is told to ignore; it is not what is allowed.
  const off = await (await subagentBridge(t, [SUBAGENT_ROW({ enabled: false, allowedModels: [FLASH] })])).read()
  assert.deepEqual([off.allowed, off.editable], [[], true])
})

test('hand-written subagent rows dshrs cannot represent stay read-only', async t => {
  for (const entry of [
    SUBAGENT_ROW({ enabled: true, allowedModels: { __jsExpr: CANARIES[0] } }),
    { ...SUBAGENT_ROW({ enabled: true, allowedModels: [FLASH] }), fiber: undefined },
  ]) {
    const { read, call, calls } = await subagentBridge(t, [SUBAGENT_TOOL(), entry])
    const state = await read()
    assert.equal(state.editable, false)
    assert.ok(!JSON.stringify(state).includes(CANARIES[0]))
    const reply = await call('settings/subagents', { allowed: [FLASH], default: null, revision: state.revision })
    assert.equal(reply.outcome, 'read-only')
    assert.deepEqual(calls, [])
  }
})

test('subagent writes are validated, keep tool options and hide raw errors', async t => {
  const entries = [SUBAGENT_TOOL()]
  const { read, call, calls } = await subagentBridge(t, entries)
  const { revision } = await read()
  for (const bad of [
    { allowed: 'x', default: null, revision },
    { allowed: [{ provider: 'cheap' }], default: null, revision },
    { allowed: [FLASH, FLASH], default: null, revision },
    { allowed: [FLASH], default: 'flash', revision },
    { allowed: [FLASH], default: null },
  ]) await assert.rejects(call('settings/subagents', bad), JSON.stringify(bad))
  assert.deepEqual(calls, [])
  const stale = await call('settings/subagents', { allowed: [FLASH], default: null, revision: 'old' })
  assert.equal(stale.outcome, 'conflict')

  const saved = await call('settings/subagents', { allowed: [FLASH], default: FLASH, revision })
  assert.equal(saved.outcome, 'updated')
  assert.deepEqual(entries[0].options.config, { provider: 'spawn', maxDepth: 2, modelSelection: true, modelDiscovery: true })
  assert.deepEqual(calls, ['insert subagent-model-selection-settings', 'tool-subagent'])

  const failing = await subagentBridge(t, [SUBAGENT_ROW({})], { fail: () => { throw new Error(CANARIES[4]) } })
  const { revision: current } = await failing.read()
  await assert.rejects(
    failing.call('settings/subagents', { allowed: [FLASH], default: null, revision: current }),
    error => !error.message.includes(CANARIES[4]),
  )
})

test('a save whose second row fails takes the first back, but never a newer one', async t => {
  const saved = { enabled: true, allowedModels: [FLASH] }
  const other = { enabled: true, allowedModels: [{ provider: 'other', model: 'theirs' }] }
  for (const [name, rows, during, expected] of [
    ['edited', [SUBAGENT_ROW(saved)], () => {}, [saved]],
    // Harness has no conditional removal, so the added row stays, switched off.
    ['inserted', [], () => {}, [{ enabled: false, allowedModels: [] }]],
    ['replaced since', [SUBAGENT_ROW(saved)], row => { row.options.config = other }, [other]],
  ]) {
    const entries = [SUBAGENT_TOOL(), ...rows]
    const before = structuredClone(entries[0].options.config)
    const { read, call } = await subagentBridge(t, entries, {
      fail(id) {
        if (id !== 'tool-subagent') return
        during(entries[1])
        throw new Error(CANARIES[4])
      },
    })
    const { revision } = await read()
    await assert.rejects(call('settings/subagents', { allowed: [{ provider: 'big', model: 'new' }], default: null, revision }))
    assert.deepEqual(entries[0].options.config, before, name)
    assert.deepEqual(entries.slice(1).map(entry => entry.options.config), expected, name)
  }
})

test('a failed first save never takes back a newer one made just before the lock', async t => {
  const other = { enabled: true, allowedModels: [{ provider: 'other', model: 'theirs' }] }
  const entries = [SUBAGENT_TOOL()]
  let failed = false
  const { read, call, calls } = await subagentBridge(t, entries, {
    fail(id) {
      if (id !== 'tool-subagent') return
      failed = true
      throw new Error(CANARIES[4])
    },
    lock(entry) {
      if (failed && entry === entries[1]) entry.options.config = other
    },
  })
  const { revision } = await read()
  await assert.rejects(call('settings/subagents', { allowed: [FLASH], default: null, revision }))
  assert.deepEqual(entries.slice(1).map(entry => entry.options.config), [other])
  assert.ok(!calls.some(name => name.startsWith('remove')), calls.join())
  assert.deepEqual((await read()).allowed, other.allowedModels)
})

test('a save that can be neither finished nor taken back says so', async t => {
  for (const rows of [[], [SUBAGENT_ROW({ enabled: false, allowedModels: [] })]]) {
    let failed = false
    const { read, call } = await subagentBridge(t, [SUBAGENT_TOOL(), ...rows], {
      fail(id) {
        failed ||= id === 'tool-subagent'
        if (failed) throw new Error(CANARIES[4])
      },
    })
    const { revision } = await read()
    await assert.rejects(call('settings/subagents', { allowed: [FLASH], default: null, revision }),
      error => /could not be undone/.test(error.message) && !error.message.includes(CANARIES[4]))
    assert.deepEqual((await read()).allowed, [FLASH])
  }
})

test('the subagent limit is offered without a provider and takes whole numbers only', async t => {
  const mutations = []
  let value = 8
  const services = {
    settings: {
      describe: () => [{ ns: 'subagent', revision: 3, value: { maxActiveSubagents: value, maxDepth: 1 }, base: { maxActiveSubagents: 8, maxDepth: 1 }, user: value === 8 ? {} : { maxActiveSubagents: value } }],
      async mutate(...args) { mutations.push(args); value = args[1][0].value ?? 8 },
    },
    llm: { listProviders: () => [], listConfigurableProviders: () => [] },
  }
  const call = await openBridge(t, services)
  const id = 'subagent.maxActiveSubagents'
  const [setting, ...rest] = (await call('settings/describe', {})).settings
  assert.deepEqual(rest, [])
  assert.equal(setting.id, id)
  assert.equal(setting.value, 8)
  assert.equal(JSON.stringify(setting).includes('maxDepth'), false)
  for (const bad of [0, -1, 1.5, '16', null, 2 ** 53]) {
    await assert.rejects(call('settings/update', { id, action: 'set', value: bad, revision: 3 }), /invalid setting value/)
  }
  assert.deepEqual(mutations, [])
  const { outcome, setting: saved } = await call('settings/update', { id, action: 'set', value: 16, revision: 3 })
  assert.deepEqual([outcome, saved.value, saved.source], ['updated', 16, 'user'])
  assert.deepEqual(mutations, [['subagent', [{ op: 'set', path: ['maxActiveSubagents'], value: 16 }], 3]])
})

/** The parts of Harness's workflow engine and subagent service a run uses. */
function workflows({ limit = 8, width = 0, running = 0, start, run } = {}) {
  const state = { limit, running, attempts: 0 }
  const subagents = {
    capacityOf: () => ({ running: state.running, limit: state.limit }),
    async startActivation(spec) {
      state.attempts += 1
      return start === undefined ? { childId: spec.label } : start(state, spec)
    },
  }
  class Engine {
    config = { maxConcurrentAgents: width }
    start() { return run ?? { subagents, init: { limits: { maxConcurrentAgents: width === 0 ? 12 : width } } } }
  }
  const engine = new Engine()
  const disposers = []
  apply({
    get: () => undefined, on() {}, effect() {},
    inject(names, use) {
      if (names.includes('workflowEngine')) use({ workflowEngine: engine, subagents, effect: run => disposers.push(run()) })
    },
  }, { socket: join(tmpdir(), 'dshrs-no-such.sock') })
  const parent = (depth = 0) => ({ session: { header: { delegationDepth: depth } } })
  return { engine, state, subagents, parent, dispose: () => disposers.forEach(run => run()) }
}
const widthOf = run => run.init.limits.maxConcurrentAgents

test('a workflow is as wide as the subagent limit of the moment', () => {
  const { engine, state, parent, dispose } = workflows()
  const first = engine.start({ parent: parent() })
  assert.equal(widthOf(first), 8)
  state.limit = 40
  assert.equal(widthOf(engine.start({ parent: parent() })), 40)
  assert.equal(widthOf(first), 8, 'a run keeps the width it started with')
  state.limit = 5000
  assert.equal(widthOf(engine.start({ parent: parent() })), 120)
  assert.equal(widthOf(workflows({ width: 3 }).engine.start({ parent: parent() })), 3, 'a width set in the profile stays')
  dispose()
  assert.equal(widthOf(engine.start({ parent: parent() })), 12, 'Harness has its own start back')
})

test('a workflow waits for a slot, also when another start takes it first', async () => {
  const taken = Object.assign(new Error('limit'), { code: 'ACTIVATION_LIMIT_REACHED' })
  const { engine, state, parent } = workflows({
    limit: 2, running: 2, start: current => { if (current.attempts === 1) throw taken; return 'started' },
  })
  const run = engine.start({ parent: parent() })
  let settled = false
  const child = run.subagents.startActivation({ signal: new AbortController().signal }).finally(() => { settled = true })
  await delay(300)
  assert.deepEqual([settled, state.attempts], [false, 0], 'a full tree is not even asked')
  state.running = 1
  assert.equal(await child, 'started')
  assert.equal(state.attempts, 2)
})

test('cancelling ends the wait, and other start errors are not retried', async () => {
  const full = workflows({ limit: 1, running: 1 })
  const cancel = new AbortController()
  const waiting = full.engine.start({ parent: full.parent() }).subagents.startActivation({ signal: cancel.signal })
  cancel.abort()
  await assert.rejects(waiting, { name: 'AbortError' })
  assert.equal(full.state.attempts, 0)

  const broken = workflows({ start: () => { throw new Error('no such model') } })
  const run = broken.engine.start({ parent: broken.parent() })
  await assert.rejects(run.subagents.startActivation({}), /no such model/)
  assert.equal(broken.state.attempts, 1)
})

test("a subagent's own workflow never waits, and an unknown engine is left alone", () => {
  const { engine, subagents, parent } = workflows({ limit: 8, running: 5 })
  const nested = engine.start({ parent: parent(1) })
  assert.equal(widthOf(nested), 3)
  assert.equal(nested.subagents, subagents)
  assert.equal(widthOf(workflows({ limit: 2, running: 2 }).engine.start({ parent: parent(1) })), 1)

  const unknown = Object.freeze({ result: 'another shape' })
  assert.equal(workflows({ run: unknown }).engine.start({ parent: parent() }), unknown)
  // Failing to read the limit must not fail a run that has already started.
  assert.equal(widthOf(engine.start({ parent: undefined })), 12)
})
