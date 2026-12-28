import assert from 'node:assert/strict'
import { once } from 'node:events'
import { mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { test, mock } from 'node:test'
import { apply } from '../src/bridge/dshrs-bridge.mjs'

function deferred() {
  let resolve
  let reject
  const promise = new Promise((done, fail) => {
    resolve = done
    reject = fail
  })
  return { promise, resolve, reject }
}

function fakeContext({ services = {}, agents = new Map() } = {}) {
  const listeners = new Map()
  const handles = []
  const ctx = {
    agents,
    get(name) {
      if (name === 'agents') return { get: id => agents.get(id) }
      return services[name]
    },
    on(event, listener) {
      const set = listeners.get(event) ?? new Set()
      set.add(listener)
      listeners.set(event, set)
      const dispose = () => set.delete(listener)
      handles.push(dispose)
      return dispose
    },
    effect(fn) {
      const dispose = fn()
      if (typeof dispose === 'function') handles.push(dispose)
    },
    emit(event, ...args) {
      for (const listener of [...(listeners.get(event) ?? [])]) listener(...args)
    },
    listenerCount(event) {
      return listeners.get(event)?.size ?? 0
    },
    disposeAll() {
      for (const dispose of handles.splice(0)) dispose()
    },
  }
  return ctx
}

async function openBridge(t, ctx) {
  const dir = await mkdtemp(join(tmpdir(), 'dsh-work-'))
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
  apply(ctx, { socket })
  ;[peer] = await connected
  peer.setTimeout(2500, () => peer.destroy())
  const lines = createInterface({ input: peer })[Symbol.asyncIterator]()
  const pending = []
  const take = async matches => {
    for (;;) {
      const index = pending.findIndex(matches)
      if (index >= 0) return pending.splice(index, 1)[0]
      const { value, done } = await lines.next()
      assert.equal(done, false, 'bridge socket closed before expected frame')
      const frame = JSON.parse(value)
      if (matches(frame)) return frame
      pending.push(frame)
    }
  }
  await take(frame => frame.method === 'bridge/ready')
  let lastId = 0
  const bridge = {
    pending,
    request(method, params) {
      const id = ++lastId
      peer.write(JSON.stringify({ id, method, params }) + '\n')
      return id
    },
    response(id) {
      return take(frame => frame.id === id)
    },
    async call(method, params) {
      return this.response(this.request(method, params))
    },
    notice(method) {
      return take(frame => frame.method === method)
    },
    async settle() {
      for (let round = 0; round < 4; round += 1) {
        await new Promise(resolve => setImmediate(resolve))
      }
    },
    async expectNoNotice(method) {
      await this.settle()
      const index = pending.findIndex(frame => frame.method === method)
      return index >= 0 ? pending.splice(index, 1)[0] : undefined
    },
    drain() {
      pending.length = 0
    },
    close() {
      peer.destroy()
    },
  }
  return bridge
}

function useFakeTimers(t) {
  mock.timers.enable({ apis: ['setTimeout'] })
  t.after(() => mock.timers.reset())
}

// The bridge itself listens once, to name each child's model (`subagent/model`).
const OWN_LISTENERS = 1

test('work watch scopes one session and reports absent capabilities', { timeout: 5000 }, async t => {
  const ctx = fakeContext()
  const bridge = await openBridge(t, ctx)
  useFakeTimers(t)
  const watch = await bridge.call('work/watch', { sessionId: 's1', active: true })
  assert.deepEqual(watch.result, {
    sessionId: 's1',
    revision: 0,
    available: false,
    capabilities: {
      jobs: false, subagents: false, workflows: false,
      interrupt: false, jobStop: false, message: false, conversations: false, facts: false, selectModel: false, schedules: false,
    },
    counts: { workflows: 0, subagents: 0, jobs: 0, schedules: 0 },
  })
  const snapshot = await bridge.call('work/snapshot', { sessionId: 's1' })
  assert.equal(typeof snapshot.result.now, 'number')
  assert.deepEqual(snapshot.result.workflows, [])
  assert.deepEqual(snapshot.result.subagents, [])
  assert.deepEqual(snapshot.result.jobs, [])
  assert.equal((await bridge.call('work/snapshot', { sessionId: 's1', since: 0 })).result.unchanged, true)
  assert.match((await bridge.call('work/stop-job', { sessionId: 's1', jobId: 'j' })).result.message, /Jobs are not installed/)
  assert.match((await bridge.call('work/interrupt', { sessionId: 's1', runId: 'r' })).result.message, /no longer active/)
  assert.match((await bridge.call('work/detail', { sessionId: 's1', kind: 'nope', id: 'x' })).error.message, /kind/)
  for (const [method, params] of [
    ['work/snapshot', { sessionId: 's2' }],
    ['work/detail', { sessionId: 's2', kind: 'job', id: 'j' }],
    ['work/job-output', { sessionId: 's2', jobId: 'j', active: false }],
    ['work/interrupt', { sessionId: 's2', runId: 'r' }],
    ['work/stop-job', { sessionId: 's2', jobId: 'j' }],
  ]) {
    assert.match((await bridge.call(method, params)).error?.message ?? '', /watched/)
  }

  const listeners = ctx.listenerCount('subagent/start')
  assert.equal(listeners, OWN_LISTENERS + 1)
  const replaced = await bridge.call('work/watch', { sessionId: 's2', active: false })
  assert.equal(replaced.result.sessionId, 's2')
  // The outgoing session keeps folding while inactive, so its subscriptions
  // stay alive alongside the new current tracker's.
  assert.equal(ctx.listenerCount('subagent/start'), listeners + 1)
  assert.match((await bridge.call('work/snapshot', { sessionId: 's1' })).error.message, /watched/)
  assert.deepEqual((await bridge.call('work/snapshot', { sessionId: 's2' })).result.subagents, [])
  ctx.disposeAll()
  assert.equal(ctx.listenerCount('subagent/start'), 0)
})

test('subagent epochs stay keyed by runId and only resolved local agents get activity', { timeout: 5000 }, async t => {
  const childCtx = fakeContext()
  const events = new Map([
    [2, { type: 'tool/call', seq: 2, data: { callId: 'inherited', name: 'read', arguments: '{"path":"old"}' } }],
    [3, { type: 'turn/start', seq: 3, data: { turn: 1 } }],
    [4, { type: 'tool/call', seq: 4, data: { callId: 'current', name: 'read', arguments: '{"path":"src/app.rs"}' } }],
  ])
  const childSession = {
    id: 'child',
    seq: 5,
    inheritedEventCount: 2,
    eventAt: seq => events.get(seq),
  }
  const child = { session: childSession, ctx: childCtx, status: 'running', options: {} }
  const root = { id: 's' }
  const agents = new Map([['s', { session: root }], ['child', child]])
  const interrupted = []
  const toolArgs = []
  const services = {
    subagents: {
      async listDescendants(id, signal) {
        assert.equal(id, 's')
        assert.ok(signal instanceof AbortSignal)
        return [
          { kind: 'child', id: 'child', depth: 1, mode: 'continuable', label: 'Architect', activity: 'running', hasChildren: true },
          { kind: 'child', id: 'exec', depth: 1, mode: 'external', label: 'Remote', activity: 'running', hasChildren: true },
          { kind: 'child', id: 'missing', depth: 1, mode: 'one-shot', label: 'Cold', activity: 'inactive', hasChildren: false },
          { kind: 'child', id: 'grand', depth: 2, mode: 'continuable' },
          { kind: 'diagnostic', id: 'diag', depth: 1, reason: 'unavailable' },
        ]
      },
      interrupt(id, authority) {
        interrupted.push([id, authority])
      },
    },
    tools: {
      get(name, scope) {
        assert.equal(scope, child)
        const views = {
          read: { card: 'generic', kind: 'read', title: 'src/app.rs' },
          grep: { card: 'generic', kind: 'search', title: 'needle' },
          bash: { card: 'terminal', title: 'cargo test' },
          write: { card: 'diff', title: 'edit app' },
        }
        const view = views[name]
        if (view === undefined) return undefined
        return {
          presentCall(args) {
            toolArgs.push([name, args])
            return view
          },
        }
      },
    },
  }
  const ctx = fakeContext({ services, agents })
  const bridge = await openBridge(t, ctx)
  useFakeTimers(t)
  await bridge.call('work/watch', { sessionId: 's', active: true })
  ctx.emit('subagent/start', { runId: 'run-1', provider: 'spawn', parentSessionId: 's', id: 'child', local: true })
  ctx.emit('subagent/start', { runId: 'run-ext', provider: 'remote', parentSessionId: 's', id: 'exec', local: false })
  ctx.emit('subagent/start', { runId: 'run-missing', provider: 'spawn', parentSessionId: 's', id: 'missing', local: true })
  ctx.emit('subagent/start', { runId: 'foreign', provider: 'spawn', parentSessionId: 'other', id: 'child', local: true })
  ctx.emit('subagent/start', { runId: 'run-2', provider: 'spawn', parentSessionId: 's', id: 'child', local: true })
  await bridge.settle()
  mock.timers.tick(100)
  const snapshot = (await bridge.call('work/snapshot', { sessionId: 's' })).result
  const rows = new Map(snapshot.subagents.map(row => [row.runId, row]))
  assert.deepEqual([...rows.keys()], ['run-1', 'run-ext', 'run-missing', 'run-2'])
  assert.equal(rows.get('run-1').id, 'child')
  assert.equal(rows.get('run-1').label, 'Architect')
  assert.equal(rows.get('run-1').mode, 'continuable')
  assert.equal(rows.get('run-1').residency, 'resident')
  assert.equal(rows.get('run-1').hasChildren, true)
  assert.equal(rows.get('run-1').interruptible, true)
  assert.equal(rows.get('run-1').busy, true)
  assert.deepEqual(rows.get('run-1').activity, { word: 'reading', title: 'src/app.rs' })
  assert.equal(rows.get('run-2').activity.word, 'reading')
  assert.deepEqual(toolArgs.map(([name]) => name), ['read', 'read'])
  assert.deepEqual(toolArgs[0][1], { path: 'src/app.rs' })
  assert.equal(rows.get('run-ext').local, false)
  assert.equal(rows.get('run-ext').mode, 'external')
  assert.equal(rows.get('run-ext').interruptible, true)
  // Harness says nothing of what it does, so its open run counts as work.
  assert.equal(rows.get('run-ext').busy, true)
  assert.equal(rows.get('run-ext').activity, undefined)
  assert.equal('residency' in rows.get('run-ext'), false)
  assert.equal('hasChildren' in rows.get('run-ext'), false)
  assert.equal(rows.get('run-missing').local, true)
  assert.equal(rows.get('run-missing').busy, false)
  assert.equal(rows.get('run-missing').activity, undefined)
  assert.equal(rows.get('run-missing').residency, 'stored')
  assert.equal(rows.get('run-missing').hasChildren, false)
  assert.equal(snapshot.counts.subagents, 4)

  // A foreign parent's end cannot delete a watched epoch.
  ctx.emit('subagent/end', {
    runId: 'run-1', provider: 'spawn', parentSessionId: 'other', id: 'child', local: true,
    stopReason: 'completed',
  })
  assert.equal(
    (await bridge.call('work/snapshot', { sessionId: 's' })).result.subagents.some(row => row.runId === 'run-1'),
    true,
  )

  assert.deepEqual((await bridge.call('work/interrupt', { sessionId: 's', runId: 'run-ext' })).result, {
    sessionId: 's', runId: 'run-ext', status: 'requested', message: 'Stopping · the main agent will be told.',
  })
  assert.deepEqual(interrupted, [['exec', { kind: 'user' }]])
  assert.equal((await bridge.call('work/interrupt', { sessionId: 's', runId: 'run-missing' })).result.status, 'unsupported')

  ctx.emit('session/event', childSession, { type: 'tool/result', seq: 5, data: { message: { toolCallId: 'current' } } })
  childCtx.emit('agent/assistant-stream', {
    agent: child,
    frame: { type: 'chunk', attemptId: 'a', revision: 1, index: 0, time: 0, chunk: { type: 'text-delta', text: 'hello' } },
  })
  const live = (await bridge.call('work/snapshot', { sessionId: 's' })).result
  const liveRow = live.subagents.find(row => row.runId === 'run-2')
  assert.deepEqual(liveRow.activity, { word: 'responding' })
  assert.equal(liveRow.busy, true)
  assert.equal(liveRow.outputTail, undefined)

  for (const [callId, name, expected] of [
    ['terminal', 'bash', { word: 'running', title: 'cargo test' }],
    ['search', 'grep', { word: 'searching', title: 'needle' }],
    ['diff', 'write', { word: 'editing', title: 'edit app' }],
    ['unknown', 'mystery', { word: 'working' }],
  ]) {
    ctx.emit('session/event', childSession, {
      type: 'tool/call', seq: 6, data: { callId, name, arguments: '{"path":"x"}' },
    })
    const row = (await bridge.call('work/snapshot', { sessionId: 's' })).result.subagents
      .find(candidate => candidate.runId === 'run-2')
    assert.deepEqual(row.activity, expected)
    ctx.emit('session/event', childSession, { type: 'tool/result', seq: 7, data: { message: { toolCallId: callId } } })
  }
  ctx.emit('session/event', childSession, {
    type: 'tool/call', seq: 8, data: { callId: 'mixed-a', name: 'read', arguments: '{}' },
  })
  ctx.emit('session/event', childSession, {
    type: 'tool/call', seq: 9, data: { callId: 'mixed-b', name: 'bash', arguments: '{}' },
  })
  const mixed = (await bridge.call('work/snapshot', { sessionId: 's' })).result.subagents
    .find(candidate => candidate.runId === 'run-2')
  assert.deepEqual(mixed.activity, { word: 'working' })
  ctx.emit('session/event', childSession, { type: 'tool/result', seq: 10, data: { message: { toolCallId: 'mixed-a' } } })
  ctx.emit('session/event', childSession, { type: 'tool/result', seq: 11, data: { message: { toolCallId: 'mixed-b' } } })

  ctx.emit('subagent/end', { runId: 'run-1' })
  const ended = (await bridge.call('work/snapshot', { sessionId: 's' })).result
  assert.deepEqual(ended.subagents.map(row => row.runId), ['run-ext', 'run-missing', 'run-2'])
  assert.equal(ended.counts.subagents, 3)
  assert.equal((await bridge.call('work/interrupt', { sessionId: 's', runId: 'run-1' })).result.status, 'unsupported')
})

test('detail is the expensive read and output tail is bounded and cleared', { timeout: 5000 }, async t => {
  const childCtx = fakeContext()
  const childSession = {
    id: 'child',
    seq: 2,
    inheritedEventCount: 0,
    requestHeader: () => ({ config: { provider: 'deepseek', model: 'v4', reasoningEffort: 'high' } }),
    eventAt: seq => seq === 0 ? { type: 'turn/start', seq: 0, data: { turn: 1 } } : undefined,
  }
  const child = { session: childSession, ctx: childCtx, status: 'running', options: { provider: 'created', model: 'fallback' } }
  const agents = new Map([['s', { session: { id: 's' } }], ['child', child]])
  let projectionReads = 0
  let headerReads = 0
  const services = {
    subagents: {
      async listDescendants() {
        return [{ kind: 'child', id: 'child', depth: 1, mode: 'continuable', label: 'Writer', activity: 'running', hasChildren: false }]
      },
    },
    sessionProjections: {
      getProjections(session, keys) {
        assert.equal(session, childSession)
        assert.deepEqual(keys, ['subagentTiming', 'tokenUsage'])
        projectionReads += 1
        return {
          values: {
            subagentTiming: { settledMs: 500, active: { since: 700, through: 900 } },
            tokenUsage: { uncachedInputTokens: 10, outputTokens: 20, cacheReadTokens: 3, cacheWriteTokens: 4 },
          },
        }
      },
    },
  }
  childSession.requestHeader = () => {
    headerReads += 1
    return { config: { provider: 'deepseek', model: 'v4', reasoningEffort: 'high' } }
  }
  const ctx = fakeContext({ services, agents })
  const bridge = await openBridge(t, ctx)
  useFakeTimers(t)
  await bridge.call('work/watch', { sessionId: 's', active: true })
  ctx.emit('subagent/start', { runId: 'run-1', provider: 'spawn', parentSessionId: 's', id: 'child', local: true })
  await bridge.settle()
  const detail = (await bridge.call('work/detail', { sessionId: 's', kind: 'subagent', id: 'run-1' })).result
  assert.equal(detail.found, true)
  assert.equal(detail.item.id, 'child')
  assert.equal(detail.item.runId, 'run-1')
  assert.deepEqual(detail.item.route, { provider: 'deepseek', model: 'v4', reasoningEffort: 'high' })
  assert.deepEqual(detail.item.timing, { settledMs: 500, active: { since: 700, through: 900 } })
  assert.equal(detail.item.tokens, 37)
  assert.equal(detail.item.agentStatus, 'running')
  assert.equal(detail.item.busy, true)
  assert.equal(projectionReads, 1)
  // Once to announce the child's model, once for the detail.
  assert.equal(headerReads, 2)

  // Snapshot stays cheap: no route/projection/transcript reads.
  const before = [projectionReads, headerReads]
  await bridge.call('work/snapshot', { sessionId: 's' })
  assert.deepEqual([projectionReads, headerReads], before)

  const astral = '😀'
  const text = astral.repeat(200) + 'abc'
  childCtx.emit('agent/assistant-stream', {
    agent: child,
    frame: { type: 'start', attemptId: 'att', revision: 1, turn: 1, step: 1 },
  })
  childCtx.emit('agent/assistant-stream', {
    agent: child,
    frame: { type: 'chunk', attemptId: 'att', revision: 1, index: 0, time: 1, chunk: { type: 'text-delta', text } },
  })
  const tail = (await bridge.call('work/detail', { sessionId: 's', kind: 'subagent', id: 'run-1' })).result.item.outputTail
  assert.ok(tail.length <= 256)
  assert.ok(!(tail.charCodeAt(0) >= 0xdc00 && tail.charCodeAt(0) <= 0xdfff))
  assert.ok(tail.endsWith('abc'))
  childCtx.emit('agent/assistant-stream', {
    agent: child,
    frame: { type: 'end', attemptId: 'att', revision: 1, index: 1, outcome: { kind: 'abandoned' } },
  })
  const cleared = (await bridge.call('work/detail', { sessionId: 's', kind: 'subagent', id: 'run-1' })).result.item
  assert.equal(cleared.outputTail, undefined)

  childSession.inheritedEventCount = 3
  const forked = (await bridge.call('work/detail', { sessionId: 's', kind: 'subagent', id: 'run-1' })).result.item
  assert.equal(forked.tokens, undefined)
  assert.deepEqual(forked.timing, { settledMs: 500, active: { since: 700, through: 900 } })
  childSession.requestHeader = () => undefined
  const fallback = (await bridge.call('work/detail', { sessionId: 's', kind: 'subagent', id: 'run-1' })).result.item
  assert.deepEqual(fallback.route, { provider: 'created', model: 'fallback' })

  // A capture from the child's own session clears pending calls and the tail
  // at turn/end; agent/disposed clears it again and stops the observer.
  childCtx.emit('agent/assistant-stream', {
    agent: child,
    frame: { type: 'start', attemptId: 'att-2', revision: 2, turn: 1, step: 1 },
  })
  childCtx.emit('agent/assistant-stream', {
    agent: child,
    frame: { type: 'chunk', attemptId: 'att-2', revision: 2, index: 0, time: 2, chunk: { type: 'text-delta', text: 'turn tail' } },
  })
  childCtx.emit('agent/status', { agent: child, status: 'idle' })
  ctx.emit('session/event', childSession, { type: 'tool/call', seq: 4, data: { callId: 'c', name: 'read', arguments: '{}' } })
  ctx.emit('session/event', childSession, { type: 'turn/end', seq: 5, data: { turn: 1 } })
  const afterTurn = (await bridge.call('work/snapshot', { sessionId: 's' })).result.subagents[0]
  assert.deepEqual(afterTurn.activity, { word: 'waiting' })
  assert.equal(afterTurn.busy, false)
  assert.equal((await bridge.call('work/detail', { sessionId: 's', kind: 'subagent', id: 'run-1' })).result.item.outputTail, undefined)

  childCtx.emit('agent/assistant-stream', {
    agent: child,
    frame: { type: 'start', attemptId: 'att-3', revision: 3, turn: 2, step: 1 },
  })
  childCtx.emit('agent/assistant-stream', {
    agent: child,
    frame: { type: 'chunk', attemptId: 'att-3', revision: 3, index: 0, time: 3, chunk: { type: 'text-delta', text: 'disposed tail' } },
  })
  assert.equal((await bridge.call('work/detail', { sessionId: 's', kind: 'subagent', id: 'run-1' })).result.item.outputTail, 'disposed tail')
  childCtx.emit('agent/disposed', { agent: child })
  const disposed = (await bridge.call('work/snapshot', { sessionId: 's' })).result.subagents[0]
  assert.equal(disposed.activity, undefined)
  assert.equal(disposed.busy, false)
  assert.equal((await bridge.call('work/detail', { sessionId: 's', kind: 'subagent', id: 'run-1' })).result.item.outputTail, undefined)
})

test('workflow ownership is durable, member childId joins once, and claims release only on agent-end', { timeout: 5000 }, async t => {
  const root = { id: 's' }
  const agents = new Map([['s', { session: root }]])
  const workflowJob = {
    id: 'workflow-job', kind: 'workflow', label: 'audit', status: 'running',
    startedAt: 110, owner: 's', output: { total: 0 },
  }
  const services = {
    workflowEngine: {},
    subagents: {
      async listDescendants() {
        return [{ kind: 'child', id: 'child-1', depth: 1, mode: 'external', label: 'Member', activity: 'running' }]
      },
    },
    jobs: {
      list: () => [workflowJob],
      get: () => workflowJob,
      kill: () => 'requested',
      readAt: () => ({ chunks: [], next: 0, lossy: false }),
      events: { subscribe: () => () => {} },
    },
  }
  const ctx = fakeContext({ services, agents })
  const bridge = await openBridge(t, ctx)
  useFakeTimers(t)
  const watched = await bridge.call('work/watch', { sessionId: 's', active: true })
  assert.deepEqual(watched.result.capabilities, {
    jobs: true, subagents: true, workflows: true,
    interrupt: true, jobStop: true, message: false, conversations: false, facts: false, selectModel: false, schedules: false,
  })
  assert.equal(ctx.listenerCount('workflow/start'), 0)
  assert.equal(ctx.listenerCount('workflow/agent-end'), 0)
  ctx.emit('workflow/start', { id: 'w1', meta: { description: 'unowned' } })
  ctx.emit('workflow/phase', { id: 'w1', meta: { description: 'unowned' } }, 'ignored')
  // A replacement Session instance with the same id is not this watch's session.
  ctx.emit('session/event', { id: 's' }, { time: 1, type: 'tool-workflow/run-start', data: { runId: 'w1', name: 'ignored' } })
  let snapshot = (await bridge.call('work/snapshot', { sessionId: 's' })).result
  assert.deepEqual(snapshot.workflows, [])

  ctx.emit('session/event', root, { time: 100, type: 'tool-workflow/run-start', data: { runId: 'w1', name: 'audit' } })
  ctx.emit('workflow/agent-start', { id: 'w1', meta: { description: 'audit all' } }, { seq: 1, label: 'reviewer', childId: 'child-1' })
  ctx.emit('session/event', root, {
    time: 101,
    type: 'tool-workflow/agent-start',
    data: { runId: 'w1', seq: 1, label: 'reviewer', phase: 'scan', childId: 'child-1' },
  })
  ctx.emit('workflow/phase', { id: 'w1', meta: { description: 'audit all' } }, 'Verification')
  ctx.emit('workflow/log', { id: 'w1', meta: { description: 'audit all' } }, 'scanning')
  ctx.emit('subagent/start', { runId: 'r1', provider: 'spawn', parentSessionId: 's', id: 'child-1', local: false })
  ctx.emit('subagent/start', { runId: 'r2', provider: 'spawn', parentSessionId: 's', id: 'child-1', local: false })
  await bridge.settle()
  mock.timers.tick(100)
  snapshot = (await bridge.call('work/snapshot', { sessionId: 's' })).result
  assert.deepEqual(snapshot.counts, { workflows: 1, subagents: 0, jobs: 1, schedules: 0 })
  assert.equal(snapshot.workflows.length, 1)
  // Harness did not register this job for the run, so it stays a job of its own.
  assert.deepEqual(snapshot.jobs.map(row => [row.id, row.kind]), [['workflow-job', 'workflow']])
  const [{ members: roster, ...audit }] = snapshot.workflows
  assert.deepEqual(audit, {
    id: 'w1', label: 'audit', startedAt: 100, state: 'running', stoppable: false,
    phase: 'Verification', log: 'scanning', membersStarted: 1, membersActive: 1,
    membersExecuting: 1, description: 'audit all',
  })
  assert.deepEqual(roster.map(member => [member.childId, member.subagent.runId]), [['child-1', 'r1']])
  assert.deepEqual(snapshot.subagents, [])

  const workflowDetail = (await bridge.call('work/detail', { sessionId: 's', kind: 'workflow', id: 'w1' })).result
  assert.equal(workflowDetail.found, true)
  assert.equal(workflowDetail.item.description, 'audit all')
  assert.equal(workflowDetail.item.members.length, 1)
  assert.deepEqual(workflowDetail.item.members[0], {
    seq: 1, label: 'reviewer', phase: 'scan', childId: 'child-1',
    subagent: workflowDetail.item.members[0].subagent,
  })
  assert.equal(workflowDetail.item.members[0].subagent.runId, 'r1')
  const membership = (await bridge.call('work/detail', { sessionId: 's', kind: 'subagent', id: 'r1' })).result.item.membership
  assert.deepEqual(membership, {
    workflowId: 'w1', workflowLabel: 'audit', phase: 'scan', memberLabel: 'reviewer', seq: 1,
  })

  ctx.emit('session/event', root, {
    time: 102, type: 'tool-workflow/agent-end', data: { runId: 'w1', seq: 1, outcome: 'completed' },
  })
  snapshot = (await bridge.call('work/snapshot', { sessionId: 's' })).result
  assert.deepEqual(snapshot.counts, { workflows: 1, subagents: 2, jobs: 1, schedules: 0 })
  assert.deepEqual(snapshot.subagents.map(row => row.runId), ['r1', 'r2'])
  assert.equal(snapshot.workflows[0].membersActive, 0)
  const settledMember = (await bridge.call('work/detail', { sessionId: 's', kind: 'workflow', id: 'w1' })).result.item.members[0]
  assert.equal(settledMember.outcome, 'completed')
  assert.equal(settledMember.subagent, undefined)
  // A settled participation does not own the durable child id, so its old
  // epoch no longer inherits workflow membership either.
  assert.equal(
    (await bridge.call('work/detail', { sessionId: 's', kind: 'subagent', id: 'r1' })).result.item.membership,
    undefined,
  )

  // The same durable child starts a new epoch outside the workflow. It is a
  // loose subagent, and neither the workflow detail nor its own detail may
  // pretend it is still the settled member's live epoch.
  ctx.emit('subagent/start', { runId: 'r3', provider: 'spawn', parentSessionId: 's', id: 'child-1', local: false })
  await bridge.settle()
  snapshot = (await bridge.call('work/snapshot', { sessionId: 's' })).result
  assert.deepEqual(snapshot.counts, { workflows: 1, subagents: 3, jobs: 1, schedules: 0 })
  assert.deepEqual(snapshot.subagents.map(row => row.runId), ['r1', 'r2', 'r3'])
  const outsideMember = (await bridge.call('work/detail', { sessionId: 's', kind: 'workflow', id: 'w1' })).result.item.members[0]
  assert.equal(outsideMember.subagent, undefined)
  assert.equal(
    (await bridge.call('work/detail', { sessionId: 's', kind: 'subagent', id: 'r3' })).result.item.membership,
    undefined,
  )

  ctx.emit('workflow/end', { id: 'w1', meta: { description: 'audit all' } }, { stopReason: 'completed', agentsStarted: 2 })
  snapshot = (await bridge.call('work/snapshot', { sessionId: 's' })).result
  assert.equal(snapshot.workflows[0].state, 'completed')
  assert.equal(snapshot.workflows[0].agentsStarted, 2)
  ctx.emit('session/event', root, {
    time: 103, type: 'tool-workflow/run-end', data: { runId: 'w1', stopReason: 'completed' },
  })
  snapshot = (await bridge.call('work/snapshot', { sessionId: 's' })).result
  assert.deepEqual(snapshot.workflows, [])
  assert.deepEqual(snapshot.counts, { workflows: 0, subagents: 3, jobs: 1, schedules: 0 })
  assert.deepEqual(snapshot.endedWorkflows.map(run => [run.id, run.state, run.endedAt, run.members[0].outcome]),
    [['w1', 'completed', 103, 'completed']])
  assert.equal((await bridge.call('work/detail', { sessionId: 's', kind: 'workflow', id: 'w1' })).result.item.state, 'completed')
})

test('a background workflow is listed once and cancelled through its own job', { timeout: 5000 }, async t => {
  const root = { id: 's' }
  let registered
  const views = [], kills = []
  const jobs = {
    list: () => views, get: id => views.find(view => view.id === id), readAt: () => undefined,
    kill: (...call) => { kills.push(call); return 'requested' },
    events: { subscribe: (_, listener) => { registered = listener; return () => {} } },
  }
  const ctx = fakeContext({ services: { workflowEngine: {}, jobs }, agents: new Map([['s', { session: root }]]) })
  const bridge = await openBridge(t, ctx)
  await bridge.call('work/watch', { sessionId: 's', active: true })
  const start = runId => ctx.emit('session/event', root, { time: 1, type: 'tool-workflow/run-start', data: { runId, name: 'audit' } })
  const register = (id, kind) => {
    views.push({ id, kind, label: 'audit', status: 'running', startedAt: 1, owner: 's', output: { total: 0 } })
    registered({ type: 'registered', job: views.at(-1) })
  }
  // One the main agent waits for has no job; a later one must not lend it its own.
  start('waited')
  await bridge.settle()
  start('background')
  register('workflow-1', 'workflow')
  register('bash-1', 'bash')
  const snapshot = (await bridge.call('work/snapshot', { sessionId: 's' })).result
  assert.deepEqual(snapshot.workflows.map(run => [run.id, run.stoppable]), [['waited', false], ['background', true]])
  assert.deepEqual(snapshot.jobs.map(job => job.id), ['bash-1'])
  assert.deepEqual(snapshot.counts, { workflows: 2, subagents: 0, jobs: 1, schedules: 0 })
  const stop = async runId => (await bridge.call('work/stop-workflow', { sessionId: 's', runId })).result
  assert.equal((await stop('waited')).status, 'unsupported')
  assert.deepEqual(await stop('background'), { sessionId: 's', runId: 'background', status: 'requested', message: 'Stop requested.' })
  assert.deepEqual(kills, [['workflow-1', 's', 'cancelled by the user']])
  assert.match((await stop('gone')).message, /already finished/)
})

test('a message goes only to this session\'s continuable subagents, and a refusal says why', { timeout: 5000 }, async t => {
  const sent = []
  let refusal
  const ctx = fakeContext({
    agents: new Map([['s', { session: { id: 's' } }]]),
    services: { subagents: {
      listDescendants: async () => [
        { kind: 'child', id: 'child', depth: 1, mode: 'continuable' },
        { kind: 'child', id: 'ext', depth: 1, mode: 'external' },
        { kind: 'child', id: 'once', depth: 1, mode: 'one-shot' },
      ],
      async prompt({ requestId, ...request }, signal) {
        assert.ok(requestId !== '' && signal instanceof AbortSignal)
        if (refusal !== undefined) throw refusal
        sent.push(request)
        return { messageId: 'm1' }
      },
    } },
  })
  const bridge = await openBridge(t, ctx)
  assert.equal((await bridge.call('work/watch', { sessionId: 's', active: true })).result.capabilities.message, true)
  const send = async (childId, delivery = 'steer') => {
    const { result, error } = await bridge.call('work/message', { sessionId: 's', childId, text: 'and the tests?', delivery })
    return error?.message ?? [result.status, result.message, result.messageId]
  }
  assert.deepEqual(await send('child'), ['requested', 'Sent.', 'm1'])
  assert.deepEqual(sent, [{ childSessionId: 'child', delivery: 'steer', content: [{ type: 'text', text: 'and the tests?' }] }])
  for (const [childId, reason] of [['ext', /outside Harness/], ['once', /one task/], ['stranger', /does not belong/]]) {
    const [status, message] = await send(childId)
    assert.equal(status, 'unsupported')
    assert.match(message, reason)
  }
  assert.match(await send('child', 'later'), /delivery must be/)
  refusal = Object.assign(new Error('x'), { code: 'subagent/delivery-unavailable' })
  assert.match((await send('child'))[1], /Try again when one has finished/)
  assert.equal(sent.length, 1)
})

test('a subagent\'s facts come from its agent, or from its log once it is unloaded', { timeout: 5000 }, async t => {
  const tokenUsage = { uncachedInputTokens: 1, cacheReadTokens: 2, cacheWriteTokens: 0, outputTokens: 3 }
  let inheritedEventCount = 0
  const values = {
    tokenUsage, modelSelection: { lastUsed: { provider: 'p', model: 'old' }, next: { provider: 'p', model: 'new', reasoningEffort: 'high' } },
    contextPressure: { projectedTokens: 50, contextWindow: 100 }, workingDirectory: '/w', permissions: { currentValue: 'custom' },
  }
  const child = { session: { id: 'child', seq: 0 }, model: { current: () => ({ provider: 'p', model: 'old' }) }, status: 'running', ctx: fakeContext() }
  const agents = new Map([['s', { session: { id: 's' } }], ['child', child]])
  let disposed = 0
  let lookups = 0
  const ctx = fakeContext({ agents, services: {
    llm: { resolveModelInfo: async () => { lookups += 1; return { context: { contextWindow: 200 }, reasoning: { efforts: [{ id: 'high' }] } } } },
    sessionProjections: { getProjections: session => ({ values: session.id === 'child' ? values : {} }) },
    sessionQuery: { observeSession: async (id, { projectionMode }) => {
      assert.deepEqual([id, projectionMode], ['child', 'all'])
      return { inheritedEventCount, projections: { values }, [Symbol.dispose]: () => { disposed += 1 } }
    } },
    subagents: { listDescendants: async () => [
      { kind: 'child', id: 'child', depth: 1, mode: 'continuable' }, { kind: 'child', id: 'ext', depth: 1, mode: 'external' },
    ] },
  } })
  const bridge = await openBridge(t, ctx)
  assert.equal((await bridge.call('work/watch', { sessionId: 's', active: true })).result.capabilities.facts, true)
  const read = async (childId, includeModel = true) => {
    const { result, error } = await bridge.call('work/facts', { sessionId: 's', childId, includeModel })
    return error?.message ?? result
  }
  const live = await read('child')
  assert.equal(live.current.model, 'old')
  assert.deepEqual([live.contextPressure.contextWindow, live.model.contextWindow, live.workingDirectory], [100, 200, '/w'])
  assert.equal((await read('child', false)).model, undefined)
  assert.equal(lookups, 1, 'a read after a step asks no provider')
  assert.deepEqual(live.tokenUsage, tokenUsage)
  child.session.inheritedEventCount = 4
  assert.equal((await read('child')).tokenUsage, undefined, 'its parent used some of it')
  agents.delete('child')
  const stored = await read('child')
  assert.deepEqual(stored.tokenUsage, tokenUsage)
  assert.equal(stored.current.model, 'new', 'the choice, not what ran last')
  assert.deepEqual(stored.contextPressure, { projectedTokens: 50 }, 'the window is the old model\'s')
  assert.deepEqual([live.requestWindow, stored.requestWindow], [100, 100], 'which its context may still fill')
  assert.equal(disposed, 1)
  inheritedEventCount = 4
  const forked = await read('child')
  assert.equal(forked.tokenUsage, undefined)
  assert.equal(forked.contextPressure.projectedTokens, 50, 'its context holds the copy too')
  assert.match(await read('stranger'), /does not belong/)
  assert.match(await read('ext'), /outside Harness/)
})

test('a model is chosen only for this session\'s continuable subagents', { timeout: 5000 }, async t => {
  const chosen = []
  let refusal
  const ctx = fakeContext({ agents: new Map([['s', { session: { id: 's' } }]]), services: { subagents: {
    listDescendants: async () => [
      { kind: 'child', id: 'child', depth: 1, mode: 'continuable' }, { kind: 'child', id: 'once', depth: 1, mode: 'one-shot' },
    ],
    async selectModelByUser(request, signal) {
      assert.ok(signal instanceof AbortSignal)
      if (refusal !== undefined) throw refusal
      chosen.push(request)
    },
  } } })
  const bridge = await openBridge(t, ctx)
  await bridge.call('work/watch', { sessionId: 's', active: true })
  const choose = async (childId, more = {}) => {
    const { result } = await bridge.call('work/select-model', { sessionId: 's', childId, provider: 'p', model: 'm', ...more })
    return [result.status, result.message]
  }
  assert.equal((await choose('child', { reasoningEffort: 'high' }))[0], 'requested')
  assert.equal((await choose('child'))[0], 'requested')
  assert.deepEqual(chosen, [
    { childSessionId: 'child', provider: 'p', model: 'm', reasoningEffort: 'high' }, { childSessionId: 'child', provider: 'p', model: 'm' },
  ])
  assert.match((await choose('once')).join(), /^unsupported,.*one task/)
  assert.match((await choose('stranger')).join(), /^unsupported,.*does not belong/)
  refusal = new Error('no such model')
  assert.deepEqual(await choose('child'), ['failed', 'no such model'])
})

test('a finished subagent keeps its outcome, task and reply until it runs again', { timeout: 5000 }, async t => {
  const log = [
    { type: 'user/message', seq: 0, data: { source: { kind: 'context' }, content: 'injected' } },
    { type: 'user/message', seq: 1, data: { source: { kind: 'agent-message' }, content: 'Find every caller' } },
  ]
  const child = { session: { id: 'child', seq: 2, inheritedEventCount: 0, eventAt: seq => log[seq] }, status: 'running', ctx: fakeContext() }
  const ctx = fakeContext({
    agents: new Map([['s', { session: { id: 's' } }], ['child', child]]),
    services: { subagents: {
      listDescendants: async () => [{ kind: 'child', id: 'child', parentId: 's', depth: 1, mode: 'continuable', label: 'scout', activity: 'inactive' }],
      capacityOf: () => ({ running: 1, limit: 8 }),
    } },
  })
  const bridge = await openBridge(t, ctx)
  await bridge.call('work/watch', { sessionId: 's', active: true })
  const info = { runId: 'r1', provider: 'spawn', parentSessionId: 's', id: 'child', local: true }
  const snapshot = async () => {
    await bridge.settle()
    return (await bridge.call('work/snapshot', { sessionId: 's' })).result
  }
  ctx.emit('subagent/start', info)
  ctx.emit('session/event', child.session, log[1])
  assert.deepEqual((await snapshot()).slots, { running: 1, limit: 8 })
  assert.equal((await bridge.call('work/detail', { sessionId: 's', kind: 'subagent', id: 'r1' })).result.item.task, 'Find every caller')
  ctx.emit('subagent/end', { ...info, stopReason: 'aborted', lastAssistantMessage: [{ type: 'text', text: 'Halfway.' }] })
  const [{ startedAt, endedAt, ...ended }] = (await snapshot()).others
  assert.ok(startedAt <= endedAt)
  assert.deepEqual(ended, {
    id: 'child', label: 'scout', parentId: 's', mode: 'continuable', depth: 1, running: false,
    runId: 'r1', outcome: 'stopped', task: 'Find every caller', result: 'Halfway.',
  })
  ctx.emit('subagent/start', { ...info, runId: 'r2' })
  ctx.emit('subagent/end', { ...info, runId: 'r2', stopReason: 'max-tokens' })
  const [again] = (await snapshot()).others
  assert.deepEqual([again.outcome, again.task], ['failed', 'Find every caller'])
})

test('a subagent started by another subagent keeps its outcome too', { timeout: 5000 }, async t => {
  const ctx = fakeContext({
    agents: new Map([['s', { session: { id: 's' } }]]),
    services: { subagents: {
      listDescendants: async () => [
        { kind: 'child', id: 'child', parentId: 's', depth: 1, mode: 'continuable', label: 'scout', activity: 'running' },
        { kind: 'child', id: 'deep', parentId: 'child', depth: 2, mode: 'continuable', label: 'digger', activity: 'inactive' },
      ],
    } },
  })
  const bridge = await openBridge(t, ctx)
  await bridge.call('work/watch', { sessionId: 's', active: true })
  ctx.emit('subagent/start', { runId: 'r1', provider: 'spawn', parentSessionId: 's', id: 'child', local: true })
  const nested = { runId: 'r2', provider: 'spawn', parentSessionId: 'child', id: 'deep', local: true }
  const stranger = { runId: 'r3', provider: 'spawn', parentSessionId: 'elsewhere', id: 'other', local: true }
  for (const info of [nested, stranger]) ctx.emit('subagent/start', info)
  const task = { type: 'user/message', seq: 0, data: { source: { kind: 'agent-message' }, content: 'Dig here' } }
  ctx.emit('session/event', { id: 'deep', seq: 1, inheritedEventCount: 0, eventAt: () => task }, task)
  const said = [{ type: 'text', text: 'Found it.' }]
  for (const info of [nested, stranger]) ctx.emit('subagent/end', { ...info, stopReason: 'completed', lastAssistantMessage: said })
  await bridge.settle()
  const { others, subagents } = (await bridge.call('work/snapshot', { sessionId: 's' })).result
  assert.deepEqual(subagents.map(item => item.id), ['child'], 'the nested one is not a run of this session')
  const [deep, ...rest] = others.filter(other => other.id !== 'child')
  assert.deepEqual(rest, [])
  assert.deepEqual([deep.id, deep.outcome, deep.task, deep.result], ['deep', 'completed', 'Dig here', 'Found it.'])
})

test('a nested subagent runs until its run ends, not while it is loaded', { timeout: 5000 }, async t => {
  // Harness lists a session as running for as long as it is in memory.
  const child = { session: { id: 'child', seq: 0 }, status: 'running', ctx: fakeContext() }
  const deep = { session: { id: 'deep', seq: 0 }, status: 'running', ctx: fakeContext() }
  const entry = (id, parentId, depth) => ({ kind: 'child', id, parentId, depth, mode: 'continuable', label: id, activity })
  let activity = 'running'
  const ctx = fakeContext({
    agents: new Map([['s', { session: { id: 's' } }], ['child', child], ['deep', deep]]),
    services: { subagents: {
      listDescendants: async () => [entry('child', 's', 1), entry('deep', 'child', 2)],
      capacityOf: () => ({ running: 1, limit: 8 }),
    } },
  })
  const bridge = await openBridge(t, ctx)
  await bridge.call('work/watch', { sessionId: 's', active: true })
  ctx.emit('subagent/start', { runId: 'r1', provider: 'spawn', parentSessionId: 's', id: 'child', local: true })
  await bridge.settle()
  const nested = { runId: 'r2', provider: 'spawn', parentSessionId: 'child', id: 'deep', local: true }
  ctx.emit('subagent/start', nested)
  const read = async () => {
    await bridge.settle()
    const { others } = (await bridge.call('work/snapshot', { sessionId: 's' })).result
    return others.find(other => other.id === 'deep')
  }
  const state = async () => {
    const { running, busy } = await read()
    return [running, busy]
  }
  const word = async () => (await read()).activity?.word
  assert.deepEqual(await state(), [true, true])
  const listed = (await bridge.call('work/snapshot', { sessionId: 's' })).result
  assert.ok(Math.abs(listed.now - listed.others.find(other => other.id === 'deep').startedAt) < 5000)
  assert.equal(await word(), 'waiting', 'for the model')
  deep.ctx.emit('agent/assistant-stream', { agent: deep, frame: { type: 'start', attemptId: 'a' } })
  deep.ctx.emit('agent/assistant-stream', { agent: deep, frame: { type: 'chunk', attemptId: 'a', chunk: { type: 'reasoning-delta', text: 'hm' } } })
  assert.equal(await word(), 'thinking')
  deep.status = 'idle'
  assert.deepEqual(await state(), [true, undefined], 'its run is open: it waits')
  ctx.emit('subagent/end', { ...nested, stopReason: 'completed' })
  assert.deepEqual(await state(), [false, undefined], 'still loaded, but it has ended')
  activity = 'stored'
  ctx.emit('subagent/start', { ...nested, runId: 'r3' })
  assert.deepEqual(await state(), [true, undefined], 'its run is open, whatever the list says')
})

test('a workflow lists every finished agent once it is asked for', { timeout: 5000 }, async t => {
  const session = { id: 's' }
  const ctx = fakeContext({ agents: new Map([['s', { session }]]) })
  const bridge = await openBridge(t, ctx)
  await bridge.call('work/watch', { sessionId: 's', active: true })
  const emit = (type, data) => ctx.emit('session/event', session, { type, data: { runId: 'w', ...data } })
  emit('tool-workflow/run-start', { name: 'Audit' })
  for (let seq = 1; seq <= 60; seq += 1) {
    emit('tool-workflow/agent-start', { seq, label: `a${seq}`, childId: `c${seq}` })
    emit('tool-workflow/agent-end', { seq, outcome: 'completed' })
  }
  const listed = async params => (await bridge.call('work/snapshot', { sessionId: 's', ...params })).result.workflows[0].members.length
  assert.equal(await listed({}), 50)
  assert.equal(await listed({ wholeWorkflows: ['w'] }), 60)
  assert.match((await bridge.call('work/snapshot', { sessionId: 's', wholeWorkflows: 'w' })).error.message, /list of workflow ids/)
})

test('jobs are active-only, progress updates while active, and stop revalidates', { timeout: 5000 }, async t => {
  const root = { id: 's' }
  const agents = new Map([['s', { session: root }]])
  const views = [
    { id: 'j1', kind: 'bash', label: 'test', status: 'running', startedAt: 10, owner: 's', output: { total: 0 } },
    { id: 'j2', kind: 'bash', label: 'stop', status: 'stopping', startedAt: 20, owner: 's', output: { total: 0 } },
    { id: 'j3', kind: 'bash', label: 'done', status: 'completed', startedAt: 30, finishedAt: 35, exitCode: 1, owner: 's', output: { total: 0 } },
    { id: 'j4', kind: 'bash', label: 'shared', status: 'running', startedAt: 40, output: { total: 0 } },
  ]
  let killResult = 'requested'
  let killThrows = false
  const kills = []
  const getCalls = []
  const subscriptions = []
  const jobs = {
    list(caller) {
      return views.filter(view => view.owner === undefined || view.owner === caller)
    },
    get(id, caller) {
      getCalls.push([id, caller])
      const view = views.find(candidate => candidate.id === id)
      if (view === undefined) throw new Error('unknown job')
      return view
    },
    kill(id, caller, reason) {
      if (killThrows) throw new Error('producer refused the stop')
      kills.push([id, caller, reason])
      return killResult
    },
    readAt() {
      throw new Error('job output was not requested')
    },
    read() {
      throw new Error('the consuming read must never run')
    },
    wait() {
      throw new Error('wait must never run')
    },
    events: {
      subscribe(filter, listener) {
        subscriptions.push([filter, listener])
        return () => {}
      },
    },
  }
  const ctx = fakeContext({ services: { jobs }, agents })
  const bridge = await openBridge(t, ctx)
  useFakeTimers(t)
  await bridge.call('work/watch', { sessionId: 's', active: true })
  let snapshot = (await bridge.call('work/snapshot', { sessionId: 's' })).result
  assert.deepEqual(snapshot.jobs.map(row => row.id), ['j1', 'j2', 'j4'])
  assert.equal(snapshot.jobs[0].ownership, 'this-session')
  assert.equal(snapshot.jobs[2].ownership, 'unowned')
  assert.deepEqual(snapshot.counts, { workflows: 0, subagents: 0, jobs: 3, schedules: 0 })
  assert.deepEqual(subscriptions.map(([filter]) => filter), [{ owner: 's' }])
  assert.deepEqual(snapshot.finishedJobs.map(row => [row.id, row.state, row.endedAt, row.exitCode]), [['j3', 'completed', 35, 1]])
  assert.equal((await bridge.call('work/detail', { sessionId: 's', kind: 'job', id: 'j3' })).result.item.state, 'completed')
  assert.equal((await bridge.call('work/detail', { sessionId: 's', kind: 'job', id: 'j1' })).result.item.label, 'test')

  views[0] = { ...views[0], progress: '3/10' }
  subscriptions[0][1]({ type: 'progress', job: views[0] })
  mock.timers.tick(100)
  const progressNotice = await bridge.notice('work/changed')
  assert.equal(progressNotice.params.activity, false)
  assert.deepEqual(progressNotice.params.counts, { workflows: 0, subagents: 0, jobs: 3, schedules: 0 })
  snapshot = (await bridge.call('work/snapshot', { sessionId: 's' })).result
  assert.equal(snapshot.jobs[0].progress, '3/10')

  assert.deepEqual((await bridge.call('work/stop-job', { sessionId: 's', jobId: 'j2' })).result, {
    sessionId: 's', jobId: 'j2', status: 'unsupported', message: 'This job is already stopping.',
  })
  assert.deepEqual(kills, [])
  assert.deepEqual((await bridge.call('work/stop-job', { sessionId: 's', jobId: 'j1' })).result, {
    sessionId: 's', jobId: 'j1', status: 'requested', message: 'Stop requested.',
  })
  assert.deepEqual(kills, [['j1', 's', 'cancelled by the user']])
  killResult = 'already-finished'
  assert.match((await bridge.call('work/stop-job', { sessionId: 's', jobId: 'j1' })).result.message, /already finished/)
  killThrows = true
  assert.equal((await bridge.call('work/stop-job', { sessionId: 's', jobId: 'j1' })).result.status, 'failed')
  killThrows = false
  assert.match((await bridge.call('work/stop-job', { sessionId: 's', jobId: 'j3' })).result.message, /already finished/)
  assert.match((await bridge.call('work/stop-job', { sessionId: 's', jobId: 'missing' })).result.message, /unknown job/)
  assert.ok(getCalls.some(([id, caller]) => id === 'j3' && caller === 's'))

  mock.timers.tick(100)
  await bridge.notice('work/changed')
  await bridge.settle()
  bridge.drain()
  await bridge.call('work/watch', { sessionId: 's', active: false })
  views[0] = { ...views[0], progress: '7/10' }
  subscriptions[0][1]({ type: 'progress', job: views[0] })
  mock.timers.tick(100)
  assert.equal(await bridge.expectNoNotice('work/changed'), undefined)
  views.push({ id: 'j5', kind: 'bash', label: 'new', status: 'running', startedAt: 50, owner: 's', output: { total: 0 } })
  subscriptions[0][1]({ type: 'registered', job: views.at(-1) })
  mock.timers.tick(100)
  const inactiveNotice = await bridge.notice('work/changed')
  assert.equal(inactiveNotice.params.activity, false)
  assert.deepEqual(inactiveNotice.params.counts, { workflows: 0, subagents: 0, jobs: 4, schedules: 0 })
})

test('job output uses readAt byte cursors, coalesces, marks gaps, and bounds retention', { timeout: 5000 }, async t => {
  const root = { id: 's' }
  const agents = new Map([['s', { session: root }]])
  const view = { id: 'j1', kind: 'bash', label: 'stream', status: 'running', startedAt: 10, owner: 's', output: { total: 100 } }
  const order = []
  const reads = []
  const listeners = []
  const scripts = []
  const jobs = {
    get(id, caller) {
      order.push('get')
      assert.deepEqual([id, caller], ['j1', 's'])
      return view
    },
    readAt(id, from, caller) {
      order.push('readAt')
      reads.push([id, from, caller])
      const script = scripts.shift()
      if (script instanceof Error) throw script
      return script ?? { chunks: [], next: from, lossy: false }
    },
    read() {
      assert.fail('the consuming read must never run')
    },
    wait() {
      assert.fail('wait must never run')
    },
    events: {
      subscribe(filter, listener) {
        order.push('subscribe')
        assert.deepEqual(filter, { owner: 's' })
        listeners.push(listener)
        return () => { order.push('unsubscribe') }
      },
    },
  }
  const ctx = fakeContext({ services: { jobs }, agents })
  const bridge = await openBridge(t, ctx)
  useFakeTimers(t)
  await bridge.call('work/watch', { sessionId: 's', active: true })
  order.length = 0
  scripts.push({ chunks: [{ at: 0, text: 'Aé', channel: 'stdout' }], next: 2, lossy: false })
  const started = (await bridge.call('work/job-output', { sessionId: 's', jobId: 'j1', active: true })).result
  assert.deepEqual(started, { sessionId: 's', jobId: 'j1', active: true, cursor: 2 })
  assert.deepEqual(order.slice(0, 3), ['subscribe', 'get', 'readAt'])
  const jobListener = listeners.at(-1)
  mock.timers.tick(100)
  const first = await bridge.notice('work/job-output')
  assert.equal(first.params.next, 3)
  assert.equal(first.params.from, 0)
  assert.equal(first.params.chunks[0].text, 'Aé')
  assert.equal(first.params.settled, false)

  scripts.push({
    chunks: [{ at: 0, text: 'Aé' }, { at: 3, text: 'B', channel: 'stderr' }],
    next: 4,
    lossy: false,
  })
  jobListener({ type: 'output', id: 'j1', owner: 's', total: 4 })
  mock.timers.tick(100)
  const second = await bridge.notice('work/job-output')
  assert.equal(second.params.chunks.length, 1)
  assert.equal(second.params.chunks[0].text, 'B')
  assert.equal(second.params.chunks[0].at, 3)
  assert.equal(second.params.chunks[0].channel, 'stderr')
  assert.equal(JSON.stringify(second.params).includes('\ufffd'), false)

  // A lossy read that retains nothing still reports the missing region.
  scripts.push({ chunks: [], next: 100, lossy: true })
  jobListener({ type: 'output', id: 'j1', owner: 's', total: 100 })
  mock.timers.tick(100)
  const gapOnly = await bridge.notice('work/job-output')
  assert.equal(gapOnly.params.gap, true)
  assert.deepEqual(gapOnly.params.chunks, [])
  assert.equal(gapOnly.params.next, 100)

  // A producer gap travels on its own chunk.
  scripts.push({ chunks: [{ at: 100, text: 'later', channel: 'log', gapBefore: true }], next: 105, lossy: false })
  jobListener({ type: 'output', id: 'j1', owner: 's', total: 105 })
  mock.timers.tick(100)
  const producerGap = await bridge.notice('work/job-output')
  assert.equal(producerGap.params.gap, true)
  assert.equal(producerGap.params.chunks[0].gapBefore, true)
  assert.equal(producerGap.params.chunks[0].channel, 'log')
  assert.deepEqual(reads.map(([, from]) => from), [0, 2, 4, 100])

  // A throwing read is contained and does not tear the observation down.
  scripts.push(new Error('registry disappeared'))
  jobListener({ type: 'output', id: 'j1', owner: 's', total: 110 })
  mock.timers.tick(100)
  assert.equal(await bridge.expectNoNotice('work/job-output'), undefined)
  scripts.push({ chunks: [{ at: 105, text: '!' }], next: 106, lossy: false })
  jobListener({ type: 'output', id: 'j1', owner: 's', total: 110 })
  mock.timers.tick(100)
  assert.equal((await bridge.notice('work/job-output')).params.chunks[0].text, '!')

  // Leaving hidden stops exactly this observation and no later read occurs.
  assert.deepEqual((await bridge.call('work/job-output', { sessionId: 's', jobId: 'j1', active: false })).result, {
    sessionId: 's', jobId: 'j1', active: false,
  })
  const readsBefore = reads.length
  jobListener({ type: 'output', id: 'j1', owner: 's', total: 120 })
  mock.timers.tick(100)
  assert.equal(reads.length, readsBefore)
  assert.equal(await bridge.expectNoNotice('work/job-output'), undefined)
  assert.equal(order.includes('unsubscribe'), true)
})

test('job output retains at most 32 KiB, sends at most 16 KiB, and settles once', { timeout: 5000 }, async t => {
  const view = { id: 'j1', kind: 'bash', label: 'big', status: 'running', startedAt: 10, owner: 's', output: { total: 40960 } }
  const listeners = []
  const jobs = {
    get: () => view,
    readAt(id, from) {
      if (from !== 0) return { chunks: [], next: from, lossy: false }
      return { chunks: [{ at: 0, text: 'a'.repeat(20 * 1024) + 'b'.repeat(20 * 1024) }], next: 40960, lossy: false }
    },
    read: () => assert.fail('read must never run'),
    wait: () => assert.fail('wait must never run'),
    events: { subscribe: (filter, listener) => { listeners.push(listener); return () => {} } },
  }
  const ctx = fakeContext({ services: { jobs }, agents: new Map([['s', { session: { id: 's' } }]]) })
  const bridge = await openBridge(t, ctx)
  useFakeTimers(t)
  await bridge.call('work/watch', { sessionId: 's', active: true })
  await bridge.call('work/job-output', { sessionId: 's', jobId: 'j1', active: true })
  const jobListener = listeners.at(-1)
  mock.timers.tick(100)
  const first = await bridge.notice('work/job-output')
  assert.equal(first.params.gap, true)
  assert.equal(first.params.chunks[0].gapBefore, true)
  assert.equal(Buffer.byteLength(first.params.chunks[0].text, 'utf8'), 16 * 1024)
  assert.equal(first.params.next, 24576)
  mock.timers.tick(100)
  const second = await bridge.notice('work/job-output')
  assert.equal(Buffer.byteLength(second.params.chunks[0].text, 'utf8'), 16 * 1024)
  assert.equal(second.params.next, 40960)
  assert.equal(second.params.settled, false)

  view.status = 'completed'
  jobListener({ type: 'settled', job: view, cause: 'producer', awaited: false })
  mock.timers.tick(100)
  const final = await bridge.notice('work/job-output')
  assert.equal(final.params.settled, true)
  assert.deepEqual(final.params.chunks, [])
  assert.equal(final.params.total, 40960)
  jobListener({ type: 'output', id: 'j1', owner: 's', total: 50000 })
  mock.timers.tick(100)
  assert.equal(await bridge.expectNoNotice('work/job-output'), undefined)
})

test('snapshot since is a roster watermark even mid-coalescing-window', { timeout: 5000 }, async t => {
  const ctx = fakeContext()
  const bridge = await openBridge(t, ctx)
  useFakeTimers(t)
  const watched = await bridge.call('work/watch', { sessionId: 's', active: false })
  const since = watched.result.revision
  ctx.emit('subagent/start', { runId: 'a', provider: 'spawn', parentSessionId: 's', id: 'cold-a', local: false })
  const first = (await bridge.call('work/snapshot', { sessionId: 's', since })).result
  assert.equal(first.unchanged, undefined)
  assert.deepEqual(first.subagents.map(row => row.runId), ['a'])
  ctx.emit('subagent/start', { runId: 'b', provider: 'spawn', parentSessionId: 's', id: 'cold-b', local: false })
  const second = (await bridge.call('work/snapshot', { sessionId: 's', since: first.revision })).result
  assert.equal(second.unchanged, undefined)
  assert.deepEqual(second.subagents.map(row => row.runId), ['a', 'b'])
  mock.timers.tick(100)
  const changed = await bridge.notice('work/changed')
  assert.equal(changed.params.revision, second.revision)
})

test('inactive watches defer discovery and labels are bounded', { timeout: 5000 }, async t => {
  let walks = 0
  const services = {
    subagents: {
      async listDescendants() {
        walks += 1
        return [{
          kind: 'child', id: 'child', depth: 1, mode: 'continuable',
          label: 'L'.repeat(10_000), activity: 'running', hasChildren: false,
        }]
      },
    },
  }
  const ctx = fakeContext({ services })
  const bridge = await openBridge(t, ctx)
  useFakeTimers(t)
  await bridge.call('work/watch', { sessionId: 's', active: false })
  ctx.emit('subagent/start', { runId: 'r', provider: 'spawn', parentSessionId: 's', id: 'child', local: false })
  mock.timers.tick(100)
  await bridge.settle()
  assert.equal(walks, 0)
  await bridge.call('work/watch', { sessionId: 's', active: true })
  await bridge.settle()
  const row = (await bridge.call('work/snapshot', { sessionId: 's' })).result.subagents[0]
  assert.equal(walks, 1)
  assert.equal(row.label.length, 4096)
})

test('changed notifications coalesce and inactive watches ignore activity and progress', { timeout: 5000 }, async t => {
  const childCtx = fakeContext()
  const child = { session: { id: 'child' }, ctx: childCtx, status: 'running' }
  const agents = new Map([['s', { session: { id: 's' } }], ['child', child]])
  const views = [{ id: 'j1', kind: 'bash', label: 'job', status: 'running', startedAt: 1, owner: 's', output: { total: 0 } }]
  const listeners = []
  const jobs = {
    list: () => views,
    get: id => views.find(view => view.id === id),
    kill: () => 'requested',
    readAt: () => ({ chunks: [], next: 0, lossy: false }),
    events: { subscribe: (filter, listener) => { listeners.push(listener); return () => {} } },
  }
  const ctx = fakeContext({ services: { jobs }, agents })
  const bridge = await openBridge(t, ctx)
  useFakeTimers(t)
  await bridge.call('work/watch', { sessionId: 's', active: true })
  await bridge.settle()
  mock.timers.tick(100)
  bridge.drain()
  ctx.emit('subagent/start', { runId: 'a', provider: 'spawn', parentSessionId: 's', id: 'cold-a', local: false })
  ctx.emit('subagent/start', { runId: 'b', provider: 'spawn', parentSessionId: 's', id: 'cold-b', local: false })
  ctx.emit('subagent/start', { runId: 'c', provider: 'spawn', parentSessionId: 's', id: 'child', local: true })
  mock.timers.tick(100)
  const changed = await bridge.notice('work/changed')
  assert.ok(changed.params.revision >= 1)
  assert.deepEqual(changed.params.counts, { workflows: 0, subagents: 3, jobs: 1, schedules: 0 })
  assert.equal(changed.params.activity, true)
  mock.timers.tick(100)
  assert.equal(await bridge.expectNoNotice('work/changed'), undefined)

  childCtx.emit('agent/assistant-stream', {
    agent: child,
    frame: { type: 'chunk', attemptId: 'a', revision: 1, index: 0, time: 0, chunk: { type: 'text-delta', text: 'x' } },
  })
  mock.timers.tick(100)
  const activity = await bridge.notice('work/changed')
  assert.equal(activity.params.activity, true)
  assert.ok(activity.params.revision > changed.params.revision)

  mock.timers.tick(100)
  bridge.drain()
  await bridge.call('work/watch', { sessionId: 's', active: false })
  mock.timers.tick(100)
  bridge.drain()
  views[0] = { ...views[0], progress: 'nope' }
  listeners[0]({ type: 'progress', job: views[0] })
  childCtx.emit('agent/assistant-stream', {
    agent: child,
    frame: { type: 'chunk', attemptId: 'b', revision: 2, index: 0, time: 1, chunk: { type: 'text-delta', text: 'y' } },
  })
  mock.timers.tick(100)
  assert.equal(await bridge.expectNoNotice('work/changed'), undefined)
  ctx.emit('subagent/start', { runId: 'd', provider: 'spawn', parentSessionId: 's', id: 'cold-d', local: false })
  mock.timers.tick(100)
  const inactive = await bridge.notice('work/changed')
  assert.equal(inactive.params.activity, false)
  assert.deepEqual(inactive.params.counts, { workflows: 0, subagents: 4, jobs: 1, schedules: 0 })
})

test('discovery coalesces one owed walk and a watch switch aborts discovery and outgoing observations', { timeout: 5000 }, async t => {
  const childCtx = fakeContext()
  const child = { session: { id: 'child' }, ctx: childCtx, status: 'running' }
  const agents = new Map([['s1', { session: { id: 's1' } }], ['s2', { session: { id: 's2' } }], ['child', child]])
  const firstWalk = deferred()
  const secondWalk = deferred()
  const signals = []
  let calls = 0
  const subagents = {
    listDescendants(id, signal) {
      calls += 1
      signals.push(signal)
      if (calls === 1) return firstWalk.promise
      if (calls === 2) return secondWalk.promise
      return Promise.resolve([])
    },
  }
  const jobUnsubscribes = []
  const jobs = {
    list: () => [{ id: 'j1', kind: 'bash', label: 'job', status: 'running', startedAt: 1, owner: 's1', output: { total: 0 } }],
    get: id => ({ id: 'j1', kind: 'bash', label: 'job', status: 'running', startedAt: 1, owner: 's1', output: { total: 0 } }),
    kill: () => 'requested',
    readAt: () => ({ chunks: [], next: 0, lossy: false }),
    events: { subscribe: (filter, listener) => { jobUnsubscribes.push(listener); return () => jobUnsubscribes.push('gone') } },
  }
  const ctx = fakeContext({ services: { subagents, jobs }, agents })
  const bridge = await openBridge(t, ctx)
  useFakeTimers(t)
  await bridge.call('work/watch', { sessionId: 's1', active: true })
  await Promise.resolve()
  await Promise.resolve()
  assert.equal(calls, 1)
  ctx.emit('subagent/start', { runId: 'run-1', provider: 'spawn', parentSessionId: 's1', id: 'child', local: true })
  ctx.emit('subagent/start', { runId: 'run-2', provider: 'spawn', parentSessionId: 's1', id: 'cold', local: true })
  ctx.emit('subagent/start', { runId: 'run-3', provider: 'spawn', parentSessionId: 's1', id: 'cold-2', local: true })
  assert.equal(calls, 1)
  firstWalk.resolve([{ kind: 'child', id: 'child', depth: 1, mode: 'continuable', label: 'One', activity: 'running', hasChildren: false }])
  await bridge.settle()
  assert.equal(calls, 2)
  assert.equal(childCtx.listenerCount('agent/assistant-stream'), 1)
  await bridge.call('work/job-output', { sessionId: 's1', jobId: 'j1', active: true })

  await bridge.call('work/watch', { sessionId: 's2', active: true })
  assert.equal(signals[1].aborted, true)
  assert.equal(childCtx.listenerCount('agent/assistant-stream'), 0)
  assert.equal(jobUnsubscribes.includes('gone'), true)
  assert.match((await bridge.call('work/snapshot', { sessionId: 's1' })).error.message, /watched/)
  await bridge.call('work/watch', { sessionId: 's2', active: false })
  mock.timers.tick(100)
  await bridge.settle()
  assert.equal(bridge.pending.some(frame => frame.params?.sessionId === 's1'), false)
})

test('a switch keeps still-live work and silences the inactive session', { timeout: 5000 }, async t => {
  const rootA = { id: 'a' }
  const rootB = { id: 'b' }
  const agents = new Map([['a', { session: rootA }], ['b', { session: rootB }]])
  const services = {
    subagents: {
      async listDescendants() {
        return []
      },
    },
  }
  const ctx = fakeContext({ services, agents })
  const bridge = await openBridge(t, ctx)
  useFakeTimers(t)
  await bridge.call('work/watch', { sessionId: 'a', active: true })
  ctx.emit('subagent/start', { runId: 'run-a1', provider: 'spawn', parentSessionId: 'a', id: 'child-a1', local: false })
  ctx.emit('subagent/start', { runId: 'run-a2', provider: 'spawn', parentSessionId: 'a', id: 'child-a2', local: false })
  ctx.emit('session/event', rootA, {
    time: 100, type: 'tool-workflow/run-start', data: { runId: 'w-open', name: 'open' },
  })
  await bridge.settle()
  mock.timers.tick(100)
  bridge.drain()

  await bridge.call('work/watch', { sessionId: 'b', active: true })
  await bridge.settle()
  bridge.drain()

  // A keeps folding while B is current: one epoch ends, another starts, the
  // open workflow gains a member and a second workflow starts and settles.
  ctx.emit('subagent/end', { runId: 'run-a1', parentSessionId: 'a' })
  ctx.emit('subagent/start', { runId: 'run-a3', parentSessionId: 'a', id: 'child-a3', local: false })
  ctx.emit('session/event', rootA, {
    time: 101,
    type: 'tool-workflow/agent-start',
    data: { runId: 'w-open', seq: 1, label: 'member', childId: 'child-a3' },
  })
  ctx.emit('session/event', rootA, {
    time: 102, type: 'tool-workflow/run-start', data: { runId: 'w-settled', name: 'settled' },
  })
  ctx.emit('session/event', rootA, {
    time: 103, type: 'tool-workflow/run-end', data: { runId: 'w-settled', stopReason: 'completed' },
  })
  await bridge.settle()
  mock.timers.tick(100)
  await bridge.settle()
  const fromA = () => bridge.pending.filter(frame => frame.method === 'work/changed' && frame.params?.sessionId === 'a')
  assert.deepEqual(fromA(), [])
  mock.timers.tick(100)
  await bridge.settle()
  assert.deepEqual(fromA(), [])

  const returned = await bridge.call('work/watch', { sessionId: 'a', active: true })
  assert.equal(returned.result.sessionId, 'a')
  const snapshot = (await bridge.call('work/snapshot', { sessionId: 'a' })).result
  // run-a3 is claimed by the still-open workflow's member, so it is represented
  // through the workflow detail rather than as a loose subagent row.
  assert.deepEqual(snapshot.subagents.map(row => row.runId), ['run-a2'])
  assert.deepEqual(snapshot.workflows.map(row => row.id), ['w-open'])
  assert.equal(snapshot.workflows[0].membersStarted, 1)
  assert.deepEqual(snapshot.counts, { workflows: 1, subagents: 1, jobs: 0, schedules: 0 })
  const member = (await bridge.call('work/detail', { sessionId: 'a', kind: 'workflow', id: 'w-open' })).result.item.members[0]
  assert.equal(member.childId, 'child-a3')
  assert.equal(member.subagent.runId, 'run-a3')
})

test('returning to a live session reuses folded state without a history scan', { timeout: 5000 }, async t => {
  let historyReads = 0
  const rootA = {
    id: 'a',
    snapshotEvents() {
      historyReads += 1
      throw new Error('the work watch must not read session history')
    },
  }
  const rootB = { id: 'b' }
  const agents = new Map([['a', { session: rootA }], ['b', { session: rootB }]])
  const walks = []
  const services = {
    subagents: {
      async listDescendants(id) {
        walks.push(id)
        return []
      },
    },
  }
  const ctx = fakeContext({ services, agents })
  const bridge = await openBridge(t, ctx)
  useFakeTimers(t)
  await bridge.call('work/watch', { sessionId: 'a', active: true })
  ctx.emit('subagent/start', { runId: 'run-a1', provider: 'spawn', parentSessionId: 'a', id: 'cold-a', local: false })
  await bridge.settle()
  mock.timers.tick(100)
  bridge.drain()
  const before = (await bridge.call('work/snapshot', { sessionId: 'a' })).result.revision
  assert.ok(before > 0)

  await bridge.call('work/watch', { sessionId: 'b', active: true })
  await bridge.settle()
  const returned = await bridge.call('work/watch', { sessionId: 'a', active: true })
  await bridge.settle()
  // A recreated tracker would restart its projection watermark at zero.
  assert.equal(returned.result.revision, before)
  assert.deepEqual(returned.result.counts, { workflows: 0, subagents: 1, jobs: 0, schedules: 0 })
  const snapshot = (await bridge.call('work/snapshot', { sessionId: 'a' })).result
  assert.deepEqual(snapshot.subagents.map(row => row.runId), ['run-a1'])
  assert.ok(walks.filter(id => id === 'a').length >= 2)
  assert.equal(historyReads, 0)
  assert.equal(ctx.listenerCount('subagent/start'), OWN_LISTENERS + 2)
  ctx.disposeAll()
  assert.equal(ctx.listenerCount('subagent/start'), 0)
})

test('a root Agent disposed while away does not resurrect dead work', { timeout: 5000 }, async t => {
  const rootA = { id: 'a' }
  const rootB = { id: 'b' }
  const agents = new Map([['a', { session: rootA }], ['b', { session: rootB }]])
  const services = {
    subagents: {
      async listDescendants() {
        return []
      },
    },
  }
  const ctx = fakeContext({ services, agents })
  const bridge = await openBridge(t, ctx)
  useFakeTimers(t)
  await bridge.call('work/watch', { sessionId: 'a', active: true })
  ctx.emit('subagent/start', { runId: 'run-a1', provider: 'spawn', parentSessionId: 'a', id: 'cold-a', local: false })
  ctx.emit('session/event', rootA, {
    time: 100, type: 'tool-workflow/run-start', data: { runId: 'w-a', name: 'dead' },
  })
  await bridge.settle()
  mock.timers.tick(100)
  bridge.drain()

  await bridge.call('work/watch', { sessionId: 'b', active: true })
  await bridge.settle()
  agents.delete('a')

  const returned = await bridge.call('work/watch', { sessionId: 'a', active: true })
  assert.equal(returned.result.revision, 0)
  assert.deepEqual(returned.result.counts, { workflows: 0, subagents: 0, jobs: 0, schedules: 0 })
  const snapshot = (await bridge.call('work/snapshot', { sessionId: 'a' })).result
  assert.deepEqual(snapshot.subagents, [])
  assert.deepEqual(snapshot.workflows, [])
  assert.equal((await bridge.call('work/detail', { sessionId: 'a', kind: 'workflow', id: 'w-a' })).result.found, false)
  assert.equal((await bridge.call('work/detail', { sessionId: 'a', kind: 'subagent', id: 'run-a1' })).result.found, false)
})

test('a replacement root Agent starts a fresh projection', { timeout: 5000 }, async t => {
  const rootA = { id: 'a' }
  const replacement = { id: 'a' }
  const rootB = { id: 'b' }
  const agents = new Map([['a', { session: rootA }], ['b', { session: rootB }]])
  const services = {
    subagents: {
      async listDescendants() {
        return []
      },
    },
  }
  const ctx = fakeContext({ services, agents })
  const bridge = await openBridge(t, ctx)
  useFakeTimers(t)
  await bridge.call('work/watch', { sessionId: 'a', active: true })
  ctx.emit('subagent/start', { runId: 'run-a1', provider: 'spawn', parentSessionId: 'a', id: 'cold-a', local: false })
  ctx.emit('session/event', rootA, {
    time: 100, type: 'tool-workflow/run-start', data: { runId: 'w-a', name: 'dead' },
  })
  await bridge.settle()
  await bridge.call('work/watch', { sessionId: 'b', active: true })
  await bridge.settle()

  agents.set('a', { session: replacement })
  ctx.emit('agent/created', { agent: { session: replacement } })
  await bridge.settle()
  const returned = await bridge.call('work/watch', { sessionId: 'a', active: true })
  await bridge.settle()
  assert.deepEqual(returned.result.counts, { workflows: 0, subagents: 0, jobs: 0, schedules: 0 })
  const snapshot = (await bridge.call('work/snapshot', { sessionId: 'a' })).result
  assert.deepEqual(snapshot.subagents, [])
  assert.deepEqual(snapshot.workflows, [])
})

test('inactive trackers are capped by LRU and all dispose on socket close', { timeout: 5000 }, async t => {
  const ctx = fakeContext()
  const bridge = await openBridge(t, ctx)
  const watch = async (sessionId) => {
    const response = await bridge.call('work/watch', { sessionId, active: true })
    ctx.emit('subagent/start', {
      runId: `run-${sessionId}`, provider: 'spawn', parentSessionId: sessionId, id: `child-${sessionId}`, local: false,
    })
    await bridge.settle()
    return response.result
  }
  for (let index = 0; index < 10; index += 1) await watch(`s${index}`)
  assert.equal(ctx.listenerCount('subagent/start'), OWN_LISTENERS + 9)
  // s1 is still folded; s0 is the oldest inactive tracker and was evicted.
  const kept = await watch('s1')
  assert.ok(kept.revision > 0)
  assert.deepEqual(kept.counts, { workflows: 0, subagents: 1, jobs: 0, schedules: 0 })
  assert.equal((await watch('s0')).revision, 0)
  assert.equal(ctx.listenerCount('subagent/start'), OWN_LISTENERS + 9)

  bridge.close()
  for (let turn = 0; turn < 50 && ctx.listenerCount('subagent/start') !== OWN_LISTENERS; turn += 1) {
    await new Promise(resolve => setImmediate(resolve))
  }
  assert.equal(ctx.listenerCount('subagent/start'), OWN_LISTENERS)
  const pending = bridge.pending.length
  ctx.emit('subagent/start', { runId: 'late', provider: 'spawn', parentSessionId: 's1', id: 'late', local: false })
  await bridge.settle()
  assert.equal(bridge.pending.length, pending)
  assert.equal(bridge.pending.some(frame => frame.method === 'work/changed'), false)
})

/** A watched root `s` with one running, one finished, one forked and one external subagent. */
async function openConversations(t, { listed, reading } = {}) {
  const log = [
    { type: 'user/message', seq: 0, data: { source: { kind: 'user' }, content: [{ type: 'text', text: 'go' }] } },
    { type: 'user/message', seq: 1, data: { source: { kind: 'latest-reminder' }, content: 'injected' } },
    { type: 'turn/start', seq: 2, data: { turn: 1 } },
    { type: 'request/header', seq: 3, data: { huge: 'x' } },
    { type: 'assistant/message', seq: 4, data: { stream: ['raw'], message: { content: [{ type: 'reasoning', text: 'hm', signature: 's' }] } } },
  ]
  const child = { id: 'child', header: { origin: 'subagent' }, inheritedEventCount: 0, get seq() { return log.length } }
  child.readEvents = async (from, to) => {
    const page = log.slice(from, to)
    await reading?.promise
    return page
  }
  const stored = {
    done: { inheritedEventCount: 0, events: [{ type: 'turn/start', seq: 0, data: {} }, { type: 'turn/end', seq: 1, data: { reason: { kind: 'completed' } } }] },
    fork: { inheritedEventCount: 1, events: [{ type: 'turn/start', seq: 0, data: {} }, { type: 'tool/call', seq: 1, data: { callId: 'own', name: 'read', arguments: '{}' } }] },
  }
  const agent = { status: 'running', session: child }
  const observed = []
  const ctx = fakeContext({
    agents: new Map([['s', { session: { id: 's' } }], ['child', agent]]),
    services: {
      subagents: {
        async listDescendants() {
          await listed?.promise
          return [
            { kind: 'child', id: 'child', depth: 1, mode: 'continuable', label: 'Live', activity: 'running' },
            { kind: 'child', id: 'done', depth: 1, mode: 'continuable', label: 'Done', activity: 'inactive' },
            { kind: 'child', id: 'fork', depth: 2, mode: 'continuable', name: 'forked', activity: 'inactive' },
            { kind: 'child', id: 'ext', depth: 1, mode: 'external', label: 'Remote' },
          ]
        },
      },
      sessionQuery: {
        async observeSession(id) {
          observed.push(id)
          return { ...stored[id], [Symbol.dispose]: () => observed.push(`closed ${id}`) }
        },
      },
    },
  })
  const bridge = await openBridge(t, ctx)
  await bridge.call('work/watch', { sessionId: 's', active: true })
  const commit = event => {
    log.push({ ...event, seq: log.length })
    ctx.emit('session/event', child, log.at(-1))
  }
  const stream = frame => ctx.emit('agent/assistant-stream', { agent, frame: { attemptId: 'a', ...frame } })
  const delta = text => stream({ type: 'chunk', chunk: { type: 'reasoning-delta', text } })
  return { bridge, ctx, commit, stream, delta, observed }
}

test('a conversation opened mid-step has everything once, in order', { timeout: 5000 }, async t => {
  const reading = deferred()
  const { bridge, commit, stream, delta } = await openConversations(t, { reading })
  stream({ type: 'start' })
  delta('a')
  const id = bridge.request('work/conversation', { sessionId: 's', childId: 'child', active: true })
  await bridge.settle()
  // While the log is being read: the step commits and the next one starts.
  delta('b')
  commit({ type: 'assistant/message', data: { message: { content: [{ type: 'reasoning', text: 'ab' }] } } })
  stream({ type: 'end', outcome: { kind: 'committed' } })
  commit({ type: 'tool/call', data: { callId: 'c', name: 'read', arguments: '{}' } })
  stream({ type: 'start' })
  delta('next ')
  await bridge.settle()
  reading.resolve()
  assert.deepEqual((await bridge.response(id)).result, { sessionId: 's', childId: 'child', active: true })
  const { params } = await bridge.notice('work/conversation')
  assert.deepEqual(params.events.map(event => [event.seq, event.type]), [
    [0, 'user/message'], [2, 'turn/start'], [4, 'assistant/message'], [5, 'assistant/message'], [6, 'tool/call'],
  ])
  assert.deepEqual(params.events[2].data, { message: { content: [{ type: 'reasoning', text: 'hm' }] } })
  assert.deepEqual(params.unfinished, { reasoning: 'next ', text: '' })
  assert.equal(params.running, true)
  bridge.drain()
  delta('delta')
  commit({ type: 'turn/end', data: { reason: { kind: 'completed' } } })
  assert.deepEqual((await bridge.notice('work/conversation-stream')).params,
    { sessionId: 's', childId: 'child', attemptId: 'a', kind: 'reasoning', text: 'delta' })
  assert.equal((await bridge.notice('work/conversation-event')).params.event.type, 'turn/end')
  // The open conversation's deltas are not sent a second time.
  assert.equal(await bridge.expectNoNotice('session/stream'), undefined)
  await bridge.call('work/conversation', { sessionId: 's', childId: 'child', active: false })
  delta('later')
  commit({ type: 'turn/start', data: {} })
  assert.equal((await bridge.notice('session/stream')).params.text, 'later')
  assert.equal(await bridge.expectNoNotice('work/conversation-event'), undefined)
})

test('a message in a conversation names the agent that wrote it', { timeout: 5000 }, async t => {
  const { bridge, commit } = await openConversations(t)
  await bridge.call('work/conversation', { sessionId: 's', childId: 'child', active: true })
  const from = async source => {
    bridge.drain()
    commit({ type: 'user/message', data: { source, content: 'go on' } })
    return (await bridge.notice('work/conversation-event')).params.event.data.from
  }
  const agent = senderSessionId => ({ kind: 'agent-message', senderSessionId })
  assert.equal(await from(agent('s')), 'main')
  assert.equal(await from(agent('done')), 'Done')
  assert.equal(await from(agent('stranger')), 'another agent')
  assert.equal(await from({ kind: 'user' }), undefined)
})

test('finished conversations are read from storage, without the inherited part', { timeout: 5000 }, async t => {
  const { bridge, observed } = await openConversations(t)
  const snapshot = (await bridge.call('work/snapshot', { sessionId: 's' })).result
  assert.deepEqual(snapshot.others, [
    { id: 'fork', label: 'forked', mode: 'continuable', depth: 2, running: false },
    { id: 'done', label: 'Done', mode: 'continuable', depth: 1, running: false },
    { id: 'child', label: 'Live', mode: 'continuable', depth: 1, running: true, busy: true },
  ])
  assert.equal(snapshot.capabilities.conversations, true)
  await bridge.call('work/conversation', { sessionId: 's', childId: 'done', active: true })
  assert.equal((await bridge.notice('work/conversation')).params.running, false)
  await bridge.call('work/conversation', { sessionId: 's', childId: 'fork', active: true })
  const { params } = await bridge.notice('work/conversation')
  assert.equal(params.inherited, true)
  assert.equal(params.truncated, false)
  assert.deepEqual(params.events.map(event => event.data.callId), ['own'])
  assert.deepEqual(observed, ['done', 'closed done', 'fork', 'closed fork'])
})

test('a conversation opens only for this session\'s own subagents', { timeout: 5000 }, async t => {
  const { bridge, observed } = await openConversations(t)
  const refused = async (childId, sessionId = 's') =>
    (await bridge.call('work/conversation', { sessionId, childId, active: true })).error?.message
  assert.match(await refused('stranger'), /does not belong to this session/)
  assert.match(await refused('s'), /does not belong to this session/)
  assert.match(await refused('ext'), /runs outside Harness/)
  assert.match(await refused('child', 'other'), /not the watched session/)
  assert.deepEqual(observed, [])
  assert.equal(await bridge.expectNoNotice('work/conversation'), undefined)
})

test('opening another conversation, or closing Work, ends the one being opened', { timeout: 5000 }, async t => {
  const listed = deferred()
  const { bridge } = await openConversations(t, { listed })
  const first = bridge.request('work/conversation', { sessionId: 's', childId: 'child', active: true })
  const second = bridge.request('work/conversation', { sessionId: 's', childId: 'done', active: true })
  await bridge.settle()
  listed.resolve()
  assert.equal((await bridge.response(first)).result.active, false)
  assert.equal((await bridge.response(second)).result.active, true)
  assert.equal((await bridge.notice('work/conversation')).params.childId, 'done')
  const third = bridge.request('work/conversation', { sessionId: 's', childId: 'child', active: true })
  const closed = bridge.request('work/watch', { sessionId: 's', active: false })
  await bridge.response(closed)
  assert.equal((await bridge.response(third)).result.active, false)
  assert.equal(await bridge.expectNoNotice('work/conversation'), undefined)
})

const OPENING_BYTES = 2 * 1024 * 1024
const LEFT_OUT = '[Earlier output left out]\n'
/** The size of a received frame as the bridge wrote it, newline included. */
const wireBytes = frame => Buffer.byteLength(JSON.stringify(frame)) + 1
const openChild = async bridge => {
  await bridge.call('work/conversation', { sessionId: 's', childId: 'child', active: true })
  return bridge.notice('work/conversation')
}

test('one oversized event is shortened to fit the opening, and says so', { timeout: 20_000 }, async t => {
  const huge = 'é\n'.repeat(1024 * 1024) + 'the end'
  const cases = {
    'tool result': [
      { type: 'tool/result', data: { message: { toolCallId: 'c', isError: false, content: [{ type: 'text', text: huge }] } } },
      ({ message }) => { assert.equal(message.toolCallId, 'c'); return message.content[0].text },
    ],
    'text content': [
      { type: 'tool/result', data: { message: { toolCallId: 'c', content: huge } } },
      ({ message }) => message.content[0].text,
    ],
    reply: [
      { type: 'assistant/message', data: { message: { content: [{ type: 'reasoning', text: 'why' }, { type: 'text', text: huge }] } } },
      ({ message }) => message.content[0].text,
    ],
    prompt: [
      { type: 'user/message', data: { source: { kind: 'user' }, content: [{ type: 'text', text: huge }] } },
      ({ content }) => content[0].text,
    ],
    'tool call': [
      { type: 'tool/call', data: { callId: 'c', name: 'write', arguments: JSON.stringify({ path: 'a.txt', content: huge }) } },
      data => { const args = JSON.parse(data.arguments); assert.equal(args.path, 'a.txt'); return args.content },
    ],
    'broken tool call': [
      { type: 'tool/call', data: { callId: 'c', name: 'write', arguments: `{${huge}` } },
      data => data.arguments,
    ],
    'turn error': [
      { type: 'turn/end', data: { reason: { kind: 'error', error: { message: huge } } } },
      ({ reason }) => { assert.equal(reason.kind, 'error'); return reason.error.message },
    ],
  }
  for (const [name, [event, shown]] of Object.entries(cases)) {
    await t.test(name, async t => {
      const { bridge, commit } = await openConversations(t)
      commit(event)
      const frame = await openChild(bridge)
      assert.ok(wireBytes(frame) <= OPENING_BYTES, `${wireBytes(frame)} bytes`)
      // The events before it still fit, and it keeps its place and identity.
      assert.deepEqual(frame.params.events.map(event => event.seq), [0, 2, 4, 5])
      const text = shown(frame.params.events.at(-1).data)
      assert.ok(text.startsWith(LEFT_OUT), text.slice(0, 40))
      assert.ok(text.endsWith('the end'))
    })
  }
})

test('an oversized diff is left out visibly, and a small one survives long output', { timeout: 10_000 }, async t => {
  const result = (content, diffs) => ({ type: 'tool/result', data: { message: { toolCallId: 'c', content }, meta: { diffs } } })
  const { bridge, commit } = await openConversations(t)
  commit(result('edited', [{ patch: 'x'.repeat(3 * 1024 * 1024) }]))
  commit(result('y'.repeat(3 * 1024 * 1024), [{ patch: 'small' }]))
  const frame = await openChild(bridge)
  assert.ok(wireBytes(frame) <= OPENING_BYTES, `${wireBytes(frame)} bytes`)
  const [large, small] = frame.params.events.slice(-2).map(event => event.data)
  assert.equal(large.meta, undefined)
  assert.deepEqual(large.message.content, [{ type: 'text', text: '[Diff left out]' }, { type: 'text', text: 'edited' }])
  assert.deepEqual(small.meta, { diffs: [{ patch: 'small' }] })
})

test('an event that cannot be shortened is left out, and what follows still opens', { timeout: 10_000 }, async t => {
  const { bridge, commit } = await openConversations(t)
  commit({ type: 'tool/result', data: { message: { toolCallId: 'c'.repeat(3 * 1024 * 1024), content: 'ok' } } })
  commit({ type: 'turn/end', data: { reason: { kind: 'completed' } } })
  const frame = await openChild(bridge)
  assert.ok(wireBytes(frame) <= OPENING_BYTES, `${wireBytes(frame)} bytes`)
  assert.equal(frame.params.truncated, true)
  assert.deepEqual(frame.params.events.map(event => event.seq), [0, 2, 4, 6])
})

for (const [name, unit] of [['multibyte', '界🙂'], ['escaped', '\u0001']]) {
  test(`near-limit history and ${name} unfinished output share the opening, and streaming goes on`, { timeout: 10_000 }, async t => {
    const { bridge, commit, stream, delta } = await openConversations(t)
    // Together just under the limit without the envelope and the unfinished step.
    for (let index = 0; index < 20; index += 1) {
      commit({ type: 'tool/result', data: { message: { toolCallId: `c${index}`, content: 'z'.repeat(104_000) } } })
    }
    stream({ type: 'start' })
    const long = unit.repeat(Math.floor(250_000 / unit.length))
    delta(`${long}reasoned`)
    stream({ type: 'chunk', chunk: { type: 'text-delta', text: `${long}replied` } })
    const frame = await openChild(bridge)
    assert.ok(wireBytes(frame) <= OPENING_BYTES, `${wireBytes(frame)} bytes`)
    assert.equal(frame.params.truncated, true)
    // The newest events, without a gap.
    const seqs = frame.params.events.map(event => event.seq)
    assert.ok(seqs.length > 5)
    assert.deepEqual(seqs, Array.from(seqs, (_, index) => 24 - seqs.length + 1 + index))
    const { reasoning, text } = frame.params.unfinished
    for (const [part, end] of [[reasoning, 'reasoned'], [text, 'replied']]) {
      assert.ok(part.startsWith(LEFT_OUT) && part.endsWith(end), `${part.slice(0, 40)} … ${part.slice(-20)}`)
      assert.ok(part.isWellFormed(), 'a character was cut in half')
    }
    bridge.drain()
    delta(' more')
    commit({ type: 'turn/end', data: { reason: { kind: 'completed' } } })
    assert.equal((await bridge.notice('work/conversation-stream')).params.text, ' more')
    assert.equal((await bridge.notice('work/conversation-event')).params.event.seq, 25)
  })
}

test('unfinished output dropped before the opening is marked too', { timeout: 10_000 }, async t => {
  const { bridge, stream, delta } = await openConversations(t)
  stream({ type: 'start' })
  delta('a'.repeat(300_000))
  delta('end')
  const { unfinished } = (await openChild(bridge)).params
  assert.ok(unfinished.reasoning.startsWith(LEFT_OUT) && unfinished.reasoning.endsWith('aend'))
  assert.equal(unfinished.text, '')
})

const revision = second => `2026-12-23T12:40:${String(second).padStart(2, '0')}.000Z`

function scheduleService(tasks) {
  const edits = []
  let revised = 0
  return {
    tasks,
    edits,
    reads: 0,
    /** Replaced by tests that hold a read back. */
    read: async read => read,
    async catalog() {
      this.reads += 1
      return this.read(tasks.map(task => ({ ...task })))
    },
    async edit(request) {
      edits.push(request)
      const index = tasks.findIndex(task => task.id === request.id)
      if (index < 0) return { id: request.id, code: 'schedule_not_found' }
      // As in the pinned service: only an absent field skips the check.
      if (request.expectedUpdatedAt !== undefined
        && request.expectedUpdatedAt !== (tasks[index].updatedAt ?? null)) {
        return { id: request.id, code: 'schedule_conflict' }
      }
      if (request.action === 'delete') return tasks.splice(index, 1), { id: request.id, deleted: true }
      const status = request.patch.active ? 'active' : 'paused'
      tasks[index] = { ...tasks[index], status, updatedAt: revision(++revised) }
      return tasks[index]
    },
  }
}

const task = (id, fields = {}) => ({
  id, kind: 'rrule', title: `Task ${id}`, prompt: 'Look at the PRs.', status: 'active',
  rrule: 'DTSTART;TZID=Europe/Madrid:20261223T133300\nRRULE:FREQ=MINUTELY;INTERVAL=5;COUNT=24',
  scheduledAt: '2026-12-23T12:38:00.000Z', involvedSessionIds: ['s1'],
  target: { kind: 'session', sessionId: 's1' }, ...fields,
})

test('schedules are listed with this session first, and only its own count', { timeout: 5000 }, async t => {
  const schedule = scheduleService([
    task('other', { involvedSessionIds: ['s2'], target: { kind: 'session', sessionId: 's2' }, scheduledAt: '2026-12-23T12:00:00.000Z' }),
    task('paused', { status: 'paused' }),
    task('ended', { status: 'ended' }),
    task('mine', { executionActive: true, lastDelivery: { deliveredAt: '2026-12-23T12:33:00.024Z' } }),
  ])
  const ctx = fakeContext({ services: { schedule } })
  const bridge = await openBridge(t, ctx)
  await bridge.call('work/watch', { sessionId: 's1', active: true })
  const changed = await bridge.notice('work/changed')
  assert.equal(changed.params.available, true)
  assert.equal(changed.params.counts.schedules, 1)
  const { result } = await bridge.call('work/snapshot', { sessionId: 's1' })
  assert.deepEqual(result.schedules.map(({ id, state, here, target }) => [id, state, here, target]), [
    ['mine', 'running', true, 'this-session'],
    ['paused', 'paused', true, 'this-session'],
    ['other', 'waiting', false, 'other-session'],
  ])
  assert.equal(result.schedules[0].repeat, 'every 5 minutes, 24 times')
  assert.equal(result.schedules[0].next, Date.parse('2026-12-23T12:38:00.000Z'))
  assert.ok(result.schedules[0].lastText)

  // Harness says when anything about its tasks changed.
  schedule.tasks.length = 0
  ctx.emit('schedule/changed')
  assert.equal((await bridge.notice('work/changed')).params.counts.schedules, 0)
})

test('a schedule is changed only from its own session', { timeout: 5000 }, async t => {
  const updatedAt = '2026-12-23T12:33:00.024Z'
  const schedule = scheduleService([task('mine', { updatedAt }), task('other', { involvedSessionIds: ['s2'], updatedAt })])
  const bridge = await openBridge(t, fakeContext({ services: { schedule } }))
  await bridge.call('work/watch', { sessionId: 's1', active: true })
  const change = (id, action, expectedUpdatedAt = updatedAt) =>
    bridge.call('work/schedule', { sessionId: 's1', id, action, expectedUpdatedAt })
  assert.equal((await change('mine', 'pause')).result.status, 'requested')
  assert.equal((await change('mine', 'resume', revision(1))).result.status, 'requested')
  assert.equal((await change('mine', 'delete', revision(2))).result.status, 'requested')
  assert.deepEqual(schedule.edits, [
    { id: 'mine', action: 'update', patch: { active: false }, expectedUpdatedAt: updatedAt },
    { id: 'mine', action: 'update', patch: { active: true }, expectedUpdatedAt: revision(1) },
    { id: 'mine', action: 'delete', expectedUpdatedAt: revision(2) },
  ])
  assert.equal((await change('mine', 'pause')).result.status, 'unsupported')
  assert.equal((await change('other', 'delete')).result.status, 'unsupported')
  assert.match((await change('other', 'run')).error.message, /action must be/)
  // Without a revision Harness would apply the change to whatever is there now.
  const blind = await bridge.call('work/schedule', { sessionId: 's1', id: 'mine', action: 'delete' })
  assert.match(blind.error.message, /expectedUpdatedAt must be/)
  assert.equal(schedule.edits.length, 3)
})

test('a change to an older revision is refused, and the roster shows the new one', { timeout: 5000 }, async t => {
  const schedule = scheduleService([task('mine', { updatedAt: revision(1) }), task('legacy')])
  const bridge = await openBridge(t, fakeContext({ services: { schedule } }))
  await bridge.call('work/watch', { sessionId: 's1', active: true })
  await bridge.notice('work/changed')
  const roster = async () => new Map((await bridge.call('work/snapshot', { sessionId: 's1' })).result.schedules
    .map(item => [item.id, item]))
  assert.equal((await roster()).get('mine').updatedAt, revision(1))
  assert.equal((await roster()).get('legacy').updatedAt, null)

  // Changed without the event having arrived yet.
  schedule.tasks[0] = { ...schedule.tasks[0], prompt: 'Merge them.', updatedAt: revision(2) }
  for (const action of ['pause', 'resume', 'delete']) {
    const { result } = await bridge.call('work/schedule', {
      sessionId: 's1', id: 'mine', action, expectedUpdatedAt: revision(1),
    })
    assert.equal(result.status, 'failed', action)
    assert.match(result.message, /changed meanwhile/)
  }
  assert.equal(schedule.tasks[0].status, 'active')
  const now = (await roster()).get('mine')
  assert.deepEqual([now.prompt, now.updatedAt], ['Merge them.', revision(2)])

  // A task stored before Harness kept revisions: null matches until it changes.
  const legacy = () => bridge.call('work/schedule', {
    sessionId: 's1', id: 'legacy', action: 'pause', expectedUpdatedAt: null,
  })
  assert.equal((await legacy()).result.status, 'requested')
  assert.equal((await legacy()).result.status, 'failed')
})

test('schedule rules are described in words, or as written', { timeout: 5000 }, async t => {
  const rrule = rule => ({ rrule: `DTSTART:20261223T133300Z\nRRULE:${rule}` })
  const cases = [
    [rrule('FREQ=DAILY;COUNT=1'), 'once'],
    [rrule('FREQ=HOURLY'), 'every hour'],
    [rrule('FREQ=WEEKLY;BYDAY=MO,TU'), 'FREQ=WEEKLY;BYDAY=MO,TU'],
    [{ kind: 'at' }, 'once'],
    [{ kind: 'every', everySeconds: 7200 }, 'every 2 hours'],
    [{ kind: 'every', everySeconds: 90 }, 'every 90 seconds'],
    [{ kind: 'daily', time: '09:00:00.000', timeZone: 'UTC' }, 'every day at 09:00 (UTC)'],
    [{ kind: 'weekly', time: '09:30:00.000', timeZone: 'UTC', weekdays: [1, 7] }, 'every Mon, Sun at 09:30 (UTC)'],
    [{ kind: 'cron', expression: '*/5 * * * *', timeZone: 'UTC' }, 'cron */5 * * * * (UTC)'],
  ]
  const schedule = scheduleService(cases.map(([fields], index) => task(`t${index}`, fields)))
  const bridge = await openBridge(t, fakeContext({ services: { schedule } }))
  await bridge.call('work/watch', { sessionId: 's1', active: true })
  await bridge.notice('work/changed')
  const { result } = await bridge.call('work/snapshot', { sessionId: 's1' })
  assert.deepEqual(result.schedules.map(item => item.repeat), cases.map(([, words]) => words))
})

test('a schedule change is read once, for the current session only', { timeout: 5000 }, async t => {
  const mine = id => task(`of-${id}`, { involvedSessionIds: [id] })
  const schedule = scheduleService([mine('s0'), mine('s8')])
  const ctx = fakeContext({ services: { schedule } })
  const bridge = await openBridge(t, ctx)
  const watch = async (sessionId, active = true) => {
    const { result } = await bridge.call('work/watch', { sessionId, active })
    await bridge.settle()
    return result
  }
  const reads = async act => {
    const before = schedule.reads
    await act()
    await bridge.settle()
    return schedule.reads - before
  }
  // Eight sessions stay cached behind the current one.
  for (let index = 0; index < 9; index += 1) {
    assert.equal(await reads(() => watch(`s${index}`)), 1, `switch to s${index}`)
  }
  assert.equal(ctx.listenerCount('schedule/changed'), 9)
  assert.equal(await reads(() => ctx.emit('schedule/changed')), 1)

  // The footer counts them while /work is closed.
  await watch('s8', false)
  bridge.drain()
  schedule.tasks.push(mine('s8'), mine('s0'))
  assert.equal(await reads(() => ctx.emit('schedule/changed')), 1)
  const changed = (await bridge.notice('work/changed')).params
  assert.deepEqual([changed.sessionId, changed.counts.schedules], ['s8', 2])

  // A session that was away catches up when it is current again, also closed.
  assert.equal(await reads(() => watch('s0', false)), 1)
  const caughtUp = (await bridge.notice('work/changed')).params
  assert.deepEqual([caughtUp.sessionId, caughtUp.counts.schedules], ['s0', 2])
})

test('a late schedule read neither replaces a newer one nor outlives its tracker', { timeout: 5000 }, async t => {
  const schedule = scheduleService([task('old')])
  const ctx = fakeContext({ services: { schedule } })
  const bridge = await openBridge(t, ctx)
  const held = []
  const hold = tasks => new Promise(resolve => held.push(() => resolve(tasks)))
  const shown = async () => (await bridge.call('work/snapshot', { sessionId: 's1' })).result.schedules?.map(item => item.id)
  schedule.read = hold
  await bridge.call('work/watch', { sessionId: 's1', active: true })
  // Leave while the first read is out, change the schedules, and come back.
  await bridge.call('work/watch', { sessionId: 's2', active: true })
  schedule.tasks.splice(0, 1, task('new'))
  await bridge.call('work/watch', { sessionId: 's1', active: true })
  assert.equal(held.length, 3)
  held[2]()
  await bridge.settle()
  assert.deepEqual(await shown(), ['new'])
  held[0]()
  held[1]()
  await bridge.settle()
  assert.deepEqual(await shown(), ['new'])

  ctx.emit('schedule/changed')
  assert.equal(held.length, 4)
  bridge.close()
  for (let turn = 0; turn < 50 && ctx.listenerCount('schedule/changed') > 0; turn += 1) {
    await new Promise(resolve => setImmediate(resolve))
  }
  assert.equal(ctx.listenerCount('schedule/changed'), 0)
  held[3]()
  ctx.emit('schedule/changed')
  await bridge.settle()
  assert.equal(held.length, 4, 'a closed bridge read again')
})
