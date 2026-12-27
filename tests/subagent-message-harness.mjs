// Opt-in pinned-Harness contract suite: messages to subagents, how their runs
// end, and cancelling a background workflow (docs/adr/0028).
//
//   DSHRS_PINNED_RUNTIME=target/pinned node --test tests/subagent-message-harness.mjs
//
// A scripted loopback model holds each child until the test releases it.
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { startMockLlm } from './mock-llm-endpoint.mjs'
import { openHarness, scratch, seedProfile, skip } from './pinned-harness.mjs'

const SESSION = 's-message'
const seen = record => JSON.stringify(record.body?.messages ?? '')

/** A Harness whose first reply makes `call`; children answer once `release` ran. */
async function lead(t, call) {
  let release
  const held = new Promise(resolve => { release = resolve })
  let called = false
  const isChild = record => seen(record).includes('CHILD_TASK') && !seen(record).includes('LEAD_GO')
  const llm = await startMockLlm({
    gate: record => isChild(record) && !seen(record).includes('and the tests') ? held : undefined,
    reply: record => isChild(record) ? `child read ${seen(record).includes('and the tests') ? 'the message' : 'the task'}` : 'lead is done',
    toolCall: record => {
      if (isChild(record) || called || !seen(record).includes('LEAD_GO')) return undefined
      called = true
      return { id: 'lead-1', ...call }
    },
  })
  t.after(() => { release(); return llm.close() })
  const root = scratch()
  seedProfile(root, { probe: {
    api: 'openai-completions', baseURL: `${llm.url}/v1`, apiKeyEnv: 'SYNTHETIC_KEY',
    models: [{ id: 'lead', contextWindow: 200000, maxTokens: 4096 }],
  } })
  const harness = await openHarness(root, { provider: 'probe', model: 'lead', env: { SYNTHETIC_KEY: 'synthetic' } })
  t.after(() => harness.close())
  const work = (method, params = {}) => harness.bridge.request(`work/${method}`, { sessionId: SESSION, ...params })
  const until = async (read, label) => {
    for (const end = Date.now() + 20_000; ;) {
      const found = await read()
      if (found) return found
      assert.ok(Date.now() < end, `timed out waiting for ${label}`)
      await new Promise(resolve => setTimeout(resolve, 25))
    }
  }
  await harness.sdk.request('session/query', { sessionId: SESSION, contentBlocks: [{ type: 'text', text: 'LEAD_GO' }] })
  await work('watch', { active: true })
  const turns = () => harness.sdk.notes.filter(frame => frame.method === 'session.event'
    && frame.params.sessionId === SESSION && frame.params.event.type === 'turn/start').length
  return { harness, llm, work, until, release, turns }
}

const subagent = { name: 'subagent', arguments: { description: 'scout', prompt: 'CHILD_TASK look around' } }

test('a finished subagent continues with the message, and its parent is told', { skip }, async t => {
  const { harness, llm, work, until, release, turns } = await lead(t, subagent)
  const running = await until(async () => (await work('snapshot')).subagents?.find(item => item.mode !== undefined), 'the subagent')
  assert.equal(running.mode, 'continuable')
  const task = await until(async () => (await work('detail', { kind: 'subagent', id: running.runId })).item.task, 'its task')
  assert.equal(task, 'CHILD_TASK look around')
  release()
  const first = await until(() => ended(work), 'its end')
  assert.deepEqual([first.outcome, first.result], ['completed', 'child read the task'])
  assert.equal(first.task, 'CHILD_TASK look around')
  await work('conversation', { childId: running.id, active: true })
  const opened = await harness.bridge.waitFor(frame => frame.method === 'work/conversation', 'its conversation')
  const given = opened.params.events.find(event => event.type === 'user/message').data
  assert.equal(given.from, 'main')
  assert.deepEqual(given.content, [{ type: 'text', text: 'CHILD_TASK look around' }])
  const before = turns()

  const sent = await work('message', { childId: running.id, text: 'and the tests?', delivery: 'steer' })
  assert.equal(sent.status, 'requested', sent.message)
  const said = await harness.bridge.waitFor(frame => frame.method === 'work/conversation-event'
    && frame.params.event.type === 'user/message', 'the message in its conversation')
  assert.equal(said.params.event.data.id, sent.messageId)
  assert.equal(said.params.event.data.from, undefined, 'the user wrote it')
  assert.deepEqual(said.params.event.data.content, [{ type: 'text', text: 'and the tests?' }])
  await until(async () => (await work('snapshot')).others?.find(item => item.result === 'child read the message'), 'the reply')
  assert.ok(llm.requests.some(request => seen(request).includes('and the tests') && seen(request).includes('child read the task')))
  // The parent hears of it, which costs it a turn.
  await until(() => turns() > before, 'the parent to be told')
})

