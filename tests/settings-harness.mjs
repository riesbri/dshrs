// Opt-in pinned-Harness contract suite for reviewed settings.
//
//   DSHRS_PINNED_RUNTIME=target/pinned \
//     node --test tests/settings-harness.mjs
//
// Each case gets fresh isolated HOME/DSH_HOME/XDG dirs, synthetic canaries,
// no real provider calls, and only the real embedded bridge plugin.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import fs from 'node:fs'
import net from 'node:net'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import { openHarness, profileDocument, scratch, seedInheritedBundle, skip } from './pinned-harness.mjs'

const yaml = await (async () => {
  if (skip) return undefined
  const { createRequire } = await import('node:module')
  const require = createRequire(path.resolve(process.env.DSHRS_PINNED_RUNTIME, 'package.json'))
  return require('yaml')
})()

const REPO_ROOT = path.dirname(path.dirname(fileURLToPath(import.meta.url)))
const BRIDGE_PLUGIN = process.env.DSHRS_BRIDGE_PLUGIN ?? path.join(REPO_ROOT, 'src/bridge/dshrs-bridge.mjs')
const PINNED_DSH = process.env.DSHRS_PINNED_RUNTIME === undefined
  ? undefined
  : path.resolve(process.env.DSHRS_PINNED_RUNTIME, 'node_modules/.bin/dsh')

const API = 'deepseek-official.modelsTimeoutMs'
const ACCOUNT = 'deepseek-account.modelsTimeoutMs'
const LIMIT = 'subagent.maxActiveSubagents'
/** The provider rows; tests/workflow-limit-harness.mjs covers the subagent limit. */
const routes = snapshot => snapshot.settings.filter(setting => setting.id !== LIMIT)
const CANARIES = [
  'sk-CANARY-RAW-DESCRIPTOR-SECRET-0001',
  'Bearer CANARY-HEADER-0003',
  'sk-CANARY-CUSTOM-ENV-0005',
]

const apiConfig = (timeout) => ({
  baseURL: 'http://127.0.0.1:9/anthropic/v1',
  apiKeyEnv: 'CANARY_DEEPSEEK_KEY',
  modelsMaxAgeMs: 111111,
  models: [{ id: 'probe-model', contextWindow: 8192 }],
  ...(timeout === undefined ? {} : { modelsTimeoutMs: timeout }),
})
const accountConfig = (timeout) => ({
  baseURL: 'http://127.0.0.1:9/anthropic/v1',
  modelsMaxAgeMs: 222222,
  modelOverrides: { 'deepseek-flash': { contextWindow: 123456 } },
  ...(timeout === undefined ? {} : { modelsTimeoutMs: timeout }),
})
const customConfig = () => ({
  providers: {
    'canary-custom': {
      displayName: 'Canary',
      api: 'openai-completions',
      baseURL: 'http://127.0.0.1:9/v1',
      apiKeyEnv: 'CANARY_CUSTOM_KEY',
      headers: { 'X-Canary': 'Bearer CANARY-HEADER-0003' },
      models: [{ id: 'kept-model', contextWindow: 9999 }],
    },
  },
})
const baseRows = (apiTimeout, accountTimeout) => [
  { id: 'llm-deepseek', config: apiConfig(apiTimeout) },
  { id: 'llm-deepseek-account', config: accountConfig(accountTimeout) },
  { id: 'llm-pi-ai', config: customConfig() },
  { id: 'web-search-deepseek', config: { apiKey: 'sk-CANARY-RAW-DESCRIPTOR-SECRET-0001' } },
]

function seedRows(root, rows) {
  const dir = path.join(root, 'dsh/profiles/sdk')
  fs.mkdirSync(dir, { recursive: true })
  fs.writeFileSync(path.join(dir, 'cordis.patch.yml'), JSON.stringify(rows))
}

function seedsBundleRows(root, rows) {
  seedInheritedBundle(root, {})
  const dir = path.join(root, 'dsh/profiles/sdk')
  const bundle = path.join(dir, 'node_modules/dshrs-test-inherited')
  fs.writeFileSync(path.join(bundle, 'cordis.patch.yml'), JSON.stringify(rows))
}

