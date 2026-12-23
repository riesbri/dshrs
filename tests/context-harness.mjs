// Opt-in pinned-Harness contract for the context projection across a model
// switch. The footer's occupancy pair is deliberately last-wins in Harness:
// selecting a model records nothing, so `contextPressure.contextWindow` and
// `projectedTokens` keep the retired route's values until the next request is
// prepared. The frontend must not treat that pair as fresh. Once that request
// is prepared, its capacity is already recorded when the first
// `assistant/message` usage sample arrives, before `turn/end`; a read at that
// point is the fresh pair and lets the meter return without waiting.
//
//   DSHRS_PINNED_RUNTIME=target/pinned node --test tests/context-harness.mjs
//
// See tests/pinned-harness.mjs for the isolated scratch state, real embedded
// bridge and loopback provider used here. No credential or network is used.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { startMockLlm } from './mock-llm-endpoint.mjs'
import { openHarness, scratch, seedProfile, skip, turn } from './pinned-harness.mjs'

const KEY = 'sk-synthetic-context-0001'

test('a model switch keeps the previous route capacity until the next request', { skip }, async t => {
  const mock = await startMockLlm({ key: KEY })
  t.after(() => mock.close())
  const root = scratch()
  seedProfile(root, {
    'mock-gw': {
      displayName: 'Mock Gateway',
      api: 'openai-completions',
      baseURL: `${mock.url}/v1`,
      apiKeyEnv: 'MOCK_GW_API_KEY',
      models: [
        { id: 'small', contextWindow: 200_000, maxTokens: 4096 },
        { id: 'large', contextWindow: 1_000_000, maxTokens: 4096 },
      ],
    },
  })
  const harness = await openHarness(root, {
    provider: 'mock-gw',
    model: 'small',
    env: { MOCK_GW_API_KEY: KEY },
  })
  t.after(() => harness.close())

  const sessionId = 's-context-switch'
  const info = includeModel => harness.bridge.request('session/info', { sessionId, includeModel })
  const capacityRecords = () => harness.sdk.notes
    .filter(frame => frame.method === 'session.event'
      && frame.params.sessionId === sessionId
      && frame.params.event.type === 'request/context')
    .map(frame => frame.params.event.data.contextWindow)

  const firstTurn = await turn(harness, sessionId, 'first turn')
  const firstStart = firstTurn.find(event => event.type === 'turn/start')
  const firstMessage = firstTurn.find(event => event.type === 'assistant/message')
  const firstEnd = firstTurn.find(event => event.type === 'turn/end')
  assert.ok(firstStart && firstMessage && firstEnd)
  assert.equal(firstStart.data.turn, 1)
  assert.equal(firstMessage.data.turn, firstStart.data.turn)
  assert.ok(firstMessage.seq < firstEnd.seq, 'usage settles before its turn ends')
  const before = await info(true)
  assert.equal(before.current.provider, 'mock-gw')
  assert.equal(before.current.model, 'small')
  assert.equal(before.contextPressure.contextWindow, 200_000)
  assert.equal(before.model.contextWindow, 200_000)
  assert.deepEqual(capacityRecords(), [200_000])

  await harness.bridge.request('session/model', {
    sessionId,
    provider: 'mock-gw',
    model: 'large',
  })
  const meter = await info(false)
  const dashboard = await info(true)
  // The current route already names the new selection...
  assert.equal(meter.current.model, 'large')
  assert.equal(dashboard.current.model, 'large')
  // ...while the recorded occupancy pair still belongs to the retired route.
  assert.equal(meter.contextPressure.contextWindow, 200_000)
  assert.equal(meter.contextPressure.projectedTokens, before.contextPressure.projectedTokens)
  assert.equal(meter.model, undefined, 'the meter read must not pay for model metadata')
  assert.deepEqual(capacityRecords(), [200_000], 'selection alone records no capacity')
  // The dashboard can show the new capacity as a separate observation.
  assert.equal(dashboard.model.contextWindow, 1_000_000)
  assert.equal(dashboard.contextPressure.contextWindow, 200_000)

  // Drive the next turn far enough to observe the first provider usage sample.
  // At that point the new request's capacity is already recorded, so a read
  // made on the usage event is a fresh pair for the selected route.
  const from = harness.sdk.notes.length
  await harness.sdk.request('session/query', {
    sessionId,
    contentBlocks: [{ type: 'text', text: 'second turn' }],
  })
  const messageFrame = await harness.sdk.waitFor(
    (frame, index) => index >= from
      && frame.method === 'session.event'
      && frame.params.sessionId === sessionId
      && frame.params.event.type === 'assistant/message',
    'assistant/message for the second turn',
    30_000,
  )
  const message = messageFrame.params.event
  assert.ok(message.data.usage, 'assistant/message carries the provider usage sample')
  // The event names the route that produced it, and reports prompt-side
  // input. These are the two facts the frontend's early verification needs.
  assert.equal(message.data.message.source.provider, 'mock-gw')
  assert.equal(message.data.message.source.model, 'large')
  assert.equal(typeof message.data.usage.inputTokens, 'number')
  assert.ok(message.data.usage.inputTokens > 0, 'the sample reports prompt-side input')
  assert.equal(typeof message.data.usage.outputTokens, 'number')
  // Both may already have arrived in one read, so compare their order.
  const beforeUsage = harness.sdk.notes.slice(from, harness.sdk.notes.indexOf(messageFrame))
    .filter(frame => frame.method === 'session.event' && frame.params.sessionId === sessionId)
    .map(frame => frame.params.event)
  assert.ok(beforeUsage.some(event => event.type === 'turn/start'))
  assert.ok(
    !beforeUsage.some(event => event.type === 'turn/end'),
    'the usage sample arrives before turn/end',
  )
  const atUsage = await info(false)
  assert.equal(atUsage.current.model, 'large')
  assert.equal(atUsage.contextPressure.contextWindow, 1_000_000)
  assert.equal(typeof atUsage.contextPressure.projectedTokens, 'number')

  const turnEvents = harness.sdk.notes.slice(from)
    .filter(frame => frame.method === 'session.event' && frame.params.sessionId === sessionId)
    .map(frame => frame.params.event)
  const secondStart = turnEvents.find(event => event.type === 'turn/start')
  assert.ok(secondStart && secondStart.seq > firstEnd.seq, 'turns do not interleave')
  assert.ok(secondStart.data.turn > firstStart.data.turn)
  assert.equal(message.data.turn, secondStart.data.turn)
  // No earlier turn's message can appear after the later turn starts.
  const laterMessages = turnEvents.filter(event => event.type === 'assistant/message'
    && event.seq > secondStart.seq)
  assert.ok(laterMessages.every(event => event.data.turn === secondStart.data.turn))
  const context = turnEvents.find(event => event.type === 'request/context')
  assert.ok(context, 'the request records capacity before dispatch')
  assert.equal(context.data.contextWindow, 1_000_000)
  assert.ok(context.seq < message.seq, 'capacity is recorded before its usage sample')

  await harness.sdk.waitFor(
    (frame, index) => index >= from
      && frame.method === 'session.event'
      && frame.params.sessionId === sessionId
      && frame.params.event.type === 'turn/end',
    'turn/end for the second turn',
    30_000,
  )
  const after = await info(false)
  assert.equal(after.current.model, 'large')
  assert.equal(after.contextPressure.contextWindow, 1_000_000)
  assert.deepEqual(capacityRecords(), [200_000, 1_000_000])
})

