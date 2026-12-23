import assert from 'node:assert/strict'
import { once } from 'node:events'
import { mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { test } from 'node:test'
import { apply } from '../src/bridge/dshrs-bridge.mjs'

const message = (id, kind = 'user', extra = {}) => ({ id, role: 'user', content: [{ type: 'text', text: 'same text' }], source: { kind, ...extra } })

// A fake Inbox with the pinned lookup semantics: remove(id) finds an identity
// in either list and reports whether it was still pending. `onRemove` runs
// synchronously after each removal, like Harness's event listeners do.
function fakeAgent(nextTurn, nextStep = []) {
  const inbox = {
    nextTurn: [...nextTurn],
    nextStep: [...nextStep],
    removed: [],
    onRemove: undefined,
    failAt: undefined,
    clear() { throw new Error('Inbox.clear must never be called') },
    remove(id) {
      if (inbox.failAt === id) throw new Error('session log append failed')
      for (const target of ['nextTurn', 'nextStep']) {
        const index = inbox[target].findIndex(entry => entry.id === id)
        if (index < 0) continue
        inbox[target] = inbox[target].toSpliced(index, 1)
        inbox.removed.push(id)
        inbox.onRemove?.(id)
        return true
      }
      return false
    },
  }
  return { status: 'running', session: { id: 's' }, inbox }
}

async function open(t, agents, services = {}) {
  const ctx = {
    agents,
    get: name => services[name],
    effect() {},
    on() { return () => {} },
  }
  const dir = await mkdtemp(join(tmpdir(), 'dsh-queue-'))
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
  const lines = createInterface({ input: peer })[Symbol.asyncIterator]()
  assert.equal(JSON.parse((await lines.next()).value).method, 'bridge/ready')
  let id = 0
  return async (params, method = 'session/queue/clear') => {
    peer.write(JSON.stringify({ id: ++id, method, params }) + '\n')
    const frame = JSON.parse((await lines.next()).value)
    assert.equal(frame.id, id)
    return frame
  }
}

test('queue clear removes only pending user prompts, by identity, and keeps survivors in order', { timeout: 5000 }, async t => {
  // Seven entries, more than the three rows the composer shows; identical
  // text under distinct identities; injected context interleaved; a steer.
  const agent = fakeAgent([
    message('u1'), message('sys', 'system'), message('u2'), message('goal', 'goal'),
    message('u3'), message('u4'), message('retry', 'retry'), message('u5'),
  ], [message('steer')])
  const clear = await open(t, new Map([['s', agent]]))
  assert.deepEqual((await clear({ sessionId: 's' })).result, { cleared: 5, missing: 0 })
  assert.deepEqual(agent.inbox.removed, ['u1', 'u2', 'u3', 'u4', 'u5'])
  assert.deepEqual(agent.inbox.nextTurn.map(entry => entry.id), ['sys', 'goal', 'retry'])
  assert.deepEqual(agent.inbox.nextStep.map(entry => entry.id), ['steer'])
  // Repeating is safe and reports nothing to clear.
  assert.deepEqual((await clear({ sessionId: 's' })).result, { cleared: 0, missing: 0 })
  assert.deepEqual(agent.inbox.nextStep.map(entry => entry.id), ['steer'])
})

test('queue clear never removes a claimed entry or one that arrives after its snapshot', { timeout: 5000 }, async t => {
  const agent = fakeAgent([message('a'), message('b'), message('c')])
  agent.inbox.onRemove = id => {
    if (id !== 'a') return
    // A turn claims `b` without a cancel, and a new prompt is queued.
    agent.inbox.nextTurn = agent.inbox.nextTurn.filter(entry => entry.id !== 'b')
    agent.inbox.nextTurn = [...agent.inbox.nextTurn, message('late')]
  }
  const clear = await open(t, new Map([['s', agent]]))
  assert.deepEqual((await clear({ sessionId: 's' })).result, { cleared: 2, missing: 1 })
  assert.deepEqual(agent.inbox.removed, ['a', 'c'])
  assert.deepEqual(agent.inbox.nextTurn.map(entry => entry.id), ['late'])

  // An entry that became a steer (same identity, next-step) is no longer a
  // queued prompt: it is counted missing, never removed from next-step.
  const moved = fakeAgent([message('x'), message('y')])
  moved.inbox.onRemove = id => {
    if (id !== 'x') return
    const [y] = moved.inbox.nextTurn
    moved.inbox.nextTurn = []
    moved.inbox.nextStep = [y]
  }
  const clearMoved = await open(t, new Map([['s', moved]]))
  assert.deepEqual((await clearMoved({ sessionId: 's' })).result, { cleared: 1, missing: 1 })
  assert.deepEqual(moved.inbox.nextStep.map(entry => entry.id), ['y'])
})

test('a failed removal reports the confirmed count and stops without broadening', { timeout: 5000 }, async t => {
  const agent = fakeAgent([message('a'), message('b'), message('c')])
  agent.inbox.failAt = 'b'
  const clear = await open(t, new Map([['s', agent]]))
  assert.deepEqual((await clear({ sessionId: 's' })).result,
    { cleared: 1, missing: 0, error: 'session log append failed' })
  assert.deepEqual(agent.inbox.nextTurn.map(entry => entry.id), ['b', 'c'])
})

test('removed Remote prompts retire their upload receipts; SDK prompts have none', { timeout: 5000 }, async t => {
  const agent = fakeAgent([message('sdk'), message('remote', 'user', { rpcId: 'rpc-1' }), message('retry', 'retry', { rpcId: 'rpc-2' })])
  const retired = []
  const clear = await open(t, new Map([['s', agent]]), {
    fileUploads: { retirePrompt: (owner, rpcId) => retired.push([owner, rpcId]) },
  })
  assert.deepEqual((await clear({ sessionId: 's' })).result, { cleared: 2, missing: 0 })
  assert.deepEqual(retired, [[agent, 'rpc-1']])
  assert.deepEqual(agent.inbox.nextTurn.map(entry => entry.id), ['retry'])
})

test('queue clear targets only a live session; a fresh unmaterialized one has nothing queued', { timeout: 5000 }, async t => {
  const clear = await open(t, new Map())
  assert.match((await clear({ sessionId: 'gone' })).error.message, /no live session "gone"/)
  assert.match((await clear({})).error.message, /no live session/)
  assert.deepEqual((await clear({ sessionId: 'fresh', allowUnmaterialized: true })).result, { cleared: 0, missing: 0 })
})

test('without an upload service a Remote prompt and later entries stay queued', { timeout: 5000 }, async t => {
  const agent = fakeAgent([message('sdk-1'), message('remote', 'user', { rpcId: 'rpc-1' }), message('sdk-2')])
  const clear = await open(t, new Map([['s', agent]]))
  const frame = await clear({ sessionId: 's' })
  assert.equal(frame.error, undefined, 'the confirmed removal is reported, not a rejection')
  assert.deepEqual(frame.result,
    { cleared: 1, missing: 0, error: 'upload cleanup is unavailable in this Harness profile' })
  assert.deepEqual(agent.inbox.removed, ['sdk-1'])
  assert.deepEqual(agent.inbox.nextTurn.map(entry => entry.id), ['remote', 'sdk-2'])
})

test('SDK prompts without an rpcId clear without an upload service', { timeout: 5000 }, async t => {
  const agent = fakeAgent([message('a'), message('b')])
  const clear = await open(t, new Map([['s', agent]]), { fileUploads: {} })
  assert.deepEqual((await clear({ sessionId: 's' })).result, { cleared: 2, missing: 0 })
  assert.deepEqual(agent.inbox.nextTurn, [])
})

test('an upload cleanup failure keeps the confirmed removal counted and stops',{ timeout: 5000 }, async t => {
  const agent = fakeAgent([message('remote', 'user', { rpcId: 'rpc-1' }), message('next')])
  const clear = await open(t, new Map([['s', agent]]), {
    fileUploads: { retirePrompt() { throw new Error('cleanup failed') } },
  })
  const frame = await clear({ sessionId: 's' })
  assert.equal(frame.error, undefined, 'a confirmed removal is never reported as a rejection')
  assert.deepEqual(frame.result, { cleared: 1, missing: 0, error: 'cleanup failed', cleanup: true })
  assert.deepEqual(agent.inbox.removed, ['remote'])
  assert.deepEqual(agent.inbox.nextTurn.map(entry => entry.id), ['next'])
})

const RECALL = 'session/queue/recall'
const said = (id, text, extra) => ({ ...message(id, 'user', extra), content: [{ type: 'text', text }] })

test('recall returns text prompts in order and withdraws only the named steers', { timeout: 5000 }, async t => {
  const agent = fakeAgent([
    said('a', 'first'), message('sys', 'system'),
    { ...said('pic', 'look'), content: [{ type: 'text', text: 'look' }, { type: 'image' }] },
    said('remote', 'elsewhere', { rpcId: 'rpc-1' }), said('b', 'second'),
  ], [said('mine', 'steer'), said('other', 'steer'), message('goal', 'goal')])
  const call = await open(t, new Map([['s', agent]]))
  const frame = await call({ sessionId: 's', steers: ['mine', 'goal', 'b', 'gone'] }, RECALL)
  assert.deepEqual(frame.result, { texts: ['first', 'second'], steers: 1, kept: 2 })
  assert.deepEqual(agent.inbox.nextTurn.map(entry => entry.id), ['sys', 'pic', 'remote'])
  assert.deepEqual(agent.inbox.nextStep.map(entry => entry.id), ['other', 'goal'])
  assert.deepEqual((await call({ sessionId: 's' }, RECALL)).result, { texts: [], steers: 0, kept: 2 })
  assert.match((await call({ sessionId: 'gone' }, RECALL)).error.message, /no live session/)
})

test('a recall that stops part-way still returns what it removed', { timeout: 5000 }, async t => {
  const agent = fakeAgent([said('a', 'first'), said('b', 'second')])
  agent.inbox.failAt = 'b'
  const call = await open(t, new Map([['s', agent]]))
  assert.deepEqual((await call({ sessionId: 's' }, RECALL)).result,
    { texts: ['first'], steers: 0, kept: 0, error: 'session log append failed' })
  assert.deepEqual(agent.inbox.nextTurn.map(entry => entry.id), ['b'])
})

test('a prompt claimed during a recall is not returned', { timeout: 5000 }, async t => {
  const agent = fakeAgent([said('a', 'first'), said('b', 'second')])
  agent.inbox.onRemove = () => { agent.inbox.nextTurn = [] }
  const call = await open(t, new Map([['s', agent]]))
  assert.deepEqual((await call({ sessionId: 's' }, RECALL)).result, { texts: ['first'], steers: 0, kept: 0 })
})

test('file completion passes through Harness paths and nothing else', { timeout: 5000 }, async t => {
  const agent = fakeAgent([])
  const asked = []
  const call = await open(t, new Map([['s', agent]]), {
    fileReferences: {
      list: async (owner, query, signal) => {
        asked.push([owner, query, signal instanceof AbortSignal])
        return [{ path: 'src', kind: 'directory', extra: 1 }, { path: 'a.rs', kind: 'file' }]
      },
    },
  })
  assert.deepEqual((await call({ sessionId: 's', query: 's' }, 'files/complete')).result,
    { files: [{ path: 'src', kind: 'directory' }, { path: 'a.rs', kind: 'file' }] })
  assert.deepEqual(asked, [[agent, 's', true]])
  const without = await open(t, new Map([['s', agent]]))
  assert.ok((await without({ sessionId: 's', query: '' }, 'files/complete')).error)
})
