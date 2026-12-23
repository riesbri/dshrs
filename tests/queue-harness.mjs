// Opt-in pinned-Harness contract suite for `/queue clear`.
//
//   DSHRS_PINNED_RUNTIME=target/pinned node --test tests/queue-harness.mjs
//
// The SDK profile mounts no session controller, so the bridge's
// `session/queue/clear` removes the queued user prompts through the live
// Agent's Inbox.remove. A loopback endpoint (tests/mock-llm-endpoint.mjs)
// gates the running turn's first model request so prompts queue behind it;
// see tests/pinned-harness.mjs for the isolation every case gets.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { startMockLlm } from './mock-llm-endpoint.mjs'
import { openHarness, scratch, seedProfile, skip, turn } from './pinned-harness.mjs'

const KEY = 'sk-synthetic-queue-0001'
// A 1×1 PNG, so the queued image prompt is a real durable attachment.
const PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=='
const route = url => ({
  displayName: 'Mock Gateway', api: 'openai-completions', baseURL: `${url}/v1`, apiKeyEnv: 'MOCK_GW_API_KEY',
  models: [{ id: 'mock/alpha', contextWindow: 200000, maxTokens: 4096, input: ['text', 'image'] }],
})

const sessionEvents = (harness, sessionId, from) => harness.sdk.notes.slice(from)
  .filter(frame => frame.method === 'session.event' && frame.params.sessionId === sessionId)
  .map(frame => frame.params.event)

const text = message => (message.content ?? []).map(block => block.text ?? '').join('')
const prompt = (text, ...rest) => ({ contentBlocks: [{ type: 'text', text }, ...rest] })

function filesUnder(dir) {
  return fs.readdirSync(dir, { withFileTypes: true, recursive: true })
    .filter(entry => entry.isFile()).map(entry => path.join(entry.parentPath, entry.name))
}