async function open(root, options = {}) {
  return await openHarness(root, {
    provider: 'deepseek-official',
    model: 'probe-model',
    env: { DSH_TELEMETRY_DISABLED: '1', CANARY_CUSTOM_KEY: 'sk-CANARY-CUSTOM-ENV-0005' },
    ...options,
  })
}

function streamLines(stream, onLine) {
  let buffer = ''
  stream.setEncoding('utf8')
  stream.on('data', chunk => {
    buffer += chunk
    for (let index = buffer.indexOf('\n'); index >= 0; index = buffer.indexOf('\n')) {
      const line = buffer.slice(0, index)
      buffer = buffer.slice(index + 1)
      if (line.trim() !== '') onLine(JSON.parse(line))
    }
  })
}

function rpcPeer(write) {
  let next = 0
  const pending = new Map()
  const notes = []
  const waiters = new Set()
  const api = {
    receive(frame) {
      if (frame.id !== undefined && frame.method === undefined && pending.has(frame.id)) {
        const { resolve, reject } = pending.get(frame.id)
        pending.delete(frame.id)
        if (frame.error) reject(new Error(frame.error.message))
        else resolve(frame.result)
        return
      }
      notes.push(frame)
      for (const waiter of waiters) waiter()
    },
    request(method, params = {}, timeoutMs = 30_000) {
      const id = ++next
      write({ jsonrpc: '2.0', id, method, params })
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => {
          pending.delete(id)
          reject(new Error(`${method} timed out`))
        }, timeoutMs)
        pending.set(id, {
          resolve: value => { clearTimeout(timer); resolve(value) },
          reject: error => { clearTimeout(timer); reject(error) },
        })
      })
    },
    waitFor(predicate, label, timeoutMs = 30_000) {
      return new Promise((resolve, reject) => {
        const check = () => {
          const hit = notes.find(predicate)
          if (hit === undefined) return
          waiters.delete(check)
          clearTimeout(timer)
          resolve(hit)
        }
        const timer = setTimeout(() => {
          waiters.delete(check)
          reject(new Error(`timed out waiting for ${label}`))
        }, timeoutMs)
        waiters.add(check)
        check()
      })
    },
  }
  return api
}

// Launch one pinned Harness on an already-prepared root. Unlike openHarness,
// each process gets its own socket, plugin copy and bridge patch so two live
// processes can share one isolated DSH_HOME/profile without touching the
// user's profile or network.
async function openSharedHarness(root, name) {
  assert.equal(skip, false)
  const socketPath = path.join(root, `run/${name}.sock`)
  const pluginPath = path.join(root, `run/dshrs-bridge-${name}.mjs`)
  fs.copyFileSync(BRIDGE_PLUGIN, pluginPath)
  const bridgePatch = path.join(root, `run/bridge-${name}.yml`)
  fs.writeFileSync(bridgePatch, JSON.stringify([
    { insert: [{ id: 'dshrs-bridge', name: pluginPath, config: { socket: socketPath } }] },
  ]))
  let bridgeSocket
  const bridge = rpcPeer(frame => bridgeSocket.write(JSON.stringify(frame) + '\n'))
  let server
  const connected = new Promise(resolve => {
    server = net.createServer(socket => {
      bridgeSocket = socket
      streamLines(socket, frame => bridge.receive(frame))
      server.close()
      resolve()
    })
    server.listen(socketPath)
  })
  const childEnv = {
    PATH: process.env.PATH,
    HOME: path.join(root, 'home'),
    DSH_HOME: path.join(root, 'dsh'),
    XDG_CONFIG_HOME: path.join(root, 'home/config'),
    XDG_DATA_HOME: path.join(root, 'home/data'),
    XDG_CACHE_HOME: path.join(root, 'home/cache'),
    XDG_STATE_HOME: path.join(root, 'home/state'),
    XDG_RUNTIME_DIR: path.join(root, 'run'),
    TMPDIR: path.join(root, 'run'),
    LC_ALL: 'C.UTF-8',
    DSH_TELEMETRY_DISABLED: '1',
    CANARY_CUSTOM_KEY: 'sk-CANARY-CUSTOM-ENV-0005',
  }
  const child = spawn(PINNED_DSH, ['--profile', 'sdk', '--patch', bridgePatch], {
    cwd: path.join(root, 'work'), env: childEnv, stdio: ['pipe', 'pipe', 'pipe'],
  })
  let stderr = ''
  child.stderr.setEncoding('utf8')
  child.stderr.on('data', chunk => { stderr += chunk })
  const sdk = rpcPeer(frame => child.stdin.write(JSON.stringify(frame) + '\n'))
  streamLines(child.stdout, frame => sdk.receive(frame))
  const exited = new Promise(resolve => child.once('exit', (code, signal) => resolve({ code, signal })))
  const close = async () => {
    bridgeSocket?.destroy()
    if (server?.listening) server.close()
    child.stdin.end()
    if (child.exitCode === null && child.signalCode === null) child.kill('SIGTERM')
    const force = setTimeout(() => {
      if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL')
    }, 5000)
    const result = await exited
    clearTimeout(force)
    return result
  }
  try {
    await sdk.request('initialize', {
      cwd: path.join(root, 'work'), provider: 'deepseek-official', model: 'probe-model',
      approvalRequests: true, capabilities: { userQuestions: true },
    }, 60_000)
    await connected
    await bridge.waitFor(frame => frame.method === 'bridge/ready', 'bridge/ready')
  } catch (error) {
    await close()
    throw new Error(`${error.message}\n${stderr.slice(-2000)}`)
  }
  return { bridge, pid: child.pid, stderr: () => stderr, close }
}

