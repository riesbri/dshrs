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

test('a failed sign-in shows neither the issuer reply nor what the user typed', { timeout: 5000 }, async t => {
  const reply = '{"access_token":"tok-secret"}'
  // The shapes pinned pi-ai uses, and what may stay of each.
  const failures = [
    [`Kimi Code token exchange response missing fields: ${reply}`, 'Kimi Code token exchange response missing fields'],
    [`Token exchange returned invalid JSON. url=https://example.invalid; body=${reply}\n; details=x`, 'url=https://example.invalid;'],
    [`Token exchange request failed. url=https://example.invalid; details=Error: tok-secret`, 'Token exchange request failed'],
    [`Invalid Meta device authorization response: ${reply}`, 'Invalid Meta device authorization response'],
    [`OpenAI Codex token poll failed (400): ${reply}`, 'token poll failed (400)'],
    [`OpenAI Codex device code request failed with status 400: ${reply}`, 'with status 400'],
    ['Kimi Code device authorization failed with status 400: tok-secret', 'with status 400'],
    ['Kimi Code device token request failed with status 500: tok-secret', 'with status 500'],
    [`OpenAI OAuth token request failed (400): ${reply}`, 'request failed (400)'],
    ['OpenRouter OAuth key exchange failed (HTTP 400): tok-secret', '(HTTP 400)'],
    ['Meta session expired (status 401). Run `/login meta` to sign in again.: tok-secret', '(status 401)'],
    ['Meta API key mint failed with status 401: tok-secret', 'with status 401'],
    ['400 Bad Request: tok-secret', '400 Bad Request'],
    ['Could not load Radius OAuth config from https://example.invalid: 500 tok-secret', 'https://example.invalid'],
    ['Google token exchange: 400 invalid_grant tok-secret', 'invalid_grant'],
    [`Unexpected token 't', "tok-secret" is not valid JSON`, 'not valid JSON', true],
  ]
  const bridge = await openBridge(t, async ({ method, interaction }) => {
    if (method === 'typed') throw new Error(`code ${await interaction.prompt({ kind: 'text', message: 'code' })} was refused`)
    throw new Error(failures[Number(method)][0])
  })
  let attempt = 0
  for (const [index, [, kept, whole]] of failures.entries()) {
    const { error } = await bridge.response(signIn(bridge, ++attempt, String(index)))
    assert.equal(error.message.includes('tok-secret'), false, error.message)
    assert.ok(error.message.includes(kept), error.message)
    if (!whole) assert.match(error.message, /\[details not shown\]$/)
  }
  const typed = signIn(bridge, ++attempt, 'typed')
  const { params } = await bridge.notice('auth/prompt')
  await bridge.response(bridge.request('providers/answer', { attempt, prompt: params.prompt, value: 'typed-secret' }))
  assert.equal((await bridge.response(typed)).error.message, 'code [redacted] was refused')
})

test('a failure without a reply is shown whole', { timeout: 5000 }, async t => {
  const message = 'Port 1455 is in use, probably by an unfinished login. Cancel that login and try again.'
  const bridge = await openBridge(t, async () => { throw new Error(message) })
  assert.equal((await bridge.response(signIn(bridge, 1, 'x'))).error.message, message)
})

test('a result that cannot be serialized answers with an error instead of ending Harness', { timeout: 5000 }, async t => {
  const bridge = await openBridge(t, async () => ({ status: 1n }))
  const { error } = await bridge.response(signIn(bridge, 1, 'x'))
  assert.match(error.message, /BigInt/)
})