test('a failed attempt reports no assistant usage and the next turn recovers', { skip }, async t => {
  const key = 'sk-synthetic-context-0002'
  const mock = await startMockLlm({ key })
  t.after(() => mock.close())
  const root = scratch()
  seedProfile(root, {
    'mock-gw': {
      displayName: 'Mock Gateway',
      api: 'openai-completions',
      baseURL: `${mock.url}/v1`,
      apiKeyEnv: 'MOCK_GW_API_KEY',
      models: [
        { id: 'small', contextWindow: 200_000, maxTokens: 4096 },
        { id: 'large', contextWindow: 1_000_000, maxTokens: 4096 },
      ],
    },
  })
  const harness = await openHarness(root, {
    provider: 'mock-gw',
    model: 'small',
    env: { MOCK_GW_API_KEY: key },
  })
  t.after(() => harness.close())
  const sessionId = 's-context-failure'
  const eventsSince = from => harness.sdk.notes.slice(from)
    .filter(frame => frame.method === 'session.event' && frame.params.sessionId === sessionId)
    .map(frame => frame.params.event)
  const endTurn = from => harness.sdk.waitFor(
    (frame, index) => index >= from
      && frame.method === 'session.event'
      && frame.params.sessionId === sessionId
      && frame.params.event.type === 'turn/end',
    'turn/end',
    30_000,
  )
  const info = () => harness.bridge.request('session/info', { sessionId, includeModel: false })

  await turn(harness, sessionId, 'first turn')
  await harness.bridge.request('session/model', {
    sessionId,
    provider: 'mock-gw',
    model: 'large',
  })

  // Make the provider reject the next request. Harness records the new
  // route's capacity, but a failed attempt settles as `assistant/attempt`
  // with no surface message and therefore no assistant/message usage.
  mock.set({ key: 'sk-wrong-key' })
  let from = harness.sdk.notes.length
  await harness.sdk.request('session/query', {
    sessionId,
    contentBlocks: [{ type: 'text', text: 'failing turn' }],
  })
  await endTurn(from)
  const failed = eventsSince(from)
  assert.ok(
    failed.some(event => event.type === 'request/context'
      && event.data.contextWindow === 1_000_000),
    'the failed request still records the selected route capacity',
  )
  assert.ok(failed.some(event => event.type === 'assistant/attempt'))
  assert.ok(
    !failed.some(event => event.type === 'assistant/message'),
    'a failed attempt has no surface assistant message',
  )
  const failedStart = failed.find(event => event.type === 'turn/start')
  const failedEnd = failed.find(event => event.type === 'turn/end')
  assert.ok(failedStart && failedEnd)
  const afterFailure = await info()
  assert.equal(afterFailure.contextPressure.contextWindow, 1_000_000)
  assert.equal(
    afterFailure.contextPressure.pressureTokens,
    0,
    'the failed attempt contributes no prompt-side pressure sample',
  )

  // The next successful turn reports fresh prompt-side usage for the route.
  mock.set({ key })
  from = harness.sdk.notes.length
  await harness.sdk.request('session/query', {
    sessionId,
    contentBlocks: [{ type: 'text', text: 'recovered turn' }],
  })
  const recovered = await harness.sdk.waitFor(
    (frame, index) => index >= from
      && frame.method === 'session.event'
      && frame.params.sessionId === sessionId
      && frame.params.event.type === 'assistant/message',
    'assistant/message after recovery',
    30_000,
  )
  const recoveredStart = eventsSince(from).find(event => event.type === 'turn/start')
  assert.ok(recoveredStart && recoveredStart.seq > failedEnd.seq)
  assert.equal(recovered.params.event.data.turn, recoveredStart.data.turn)
  assert.ok(recovered.params.event.data.usage.inputTokens > 0)
  assert.equal(recovered.params.event.data.message.source.model, 'large')
  const atUsage = await info()
  assert.equal(atUsage.contextPressure.contextWindow, 1_000_000)
  assert.ok(atUsage.contextPressure.pressureTokens > 0)
  await endTurn(from)
})