function documentRows(root) {
  const text = profileDocument(root)
  return text.trim() === '' ? [] : yaml.parse(text)
}

function rowConfig(root, id) {
  const row = documentRows(root).find(candidate => candidate?.id === id)
  return row?.config
}

function assertClean(value) {
  const encoded = typeof value === 'string' ? value : JSON.stringify(value)
  for (const canary of CANARIES) {
    assert.equal(encoded.includes(canary), false, `leaked canary ${canary}: ${encoded}`)
  }
}

test('both reviewed routes expose defaults, persist overrides and reset without touching unrelated configuration', { skip }, async () => {
  const root = scratch()
  seedRows(root, baseRows())
  const responses = []
  let harness = await open(root)
  try {
    const before = await harness.bridge.request('settings/describe', {})
    responses.push(before)
    assert.equal(before.capable, true)
    assert.deepEqual(before.settings.map(setting => setting.id), [API, ACCOUNT, LIMIT])
    assert.deepEqual(routes(before).map(({ value, source, baseSource, editable }) => ({
      value, source, baseSource, editable,
    })), [
      { value: 5000, source: 'default', baseSource: 'default', editable: true },
      { value: 5000, source: 'default', baseSource: 'default', editable: true },
    ])
    assertClean(before)

    const apiSet = await harness.bridge.request('settings/update', {
      id: API, action: 'set', value: 300, revision: before.settings[0].revision,
    })
    responses.push(apiSet)
    assert.equal(apiSet.outcome, 'updated')
    assert.equal(apiSet.setting.value, 300)
    assert.equal(apiSet.setting.source, 'user')
    assert.equal(apiSet.setting.revision, 1)
    assertClean(apiSet)
    assert.deepEqual(rowConfig(root, 'llm-deepseek'), {
      ...apiConfig(),
      modelsTimeoutMs: 300,
    })
    assert.deepEqual(rowConfig(root, 'llm-deepseek-account'), accountConfig())
    assert.deepEqual(rowConfig(root, 'llm-pi-ai'), customConfig())
    assert.equal(rowConfig(root, 'web-search-deepseek').apiKey, CANARIES[0])
    assert.equal(profileDocument(root).includes(CANARIES[2]), false, 'synthetic env credential is never persisted')

    const accountSet = await harness.bridge.request('settings/update', {
      id: ACCOUNT, action: 'set', value: 750, revision: before.settings[1].revision,
    })
    responses.push(accountSet)
    assert.equal(accountSet.outcome, 'updated')
    assert.equal(accountSet.setting.value, 750)
    assert.equal(accountSet.setting.source, 'user')
    assertClean(accountSet)
    assert.deepEqual(rowConfig(root, 'llm-deepseek'), { ...apiConfig(), modelsTimeoutMs: 300 })
    assert.deepEqual(rowConfig(root, 'llm-deepseek-account'), { ...accountConfig(), modelsTimeoutMs: 750 })

    const both = await harness.bridge.request('settings/describe', {})
    responses.push(both)
    assert.deepEqual(routes(both).map(({ value, source }) => ({ value, source })), [
      { value: 300, source: 'user' },
      { value: 750, source: 'user' },
    ])
    assertClean(both)
    assertClean(harness.stderr())
  } finally {
    await harness.close()
  }

  // The overrides survive a Harness restart; revisions are process-local.
  harness = await open(root)
  try {
    const restarted = await harness.bridge.request('settings/describe', {})
    responses.push(restarted)
    assert.equal(restarted.settings[0].value, 300)
    assert.equal(restarted.settings[0].source, 'user')
    assert.equal(restarted.settings[1].value, 750)
    assert.equal(restarted.settings[1].source, 'user')
    assert.equal(restarted.settings[0].revision, 0)
    assertClean(restarted)

    const resetApi = await harness.bridge.request('settings/update', {
      id: API, action: 'reset', revision: restarted.settings[0].revision,
    })
    responses.push(resetApi)
    assert.equal(resetApi.outcome, 'updated')
    assert.equal(resetApi.setting.value, 5000)
    assert.equal(resetApi.setting.source, 'default')
    assert.equal(Object.hasOwn(rowConfig(root, 'llm-deepseek'), 'modelsTimeoutMs'), false)
    assert.deepEqual(rowConfig(root, 'llm-deepseek'), apiConfig())
    assert.equal(rowConfig(root, 'llm-deepseek-account').modelsTimeoutMs, 750)

    const resetAccount = await harness.bridge.request('settings/update', {
      id: ACCOUNT, action: 'reset', revision: restarted.settings[1].revision,
    })
    responses.push(resetAccount)
    assert.equal(resetAccount.outcome, 'updated')
    assert.equal(resetAccount.setting.value, 5000)
    assert.equal(resetAccount.setting.source, 'default')
    assert.equal(Object.hasOwn(rowConfig(root, 'llm-deepseek-account'), 'modelsTimeoutMs'), false)
    assert.deepEqual(rowConfig(root, 'llm-deepseek-account'), accountConfig())
    assert.deepEqual(rowConfig(root, 'llm-pi-ai'), customConfig())
    assert.equal(rowConfig(root, 'web-search-deepseek').apiKey, CANARIES[0])
    assertClean(resetApi)
    assertClean(resetAccount)
    assertClean(harness.stderr())
  } finally {
    await harness.close()
  }

  harness = await open(root)
  try {
    const after = await harness.bridge.request('settings/describe', {})
    responses.push(after)
    assert.deepEqual(routes(after).map(({ value, source }) => ({ value, source })), [
      { value: 5000, source: 'default' },
      { value: 5000, source: 'default' },
    ])
    assertClean(after)
  } finally {
    await harness.close()
  }
  assertClean(responses)
})

