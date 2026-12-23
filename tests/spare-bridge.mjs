import assert from 'node:assert/strict'
import { once } from 'node:events'
import { mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { test } from 'node:test'
import { apply } from '../src/bridge/dshrs-bridge.mjs'

test('a spare waits only without active reminders and local plugins, and takes on a window', { timeout: 5000 }, async t => {
  const dir = await mkdtemp(join(tmpdir(), 'dsh-spare-'))
  const server = createServer()
  let peer
  t.after(async () => {
    peer?.destroy()
    if (server.listening) await new Promise(resolve => server.close(resolve))
    await rm(dir, { recursive: true, force: true })
  })
  const socket = join(dir, 'bridge.sock')
  server.listen(socket)
  await once(server, 'listening')
  const connected = once(server, 'connection')
  let settled = false
  let tasks = []
  const entry = (id, name) => ({ options: { id, name } })
  const bundled = [entry('llm', '@deepseek-ai/dsh-llm'), entry('dshrs-bridge', '/tmp/x/dshrs-bridge.mjs')]
  let entries = bundled
  const read = []
  const services = {
    loader: { await: async () => { settled = true }, entries: () => entries.values() },
    // Services mount while Harness boots, so none may be read before it settles.
    schedule: { catalog: async () => { assert(settled); return tasks } },
    llm: { resolveModelInfo: async (...route) => { read.push(route); throw new Error('offline') } },
  }
  apply({ agents: new Map(), get: name => services[name], effect() {}, on() {} }, { socket })
  ;[peer] = await connected
  const lines = createInterface({ input: peer })[Symbol.asyncIterator]()
  assert.equal(JSON.parse((await lines.next()).value).method, 'bridge/ready')
  async function rpc(method, params) {
    peer.write(JSON.stringify({ id: method, method, params }) + '\n')
    const frame = JSON.parse((await lines.next()).value)
    assert.equal(frame.id, method)
    return frame.result
  }
  const route = { provider: 'p', model: 'm' }

  tasks = [{ status: 'paused' }, { status: 'active' }]
  assert.deepEqual(await rpc('spare/prepare', route), { refused: 'reminders are scheduled' })
  tasks = [{ status: 'ended' }]
  for (const name of ['/home/me/plugin.mjs', './plugin.mjs', 'file:///plugin.mjs']) {
    entries = [...bundled, entry('mine', name)]
    assert.deepEqual(await rpc('spare/prepare', route), { refused: 'the profile loads a plugin from a local file' })
  }
  assert.deepEqual(read, [])
  // A listing that cannot be read is Harness's to report later.
  entries = bundled
  assert.deepEqual(await rpc('spare/prepare', route), { accepted: true })
  assert.deepEqual(read, [['p', 'm']])

  process.env.DSHRS_TEST_OLD = 'old'
  assert.deepEqual(await rpc('spare/adopt', { env: { DSHRS_TEST_OLD: null, DSHRS_TEST_NEW: 'new' } }), { accepted: true })
  assert.equal(process.env.DSHRS_TEST_OLD, undefined)
  assert.equal(process.env.DSHRS_TEST_NEW, 'new')
  delete process.env.DSHRS_TEST_NEW
})
