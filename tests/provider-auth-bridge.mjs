import assert from 'node:assert/strict'
import { once } from 'node:events'
import { mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { test } from 'node:test'
import { apply } from '../src/bridge/dshrs-bridge.mjs'

async function openBridge(t, begin) {
  const dir = await mkdtemp(join(tmpdir(), 'dsh-auth-'))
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
  apply({ get: name => name === 'authorization' ? { begin } : undefined, effect() {}, on() {} }, { socket })
  ;[peer] = await connected
  peer.setTimeout(2500, () => peer.destroy())
  const lines = createInterface({ input: peer })[Symbol.asyncIterator]()
  const pending = []
  const take = async matches => {
    const index = pending.findIndex(matches)
    if (index >= 0) return pending.splice(index, 1)[0]
    for (;;) {
      const { value, done } = await lines.next()
      assert.equal(done, false, 'bridge socket closed before expected frame')
      const frame = JSON.parse(value)
      if (matches(frame)) return frame
      pending.push(frame)
    }
  }
  await take(frame => frame.method === 'bridge/ready')
  let id = 0
  return {
    request(method, params) {
      peer.write(JSON.stringify({ id: ++id, method, params }) + '\n')
      return id
    },
    response: id => take(frame => frame.id === id),
    notice: method => take(frame => frame.method === method),
    close: () => peer.destroy(),
    pending,
  }
}

function defer() {
  let resolve
  const promise = new Promise(done => { resolve = done })
  return { promise, resolve }
}

const signIn = (bridge, attempt, method) => bridge.request('providers/sign-in', {
  attempt, key: 'fixture/provider', method,
})

function onAbort(signal) {
  return signal.aborted ? Promise.resolve() : once(signal, 'abort')
}

test('cancel uses the app id before any notice or prompt and during device wait', { timeout: 5000 }, async t => {
  let started = defer()
  const commit = defer()
  const bridge = await openBridge(t, async ({ key, method, signal, interaction }) => {
    assert.equal(key, 'fixture/provider')
    started.resolve(signal)
    if (method === 'commit') {
      await commit.promise
      return { status: 'authorized' }
    }
    if (method === 'device') interaction.notify({ url: 'https://example.invalid/device', code: 'FAKE' })
    await onAbort(signal)
    interaction.notify({ message: 'delayed after cancellation' })
    await assert.rejects(interaction.prompt({ kind: 'text', message: 'delayed prompt' }))
    return { status: 'cancelled' }
  })

  const first = signIn(bridge, 23, 'before-prompt')
  const firstSignal = await started.promise
  const cancel = bridge.request('providers/cancel', { attempt: 23 })
  assert.deepEqual((await bridge.response(cancel)).result, { attempt: 23, accepted: true })
  assert.deepEqual((await bridge.response(first)).result, { attempt: 23, status: 'cancelled' })
  assert.equal(firstSignal.aborted, true)

  started = defer()
  const second = signIn(bridge, 24, 'device')
  const secondSignal = await started.promise
  assert.deepEqual((await bridge.notice('auth/notice')).params, {
    attempt: 24, url: 'https://example.invalid/device', code: 'FAKE',
  })
  const staleCancel = bridge.request('providers/cancel', { attempt: 23 })
  assert.deepEqual((await bridge.response(staleCancel)).result, { attempt: 23, accepted: true })
  assert.equal(secondSignal.aborted, false)
  const secondCancel = bridge.request('providers/cancel', { attempt: 24 })
  assert.deepEqual((await bridge.response(secondCancel)).result, { attempt: 24, accepted: true })
  assert.deepEqual((await bridge.response(second)).result, { attempt: 24, status: 'cancelled' })
  assert.equal(secondSignal.aborted, true)

  started = defer()
  const third = signIn(bridge, 25, 'commit')
  await started.promise
  const lateCancel = bridge.request('providers/cancel', { attempt: 25 })
  assert.deepEqual((await bridge.response(lateCancel)).result, { attempt: 25, accepted: true })
  commit.resolve()
  assert.deepEqual((await bridge.response(third)).result, { attempt: 25, status: 'authorized' })
  assert.deepEqual(bridge.pending, [])
})

test('prompt withdrawal and answers are scoped to both attempt and prompt', { timeout: 5000 }, async t => {
  const withdraw = new AbortController()
  let firstInteraction
  const bridge = await openBridge(t, async ({ method, interaction }) => {
    if (method === 'withdraw') {
      firstInteraction = interaction
      await assert.rejects(interaction.prompt({ kind: 'text', message: 'withdraw me', signal: withdraw.signal }), /withdrawn/)
      return { status: 'cancelled' }
    }
    assert.equal(await interaction.prompt({ kind: 'text', message: 'fixture prompt' }), 'fixture answer')
    return { status: 'authorized' }
  })
  const first = signIn(bridge, 31, 'withdraw')
  assert.equal((await bridge.notice('auth/prompt')).params.prompt, 1)
  const overlap = signIn(bridge, 32, 'overlap')
  assert.match((await bridge.response(overlap)).error.message, /already pending/)
  withdraw.abort()
  assert.deepEqual((await bridge.notice('auth/prompt-withdrawn')).params, { attempt: 31, prompt: 1 })
  assert.deepEqual((await bridge.response(first)).result, { attempt: 31, status: 'cancelled' })

  const second = signIn(bridge, 33, 'answer')
  assert.deepEqual((await bridge.notice('auth/prompt')).params, {
    attempt: 33, prompt: 1, kind: 'text', message: 'fixture prompt',
  })
  firstInteraction.notify({ message: 'stale URL', url: 'https://example.invalid/stale' })
  await assert.rejects(firstInteraction.prompt({ kind: 'text', message: 'stale prompt' }), /no longer active/)
  const stale = bridge.request('providers/answer', { attempt: 31, prompt: 1, value: 'stale answer' })
  const staleError = (await bridge.response(stale)).error
  assert.match(staleError.message, /no longer waiting/)
  assert.deepEqual(staleError.data, { attempt: 31 })
  const answer = bridge.request('providers/answer', { attempt: 33, prompt: 1, value: 'fixture answer' })
  assert.deepEqual((await bridge.response(answer)).result, { attempt: 33, prompt: 1, accepted: true })
  assert.deepEqual((await bridge.response(second)).result, { attempt: 33, status: 'authorized' })
  const replay = signIn(bridge, 33, 'answer')
  assert.match((await bridge.response(replay)).error.message, /already used/)
  assert.deepEqual(bridge.pending, [])
})

test('closing the bridge withdraws a pending authorization and its prompt', { timeout: 5000 }, async t => {
  const stopped = defer()
  const bridge = await openBridge(t, async ({ signal, interaction }) => {
    try {
      await assert.rejects(interaction.prompt({ kind: 'text', message: 'waiting without a prompt-local signal' }), /withdrawn/)
      assert.equal(signal.aborted, true)
      stopped.resolve()
    } catch (error) {
      stopped.resolve(error)
      throw error
    }
    return { status: 'cancelled' }
  })
  signIn(bridge, 42, 'disconnect')
  assert.deepEqual((await bridge.notice('auth/prompt')).params, {
    attempt: 42, prompt: 1, kind: 'text', message: 'waiting without a prompt-local signal',
  })
  bridge.close()
  assert.equal(await stopped.promise, undefined)
})