test('home patches are edited in place by Harness; command-line overlays stay read-only', { skip }, async () => {
  // Harness 0.3 edits an existing home-patch override instead of refusing it:
  // the write lands in the home patch, the profile document stays untouched,
  // and reset drops the now-redundant override back to the inherited value.
  const homeRoot = scratch()
  seedRows(homeRoot, baseRows(2500, 2500))
  const homePatchPath = path.join(homeRoot, 'dsh/cordis.patch.yml')
  fs.writeFileSync(homePatchPath, JSON.stringify([
    { id: 'llm-deepseek', config: apiConfig(888) },
  ]))
  const homeBefore = profileDocument(homeRoot)
  let harness = await open(homeRoot)
  try {
    const described = await harness.bridge.request('settings/describe', {})
    const api = described.settings.find(setting => setting.id === API)
    assert.equal(api.value, 888)
    assert.equal(api.source, 'user')
    assert.equal(api.editable, true)
    const updated = await harness.bridge.request('settings/update', {
      id: API, action: 'set', value: 300, revision: api.revision,
    })
    assert.equal(updated.outcome, 'updated')
    assert.equal(updated.setting.value, 300)
    assert.equal(updated.setting.source, 'user')
    assert.match(fs.readFileSync(homePatchPath, 'utf8'), /modelsTimeoutMs: 300/)
    assert.equal(profileDocument(homeRoot), homeBefore)
    const reset = await harness.bridge.request('settings/update', {
      id: API, action: 'reset', revision: updated.setting.revision,
    })
    assert.equal(reset.outcome, 'updated')
    assert.equal(reset.setting.value, 2500)
    assert.doesNotMatch(fs.readFileSync(homePatchPath, 'utf8'), /modelsTimeoutMs/)
    assert.equal(profileDocument(homeRoot), homeBefore)
    assertClean(described)
    assertClean(updated)
    assertClean(reset)
  } finally {
    await harness.close()
  }

  const cliRoot = scratch()
  seedRows(cliRoot, baseRows(2500, 2500))
  const overlay = path.join(cliRoot, 'run/overlay.json')
  fs.writeFileSync(overlay, JSON.stringify([{ id: 'llm-deepseek', config: apiConfig(777) }]))
  const cliBefore = profileDocument(cliRoot)
  harness = await open(cliRoot, { patches: [overlay] })
  try {
    const described = await harness.bridge.request('settings/describe', {})
    const api = described.settings.find(setting => setting.id === API)
    assert.equal(api.value, 777)
    assert.equal(api.source, 'external')
    assert.equal(api.editable, false)
    const refused = await harness.bridge.request('settings/update', {
      id: API, action: 'reset', revision: api.revision,
    })
    assert.equal(refused.outcome, 'read-only')
    assert.equal(profileDocument(cliRoot), cliBefore)
    assertClean(described)
    assertClean(refused)
  } finally {
    await harness.close()
  }

  // An overlay whose value equals the profile override is detected when
  // Harness refuses the write; the profile stays untouched.
  const equalRoot = scratch()
  seedRows(equalRoot, baseRows(500, 500))
  const equalOverlay = path.join(equalRoot, 'run/equal-overlay.json')
  fs.writeFileSync(equalOverlay, JSON.stringify([{ id: 'llm-deepseek', config: apiConfig(500) }]))
  const equalBefore = profileDocument(equalRoot)
  harness = await open(equalRoot, { patches: [equalOverlay] })
  try {
    const before = await harness.bridge.request('settings/describe', {})
    assert.equal(before.settings[0].source, 'user')
    assert.equal(before.settings[0].value, 500)
    const refused = await harness.bridge.request('settings/update', {
      id: API, action: 'set', value: 300, revision: before.settings[0].revision,
    })
    assert.equal(refused.outcome, 'read-only')
    assert.equal(refused.setting.source, 'external')
    assert.equal(refused.setting.editable, false)
    assert.equal(profileDocument(equalRoot), equalBefore)
    assertClean(refused)
  } finally {
    await harness.close()
  }
})

