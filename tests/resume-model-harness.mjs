// Opt-in pinned-Harness contract suite for restoring a session's saved model
// route when it is reopened. The model in each request is read from the
// loopback provider's body, not from the footer. See tests/pinned-harness.mjs
// for the isolation every case gets.
//
//   DSHRS_PINNED_RUNTIME=target/pinned node --test tests/resume-model-harness.mjs
import assert from 'node:assert/strict'
import fs from 'node:fs'
import { test } from 'node:test'
import { startMockLlm } from './mock-llm-endpoint.mjs'
import { openHarness, scratch, seedProfile, skip, turn } from './pinned-harness.mjs'

const KEY = 'sk-synthetic-resume-0001'
const MODELS = [
  { id: 'launch', contextWindow: 128000, maxTokens: 4096, reasoningEfforts: { high: 'high' } },
  { id: 'parent', contextWindow: 128000, maxTokens: 4096, reasoningEfforts: { high: 'high' } },
  { id: 'child', contextWindow: 128000, maxTokens: 4096, reasoningEfforts: { high: 'high' } },
]
const provider = mock => ({
  fixture: {
    displayName: 'Fixture',
    api: 'openai-completions',
    baseURL: `${mock.url}/v1`,
    apiKeyEnv: 'MOCK_KEY',
    models: MODELS,
  },
})
const headerOf = events => events.find(event => event.type === 'request/header')?.data?.header?.config
const posts = mock => mock.requests.filter(request => request.method === 'POST')

test('a reopened session reads its saved route before resume and sends that model and effort next', { skip, timeout: 60_000 }, async t => {
  const mock = await startMockLlm({ key: KEY })
  t.after(() => mock.close())
  const root = scratch()
  t.after(() => fs.rmSync(root, { recursive: true, force: true }))
  seedProfile(root, provider(mock))
  const open = () => openHarness(root, { provider: 'fixture', model: 'launch', env: { MOCK_KEY: KEY } })
  const sessionId = 's-resume-model'

  let harness = await open()
  try {
    await turn(harness, sessionId, 'first prompt on launch')
    await harness.bridge.request('session/model', {
      sessionId, provider: 'fixture', model: 'parent', reasoningEffort: 'high',
    })
    const switched = await turn(harness, sessionId, 'second prompt on parent')
    assert.equal(headerOf(switched)?.model, 'parent')
    assert.equal(posts(mock).at(-1).body.model, 'parent')
  } finally {
    await harness.close()
  }

  harness = await open()
  try {
    const saved = await harness.bridge.request('session/route', { sessionId })
    assert.deepEqual(saved, { current: { provider: 'fixture', model: 'parent', reasoningEffort: 'high' } })

    await harness.sdk.request('session/resume', { sessionId }, 60_000)
    await harness.bridge.request('session/model', {
      sessionId,
      provider: saved.current.provider,
      model: saved.current.model,
      reasoningEffort: saved.current.reasoningEffort,
    })

    const resumed = await turn(harness, sessionId, 'third prompt after reopen')
    assert.equal(headerOf(resumed)?.provider, 'fixture')
    assert.equal(headerOf(resumed)?.model, 'parent')
    assert.equal(headerOf(resumed)?.reasoningEffort, 'high')
    const request = posts(mock).at(-1)
    assert.equal(request.body.model, 'parent')
    assert.equal(request.body.reasoning_effort, 'high')
    const info = await harness.bridge.request('session/info', { sessionId, includeModel: false })
    assert.deepEqual(info.current, { provider: 'fixture', model: 'parent', reasoningEffort: 'high' })
  } finally {
    await harness.close()
  }
})

test('the saved route projection includes an unused pending selection and reports no route for an empty session', { skip, timeout: 60_000 }, async t => {
  const mock = await startMockLlm({ key: KEY })
  t.after(() => mock.close())
  const root = scratch()
  t.after(() => fs.rmSync(root, { recursive: true, force: true }))
  seedProfile(root, provider(mock))
  const open = () => openHarness(root, { provider: 'fixture', model: 'launch', env: { MOCK_KEY: KEY } })
  const pendingId = 's-resume-pending'
  const emptyId = 's-resume-empty'

  let harness = await open()
  try {
    await harness.sdk.request('session/working-directory/get', { sessionId: emptyId })
    await turn(harness, pendingId, 'first prompt on launch')
    await harness.bridge.request('session/model', {
      sessionId: pendingId, provider: 'fixture', model: 'parent', reasoningEffort: 'high',
    })
    // A pending selection with no turn after it is still durable; let the
    // process shut down through the protocol so its final append flushes.
    await harness.sdk.request('shutdown', undefined, 15_000)
  } finally {
    await harness.close()
  }

  harness = await open()
  try {
    const pending = await harness.bridge.request('session/route', { sessionId: pendingId })
    assert.deepEqual(pending, { current: { provider: 'fixture', model: 'parent', reasoningEffort: 'high' } })
    assert.deepEqual(await harness.bridge.request('session/route', { sessionId: emptyId }), { current: null })
    await assert.rejects(harness.bridge.request('session/route', { sessionId: 'missing-session' }),
      /not found/i)
  } finally {
    await harness.close()
  }
})

