import assert from 'node:assert/strict'
import { once } from 'node:events'
import { mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { test } from 'node:test'
import { apply } from '../src/bridge/dshrs-bridge.mjs'

test('permission dispatch fences live policy, native definition and Agent identity', { timeout: 5000 }, async t => {
  const dir = await mkdtemp(join(tmpdir(), 'dsh-permission-'))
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
  const agents = new Map([['s', { status: 'idle', session: { id: 's' } }]])
  let definition = { definitionId: '@deepseek-ai/dsh-permission-presets' }
  let bundle = { sandbox: 'read-only', approval: 'ask' }
  let current = 'workspace-write'
  let removePreset = false
  let failAfterEffect = false
  const calls = []
  const presets = {
    current: () => current,
    get names() { return removePreset ? [] : ['fixture'] },
    catalog: () => ({ options: [{ value: 'fixture', name: 'Fixture' }] }),
    resolve: () => bundle,
  }
  const commands = {
    find: () => definition,
    async execute(agent, command, attachments, signal) {
      assert.equal(agent, agents.get('s'))
      assert.equal(command, '/permission fixture')
      assert.deepEqual(attachments, [])
      assert.equal(signal.aborted, false)
      calls.push(command)
      current = failAfterEffect ? 'custom' : 'fixture'
      if (failAfterEffect) throw new Error('fixture policy write failed after an earlier effect')
      return { commandId: 'native', result: { kind: 'success', text: 'preset fixture' } }
    },
  }
  const services = {
    commands, permissionPresets: presets,
    sessionProjections: { getProjections: () => ({ values: { permissions: { currentValue: current } } }) },
  }
  agents.get('s').model = { current() {} }
  const get = name => name === 'permissionPresets' ? new Proxy(services[name], {
    get: (target, key) => key === Symbol.for('cordis.original') ? target : Reflect.get(target, key),
  }) : services[name]
  apply({ agents, get, effect() {}, on() {} }, { socket })
  ;[peer] = await connected
  const lines = createInterface({ input: peer })[Symbol.asyncIterator]()
  assert.equal(JSON.parse((await lines.next()).value).method, 'bridge/ready')
  let id = 0
  async function rpc(method, params) {
    peer.write(JSON.stringify({ id: ++id, method, params: { sessionId: 's', ...params } }) + '\n')
    const frame = JSON.parse((await lines.next()).value)
    assert.equal(frame.id, id)
    return frame
  }
  async function read() {
    const { result } = await rpc('permissions/list')
    return { revision: result.revision, ...result.options[0] }
  }
  const stale = async pick => assert.match((await rpc('permissions/apply', pick)).result.rejected, /changed/)

  let pick = await read()
  bundle = { sandbox: 'danger-full-access', approval: 'ask' }
  await stale(pick) // Exact, formerly confined ID now names an unrestricted bundle.
  bundle = { sandbox: 'read-only', approval: 'ask' }
  pick = await read()
  services.permissionPresets = { ...presets }
  await stale(pick) // A remount with identical metadata still retires the read.
  services.permissionPresets = presets
  pick = await read()
  definition = { ...definition }
  await stale(pick)
  pick = await read()
  agents.set('s', { ...agents.get('s') })
  await stale(pick)
  pick = await read()
  removePreset = true
  await stale(pick)
  removePreset = false
  assert.deepEqual(calls, [])

  pick = await read()
  const { result } = await rpc('permissions/apply', pick)
  assert.equal(result.execution.commandId, 'native')
  await stale(pick) // A checked revision is single-use.
  assert.deepEqual(calls, ['/permission fixture'])

  pick = await read()
  failAfterEffect = true
  assert.match((await rpc('permissions/apply', pick)).error.message, /failed after an earlier effect/)
  const status = await rpc('session/info', { includeModel: false })
  assert.equal(status.result.permissions.currentValue, 'custom')

  // A normally running turn is not an admission fence for a live policy switch.
  failAfterEffect = false
  agents.get('s').status = 'running'
  pick = await read()
  const running = await rpc('permissions/apply', pick)
  assert.equal(running.result.execution.commandId, 'native')
  assert.deepEqual(calls, ['/permission fixture', '/permission fixture', '/permission fixture'])
})