test('stale revisions, concurrent writes and duplicate submissions are rejected honestly', { skip }, async () => {
  const root = scratch()
  seedRows(root, baseRows())
  const harness = await open(root)
  try {
    const before = await harness.bridge.request('settings/describe', {})
    const revision = before.settings[0].revision
    const results = await Promise.all([
      harness.bridge.request('settings/update', { id: API, action: 'set', value: 300, revision }),
      harness.bridge.request('settings/update', { id: API, action: 'set', value: 500, revision }),
    ])
    const updated = results.filter(result => result.outcome === 'updated')
    const conflict = results.filter(result => result.outcome === 'conflict')
    assert.equal(updated.length, 1, JSON.stringify(results))
    assert.equal(conflict.length, 1, JSON.stringify(results))
    const winner = updated[0].setting.value
    assert.ok([300, 500].includes(winner))
    assert.equal(rowConfig(root, 'llm-deepseek').modelsTimeoutMs, winner)
    assert.equal(conflict[0].setting.value, winner)

    const current = await harness.bridge.request('settings/describe', {})
    const api = current.settings[0]
    assert.equal(api.value, winner)
    assert.equal(api.revision, 1)
    const stale = await harness.bridge.request('settings/update', {
      id: API, action: 'reset', revision: 0,
    })
    assert.equal(stale.outcome, 'conflict')
    assert.equal(stale.revision, 1)
    assert.equal(rowConfig(root, 'llm-deepseek').modelsTimeoutMs, winner)

    // Same-value submission is an explicit no-op; current-revision reset works.
    const duplicate = await harness.bridge.request('settings/update', {
      id: API, action: 'set', value: winner, revision: api.revision,
    })
    assert.equal(duplicate.outcome, 'unchanged')
    assert.equal(rowConfig(root, 'llm-deepseek').modelsTimeoutMs, winner)
    const reset = await harness.bridge.request('settings/update', {
      id: API, action: 'reset', revision: api.revision,
    })
    assert.equal(reset.outcome, 'updated')
    assert.equal(reset.setting.value, 5000)
    assert.equal(reset.setting.source, 'default')
    assert.equal(reset.setting.revision, 2)
    assert.equal(Object.hasOwn(rowConfig(root, 'llm-deepseek'), 'modelsTimeoutMs'), false)
    // The other route stayed at its default through all of this.
    assert.equal(current.settings[1].value, 5000)
    assert.equal(current.settings[1].revision, 0)
  } finally {
    await harness.close()
  }
})