test('a failed later step contributes a zero pressure sample after a usage', { skip }, async t => {
  const key = 'sk-synthetic-context-0003'
  const mock = await startMockLlm({ key, failAfter: 1 })
  t.after(() => mock.close())
  const root = scratch()
  seedProfile(root, {
    'mock-gw': {
      displayName: 'Mock Gateway',
      api: 'openai-completions',
      baseURL: `${mock.url}/v1`,
      apiKeyEnv: 'MOCK_GW_API_KEY',
      models: [{ id: 'large', contextWindow: 1_000_000, maxTokens: 4096 }],
    },
  })
  const harness = await openHarness(root, {
    provider: 'mock-gw',
    model: 'large',
    env: { MOCK_GW_API_KEY: key },
  })
  t.after(() => harness.close())
  const sessionId = 's-context-midturn-failure'
  const eventsSince = from => harness.sdk.notes.slice(from)
    .filter(frame => frame.method === 'session.event' && frame.params.sessionId === sessionId)
    .map(frame => frame.params.event)

  // The first step answers with a tool call and prompt-side usage; the second
  // inference is scripted to 401, so the turn settles as assistant/attempt.
  const from = harness.sdk.notes.length
  await harness.sdk.request('session/query', {
    sessionId,
    contentBlocks: [{ type: 'text', text: 'MOCK_TOOL turn' }],
  })
  await harness.sdk.waitFor(
    (frame, index) => index >= from
      && frame.method === 'session.event'
      && frame.params.sessionId === sessionId
      && frame.params.event.type === 'turn/end',
    'turn/end after mid-turn failure',
    30_000,
  )
  const events = eventsSince(from)
  const usageMessage = events.find(event => event.type === 'assistant/message')
  const toolResult = events.find(event => event.type === 'tool/result')
  const attempt = events.find(event => event.type === 'assistant/attempt')
  assert.ok(usageMessage?.data.usage.inputTokens > 0)
  assert.ok(toolResult && attempt && usageMessage.seq < toolResult.seq)
  assert.ok(
    !events.some(event => event.type === 'assistant/message' && event.seq > toolResult.seq),
    'the failed second step has no surface assistant message',
  )
  const info = await harness.bridge.request('session/info', { sessionId, includeModel: false })
  assert.equal(info.contextPressure.contextWindow, 1_000_000)
  assert.equal(
    info.contextPressure.pressureTokens,
    0,
    'the failed later step resets last-wins pressure to zero',
  )
})

