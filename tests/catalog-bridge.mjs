import assert from 'node:assert/strict'
import { once } from 'node:events'
import { mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { test } from 'node:test'
import { apply } from '../src/bridge/dshrs-bridge.mjs'

test('catalogs stream providers while session rows list without waiting for titles', { timeout: 5000 }, async () => {
  const dir = await mkdtemp(join(tmpdir(), 'dsh-catalog-'))
  const socket = join(dir, 'bridge.sock')
  const server = createServer()
  server.listen(socket)
  await once(server, 'listening')
  const connected = once(server, 'connection')
  let refuseSlow
  const slow = new Promise((_, reject) => { refuseSlow = reject })
  const titleReads = []
  const disposed = []
  const services = {
    llm: {
      listProviders: () => [{ id: 'slow' }, { id: 'fast' }],
      listModels: id => id === 'slow' ? slow : [{ id: 'instant' }],
    },
    sessionQuery: {
      listSessions: async () => [
        { header: { id: 'older', createdAt: 1 }, persisted: true },
        { header: { id: 'newer', createdAt: 2 }, live: true },
        { header: { id: 'child', origin: 'subagent', parentSession: 'newer', createdAt: 3 }, persisted: true },
        { header: { id: 'empty', createdAt: 4 }, persisted: true },
      ],
      readTitleSnapshots: async () => assert.fail('sessions/titles must not list the corpus'),
      async observeSession(id, options) {
        assert.equal(options.projectionMode, 'none')
        assert.ok(options.signal instanceof AbortSignal)
        titleReads.push(id)
        if (id === 'newer') throw new Error('session is unreadable')
        return {
          source: id === 'older' ? 'prepared' : 'live',
          data: { sessionId: id },
          [Symbol.dispose]() { disposed.push(id) },
        }
      },
    },
    sessionProjections: {
      getProjections(data, keys) {
        assert.deepEqual(keys, ['title'])
        if (data.sessionId === 'older') return { asOfSeq: 0, values: { title: 'Example' } }
        if (data.sessionId === 'child') return { asOfSeq: 0, values: { title: 'Child task' } }
        return { asOfSeq: 0, values: {} }
      },
    },
  }
  apply({ get: name => services[name], effect() {}, on() {} }, { socket })
  const [peer] = await connected
  peer.setTimeout(2000, () => peer.destroy())
  const lines = createInterface({ input: peer })[Symbol.asyncIterator]()
  const frame = async () => JSON.parse((await lines.next()).value)
  const request = (id, method, params) => peer.write(JSON.stringify({ id, method, params }) + '\n')
  try {
    assert.equal((await frame()).method, 'bridge/ready')
    request(1, 'models/list')
    const fast = await frame()
    assert.equal(fast.method, 'models/progress')
    assert.equal(fast.params.id, 1)
    assert.deepEqual(fast.params.providers.map(row => row.provider), ['fast'])
    refuseSlow(new Error('provider refused the catalog'))
    assert.equal((await frame()).method, 'models/progress')
    const complete = await frame()
    assert.equal(complete.id, 1)
    assert.equal(complete.result.providers[0].error, 'provider refused the catalog')
    assert.equal(complete.result.providers[1].models[0].id, 'instant')

    request(2, 'sessions/list')
    const listed = await frame()
    assert.equal(listed.id, 2)
    assert.deepEqual(listed.result.sessions.map(row => row.id), ['empty', 'child', 'newer', 'older'])
    assert.equal(listed.result.sessions[1].delegated, true)
    assert.equal(listed.result.sessions[1].resumeId, 'newer')
    assert.equal(listed.result.rootTotal, 3)
    assert.equal(listed.result.delegatedTotal, 1)
    assert.ok(listed.result.sessions.every(row => row.title === undefined))
    assert.deepEqual(titleReads, [])

    request(3, 'sessions/titles', { ids: ['newer', 'older', 'empty', 'older'] })
    const titles = await frame()
    assert.equal(titles.id, 3)
    assert.deepEqual(titleReads, ['newer', 'older', 'empty'])
    assert.deepEqual(disposed, ['older', 'empty'])
    assert.deepEqual(titles.result.sessions, [
      { id: 'newer', titleUnavailable: true },
      { id: 'older', title: 'Example' },
      { id: 'empty' },
    ])
  } finally {
    peer.destroy()
    server.close()
    await rm(dir, { recursive: true, force: true })
  }
})

async function openBridge(t, services, agents = new Map()) {
  const dir = await mkdtemp(join(tmpdir(), 'dsh-reads-'))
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
  const listeners = new Map()
  apply({
    agents,
    get: name => services[name],
    effect() {},
    on(event, handler) {
      listeners.set(event, handler)
      return () => {}
    },
  }, { socket })
  ;[peer] = await connected
  peer.setTimeout(2000, () => peer.destroy())
  const lines = createInterface({ input: peer })[Symbol.asyncIterator]()
  const frame = async () => JSON.parse((await lines.next()).value)
  assert.equal((await frame()).method, 'bridge/ready')
  let id = 0
  const request = async (method, params) => {
    peer.write(JSON.stringify({ id: ++id, method, params }) + '\n')
    let reply = await frame()
    while (reply.method) reply = await frame()
    assert.equal(reply.id, id)
    return reply
  }
  request.emit = (event, ...args) => {
    const handler = listeners.get(event)
    assert.ok(handler, `bridge listens to ${event}`)
    handler(...args)
  }
  request.close = () => peer.destroy()
  return request
}

function sessionListingServices(records, { observeSession, title = id => `T-${id}` } = {}) {
  return {
    sessions: { list: () => assert.fail('session listing must use sessionQuery.listSessions') },
    sessionPersistence: { list: () => assert.fail('session listing must not inspect persistence directly') },
    sessionQuery: {
      listSessions: async signal => {
        assert.ok(signal instanceof AbortSignal)
        return records
      },
      readTitleSnapshots: async () => assert.fail('session listing must not read exact titles'),
      observeSession: observeSession ?? (async (id, options) => {
        assert.equal(options.projectionMode, 'none')
        assert.ok(options.signal instanceof AbortSignal)
        return { source: 'prepared', data: { sessionId: id }, [Symbol.dispose]() {} }
      }),
    },
    sessionProjections: {
      getProjections(data, keys) {
        assert.deepEqual(keys, ['title'])
        const value = title(data.sessionId)
        return { asOfSeq: 0, values: value === undefined ? {} : { title: value } }
      },
    },
  }
}

test('model selection validates live route and effort before recording any change', { timeout: 5000 }, async t => {
  let choice = { provider: 'primary', model: 'working' }
  const writes = []
  const validations = []
  const agents = new Map([['active', { model: {
    current: () => choice,
    select: value => { writes.push(value); choice = value },
  } }]])
  const services = { llm: {
    listProviders: () => [{ id: 'primary' }, { id: 'fixture' }, { id: 'offline' }],
    listModels: async provider => {
      if (provider === 'offline') throw new Error('catalog unavailable')
      return [{ id: provider === 'fixture' ? 'scope/alt' : 'working' }]
    },
    resolveCallConfig: async selection => {
      validations.push(selection)
      if (selection.reasoningEffort === 'bad') throw new Error('unsupported reasoning effort')
      return { reasoningEffort: 'provider-default', ...selection }
    },
  } }
  const request = await openBridge(t, services, agents)
  const choose = (provider, model, reasoningEffort) => request('session/model', {
    sessionId: 'active', provider, model, reasoningEffort,
  })
  for (const [provider, model, effort, reason] of [
    ['unregistered', 'scope/alt', undefined, /provider.*unavailable/i],
    ['fixture', 'unlisted', undefined, /model.*unavailable/i],
    ['offline', 'working', undefined, /catalog unavailable/i],
    ['fixture', 'scope/alt', 'bad', /unsupported reasoning effort/i],
  ]) {
    const reply = await choose(provider, model, effort)
    assert.match(reply.error?.message ?? '', reason)
    assert.deepEqual(writes, [])
    assert.deepEqual(choice, { provider: 'primary', model: 'working' })
  }
  assert.deepEqual(validations, [{ provider: 'fixture', model: 'scope/alt', reasoningEffort: 'bad' }])
  for (const effort of ['high', undefined]) {
    const wanted = { provider: 'fixture', model: 'scope/alt', ...(effort === undefined ? {} : { reasoningEffort: effort }) }
    assert.deepEqual((await choose('fixture', 'scope/alt', effort)).result.current, wanted)
    assert.deepEqual(writes.at(-1), wanted)
  }
  let releaseValidation, validationStarted
  const started = new Promise(resolve => { validationStarted = resolve })
  services.llm.resolveCallConfig = () => new Promise(resolve => {
    releaseValidation = resolve
    validationStarted()
  })
  const pending = choose('fixture', 'scope/alt', 'high')
  await started
  agents.set('active', { model: { select: () => assert.fail('selection reached replacement agent') } })
  releaseValidation()
  assert.match((await pending).error?.message ?? '', /session changed/i)
  assert.equal(writes.length, 2)
  delete services.llm
  const missing = await choose('fixture', 'scope/alt')
  assert.match(missing.error?.message ?? '', /llm/i)
  assert.equal(writes.length, 2)
})

test('steering delivers exact text only to a still-running session', { timeout: 5000 }, async t => {
  const delivered = []
  const agent = { status: 'running', steer: message => delivered.push(message) }
  const request = await openBridge(t, {}, new Map([['s', agent]]))
  const send = text => request('session/steer', { sessionId: 's', text })
  assert.match((await send('  \n')).error.message, /nothing to steer/)
  const text = ' unicode é\nsecond line  '
  assert.deepEqual((await send(text)).result, { accepted: true })
  assert.deepEqual(delivered[0].content, [{ type: 'text', text }])
  assert.deepEqual(delivered[0].source, { kind: 'user' })
  agent.status = 'idle'
  assert.match((await send('must not start a new turn')).error.message, /turn ended/)
  assert.equal(delivered.length, 1)
})

test('skills use the current working directory and preset-scoped registry', { timeout: 5000 }, async t => {
  const agent = { session: { id: 's' } }
  let cwd = '/project one'
  const reads = []
  const services = {
    workingDirectory: { ensure: async scope => { assert.equal(scope, agent); return cwd } },
    agentPresets: { serviceFor(scope, key) {
      assert.equal(scope, agent)
      assert.equal(key, 'skills')
      return { list(options) {
        reads.push(options)
        return [{ name: 'visible', description: 'one', invocation: { userInvocable: true } },
          { name: 'model-only', invocation: { userInvocable: false } }]
      } }
    } },
    skills: { list: () => assert.fail('preset registry must take precedence') },
  }
  const agents = new Map([['s', agent]])
  const request = await openBridge(t, services, agents)
  for (const path of ['/project one', '/雪 project two']) {
    cwd = path
    const reply = await request('skills/list', { sessionId: 's' })
    assert.deepEqual(reply.result.skills.map(skill => skill.name), ['visible'])
  }
  assert.deepEqual(reads, [{ cwd: '/project one', scope: agent }, { cwd: '/雪 project two', scope: agent }])
  assert.match((await request('skills/list', { sessionId: 'stale' })).error.message, /no live session/)
  // A session Harness has not created yet lists the launch directory's skills
  // through the global registry, without a scope and without creating it.
  services.skills = { list: options => {
    assert.equal(options.cwd, process.cwd())
    assert.equal(options.scope, undefined)
    return [{ name: 'fresh', invocation: { userInvocable: true } }]
  } }
  const fresh = await request('skills/list', { sessionId: 'new', allowUnmaterialized: true })
  assert.deepEqual(fresh.result.skills.map(skill => skill.name), ['fresh'])
  agents.delete('s')
  services.sessionSkillCatalog = { list: async ({ sessionId }) => ({ skills: [{ name: sessionId }] }) }
  assert.deepEqual((await request('skills/list', { sessionId: 'cold-s' })).result.skills, [{ name: 'cold-s' }])
})

test('session listing orders, displays and caps roots by last opened activity', { timeout: 5000 }, async t => {
  const records = [
    { header: { id: 'root-a', createdAt: 10 }, persisted: true },
    { header: { id: 'root-b', createdAt: 20 }, persisted: true },
    { header: { id: 'child-b', origin: 'subagent', parentSession: 'root-b', createdAt: 40 }, persisted: true },
    { header: { id: 'root-c', createdAt: 30 }, persisted: true },
    // Creation fallback when no open was reported.
    { header: { id: 'root-deleted', createdAt: 50 }, persisted: true },
    { header: { id: 'root-pending', createdAt: 500_000 }, persisted: true },
    // Same activity as root-b: creation time breaks the tie deterministically.
    { header: { id: 'root-tie', createdAt: 15 }, persisted: true },
    // An open timestamp older than creation never displays as older than creation.
    { header: { id: 'root-clamped', createdAt: 900_000 }, persisted: true },
    { header: { id: 'live-root', createdAt: 700_000 }, live: true },
  ]
  const opened = {
    'root-a': 400_000, 'root-b': 300_000, 'child-b': 600_000, 'root-c': 200_000,
    'root-deleted': 50_000, 'root-tie': 300_000, 'root-clamped': 100_000,
  }
  const request = await openBridge(t, sessionListingServices(records))
  const reply = await request('sessions/list', { opened })
  assert.deepEqual(reply.result.sessions.map(row => row.id), [
    'root-clamped', 'live-root', 'child-b', 'root-pending', 'root-a', 'root-b', 'root-tie', 'root-c', 'root-deleted',
  ])
  const rows = new Map(reply.result.sessions.map(row => [row.id, row]))
  assert.equal(rows.get('root-deleted').openedAt, 50_000)
  assert.equal(rows.get('root-pending').openedAt, 500_000)
  assert.equal(rows.get('root-clamped').openedAt, 900_000)
  assert.equal(rows.get('root-a').openedAt, 400_000)
  // Additive compatibility: older clients still read creation time.
  assert.equal(rows.get('root-a').createdAt, 10)
  assert.equal(rows.get('root-deleted').createdAt, 50)
  assert.equal(rows.get('live-root').live, true)
  assert.equal(rows.get('child-b').resumeId, 'root-b')
  // The displayed-root cap chooses by last opened, not creation.
  const limited = await request('sessions/list', { opened, limit: 2 })
  assert.deepEqual(limited.result.sessions.map(row => row.id), ['root-clamped', 'live-root'])
  assert.equal(limited.result.rootTotal, 8)
})

test('session listing updates opened order when a session is resumed in this process', { timeout: 5000 }, async t => {
  const request = await openBridge(t, sessionListingServices([
    { header: { id: 'old', createdAt: 10 }, persisted: true },
    { header: { id: 'other', createdAt: 20 }, persisted: true },
  ]))
  const before = await request('sessions/list')
  assert.deepEqual(before.result.sessions.map(row => row.id), ['other', 'old'])
  const opened = Date.now()
  request.emit('session/created', { id: 'old' })
  const after = await request('sessions/list')
  assert.deepEqual(after.result.sessions.map(row => row.id), ['old', 'other'])
  assert.ok(after.result.sessions[0].openedAt >= opened, `${after.result.sessions[0].openedAt} < ${opened}`)
})

test('frontend attachment timestamps update last-opened order on every reopen', { timeout: 5000 }, async t => {
  const request = await openBridge(t, sessionListingServices([
    { header: { id: 'a', createdAt: 1 }, persisted: true },
    { header: { id: 'b', createdAt: 2 }, persisted: true },
  ]))
  const listed = async opened => {
    const reply = await request('sessions/list', { opened })
    return reply.result.sessions.map(row => [row.id, row.openedAt])
  }
  assert.deepEqual(await listed({ a: 1000, b: 2000 }), [['b', 2000], ['a', 1000]])
  assert.deepEqual(await listed({ a: 1000, b: 3000 }), [['b', 3000], ['a', 1000]])
  // A→B→A: the latest attach of A wins, including over B's newer activity.
  assert.deepEqual(await listed({ a: 4000, b: 3000 }), [['a', 4000], ['b', 3000]])
  // Invalid timestamps are ignored rather than poisoning ordering.
  assert.deepEqual(await listed({ a: -1, b: 'bad' }), [['b', 2], ['a', 1]])
})

test('delegated rows keep the 200 newest-opened candidates', { timeout: 5000 }, async t => {
  const records = [{ header: { id: 'root', createdAt: 1 }, persisted: true }]
  const opened = {}
  for (let i = 0; i <= 200; i += 1) {
    records.push({
      header: { id: `child-${i}`, origin: 'subagent', parentSession: 'root', createdAt: i + 2 },
      persisted: true,
    })
    opened[`child-${i}`] = 1000 - i
  }
  const request = await openBridge(t, sessionListingServices(records, { title: id => id }))
  const reply = await request('sessions/list', { opened })
  const children = reply.result.sessions.filter(row => row.delegated).map(row => row.id)
  assert.equal(children.length, 200)
  assert.ok(children.includes('child-0'), 'oldest-created, newest-opened child is kept')
  assert.ok(!children.includes('child-200'), 'oldest-opened child is truncated')
  assert.equal(reply.result.delegatedTotal, 201)
})

test('session listing uses sessionQuery corpus without touching persistence', { timeout: 5000 }, async t => {
  const request = await openBridge(t, sessionListingServices(
    [{ header: { id: 'root', createdAt: 1 }, persisted: true }],
  ))
  const reply = await request('sessions/list')
  assert.equal(reply.result.sessions[0].id, 'root')
})

test('sessions/titles validates requests and bounds batch size', { timeout: 5000 }, async t => {
  const reads = []
  const request = await openBridge(t, sessionListingServices(
    [{ header: { id: 'root', createdAt: 1 }, persisted: true }],
    {
      observeSession: async (id, options) => {
        assert.equal(options.projectionMode, 'none')
        assert.ok(options.signal instanceof AbortSignal)
        reads.push(id)
        throw new Error('session is unreadable')
      },
    },
  ))
  assert.deepEqual((await request('sessions/titles', { ids: [] })).result, { sessions: [] })
  assert.deepEqual((await request('sessions/titles', { ids: ['root', 'root'] })).result, {
    sessions: [{ id: 'root', titleUnavailable: true }],
  })
  assert.deepEqual(reads, ['root'])
  assert.match((await request('sessions/titles', { ids: 'root' })).error.message, /ids must be an array/)
  assert.match((await request('sessions/titles', { ids: [''] })).error.message, /non-empty strings/)
  assert.match((await request('sessions/titles', { ids: ['root', 1] })).error.message, /non-empty strings/)
  const tooMany = Array.from({ length: 101 }, (_, index) => `s-${index}`)
  assert.match((await request('sessions/titles', { ids: tooMany })).error.message, /at most 100/)
  assert.deepEqual(reads, ['root'])
})

test('sessions/titles maps a whole read failure to unavailable titles', { timeout: 5000 }, async t => {
  const request = await openBridge(t, sessionListingServices(
    [{ header: { id: 'root', createdAt: 1 }, persisted: true }],
    { observeSession: async () => { throw new DOMException('deadline elapsed', 'TimeoutError') } },
  ))
  assert.deepEqual((await request('sessions/titles', { ids: ['a', 'b'] })).result, {
    sessions: [
      { id: 'a', titleUnavailable: true },
      { id: 'b', titleUnavailable: true },
    ],
  })
})

test('sessions/titles reads only title projections and isolates per-id failures', { timeout: 5000 }, async t => {
  const observed = []
  const disposed = []
  const services = sessionListingServices([], {
    observeSession: async (id, options) => {
      assert.equal(options.projectionMode, 'none')
      assert.ok(options.signal instanceof AbortSignal)
      observed.push(id)
      if (id === 'rejected') throw new Error('session is unreadable')
      return {
        source: id === 'live' ? 'live' : 'prepared',
        data: { sessionId: id },
        [Symbol.dispose]() { disposed.push(id) },
      }
    },
  })
  const projectionReads = []
  services.sessionProjections.getProjections = (data, keys) => {
    assert.deepEqual(keys, ['title'])
    projectionReads.push(data.sessionId)
    if (data.sessionId === 'throw-projection') throw new Error('corrupt projection')
    if (data.sessionId === 'error-snapshot') return { values: {}, error: new Error('projection failed') }
    if (data.sessionId === 'no-title') return { values: { title: null } }
    if (data.sessionId === 'empty-title') return { values: { title: '' } }
    return { values: { title: `Title-${data.sessionId}` } }
  }
  const request = await openBridge(t, services)
  const ids = ['z', 'live', 'no-title', 'rejected', 'throw-projection', 'error-snapshot', 'empty-title', 'prepared', 'z']
  const reply = await request('sessions/titles', { ids })
  assert.equal(reply.error, undefined)
  assert.deepEqual(reply.result.sessions, [
    { id: 'z', title: 'Title-z' },
    { id: 'live', title: 'Title-live' },
    { id: 'no-title' },
    { id: 'rejected', titleUnavailable: true },
    { id: 'throw-projection', titleUnavailable: true },
    { id: 'error-snapshot', titleUnavailable: true },
    { id: 'empty-title' },
    { id: 'prepared', title: 'Title-prepared' },
  ])
  assert.deepEqual([...observed].sort(), [...new Set(ids)].sort())
  assert.equal(projectionReads.filter(id => id === 'z').length, 1, 'duplicate ids read once')
  assert.ok(!projectionReads.includes('rejected'), 'failed observation does not project')
  assert.deepEqual([...disposed].sort(), [...new Set(ids)].filter(id => id !== 'rejected').sort())
})

test('sessions/titles bounds observation concurrency and disposes every lease', { timeout: 5000 }, async t => {
  const ids = Array.from({ length: 100 }, (_, index) => `s-${index}`)
  let active = 0
  let peak = 0
  let observed = 0
  const disposed = new Set()
  const request = await openBridge(t, sessionListingServices([], {
    observeSession: async (id, options) => {
      assert.equal(options.projectionMode, 'none')
      active += 1
      peak = Math.max(peak, active)
      observed += 1
      await new Promise(resolve => setTimeout(resolve, 2))
      active -= 1
      return {
        source: 'prepared',
        data: { sessionId: id },
        [Symbol.dispose]() { disposed.add(id) },
      }
    },
  }))
  const reply = await request('sessions/titles', { ids })
  assert.equal(reply.error, undefined)
  assert.deepEqual(reply.result.sessions, ids.map(id => ({ id, title: `T-${id}` })))
  assert.equal(observed, 100)
  assert.equal(disposed.size, 100)
  assert.ok(peak <= 4, `peak concurrency ${peak} exceeded 4`)
  assert.ok(peak > 1, `peak concurrency ${peak} did not overlap`)
})

test('sessions/titles timeout marks unfinished ids unavailable and still replies', { timeout: 5000 }, async t => {
  const original = AbortSignal.timeout
  AbortSignal.timeout = () => original.call(AbortSignal, 40)
  t.after(() => { AbortSignal.timeout = original })
  let aborted = 0
  const lateDisposed = []
  const request = await openBridge(t, sessionListingServices([], {
    observeSession: (id, options) => {
      if (id === 'fast') {
        return Promise.resolve({
          source: 'live',
          data: { sessionId: id },
          [Symbol.dispose]() {},
        })
      }
      if (id === 'late') {
        // Ignores cancellation and resolves after the batch deadline.
        return new Promise(resolve => setTimeout(() => resolve({
          source: 'prepared',
          data: { sessionId: id },
          [Symbol.dispose]() { lateDisposed.push(id) },
        }), 120))
      }
      if (id === 'hang') return new Promise(() => {})
      return new Promise((resolve, reject) => {
        const fail = () => {
          aborted += 1
          reject(options.signal.reason)
        }
        if (options.signal.aborted) fail()
        else options.signal.addEventListener('abort', fail, { once: true })
      })
    },
  }))
  const ids = ['fast', 'late', 'hang', 'wait-1', 'wait-2', 'wait-3']
  const started = Date.now()
  const reply = await request('sessions/titles', { ids })
  const elapsed = Date.now() - started
  assert.equal(reply.error, undefined)
  assert.ok(elapsed >= 30 && elapsed < 1000, `elapsed ${elapsed}ms`)
  assert.deepEqual(reply.result.sessions, [
    { id: 'fast', title: 'T-fast' },
    { id: 'late', titleUnavailable: true },
    { id: 'hang', titleUnavailable: true },
    { id: 'wait-1', titleUnavailable: true },
    { id: 'wait-2', titleUnavailable: true },
    { id: 'wait-3', titleUnavailable: true },
  ])
  assert.ok(aborted >= 1)
  await new Promise(resolve => setTimeout(resolve, 150))
  assert.deepEqual(lateDisposed, ['late'], 'lease arriving after abort is disposed')
})

test('sessions/titles maps unavailable observation or projection services to unavailable titles', { timeout: 5000 }, async t => {
  const services = sessionListingServices([])
  const request = await openBridge(t, services)
  delete services.sessionProjections
  assert.deepEqual((await request('sessions/titles', { ids: ['a'] })).result, {
    sessions: [{ id: 'a', titleUnavailable: true }],
  })
  services.sessionProjections = { getProjections: () => ({ values: {} }) }
  services.sessionQuery.observeSession = undefined
  assert.deepEqual((await request('sessions/titles', { ids: ['a', 'b'] })).result, {
    sessions: [
      { id: 'a', titleUnavailable: true },
      { id: 'b', titleUnavailable: true },
    ],
  })
  services.sessionQuery.observeSession = async () => ({
    source: 'prepared',
    data: {},
    [Symbol.dispose]() {},
  })
  services.sessionProjections = { getProjections: () => ({ values: {}, meta: {} }) }
  assert.deepEqual((await request('sessions/titles', { ids: ['a'] })).result, {
    sessions: [{ id: 'a', titleUnavailable: true }],
  })
})

test('sessions/titles aborts in-flight observations when the socket closes', { timeout: 5000 }, async t => {
  let started
  const start = new Promise(resolve => { started = resolve })
  let aborted
  const abortedSignal = new Promise(resolve => { aborted = resolve })
  const request = await openBridge(t, sessionListingServices([], {
    observeSession: (id, options) => new Promise((resolve, reject) => {
      started()
      const fail = () => {
        aborted()
        reject(options.signal.reason)
      }
      if (options.signal.aborted) fail()
      else options.signal.addEventListener('abort', fail, { once: true })
    }),
  }))
  const pending = request('sessions/titles', { ids: ['a'] }).catch(() => {})
  await start
  request.close()
  await abortedSignal
  await new Promise(resolve => setTimeout(resolve, 20))
  void pending
})

test('cold session title hint accepts a record from an earlier session format', { timeout: 5000 }, async t => {
  const services = sessionListingServices(
    [{ header: { id: 'old', createdAt: 1 }, persisted: true }],
  )
  // Harness 0.3 serves a lower-format record's title only on request, as its
  // own session list does.
  services.sessions.get = () => undefined
  services.sessionProjections = {
    getProjectionsFromCache: (header, keys, options) => {
      assert.equal(header.id, 'old')
      assert.deepEqual(keys, ['title'])
      return options?.acceptLowerFormatVersion === true
        ? { asOfSeq: 0, values: { title: 'Cached title' }, meta: {} }
        : undefined
    },
  }
  const request = await openBridge(t, services)
  const [row] = (await request('sessions/list')).result.sessions
  assert.equal(row.title, 'Cached title')
  assert.equal(row.titleUnavailable, undefined)
})

test('process open timestamps retain the newest 1024 entries', { timeout: 5000 }, async t => {
  const records = ['s-0', 's-1', 's-1024'].map(id => ({
    header: { id, createdAt: 1 }, persisted: true,
  }))
  const request = await openBridge(t, sessionListingServices(records))
  for (let index = 0; index < 1025; index += 1) {
    request.emit('session/created', { id: `s-${index}` })
  }
  const reply = await request('sessions/list')
  const rows = new Map(reply.result.sessions.map(row => [row.id, row]))
  assert.equal(rows.get('s-0').openedAt, 1, 'oldest open is evicted past the retention limit')
  assert.ok(rows.get('s-1').openedAt > 1, 'second-oldest open remains remembered')
  assert.ok(rows.get('s-1024').openedAt > 1, 'newest open remains remembered')
  assert.equal(rows.get('s-0').createdAt, 1, 'creation remains for older clients')
})

test('delegated session roots resolve through lineage and reject missing or cyclic parents', { timeout: 5000 }, async t => {
  const records = [
    { header: { id: 'root', createdAt: 1 }, persisted: true },
    { header: { id: 'child', origin: 'subagent', parentSession: 'root', createdAt: 2 }, persisted: true },
    { header: { id: 'grandchild', origin: 'subagent', parentSession: 'child', createdAt: 3 }, persisted: true },
    { header: { id: 'orphan', origin: 'subagent', parentSession: 'missing', createdAt: 4 }, persisted: true },
    { header: { id: 'cycle-a', origin: 'subagent', parentSession: 'cycle-b', createdAt: 5 }, persisted: true },
    { header: { id: 'cycle-b', origin: 'subagent', parentSession: 'cycle-a', createdAt: 6 }, persisted: true },
  ]
  const request = await openBridge(t, sessionListingServices(records))
  const reply = await request('sessions/list')
  const rows = new Map(reply.result.sessions.map(row => [row.id, row]))
  assert.equal(rows.get('child').resumeId, 'root')
  assert.equal(rows.get('grandchild').resumeId, 'root')
  assert.equal(rows.get('orphan').resumeId, undefined)
  assert.equal(rows.get('cycle-a').resumeId, undefined)
  assert.equal(rows.get('cycle-b').resumeId, undefined)
})

test('session listing caps roots and delegated rows independently', { timeout: 5000 }, async t => {
  // 205 roots created 1..205 (displayed: the newest 200, created 6..205),
  // 250 children of the newest root created after every root, 3 children
  // of a root outside the displayed set, and one orphan. Under the old
  // single slice the 200 newest rows were all children and no root showed.
  const records = [
    ...Array.from({ length: 205 }, (_, i) => ({
      header: { id: `root-${i + 1}`, createdAt: i + 1 }, persisted: true,
    })),
    ...Array.from({ length: 250 }, (_, j) => ({
      header: { id: `child-${j + 1}`, origin: 'subagent', parentSession: 'root-205', createdAt: 1000 + j + 1 },
      persisted: true,
    })),
    ...Array.from({ length: 3 }, (_, j) => ({
      header: { id: `hidden-child-${j + 1}`, origin: 'subagent', parentSession: 'root-1', createdAt: 2000 + j },
      persisted: true,
    })),
    { header: { id: 'orphan', origin: 'subagent', parentSession: 'missing', createdAt: 3000 }, persisted: true },
  ]
  const request = await openBridge(t, sessionListingServices(records))
  const reply = await request('sessions/list')
  const rows = reply.result.sessions
  const byId = new Map(rows.map(row => [row.id, row]))
  assert.equal(reply.result.rootTotal, 205)
  assert.equal(reply.result.delegatedTotal, 251) // 250 children of root-205 + orphan
  assert.equal(rows.length, 400)
  const shownRoots = rows.filter(row => !row.delegated)
  const shownDelegated = rows.filter(row => row.delegated)
  assert.equal(shownRoots.length, 200)
  assert.equal(shownDelegated.length, 200)
  // The oldest displayed root survives despite 200+ newer children, and
  // roots beyond the cap stay out.
  assert.ok(byId.has('root-6'))
  assert.ok(!byId.has('root-5'))
  assert.ok(!byId.has('root-1'))
  // Children of a non-displayed root are neither shown nor counted.
  assert.ok(!byId.has('hidden-child-1'))
  // Delegated cap keeps the newest candidates: the orphan (created 3000)
  // and child-52..child-250; child-1..child-51 are truncated away.
  assert.ok(byId.has('orphan'))
  assert.equal(byId.get('orphan').resumeId, undefined)
  assert.ok(byId.has('child-250'))
  assert.ok(byId.has('child-52'))
  assert.ok(!byId.has('child-51'))
  assert.ok(!byId.has('child-1'))
  assert.ok(shownDelegated.filter(row => row.id !== 'orphan')
    .every(row => row.resumeId === 'root-205'))
  // Listing carries no exact titles; visible rows request them lazily.
  assert.equal(byId.get('root-205').title, undefined)
})

test('turn and change reads retain Harness identities and distinguish missing records', { timeout: 5000 }, async t => {
  const events = [
    { type: 'turn/start', data: { turn: 1 } },
    { type: 'workspace/changes', data: { turn: 1 } },
    { type: 'turn/start', data: { turn: 2 } },
    { type: 'workspace/changes', data: { turn: 1 } },
    { type: 'workspace/changes', data: { turn: 2 } },
    { type: 'turn/start', data: { turn: 3 } },
    { type: 'workspace/changes', data: { turn: 1 } }, // beyond the projection cut
  ].map((event, seq) => ({ ...event, seq }))
  const session = { id: 's' }
  const files = [
    { path: 'src/lib.rs', display: 'src/lib.rs', added: 1, deleted: 2 },
    { path: 'example.bin', display: 'example.bin', added: 0, deleted: 0, binary: true },
  ]
  const counts = { total: 6, added: 10, deleted: 8 }
  const textDiff = {
    kind: 'text', path: 'src/lib.rs', display: 'src/lib.rs', before: true, after: true, coarse: false,
    hunks: [{ oldStart: 2, oldLines: 3, newStart: 2, newLines: 2, lines: [' alpha', '-beta', '-gamma', '+delta'] }],
  }
  let disposalCount = 0
  const services = {
    sessionProjections: {
      getProjections(current, keys) {
        assert.equal(current, session)
        assert.deepEqual(keys, ['turnOutline'])
        return { asOfSeq: 5, values: { turnOutline: [
          { turn: 1, seq: 0, prompt: 'Fix bug', response: 'Applied fix' },
          { turn: 2, seq: 2, prompt: 'Improve output', response: 'Done' },
          { turn: 3, seq: 5, prompt: 'Check state', response: '' },
        ] } }
      },
    },
    sessionQuery: {
      async observeSession(id, options) {
        assert.equal(id, 's')
        assert.equal(options.projectionMode, 'none')
        assert.ok(options.signal instanceof AbortSignal)
        return { source: 'live', cursor: 6, events, [Symbol.dispose]() { disposalCount += 1 } }
      },
    },
    workspaceChanges: {
      summary(id, seq) {
        assert.equal(id, 's')
        assert.ok(seq === 3 || seq === 4)
        if (seq === 3) return { turn: 1, cwd: '/repo', files, ...counts, snapshot: { before: 'a', after: 'b' } }
      },
      async diff(id, seq, index, signal) {
        assert.equal(id, 's')
        assert.equal(seq, 3)
        assert.ok(signal instanceof AbortSignal)
        if (index === 0) return textDiff
        if (index === 1) return { kind: 'binary', path: 'example.bin', display: 'example.bin' }
      },
    },
  }
  const request = await openBridge(t, services, new Map([['s', { session }]]))
  const turn = (turn, seq, prompt, response, changesSeq, changes) => ({ turn, seq, prompt, response, changesSeq, changes })
  const latest = await request('session/turns', { sessionId: 's', limit: 2 })
  assert.deepEqual(latest.result, { asOfSeq: 5, hasMore: true, turns: [
    turn(2, 2, 'Improve output', 'Done', 4, null),
    turn(3, 5, 'Check state', '', null, null),
  ] })
  const first = await request('session/turns', { sessionId: 's', beforeTurn: 2 })
  assert.deepEqual(first.result, { asOfSeq: 5, hasMore: false, turns: [
    turn(1, 0, 'Fix bug', 'Applied fix', 3, counts),
  ] })
  assert.equal(disposalCount, 2)
  assert.deepEqual((await request('session/changes', { sessionId: 's', seq: 3 })).result,
    { summary: { turn: 1, cwd: '/repo', files, ...counts } })
  assert.deepEqual((await request('session/changes', { sessionId: 's', seq: 4 })).result, { summary: null })
  assert.deepEqual((await request('session/diff', { sessionId: 's', seq: 3, index: 0 })).result, { diff: textDiff })
  assert.deepEqual((await request('session/diff', { sessionId: 's', seq: 3, index: 1 })).result,
    { diff: { kind: 'binary', path: 'example.bin', display: 'example.bin' } })
  assert.deepEqual((await request('session/diff', { sessionId: 's', seq: 3, index: 2 })).result, { diff: null })
  assert.match((await request('session/diff', { sessionId: 's', seq: 3, index: -1 })).error.message, /index must/)
  assert.match((await request('session/turns', { sessionId: 'missing' })).error.message, /no live session/)
  delete services.workspaceChanges
  const unmounted = await request('session/turns', { sessionId: 's', beforeTurn: 2 })
  assert.equal(unmounted.result.turns[0].changesSeq, null)
  assert.match((await request('session/changes', { sessionId: 's', seq: 3 })).error.message, /workspaceChanges/)
  services.sessionProjections.getProjections = () => ({ asOfSeq: 5, values: {} })
  assert.match((await request('session/turns', { sessionId: 's' })).error.message, /no turnOutline/)
})

test('fresh review stays empty without touching storage and uses the live Agent once present', { timeout: 5000 }, async t => {
  const agents = new Map()
  const events = [{ seq: 0, type: 'turn/start', data: { turn: 1 } }]
  const turns = [{ turn: 1, seq: 0, prompt: 'Fresh prompt', response: 'Saved reply' }]
  const session = { id: 'fresh' }
  let observed = 0, snapped = 0, hasOutline = true
  const services = {
    sessionQuery: {
      async observeSession(id) {
        assert.equal(id, session.id)
        observed += 1
        return { source: 'live', cursor: 0, events, [Symbol.dispose]() {} }
      },
    },
    sessionProjections: {
      getProjections(current, keys) {
        assert.equal(current, session)
        assert.deepEqual(keys, ['turnOutline'])
        snapped += 1
        return { asOfSeq: 0, values: hasOutline ? { turnOutline: turns } : {} }
      },
    },
  }
  const request = await openBridge(t, services, agents)
  const fresh = { sessionId: session.id, allowUnmaterialized: true }
  const older = { ...fresh, beforeSeq: Number.MAX_SAFE_INTEGER }
  assert.deepEqual((await request('session/older', older)).result,
    { events: [], hasMore: false, cursor: null, logEnd: 0 })
  assert.deepEqual((await request('session/turns', fresh)).result,
    { asOfSeq: -1, turns: [], hasMore: false })
  assert.match((await request('session/older', { ...older, beforeSeq: 1 })).error.message, /beyond/)
  assert.match((await request('session/older', { sessionId: 'missing', beforeSeq: 0 })).error.message, /no live session/)
  assert.match((await request('session/turns', { sessionId: 'missing' })).error.message, /no live session/)
  assert.match((await request('session/history', fresh)).error.message, /no live session/)
  // Without a Session there is nothing to read, even when the profile lacks
  // the optional outline: Harness 0.3 has no registration probe.
  hasOutline = false
  assert.deepEqual((await request('session/turns', fresh)).result,
    { asOfSeq: -1, turns: [], hasMore: false })
  const { sessionQuery, sessionProjections } = services
  delete services.sessionQuery
  delete services.sessionProjections
  assert.match((await request('session/older', older)).error.message, /no sessionQuery service/)
  assert.match((await request('session/turns', fresh)).error.message, /no sessionProjections service/)
  assert.deepEqual([observed, snapped, agents.size], [0, 0, 0])

  Object.assign(services, { sessionQuery, sessionProjections })
  hasOutline = true
  agents.set(session.id, { session })
  assert.deepEqual((await request('session/older', older)).result,
    { events, hasMore: false, cursor: 0, logEnd: 1 })
  assert.deepEqual((await request('session/turns', fresh)).result,
    { asOfSeq: 0, turns: turns.map(turn => ({ ...turn, changesSeq: null, changes: null })), hasMore: false })
  assert.deepEqual([observed, snapped], [1, 1])
  services.sessionProjections.getProjections = () => ({ asOfSeq: 0, values: {} })
  assert.match((await request('session/turns', fresh)).error.message, /no turnOutline/)
})

test('older history and corpus search delegate bounded reads without changing legacy replay', { timeout: 5000 }, async t => {
  const events = Array.from({ length: 7 }, (_, seq) => ({ seq, type: 'user/message', data: { content: [] } }))
  const agent = { session: {
    id: 's',
    seq: events.length,
    snapshotEvents: () => assert.fail('history must not snapshot the whole log'),
    readEvents: async (from, to) => events.slice(from, to),
  } }
  const agents = new Map([['s', agent]])
  let reads = 0, disposals = 0, searchDisabled = false, source = 'live', retire = false
  const services = { sessionQuery: {
    async observeSession(id, options) {
      assert.equal(id, 's')
      assert.equal(options.projectionMode, 'none')
      reads += 1
      if (retire) agents.delete(id)
      return { source, cursor: 6, events, [Symbol.dispose]() { disposals += 1 } }
    },
    async readTitleSnapshots(ids, signal) {
      assert.deepEqual(ids, ['other'])
      assert.ok(signal instanceof AbortSignal)
      return [{ status: 'fulfilled', sessionId: 'other', value: { title: { title: 'Search result' } } }]
    },
    async searchSessions(request, { signal }) {
      assert.ok(signal instanceof AbortSignal)
      assert.deepEqual(request, { query: 'the search terms', cursor: 'page-a', limit: 100,
        sessionFilters: [{ kind: 'parent', values: [null] }],
      })
      if (searchDisabled) throw Object.assign(new Error('disabled'), { code: 'SESSION_QUERY_SEARCH_DISABLED' })
      return { nextCursor: 'page-b', items: [{
        header: { id: 'other', cwd: '/work', createdAt: 10 }, live: false,
        bestMatch: { seq: 13, snippet: 'words around the search terms' },
      }] }
    },
  } }
  const request = await openBridge(t, services, agents)
  assert.deepEqual((await request('session/history', { sessionId: 's', maxEvents: 2 })).result,
    { events: events.slice(5), hasMore: true, cursor: 6 })
  assert.deepEqual((await request('session/history', { sessionId: 's' })).result,
    { events, hasMore: false, cursor: 6 })
  assert.deepEqual((await request('session/history', { sessionId: 's', throughSeq: 3, maxEvents: 2 })).result,
    { events: events.slice(2, 4), hasMore: true, cursor: 3 })
  assert.deepEqual((await request('session/history', { sessionId: 's', throughSeq: 99 })).result,
    { events, hasMore: false, cursor: 6 })
  assert.deepEqual((await request('session/history', { sessionId: 's', throughSeq: -1 })).result,
    { events: [], hasMore: false, cursor: null })
  assert.equal(reads, 0)
  const older = await request('session/older', { sessionId: 's', beforeSeq: 5, limit: 2 })
  assert.deepEqual(older.result, { events: events.slice(3, 5), hasMore: true, cursor: 3, logEnd: 7 })
  assert.deepEqual((await request('session/older', { sessionId: 's', beforeSeq: older.result.cursor })).result,
    { events: events.slice(0, 3), hasMore: false, cursor: 0, logEnd: 7 })
  assert.deepEqual((await request('session/older', { sessionId: 's', beforeSeq: 0 })).result,
    { events: [], hasMore: false, cursor: null, logEnd: 7 })
  assert.match((await request('session/older', { sessionId: 's', beforeSeq: 8 })).error.message, /beyond/)
  const pendingFreshRead = { sessionId: 's', beforeSeq: 5, allowUnmaterialized: true }
  source = 'prepared'
  assert.match((await request('session/older', pendingFreshRead)).error.message, /no longer attached/)
  source = 'live'
  retire = true
  assert.match((await request('session/older', pendingFreshRead)).error.message, /no longer attached/)
  assert.equal(reads, 6)
  assert.equal(disposals, reads)
  const query = { query: 'the search terms', cursor: 'page-a', limit: 1000 }
  assert.deepEqual((await request('sessions/search', query)).result, {
    hits: [{ id: 'other', title: 'Search result', cwd: '/work', createdAt: 10, live: false, seq: 13,
      snippet: 'words around the search terms' }],
    nextCursor: 'page-b',
  })
  searchDisabled = true
  const unavailable = await request('sessions/search', query)
  assert.equal(unavailable.error.data.serviceCode, 'SESSION_QUERY_SEARCH_DISABLED')
  assert.match(unavailable.error.message, /disabled in this profile/)
})

test('session info can read usage without resolving model capabilities', { timeout: 5000 }, async t => {
  const session = { id: 's' }
  const current = { provider: 'fixture', model: 'demo' }
  const tokenUsage = { uncachedInputTokens: 12, cacheReadTokens: 3, cacheWriteTokens: 0, outputTokens: 2 }
  const contextPressure = { projectedTokens: 30 }
  let lookups = 0
  const request = await openBridge(t, {
    sessionProjections: {
      getProjections(active) {
        assert.equal(active, session)
        return { values: { tokenUsage, contextPressure } }
      },
    },
    llm: {
      async resolveModelInfo(provider, model) {
        assert.deepEqual({ provider, model }, current)
        lookups += 1
        return { context: { contextWindow: 1000 }, reasoning: { efforts: [{ id: 'high' }] } }
      },
    },
  }, new Map([['s', { session, model: { current: () => current } }]]))

  const usage = await request('session/info', { sessionId: 's', includeModel: false })
  assert.deepEqual(usage.result, { current, tokenUsage, contextPressure })
  assert.equal(lookups, 0)
  const info = await request('session/info', { sessionId: 's', includeModel: true })
  assert.deepEqual(info.result.model, { contextWindow: 1000, efforts: [{ id: 'high' }] })
  assert.equal(lookups, 1)
})

test('session route reads a live selection or the saved modelSelection projection', { timeout: 5000 }, async t => {
  const live = { provider: 'fixture', model: 'parent', reasoningEffort: 'high', extra: 'private' }
  const shown = { provider: 'fixture', model: 'parent', reasoningEffort: 'high' }
  let observed = 0
  let disposed = 0
  const services = {
    sessionQuery: {
      async observeSession(id, options) {
        observed += 1
        assert.equal(id, 'cold')
        assert.equal(options.projectionMode, 'all')
        assert.ok(options.signal instanceof AbortSignal)
        return {
          source: 'prepared',
          projections: { values: { modelSelection: {
            lastUsed: { provider: 'old', model: 'previous' },
            next: { provider: 'fixture', model: 'parent', reasoningEffort: 'high' },
          } } },
          [Symbol.dispose]() { disposed += 1 },
        }
      },
    },
  }
  const request = await openBridge(t, services, new Map([
    ['live', { model: { current: () => live } }],
    ['none', { model: { current: () => undefined } }],
  ]))
  assert.deepEqual((await request('session/route', { sessionId: 'live' })).result, { current: shown })
  assert.deepEqual((await request('session/route', { sessionId: 'none' })).result, { current: null })
  assert.equal(observed, 0, 'a live Agent does not read the persisted projection')
  assert.deepEqual((await request('session/route', { sessionId: 'cold' })).result,
    { current: { provider: 'fixture', model: 'parent', reasoningEffort: 'high' } })
  assert.deepEqual([observed, disposed], [1, 1])

  services.sessionQuery.observeSession = async () => ({
    source: 'prepared',
    projections: { values: { modelSelection: {
      lastUsed: { provider: 'fixture', model: 'launch' }, next: null,
    } } },
    [Symbol.dispose]() {},
  })
  assert.deepEqual((await request('session/route', { sessionId: 'empty' })).result, { current: null })

  services.sessionQuery.observeSession = async () => ({
    source: 'prepared', projections: { values: {} }, [Symbol.dispose]() {},
  })
  assert.match((await request('session/route', { sessionId: 'old' })).error.message,
    /model selection projection/)

  delete services.sessionQuery
  assert.match((await request('session/route', { sessionId: 'cold' })).error.message,
    /no sessionQuery service/)
  assert.match((await request('session/route', { sessionId: '' })).error.message, /sessionId/)
})

test('long history pages cross the replay boundary and return fixed windows after append', { timeout: 5000 }, async t => {
  const anchor = 4031
  const initialEnd = 9054 // 5000+ replayed events and a short final page.
  let logEnd = initialEnd
  const events = Array.from({ length: 9201 }, (_, seq) => ({ seq, type: 'tool/result' }))
  let disposed = 0
  const agents = new Map([['s', { session: { id: 's' } }]])
  const request = await openBridge(t, { sessionQuery: {
    async observeSession(id, options) {
      assert.equal(id, 's')
      assert.equal(options.projectionMode, 'none')
      return { source: 'live', cursor: logEnd - 1, events, [Symbol.dispose]() { disposed += 1 } }
    },
  } }, agents)
  let pages = 0
  async function page(beforeSeq, limit, start, end) {
    const { error, result } = await request('session/older', { sessionId: 's', beforeSeq, limit })
    assert.equal(error, undefined)
    assert.deepEqual(result, { events: events.slice(start, end), hasMore: start > 0, cursor: start, logEnd })
    pages += 1
    return result
  }

  const anchored = await page(anchor, 100, 3931, anchor)
  logEnd = 9151
  await page(anchor + 100, 100, anchor, 4131)
  assert.deepEqual((await page(anchor, 100, 3931, anchor)).events, anchored.events)
  await page(anchored.cursor, 100, 3831, 3931)
  // Short first page and the page immediately above it are also adjacent.
  const first = await page(31, 100, 0, 31)
  await page(131, 100, 31, 131)
  assert.deepEqual(await page(31, 100, 0, 31), first)
  for (let start = 4131; start < 9031; start += 100) {
    await page(start + 100, 100, start, start + 100)
  }
  const tail = await page(initialEnd, 23, 9031, initialEnd)
  logEnd = 9201
  await page(tail.cursor, 100, 8931, 9031)
  assert.deepEqual((await page(initialEnd, 23, 9031, initialEnd)).events, tail.events)
  await page(Number.MAX_SAFE_INTEGER, 100, 9101, logEnd)
  assert.equal(disposed, pages)
})