test('inherited lower-layer timeout is reported honestly and unset restores its value', { skip }, async () => {
  const root = scratch()
  seedsBundleRows(root, [
    { id: 'llm-deepseek', config: apiConfig(4000) },
    { id: 'llm-deepseek-account', config: accountConfig() },
    { id: 'llm-pi-ai', config: customConfig() },
  ])
  const harness = await open(root)
  try {
    const before = await harness.bridge.request('settings/describe', {})
    const api = before.settings.find(setting => setting.id === API)
    assert.equal(api.value, 4000)
    assert.equal(api.source, 'inherited')
    assert.equal(api.baseSource, 'inherited')
    assert.equal(api.baseValue, 4000)
    assert.equal(api.editable, true)
    const noReset = await harness.bridge.request('settings/update', {
      id: API, action: 'reset', revision: api.revision,
    })
    assert.equal(noReset.outcome, 'unchanged')
    assert.equal(rowConfig(root, 'llm-deepseek'), undefined)

    const set = await harness.bridge.request('settings/update', {
      id: API, action: 'set', value: 500, revision: api.revision,
    })
    assert.equal(set.outcome, 'updated')
    assert.equal(set.setting.value, 500)
    assert.equal(set.setting.source, 'user')
    assert.equal(set.setting.baseSource, 'inherited')
    assert.equal(rowConfig(root, 'llm-deepseek').modelsTimeoutMs, 500)

    const reset = await harness.bridge.request('settings/update', {
      id: API, action: 'reset', revision: set.setting.revision,
    })
    assert.equal(reset.outcome, 'updated')
    assert.equal(reset.setting.value, 4000)
    // Unset removed the profile override entirely; the inherited lower-layer
    // value is effective again and there is no profile row left to reset.
    assert.equal(reset.setting.baseValue, 4000)
    assert.equal(reset.setting.baseSource, 'inherited')
    assert.equal(reset.setting.source, 'inherited')
    assert.equal(rowConfig(root, 'llm-deepseek'), undefined)
    assert.deepEqual(documentRows(root), [])
    const after = await harness.bridge.request('settings/describe', {})
    const effective = after.settings.find(setting => setting.id === API)
    assert.equal(effective.value, 4000)
    assert.equal(effective.source, 'inherited')
    const again = await harness.bridge.request('settings/update', {
      id: API, action: 'reset', revision: effective.revision,
    })
    assert.equal(again.outcome, 'unchanged')
    assert.equal(profileDocument(root), '[]\n')
    assertClean(before)
    assertClean(reset)
  } finally {
    await harness.close()
  }
})

