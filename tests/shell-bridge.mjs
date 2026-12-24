import assert from 'node:assert/strict'
import { once } from 'node:events'
import { mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { test } from 'node:test'
import { apply } from '../src/bridge/dshrs-bridge.mjs'

// The bridge over fake services: what it asks of the shell and when it injects.
async function open(t, { status = 'idle', result = {}, saved = true, fail } = {}) {
  const idle = Promise.withResolvers()
  const agent = {
    status, session: { id: 's' }, injected: [],
    whenIdle: () => idle.promise,
    inject(message) { assert.equal(agent.status, 'idle'); agent.injected.push(message) },
  }
  const specs = []
  const services = {
    sessions: { flush: async () => saved },
    workingDirectory: { ensure: async () => '/work' },
    shell: {
      resolve: request => request,
      async execute(spec) {
        specs.push(spec)
        if (fail !== undefined) throw new Error(fail)
        return {
          observed: { stdout: { readFrom: offset => ({ text: '', nextOffset: offset }) } },
          result: async () => ({ exitCode: 0, signal: null, aborted: false, stdout: { text: 'hi\n', truncated: false }, ...result }),
        }
      },
    },
  }
  const ctx = { agents: new Map([['s', agent]]), get: name => services[name], effect() {}, on() { return () => {} } }
  const dir = await mkdtemp(join(tmpdir(), 'dsh-shell-'))
  const server = createServer()
  let peer
  t.after(async () => {
    peer?.destroy()
    if (server.listening) await new Promise(resolve => server.close(resolve))
    await rm(dir, { recursive: true, force: true })
  })
  server.listen(join(dir, 'bridge.sock'))
  await once(server, 'listening')
  const connected = once(server, 'connection')
  apply(ctx, { socket: join(dir, 'bridge.sock') })
  ;[peer] = await connected
  const lines = createInterface({ input: peer })[Symbol.asyncIterator]()
  await lines.next()
  const run = async command => {
    peer.write(JSON.stringify({ id: 1, method: 'session/shell/run', params: { sessionId: 's', run: 1, command } }) + '\n')
    return JSON.parse((await lines.next()).value)
  }
  return { agent, specs, run, settle() { agent.status = 'idle'; idle.resolve() } }
}

test('a command runs unconfined and without a deadline, and is recorded once', { timeout: 5000 }, async t => {
  const { agent, specs, run } = await open(t)
  assert.equal((await run('echo hi')).result.output, 'hi\n')
  assert.equal(specs[0].workdir, '/work')
  assert.equal(specs[0].onExpiry, 'none')
  assert.equal(specs[0].sandboxPolicy.mode, 'danger-full-access')
  assert.equal(agent.injected.length, 1)
  const [message] = agent.injected
  assert.equal(message.source.kind, 'user-shell')
  assert.equal(message.content[1].text, 'hi\n')
  assert.match(message.content[2].text, /\[exit code: 0\]$/)
})

test('a running turn gets the result only after it ends', { timeout: 5000 }, async t => {
  const { agent, run, settle } = await open(t, { status: 'running' })
  assert.equal((await run('echo hi')).result.output, 'hi\n')
  assert.deepEqual(agent.injected, [])
  settle()
  await new Promise(resolve => { setImmediate(resolve) })
  assert.equal(agent.injected.length, 1)
})

test('what the model reads names a cut output, a signal and an empty output', { timeout: 5000 }, async t => {
  const { agent, run } = await open(t, {
    result: { exitCode: null, signal: 'SIGKILL', stdout: { text: '', truncated: true, spillPath: '/tmp/all' } },
  })
  await run('x')
  const { content } = agent.injected[0]
  assert.equal(content[1].text, '(no output)')
  assert.match(content[2].text, /full output: \/tmp\/all\]\n\[killed by signal: SIGKILL\]$/)
})

test('a result Harness did not save is reported, and a failed start records nothing', { timeout: 5000 }, async t => {
  assert.equal((await (await open(t, { saved: false })).run('x')).result.unrecorded, true)
  const failed = await open(t, { fail: 'no bash here' })
  assert.match((await failed.run('x')).error.message, /no bash here/)
  assert.deepEqual(failed.agent.injected, [])
  assert.match((await failed.run('')).error.message, /command must be/)
})