test('clear withdraws only the queued user prompts; the active turn and later prompts run', { skip }, async t => {
  const mock = await startMockLlm({ key: KEY })
  const root = scratch()
  seedProfile(root, { 'mock-gw': route(mock.url) })
  t.after(() => mock.close())
  const harness = await openHarness(root, { provider: 'mock-gw', model: 'mock/alpha', env: { MOCK_GW_API_KEY: KEY } })
  t.after(() => harness.close())
  const sessionId = 's-queue-clear'
  await turn(harness, sessionId, 'warm up')

  // Hold the first model request of A's turn until the queue has been cleared.
  let release
  const opened = new Promise(resolve => {
    mock.set({ gate: record => {
      if (release !== undefined || !JSON.stringify(record.body).includes('alpha-active')) return undefined
      resolve()
      return new Promise(done => { release = done })
    } })
  })
  const before = harness.sdk.notes.length
  await harness.sdk.request('session/query', { sessionId, ...prompt('alpha-active') })
  await opened

  // B and an image prompt C (identical text, distinct identities) queue
  // behind A; a steer joins A at its next step.
  await harness.sdk.request('session/query', { sessionId, ...prompt('bravo-queued') })
  await harness.sdk.request('session/query', { sessionId,
    ...prompt('bravo-queued', { type: 'image', data: PNG, mimeType: 'image/png' }) })
  assert.deepEqual(await harness.bridge.request('session/steer', { sessionId, text: 'steer-kept' }), { accepted: true })
  // The steer's reply came over the bridge; the SDK's events may still be on their way.
  const inserted = () => sessionEvents(harness, sessionId, before)
    .filter(event => event.type === 'agent/inbox/spliced' && event.data.target === 'next-turn')
    .flatMap(event => event.data.inserted).filter(message => text(message) === 'bravo-queued')
  await harness.sdk.waitFor(() => inserted().length >= 2, 'both queued prompts')
  const queued = inserted()
  assert.equal(queued.length, 2)
  assert.notEqual(queued[0].id, queued[1].id)
  const image = queued[1].content.find(block => block.type === 'image').attachment
  const digest = image.attachmentId.replace(/^sha256:/, '')
  // Harness's own temporary files may vanish between being listed and read.
  const stored = () => filesUnder(root).filter(file => !file.endsWith('.tmp'))
    .filter(file => fs.readFileSync(file).includes(digest) || path.basename(file).includes(digest))
  const beforeClear = stored().length

  const cleared = harness.sdk.notes.length
  assert.deepEqual(await harness.bridge.request('session/queue/clear', { sessionId }), { cleared: 2, missing: 0 })
  // Two durable `canceled` next-turn splices reach the SDK; the steer is untouched.
  await harness.sdk.waitFor(() => sessionEvents(harness, sessionId, cleared)
    .filter(event => event.data?.outcome === 'canceled').length === 2, 'two canceled splices')
  const splices = sessionEvents(harness, sessionId, cleared).filter(event => event.type === 'agent/inbox/spliced')
  assert.deepEqual(splices.map(event => event.data),
    [{ target: 'next-turn', start: 0, removedCount: 1, inserted: [], outcome: 'canceled' },
      { target: 'next-turn', start: 0, removedCount: 1, inserted: [], outcome: 'canceled' }])
  // Repeating is safe.
  assert.deepEqual(await harness.bridge.request('session/queue/clear', { sessionId }), { cleared: 0, missing: 0 })
  // A prompt queued after the clear is not part of it.
  await harness.sdk.request('session/query', { sessionId, ...prompt('delta-later') })

  release()
  // A finishes normally, then the later prompt runs; B and C never do.
  const endOf = target => harness.sdk.waitFor((frame, index) => index >= before && frame.method === 'session.event'
    && frame.params.sessionId === sessionId && frame.params.event.type === 'user/message'
    && text(frame.params.event.data) === target, target, 60_000)
  await endOf('delta-later')
  await harness.sdk.waitFor(() => sessionEvents(harness, sessionId, before)
    .filter(event => event.type === 'turn/end').length === 2, 'both turns ended', 60_000)
  const events = sessionEvents(harness, sessionId, before)
  const ends = events.filter(event => event.type === 'turn/end')
  assert.deepEqual(ends.map(event => event.data.reason.kind), ['completed', 'completed'])
  const users = events.filter(event => event.type === 'user/message').map(event => text(event.data))
    .filter(line => !line.startsWith('<system-reminder>') && !line.startsWith('Time sampled'))
  assert.deepEqual(users, ['alpha-active', 'steer-kept', 'delta-later'])
  assert.equal(events.some(event => event.type === 'agent/inbox/claimed' && text(event.data.message) === 'bravo-queued'), false)
  assert.equal(mock.requests.some(request => JSON.stringify(request.body ?? '').includes('bravo-queued')), false,
    'no cleared prompt reached the model')

  // The durable history agrees: no executed B/C, only the canceled splices.
  const history = await harness.bridge.request('session/history', { sessionId })
  assert.equal(history.events.some(event => event.type === 'user/message' && text(event.data) === 'bravo-queued'), false)
  assert.equal(history.events.filter(event => event.data?.outcome === 'canceled').length, 2)
  // Withdrawing the prompt deletes nothing from the content-addressed store.
  assert.ok(beforeClear > 0, 'the queued image is stored')
  assert.equal(stored().length, beforeClear)
})

test('clear never touches another session or an unknown one', { skip }, async t => {
  const mock = await startMockLlm({ key: KEY })
  const root = scratch()
  seedProfile(root, { 'mock-gw': route(mock.url) })
  t.after(() => mock.close())
  const harness = await openHarness(root, { provider: 'mock-gw', model: 'mock/alpha', env: { MOCK_GW_API_KEY: KEY } })
  t.after(() => harness.close())
  await turn(harness, 's-one', 'one')
  await assert.rejects(harness.bridge.request('session/queue/clear', { sessionId: 's-missing' }), /no live session/)
  assert.deepEqual(await harness.bridge.request('session/queue/clear', { sessionId: 's-fresh', allowUnmaterialized: true }),
    { cleared: 0, missing: 0 })
  assert.deepEqual(await harness.bridge.request('session/queue/clear', { sessionId: 's-one' }), { cleared: 0, missing: 0 })
  await turn(harness, 's-one', 'still works')
})