test('two independent Harness processes sharing one profile report stale writes as conflicts, not overlays', { skip }, async () => {
  const API_ID = API
  for (const [label, initialTimeout] of [['default', undefined], ['existing override', 2500]]) {
    const root = scratch()
    seedRows(root, baseRows(initialTimeout, initialTimeout))
    let a
    let b
    try {
      a = await openSharedHarness(root, 'a')
      const aBefore = await a.bridge.request('settings/describe', {})
      const aView = aBefore.settings.find(setting => setting.id === API_ID)
      assert.equal(aView.value, initialTimeout ?? 5000, `${label}: A initial value`)
      assert.equal(aView.revision, 0, `${label}: A initial revision`)
      assert.equal(aView.editable, true)

      b = await openSharedHarness(root, 'b')
      const bBefore = await b.bridge.request('settings/describe', {})
      const bView = bBefore.settings.find(setting => setting.id === API_ID)
      assert.equal(bView.value, initialTimeout ?? 5000, `${label}: B initial value`)
      assert.equal(bView.revision, 0, `${label}: B initial revision`)
      assert.equal(bView.editable, true)

      const aSet = await a.bridge.request('settings/update', {
        id: API_ID, action: 'set', value: 300, revision: aView.revision,
      })
      assert.equal(aSet.outcome, 'updated', `${label}: A update`)
      assert.equal(aSet.setting.value, 300)
      assert.equal(aSet.setting.source, 'user')
      assert.equal(aSet.setting.revision, 1)
      assert.equal(rowConfig(root, 'llm-deepseek').modelsTimeoutMs, 300)

      // A fresh describe in B cannot attribute the disk/profile divergence, so
      // it must not claim a home/CLI overlay definitively before the write.
      const bStaleBeforeWrite = await b.bridge.request('settings/describe', {})
      const bStaleView = bStaleBeforeWrite.settings.find(setting => setting.id === API_ID)
      assert.equal(bStaleView.source, 'external')
      assert.equal(bStaleView.editable, false)
      assert.notEqual(bStaleView.reason, 'Overridden by a home patch or command-line overlay')
      assert.match(bStaleView.reason, /Profile changed externally or overridden by a home patch\/command-line overlay/)
      assertClean(bStaleBeforeWrite)

      const bStale = await b.bridge.request('settings/update', {
        id: API_ID, action: 'set', value: 750, revision: bView.revision,
      })
      assert.equal(bStale.outcome, 'conflict', `${label}: stale B write got ${JSON.stringify(bStale)}`)
      assert.notEqual(bStale.outcome, 'read-only')
      assert.equal(bStale.id, API_ID)
      assert.equal(bStale.revision, 1)
      assert.equal(bStale.setting.value, 300)
      assert.equal(bStale.setting.source, 'user')
      assert.equal(bStale.setting.revision, 1)
      assert.equal(bStale.setting.editable, true)
      assert.equal(Object.hasOwn(bStale, 'reason'), false)
      // A's successful write is preserved; B never overwrote it.
      assert.equal(rowConfig(root, 'llm-deepseek').modelsTimeoutMs, 300)
      assert.deepEqual(rowConfig(root, 'llm-deepseek-account'), accountConfig(initialTimeout))

      const bAfter = await b.bridge.request('settings/describe', {})
      const refreshed = bAfter.settings.find(setting => setting.id === API_ID)
      assert.equal(refreshed.value, 300)
      assert.equal(refreshed.source, 'user')
      assert.equal(refreshed.revision, 1)
      assert.equal(refreshed.editable, true)

      assertClean(aBefore)
      assertClean(bBefore)
      assertClean(aSet)
      assertClean(bStale)
      assertClean(bAfter)
      assertClean(a.stderr())
      assertClean(b.stderr())
    } finally {
      await b?.close()
      await a?.close()
    }
  }
})

test('a disabled official account route is unavailable for editing', { skip }, async () => {
  const root = scratch()
  seedRows(root, [
    { id: 'llm-deepseek', config: apiConfig() },
    { id: 'llm-deepseek-account', disabled: true },
    { id: 'llm-pi-ai', config: customConfig() },
  ])
  const harness = await open(root)
  try {
    const before = await harness.bridge.request('settings/describe', {})
    assert.deepEqual(before.settings.map(setting => setting.id), [API, LIMIT])
    const unavailable = await harness.bridge.request('settings/update', {
      id: ACCOUNT, action: 'set', value: 300, revision: 0,
    })
    assert.deepEqual(unavailable, {
      outcome: 'unavailable',
      id: ACCOUNT,
      reason: 'This setting is not active in this Harness profile',
    })
    assert.deepEqual(rowConfig(root, 'llm-deepseek-account'), undefined)
    assertClean(before)
    assertClean(unavailable)
  } finally {
    await harness.close()
  }
})
