import assert from 'node:assert/strict'
import { once } from 'node:events'
import { mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { test } from 'node:test'
import { apply } from '../src/bridge/dshrs-bridge.mjs'

// One live session's assistant stream: the bridge must preserve Harness's
// attempt identity and sample the next durable append offset at start.
async function openBridge(t) {
  const listeners = new Map()
  const ctx = {
    agents: new Map(),
    get() {},
    on(event, listener) {
      const set = listeners.get(event) ?? new Set()
      set.add(listener)
      listeners.set(event, set)
      return () => set.delete(listener)
    },
    cleanups: [],
    effect(fn) {
      const cleanup = fn()
      if (typeof cleanup === 'function') this.cleanups.push(cleanup)
    },
    emit(event, ...args) {
      for (const listener of listeners.get(event) ?? []) listener(...args)
    },
  }
  const dir = await mkdtemp(join(tmpdir(), 'dsh-stream-'))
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
  const notices = []
  const take = async matches => {
    for (;;) {
      const index = notices.findIndex(matches)
      if (index >= 0) return notices.splice(index, 1)[0]
      const { value, done } = await lines.next()
      assert.equal(done, false, 'bridge socket closed before expected frame')
      const frame = JSON.parse(value)
      if (matches(frame)) return frame
      notices.push(frame)
    }
  }
  await take(frame => frame.method === 'bridge/ready')
  return {
    ctx,
    peer,
    notices,
    async stream(kind) {
      return take(frame => frame.method === 'session/stream' && frame.params.kind === kind)
    },
  }
}

test('forwards attempt identity and the durable start offset with each stream frame', async t => {
  const bridge = await openBridge(t)
  const agent = { session: { id: 'fixture', seq: 7 } }
  const emit = frame => bridge.ctx.emit('agent/assistant-stream', { agent, frame })
  emit({ type: 'start', attemptId: 'fixture:1', revision: 1, turn: 1, step: 1 })
  const start = await bridge.stream('start')
  assert.deepEqual(start.params, {
    sessionId: 'fixture', attemptId: 'fixture:1', kind: 'start', startOffset: 7,
  })
  emit({ type: 'chunk', attemptId: 'fixture:1', revision: 2, index: 0,
    chunk: { type: 'text-delta', text: 'visible' } })
  assert.deepEqual((await bridge.stream('text')).params, {
    sessionId: 'fixture', attemptId: 'fixture:1', kind: 'text', text: 'visible',
  })
  emit({ type: 'chunk', attemptId: 'fixture:1', revision: 3, index: 1,
    chunk: { type: 'tool-call-delta', index: 0, id: 'call-1', name: 'bash', argumentsDelta: '{"private":true}' } })
  emit({ type: 'end', attemptId: 'fixture:1', revision: 4, index: 2,
    outcome: { kind: 'committed', eventType: 'assistant/message', seq: 7 } })
  const end = await bridge.stream('end')
  assert.deepEqual(end.params.outcome, {
    kind: 'committed', eventType: 'assistant/message', seq: 7,
  })
  assert.equal(end.params.attemptId, 'fixture:1')
  // Tool-call deltas are not provisional text; only their size crosses.
  assert.equal(bridge.notices.some(frame => frame.params?.kind === 'text'), false)
  const tool = bridge.notices.find(frame => frame.params?.kind === 'tool')
  assert.deepEqual(tool.params, {
    sessionId: 'fixture', attemptId: 'fixture:1', kind: 'tool', index: 0, name: 'bash', bytes: 16,
  })
  assert.equal(JSON.stringify(bridge.notices).includes('private'), false)
})

test('coalesces streamed call arguments into sizes, never contents', async t => {
  const bridge = await openBridge(t)
  const agent = { session: { id: 'fixture', seq: 1 } }
  const emit = frame => bridge.ctx.emit('agent/assistant-stream', { agent, frame })
  const delta = (index, argumentsDelta, name) => emit({
    type: 'chunk', attemptId: 'fixture:1', revision: 1, index: 0, time: 0,
    chunk: { type: 'tool-call-delta', index, id: `call-${index}`, ...name ? { name } : {}, argumentsDelta },
  })
  emit({ type: 'start', attemptId: 'fixture:1', revision: 1, turn: 1, step: 1 })
  await bridge.stream('start')
  // The first frame names the call at once, before any argument bytes.
  delta(0, '', 'write')
  assert.deepEqual((await bridge.stream('tool')).params,
    { sessionId: 'fixture', attemptId: 'fixture:1', kind: 'tool', index: 0, name: 'write', bytes: 0 })
  // A burst of 500 deltas inside one window becomes one trailing frame with
  // the final size (multi-byte text counted in UTF-8 bytes).
  for (let i = 0; i < 500; i++) delta(0, 'é')
  const trailing = await bridge.stream('tool')
  assert.equal(trailing.params.bytes, 1000)
  assert.equal(trailing.params.name, 'write')
  // A second call is reported at once, with its own index.
  delta(1, '{"a"', 'edit')
  assert.deepEqual((await bridge.stream('tool')).params,
    { sessionId: 'fixture', attemptId: 'fixture:1', kind: 'tool', index: 1, name: 'edit', bytes: 4 })
  // A pending trailing frame is dropped by the attempt's end: nothing about
  // the attempt follows its end.
  delta(1, ':1}')
  emit({ type: 'end', attemptId: 'fixture:1', revision: 2, index: 503,
    outcome: { kind: 'committed', eventType: 'assistant/message', seq: 1 } })
  await bridge.stream('end')
  await new Promise(resolve => setTimeout(resolve, 150))
  emit({ type: 'start', attemptId: 'fixture:2', revision: 3, turn: 1, step: 2 })
  await bridge.stream('start')
  assert.equal(bridge.notices.some(frame => frame.params?.kind === 'tool'), false)
  assert.equal(JSON.stringify(bridge.notices).includes('é'), false)
})

test('an abandoned attempt carries no durable sequence', async t => {
  const bridge = await openBridge(t)
  const agent = { session: { id: 'fixture', seq: 3 } }
  bridge.ctx.emit('agent/assistant-stream', {
    agent, frame: { type: 'end', attemptId: 'fixture:2', revision: 1, index: 0,
      outcome: { kind: 'abandoned' } },
  })
  const end = await bridge.stream('end')
  assert.deepEqual(end.params, {
    sessionId: 'fixture', attemptId: 'fixture:2', kind: 'end',
    outcome: { kind: 'abandoned' },
  })
})

// Tool frames for one attempt of the `fixture` session.
function toolEmitter(bridge, attemptId = 'fixture:1') {
  const agent = { session: { id: 'fixture', seq: 1 } }
  const emit = frame => bridge.ctx.emit('agent/assistant-stream', { agent, frame })
  return {
    emit,
    start: (id = attemptId) => emit({ type: 'start', attemptId: id, revision: 1, turn: 1, step: 1 }),
    delta: (index, argumentsDelta, name, id = attemptId) => emit({
      type: 'chunk', attemptId: id, revision: 1, index: 0, time: 0,
      chunk: { type: 'tool-call-delta', index, id: `call-${index}`, ...name ? { name } : {}, argumentsDelta },
    }),
    text: (text, type = 'text-delta') => emit({
      type: 'chunk', attemptId, revision: 1, index: 0, time: 0, chunk: { type, index: 0, text },
    }),
  }
}

// Captured before any test wraps the global timers.
const realSetTimeout = setTimeout
const settle = ms => new Promise(resolve => realSetTimeout(resolve, ms))

test('a call named after its first delta is named at once', async t => {
  const bridge = await openBridge(t)
  const tools = toolEmitter(bridge)
  tools.start()
  await bridge.stream('start')
  tools.delta(0, '{')
  assert.deepEqual((await bridge.stream('tool')).params,
    { sessionId: 'fixture', attemptId: 'fixture:1', kind: 'tool', index: 0, bytes: 1 })
  // Inside the coalescing window, but the name is new: sent immediately.
  tools.delta(0, '"', 'write')
  assert.deepEqual((await bridge.stream('tool')).params,
    { sessionId: 'fixture', attemptId: 'fixture:1', kind: 'tool', index: 0, name: 'write', bytes: 2 })
})

test('text, reasoning and a new attempt drop a pending trailing frame', async t => {
  const bridge = await openBridge(t)
  const tools = toolEmitter(bridge)
  tools.start()
  await bridge.stream('start')
  for (const type of ['text-delta', 'reasoning-delta']) {
    await settle(120) // the next delta opens a new window: sent at once
    tools.delta(0, 'x', 'write')
    await bridge.stream('tool')
    tools.delta(0, 'z') // waits for the window
    tools.text('newer', type)
    await bridge.stream(type === 'text-delta' ? 'text' : 'reasoning')
    await settle(150)
    assert.equal(bridge.notices.some(frame => frame.params?.kind === 'tool'), false, type)
    bridge.notices.length = 0
  }
  // A pending frame of one attempt never follows the next attempt's start.
  await settle(120)
  tools.delta(0, 'w')
  await bridge.stream('tool')
  tools.delta(0, 'v') // waits for the window
  tools.start('fixture:2')
  await bridge.stream('start')
  await settle(150)
  assert.equal(bridge.notices.some(frame => frame.params?.kind === 'tool'), false)
})

test('malformed call indices are ignored', async t => {
  const bridge = await openBridge(t)
  const tools = toolEmitter(bridge)
  tools.start()
  await bridge.stream('start')
  for (const index of [-1, 1.5, '0', undefined, Number.MAX_SAFE_INTEGER + 1]) tools.delta(index, '{}', 'write')
  tools.delta(2, '{}', 'edit')
  assert.equal((await bridge.stream('tool')).params.index, 2)
  assert.equal(bridge.notices.some(frame => frame.params?.kind === 'tool'), false)
})

for (const end of ['socket close', 'effect cleanup']) {
  test(`pending trailing frames are disposed on ${end}`, async t => {
    const bridge = await openBridge(t)
    const tools = toolEmitter(bridge)
    tools.start()
    await bridge.stream('start')
    const live = new Set()
    const { setTimeout: set, clearTimeout: clear } = globalThis
    globalThis.setTimeout = (...args) => {
      const timer = set(...args)
      live.add(timer)
      return timer
    }
    globalThis.clearTimeout = timer => {
      live.delete(timer)
      clear(timer)
    }
    t.after(() => Object.assign(globalThis, { setTimeout: set, clearTimeout: clear }))
    for (const index of [0, 1]) {
      tools.delta(index, '{', 'write')
      tools.delta(index, '}')
    }
    assert.equal(live.size, 2)
    if (end === 'socket close') {
      bridge.peer.destroy()
      await settle(20)
    } else {
      for (const cleanup of bridge.ctx.cleanups) cleanup()
    }
    assert.equal(live.size, 0)
  })
}