const busy = async work => (await work('snapshot')).subagents?.find(item => item.mode !== undefined && item.busy)
const ended = async work => (await work('snapshot')).others?.find(item => item.outcome)

test('a running subagent reads a message at its next step', { skip }, async t => {
  const { work, until, release, llm } = await lead(t, subagent)
  const running = await until(() => busy(work), 'the subagent')
  await until(() => llm.requests.some(request => request.gated), 'its first step')
  const sent = await work('message', { childId: running.id, text: 'and the tests?', delivery: 'steer' })
  assert.equal(sent.status, 'requested', sent.message)
  release()
  const { outcome, runId, result } = await until(() => ended(work), 'its end')
  assert.deepEqual([outcome, runId, result], ['completed', running.runId, 'child read the message'])
  // The session's own agent is not one of its subagents.
  assert.equal((await work('message', { childId: SESSION, text: 'x', delivery: 'steer' })).status, 'unsupported')
})

test('a stopped subagent ends as stopped', { skip }, async t => {
  const { work, until, llm } = await lead(t, subagent)
  const running = await until(() => busy(work), 'the subagent')
  await until(() => llm.requests.some(request => request.gated), 'its first step')
  assert.equal((await work('interrupt', { runId: running.runId })).status, 'requested')
  assert.equal((await until(() => ended(work), 'its end')).outcome, 'stopped')
})

test('a message that still waits when its subagent is stopped is read with the next one', { skip }, async t => {
  const { work, until, llm, release } = await lead(t, subagent)
  const running = await until(() => busy(work), 'the subagent')
  await until(() => llm.requests.some(request => request.gated), 'its first step')
  await work('message', { childId: running.id, text: 'first, wait', delivery: 'steer' })
  await work('interrupt', { runId: running.runId })
  await until(async () => (await work('snapshot')).subagents?.some(item => !item.busy), 'it to idle')
  release()
  assert.equal((await work('message', { childId: running.id, text: 'and the tests?', delivery: 'steer' })).status, 'requested')
  await until(() => ended(work), 'its end')
  assert.ok(llm.requests.some(request => seen(request).includes('first, wait') && seen(request).includes('and the tests?')))
})

test('a background workflow is one row and can be cancelled', { skip }, async t => {
  const { work, until } = await lead(t, { name: 'workflow', arguments: {
    meta: { name: 'audit', description: 'probe' }, run_in_background: true,
    script: "const one = await agent('CHILD_TASK review')\nreturn one",
  } })
  const run = await until(async () => (await work('snapshot')).workflows?.find(item => item.membersExecuting === 1), 'its agent')
  assert.equal(run.stoppable, true)
  assert.equal(run.members[0].subagent.busy, true)
  assert.deepEqual((await work('snapshot')).jobs, [])
  assert.equal((await work('stop-workflow', { runId: run.id })).status, 'requested')
  const ended = await until(async () => (await work('snapshot')).endedWorkflows?.[0], 'its end')
  assert.deepEqual([ended.id, ended.state, ended.members[0].outcome], [run.id, 'cancelled', 'cancelled'])
})