test('a resumed session keeps its saved effort when the launch route already matches', { skip, timeout: 60_000 }, async t => {
  const mock = await startMockLlm({ key: KEY })
  t.after(() => mock.close())
  const root = scratch()
  t.after(() => fs.rmSync(root, { recursive: true, force: true }))
  seedProfile(root, provider(mock))
  const open = () => openHarness(root, { provider: 'fixture', model: 'launch', env: { MOCK_KEY: KEY } })
  const sessionId = 's-resume-same-route'

  let harness = await open()
  try {
    await turn(harness, sessionId, 'first prompt on launch')
    await harness.bridge.request('session/model', {
      sessionId, provider: 'fixture', model: 'launch', reasoningEffort: 'high',
    })
    await turn(harness, sessionId, 'second prompt on launch high')
  } finally {
    await harness.close()
  }

  harness = await open()
  try {
    const saved = await harness.bridge.request('session/route', { sessionId })
    assert.deepEqual(saved, { current: { provider: 'fixture', model: 'launch', reasoningEffort: 'high' } })
    await harness.sdk.request('session/resume', { sessionId }, 60_000)
    const resumed = await turn(harness, sessionId, 'after same-route reopen')
    assert.equal(headerOf(resumed)?.model, 'launch')
    assert.equal(headerOf(resumed)?.reasoningEffort, 'high')
    const request = posts(mock).at(-1)
    assert.equal(request.body.model, 'launch')
    assert.equal(request.body.reasoning_effort, 'high')
  } finally {
    await harness.close()
  }
})

test('a resumed parent with a child on another model keeps the parent route and the child model', { skip, timeout: 60_000 }, async t => {
  const mock = await startMockLlm({
    key: KEY,
    toolCall: record => {
      const messages = record.body.messages ?? []
      const at = messages.findLastIndex(message => message.role === 'user'
        && JSON.stringify(message.content).includes('PARENT_DELEGATES'))
      const answered = at >= 0 && messages.slice(at).some(message => message.role === 'tool')
      if (at < 0 || answered) return undefined
      return { name: 'subagent', arguments: { description: 'worker', prompt: 'CHILD_WORKS' } }
    },
    reply: record => JSON.stringify(record.body.messages).includes('CHILD_WORKS') ? 'child reply' : 'parent reply',
  })
  t.after(() => mock.close())
  const root = scratch()
  t.after(() => fs.rmSync(root, { recursive: true, force: true }))
  seedProfile(root, provider(mock))
  const open = () => openHarness(root, { provider: 'fixture', model: 'launch', env: { MOCK_KEY: KEY } })
  const sessionId = 's-resume-mixed'

  let harness = await open()
  try {
    await turn(harness, sessionId, 'first prompt on launch')
    const described = await harness.bridge.request('settings/describe', {})
    const saved = await harness.bridge.request('settings/subagents', {
      allowed: [{ provider: 'fixture', model: 'child' }],
      default: { provider: 'fixture', model: 'child' },
      revision: described.subagents.revision,
    })
    assert.equal(saved.outcome, 'updated', JSON.stringify(saved))
    await harness.bridge.request('session/model', {
      sessionId, provider: 'fixture', model: 'parent', reasoningEffort: 'high',
    })
    await turn(harness, sessionId, 'PARENT_DELEGATES')
    for (let attempt = 0; attempt < 400; attempt += 1) {
      if (posts(mock).some(request => request.body.model === 'child'
        && JSON.stringify(request.body.messages).includes('CHILD_WORKS'))) break
      await new Promise(resolve => setTimeout(resolve, 50))
    }
    const models = posts(mock).map(request => request.body.model)
    assert.ok(models.includes('child'), `the child request used ${JSON.stringify(models)}`)
    const parentRequests = posts(mock).filter(request => JSON.stringify(request.body.messages).includes('PARENT_DELEGATES'))
    assert.ok(parentRequests.every(request => request.body.model === 'parent'),
      `parent requests used ${JSON.stringify(parentRequests.map(request => request.body.model))}`)
  } finally {
    await harness.close()
  }

  harness = await open()
  try {
    const saved = await harness.bridge.request('session/route', { sessionId })
    assert.deepEqual(saved, { current: { provider: 'fixture', model: 'parent', reasoningEffort: 'high' } })
    await harness.sdk.request('session/resume', { sessionId }, 60_000)
    await harness.bridge.request('session/model', {
      sessionId,
      provider: saved.current.provider,
      model: saved.current.model,
      reasoningEffort: saved.current.reasoningEffort,
    })
    const after = await turn(harness, sessionId, 'PARENT_AFTER_RESUME')
    assert.equal(headerOf(after)?.model, 'parent')
    assert.equal(headerOf(after)?.reasoningEffort, 'high')
    assert.equal(posts(mock).at(-1).body.model, 'parent')

    // A later child still runs on the configured subagent model.
    const before = posts(mock).length
    await turn(harness, sessionId, 'PARENT_DELEGATES_AGAIN')
    for (let attempt = 0; attempt < 400; attempt += 1) {
      if (posts(mock).slice(before).some(request => request.body.model === 'child'
        && JSON.stringify(request.body.messages).includes('CHILD_WORKS'))) break
      await new Promise(resolve => setTimeout(resolve, 50))
    }
    const later = posts(mock).slice(before).map(request => request.body.model)
    assert.ok(later.includes('child'), `the later child request used ${JSON.stringify(later)}`)
  } finally {
    await harness.close()
  }
})
