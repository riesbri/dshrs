import assert from 'node:assert/strict'
import { once } from 'node:events'
import { mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { test } from 'node:test'
import { apply } from '../src/bridge/dshrs-bridge.mjs'

// `session/compaction/cancel` targets one open standalone compaction of one
// live Agent, and nothing else: no running turn, no automatic attempt inside a
// turn, no ended attempt and no replacement Agent under the same session id.
test('compaction cancel aborts only the exact open standalone attempt', { timeout: 5000 }, async t => {
  const listeners = new Map()
  const emit = (event, ...args) => { for (const listener of listeners.get(event) ?? []) listener(...args) }
  const cancels = []
  const agentFor = id => {
    const agent = {
      status: 'idle',
      session: { id },
      cancel(cause, options) { cancels.push({ agent, cause, options }) },
    }
    return agent
  }
  const agents = new Map([['s', agentFor('s')], ['other', agentFor('other')]])
  const ctx = {
    agents,
    get() {},
    effect() {},
    on(event, listener) {
      const set = listeners.get(event) ?? new Set()
      set.add(listener)
      listeners.set(event, set)
      return () => set.delete(listener)
    },
  }
  const dir = await mkdtemp(join(tmpdir(), 'dsh-compaction-'))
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
  async function cancel(compactionId, sessionId = 's') {
    peer.write(JSON.stringify({ id: ++id, method: 'session/compaction/cancel', params: { sessionId, compactionId } }) + '\n')
    const frame = JSON.parse((await lines.next()).value)
    assert.equal(frame.id, id)
    return frame
  }
  const event = (agent, type, data) => emit('session/event', agent.session, { type, data })
  const not = compactionId => ({ compactionId, cancelled: false })

  // Nothing open: a no-op, however often.
  assert.deepEqual((await cancel('c1')).result, not('c1'))
  assert.deepEqual((await cancel('c1')).result, not('c1'))
  assert.equal(cancels.length, 0)

  // An automatic attempt inside a turn is the turn's; interrupt owns it.
  const s = agents.get('s')
  event(s, 'compaction/start', { compactionId: 'auto', turn: 3 })
  assert.deepEqual((await cancel('auto')).result, not('auto'))
  event(s, 'compaction/end', { compactionId: 'auto', turn: 3 })

  // A standalone attempt: only its own id, only its own session.
  event(s, 'compaction/start', { compactionId: 'c1', sourceCommandId: 'cmd-1', turn: null })
  assert.deepEqual((await cancel('c0')).result, not('c0'))
  assert.deepEqual((await cancel('c1', 'other')).result, not('c1'))
  assert.equal(cancels.length, 0)
  // Belt and braces: a running Agent is never cancelled through this path.
  s.status = 'running'
  assert.deepEqual((await cancel('c1')).result, not('c1'))
  s.status = 'idle'
  assert.equal(cancels.length, 0)

  assert.deepEqual((await cancel('c1')).result, { compactionId: 'c1', cancelled: true })
  assert.equal(cancels.length, 1)
  assert.equal(cancels[0].agent, s)
  // The same cause and inbox-preserving option the turn interrupt uses.
  assert.deepEqual(cancels[0].cause, { kind: 'user' })
  assert.deepEqual(cancels[0].options, { keepInbox: true })
  // Repeating it while still open is harmless (Harness keeps the first cause).
  assert.deepEqual((await cancel('c1')).result, { compactionId: 'c1', cancelled: true })

  // Once it ended, the same id cancels nothing.
  event(s, 'compaction/end', { compactionId: 'c1', sourceCommandId: 'cmd-1', turn: null, error: 'Request aborted' })
  cancels.length = 0
  assert.deepEqual((await cancel('c1')).result, not('c1'))

  // A replacement Agent for the same session id is never the old attempt's target.
  event(s, 'compaction/start', { compactionId: 'c2', turn: null })
  const replacement = agentFor('s')
  agents.set('s', replacement)
  assert.deepEqual((await cancel('c2')).result, not('c2'))
  assert.equal(cancels.length, 0)

  // Malformed and unknown targets are refused, not guessed.
  assert.match((await cancel('')).error.message, /compactionId must be a non-empty string/)
  assert.match((await cancel('c2', 'missing')).error.message, /no live session "missing"/)
  assert.equal(cancels.length, 0)
})
