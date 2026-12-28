// Opt-in pinned-Harness contract suite: what a subagent runs on and has used,
// and changing its model while the main agent keeps its own (docs/adr/0035).
//
//   DSHRS_PINNED_RUNTIME=target/pinned node --test tests/subagent-facts-harness.mjs
//
// A scripted loopback model holds each step of the subagent until released.
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { startMockLlm } from './mock-llm-endpoint.mjs'
import { openHarness, scratch, seedProfile, skip } from './pinned-harness.mjs'

const SESSION = 's-facts'
const seen = record => JSON.stringify(record.body?.messages ?? '')
const isChild = record => seen(record).includes('CHILD_TASK') && !seen(record).includes('LEAD_GO')

test('a subagent has its own facts, and takes another effort and model', { skip }, async t => {
  const held = []
  let called = false
  let worked = false
  const llm = await startMockLlm({
    gate: record => isChild(record) ? new Promise(resolve => held.push(resolve)) : undefined,
    reply: record => isChild(record) ? 'child done' : 'lead done',
    promptTokens: record => isChild(record) ? 4321 : 999,
    toolCall: record => {
      if (isChild(record)) {
        if (worked) return undefined
        worked = true
        return { id: 'child-1', name: 'todo_write', arguments: { todos: [{ content: 'map it', status: 'in_progress' }] } }
      }
      if (called || !seen(record).includes('LEAD_GO')) return undefined
      called = true
      return { id: 'lead-1', name: 'subagent', arguments: { description: 'scout', prompt: 'CHILD_TASK look around' } }
    },
  })
  const release = () => held.splice(0).forEach(resolve => resolve())
  const root = scratch()
  const model = id => ({ id, contextWindow: 200000, maxTokens: 4096, reasoningEfforts: { low: 'low', high: 'high' } })
  seedProfile(root, { probe: {
    api: 'openai-completions', baseURL: `${llm.url}/v1`, apiKeyEnv: 'SYNTHETIC_KEY', models: [model('lead'), model('other')],
  } })
  const harness = await openHarness(root, { provider: 'probe', model: 'lead', env: { SYNTHETIC_KEY: 'synthetic' } })
  t.after(async () => { release(); await harness.close(); await llm.close() })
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
  const { capabilities } = await work('watch', { active: true })
  assert.deepEqual([capabilities.facts, capabilities.selectModel], [true, true])
  const { id: childId } = await until(async () => (await work('snapshot')).subagents?.find(item => item.busy), 'the subagent')
  await until(() => held.length > 0, 'its first step')
  const facts = () => work('facts', { childId })
  const main = async () => (await harness.bridge.request('session/info', { sessionId: SESSION })).current
  const mains = await main()
  const asked = () => llm.requests.filter(record => record.method === 'POST' && isChild(record))
    .map(record => [record.body.model, record.body.reasoning_effort])

  // While it runs: the next step has the new effort, the one under way does not.
  assert.deepEqual((await facts()).model.efforts.map(effort => effort.id).toSorted(), ['high', 'low'])
  const choose = (model, reasoningEffort) => work('select-model', { childId, provider: 'probe', model, reasoningEffort })
  assert.equal((await choose('lead', 'high')).status, 'requested')
  assert.equal((await facts()).current.reasoningEffort, 'high')
  assert.equal((await choose('lead', 'bogus')).status, 'failed')
  release()
  await until(() => held.length > 0, 'its second step')
  assert.deepEqual(asked().map(([, effort]) => effort === 'high'), [false, true])
  const live = await facts()
  assert.equal(live.contextPressure.pressureTokens, 4321)
  assert.equal(live.contextPressure.contextWindow, 200000)
  assert.ok(live.tokenUsage.uncachedInputTokens > 0 && live.contextBreakdown.messageTokens > 0)
  assert.deepEqual(live.todos.map(todo => todo.content), ['map it'])
  assert.ok(live.workingDirectory && live.permissions.currentValue)

  // Finished: the log has it all, and a choice waits there for its next turn.
  release()
  await until(async () => (await work('snapshot')).others?.find(item => item.outcome), 'its end')
  const stored = await facts()
  assert.deepEqual([stored.current, stored.tokenUsage.outputTokens > 0], [live.current, true])
  const requests = llm.requests.length
  assert.equal((await choose('other', 'low')).status, 'requested')
  const chosen = await facts()
  assert.deepEqual(chosen.current, { provider: 'probe', model: 'other', reasoningEffort: 'low' })
  assert.equal(chosen.contextPressure.contextWindow, undefined, 'that window is the other model\'s')
  assert.equal(chosen.requestWindow, 200000)
  // Without an effort Harness takes the default, not the effort before.
  assert.equal((await choose('lead', 'high')).status, 'requested')
  assert.equal((await choose('other')).status, 'requested')
  const plain = await facts()
  assert.equal(plain.current.model, 'other')
  assert.equal(plain.current.reasoningEffort, plain.model.defaultEffort)
  assert.equal((await choose('other', 'low')).status, 'requested')
  assert.equal(asked().length, 2, 'choosing runs nothing')
  assert.ok(llm.requests.length >= requests)
  assert.equal((await work('message', { childId, text: 'CHILD_TASK again', delivery: 'steer' })).status, 'requested')
  await until(() => held.length > 0, 'its next turn')
  assert.deepEqual(asked().at(-1), ['other', 'low'])
  assert.deepEqual(await main(), mains, 'the main agent keeps its own')

  // The main agent's session is not one of its subagents.
  await assert.rejects(work('facts', { childId: SESSION }), /does not belong/)
})