test('a successful compaction can project a legitimate zero', { skip }, async t => {
  const key = 'sk-synthetic-context-0004'
  const mock = await startMockLlm({ key })
  t.after(() => mock.close())
  const root = scratch()
  seedProfile(root, {
    'mock-gw': {
      displayName: 'Mock Gateway',
      api: 'openai-completions',
      baseURL: `${mock.url}/v1`,
      apiKeyEnv: 'MOCK_GW_API_KEY',
      models: [{ id: 'large', contextWindow: 1_000_000, maxTokens: 4096 }],
    },
  })
  const harness = await openHarness(root, {
    provider: 'mock-gw',
    model: 'large',
    env: { MOCK_GW_API_KEY: key },
  })
  t.after(() => harness.close())
  const sessionId = 's-context-compaction-zero'
  const info = () => harness.bridge.request('session/info', { sessionId, includeModel: false })
  const eventsSince = from => harness.sdk.notes.slice(from)
    .filter(frame => frame.method === 'session.event' && frame.params.sessionId === sessionId)
    .map(frame => frame.params.event)

  await turn(harness, sessionId, 'first prompt')
  for (let index = 0; index < 3; index += 1) {
    await turn(harness, sessionId, `long prompt ${index} ${'x'.repeat(400)}`)
  }
  const before = await info()
  assert.ok(before.contextPressure.pressureTokens > 0)
  assert.ok(before.contextPressure.projectedTokens > 0)

  const from = harness.sdk.notes.length
  await harness.sdk.request('session/query', {
    sessionId,
    contentBlocks: [{ type: 'text', text: '/compact' }],
  })
  await harness.sdk.waitFor(
    (frame, index) => index >= from
      && frame.method === 'session.event'
      && frame.params.sessionId === sessionId
      && frame.params.event.type === 'compaction/end',
    'compaction/end',
    60_000,
  )
  const summary = eventsSince(from).find(event => event.type === 'compaction/summary')
  assert.ok(summary, 'the compaction completed with a summary')
  assert.ok(summary.data.usage, 'the summary request reports its own usage')

  // The successful surface replacement clamps the projected estimate to zero
  // while the last prompt sample remains nonzero. That zero is authoritative
  // for the projection, not a failed-attempt artifact.
  const after = await info()
  assert.ok(after.contextPressure.pressureTokens > 0)
  assert.equal(after.contextPressure.projectedTokens, 0)

  await turn(harness, sessionId, 'after compaction prompt')
  const recovered = await info()
  assert.ok(recovered.contextPressure.projectedTokens > 0)
})
