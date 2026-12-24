// Opt-in pinned-Harness contract suite: the subagent limit in /settings, and
// workflows following it (docs/adr/0025).
//
//   DSHRS_PINNED_RUNTIME=target/pinned node --test tests/workflow-limit-harness.mjs
//
// Agents run on a scripted loopback model that counts how many run at once.
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { describe, test } from 'node:test'
import { startMockLlm } from './mock-llm-endpoint.mjs'
import { openHarness, profileDocument, scratch, skip } from './pinned-harness.mjs'

const ID = 'subagent.maxActiveSubagents'
const SESSION = 'lead-session'
const limitRow = limit => ({ id: 'subagent', config: { maxActiveSubagents: limit } })
const text = record => JSON.stringify(record.body?.messages ?? '')
const isAgent = record => text(record).includes('CHILD_TASK') && !text(record).includes('LEAD_GO')

/** Runs `use` in a fresh Harness whose first reply starts one workflow per entry of `sizes`. */
async function swarm({ rows = [], overlay, sizes = [], background = false, agentMs = 400 }, use) {
  const root = scratch()
  const agents = { now: 0, peak: 0, seen: 0, ms: agentMs }
  let calls = 0
  const llm = await startMockLlm({
    key: 'synthetic',
    gate: record => {
      if (!isAgent(record)) return undefined
      agents.seen += 1
      agents.peak = Math.max(agents.peak, agents.now += 1)
      return new Promise(resolve => setTimeout(() => { agents.now -= 1; resolve() }, agents.ms))
    },
    toolCall: record => {
      if (isAgent(record) || !text(record).includes('LEAD_GO') || calls >= sizes.length) return undefined
      const size = sizes[calls++]
      return {
        id: `wf${calls}`, name: 'workflow',
        arguments: {
          meta: { name: `swarm-${calls}`, description: 'probe' },
          script: `const all = await parallel(Array.from({ length: ${size} }, (_, i) => () => agent('CHILD_TASK ' + i)))\n`
            + 'return `${all.filter(Boolean).length} of ${all.length}`',
          ...background ? { run_in_background: true } : {},
        },
      }
    },
  })
  const providers = { probe: {
    api: 'openai-completions', baseURL: `${llm.url}/v1`, apiKeyEnv: 'SYNTHETIC_KEY',
    models: [{ id: 'lead', contextWindow: 200000, maxTokens: 4096 }],
  } }
  const profile = path.join(root, 'dsh/profiles/sdk')
  fs.mkdirSync(profile, { recursive: true })
  fs.writeFileSync(path.join(profile, 'cordis.patch.yml'), JSON.stringify([{ id: 'llm-pi-ai', config: { providers } }, ...rows]))
  const patches = []
  if (overlay !== undefined) {
    patches.push(path.join(root, 'run/overlay.yml'))
    fs.writeFileSync(patches[0], JSON.stringify(overlay))
  }
  let harness
  try {
    harness = await openHarness(root, { provider: 'probe', model: 'lead', env: { SYNTHETIC_KEY: 'synthetic' }, patches })
    const setting = async () => (await harness.bridge.request('settings/describe', {})).settings.find(entry => entry.id === ID)
    const set = async value => harness.bridge.request('settings/update', { id: ID, action: 'set', value, revision: (await setting()).revision })
    const go = () => harness.sdk.request('session/query', { sessionId: SESSION, contentBlocks: [{ type: 'text', text: 'LEAD_GO' }] })
    const events = type => harness.sdk.notes.filter(frame => frame.method === 'session.event'
      && frame.params.sessionId === SESSION && frame.params.event.type === type).map(frame => frame.params.event)
    const until = async (done, label) => {
      for (const end = Date.now() + 30_000; !done();) {
        assert.ok(Date.now() < end, `timed out waiting for ${label}`)
        await new Promise(resolve => setTimeout(resolve, 20))
      }
    }
    const result = async () => {
      await until(() => events('tool/result').length > 0, 'the workflow')
      return JSON.stringify(events('tool/result')[0].data.message.content)
    }
    await use({ root, harness, agents, setting, set, go, events, until, result })
  } finally {
    await harness?.close()
    await llm.close()
    fs.rmSync(root, { recursive: true, force: true })
  }
}

describe('subagent limit', { skip, concurrency: 3 }, () => {
  test('more agents than the default limit all finish', () => swarm({ sizes: [12] }, async ({ agents, go, result }) => {
    await go()
    assert.match(await result(), /12 of 12/)
    assert.equal(agents.peak, 8)
  }))

  test('a saved limit applies at once, stays in the profile and resets', () => swarm({ sizes: [30] },
    async ({ root, harness, agents, setting, set, go, result }) => {
      assert.deepEqual(await setting(), {
        id: ID, value: 8, baseValue: 8, baseSource: 'default', source: 'default', revision: 0, editable: true,
      })
      const stale = (await setting()).revision
      assert.equal((await set(20)).outcome, 'updated')
      assert.match(profileDocument(root), /maxActiveSubagents: 20/)
      await go()
      assert.match(await result(), /30 of 30/)
      assert.equal(agents.peak, 20)

      const late = await harness.bridge.request('settings/update', { id: ID, action: 'set', value: 4, revision: stale })
      assert.equal(late.outcome, 'conflict')
      const { revision } = await setting()
      const reset = await harness.bridge.request('settings/update', { id: ID, action: 'reset', revision })
      assert.deepEqual([reset.outcome, reset.setting.value, reset.setting.source], ['updated', 8, 'default'])
      assert.doesNotMatch(profileDocument(root), /maxActiveSubagents/)
      assert.match(profileDocument(root), /SYNTHETIC_KEY/, 'other rows stay')
    }))

  test('saving keeps the other options of the row', () => swarm(
    { rows: [{ id: 'subagent', config: { maxDepth: 2, maxActiveSubagents: 3 } }] }, async ({ root, set }) => {
      assert.equal((await set(5)).setting.value, 5)
      assert.match(profileDocument(root), /maxDepth"?: 2/)
      assert.match(profileDocument(root), /maxActiveSubagents"?: 5/)
    }))

  test('a limit from a launch overlay is read-only and still followed', () => swarm(
    { overlay: [limitRow(3)], sizes: [7] }, async ({ root, agents, setting, set, go, result }) => {
      const before = profileDocument(root)
      const shown = await setting()
      assert.equal(shown.value, 3)
      assert.equal((await set(50)).outcome, 'read-only')
      assert.equal(profileDocument(root), before)
      await go()
      assert.match(await result(), /7 of 7/)
      assert.equal(agents.peak, 3)
    }))

  test('a workflow width set in the profile stays', () => swarm(
    { rows: [limitRow(16), { id: 'workflow-ptc', config: { provider: 'spawn', maxConcurrentAgents: 2 } }], sizes: [5] },
    async ({ agents, go, result }) => {
      await go()
      assert.match(await result(), /5 of 5/)
      assert.equal(agents.peak, 2)
    }))

  test('two workflows at once share the limit', () => swarm({ rows: [limitRow(4)], sizes: [9, 9], background: true },
    async ({ agents, go, events, until }) => {
      await go()
      await until(() => agents.seen === 18 && agents.now === 0, 'both workflows')
      await until(() => JSON.stringify(events('tool-workflow/run-end')).split('completed').length === 3, 'both results')
      assert.equal(agents.peak, 4)
    }))

  test('lowering the limit during a run lets it finish on fewer', () => swarm(
    { rows: [limitRow(8)], sizes: [20], agentMs: 700 }, async ({ agents, set, go, result, until }) => {
      await go()
      await until(() => agents.now === 8, 'a full tree')
      assert.equal((await set(2)).outcome, 'updated')
      await until(() => agents.now <= 2, 'the first agents to finish')
      agents.peak = 0
      assert.match(await result(), /20 of 20/)
      assert.ok(agents.peak <= 2, `${agents.peak} ran at once`)
    }))

  test('interrupting ends agents that wait for a slot', () => swarm(
    { rows: [limitRow(2)], sizes: [4], agentMs: 20_000 }, async ({ harness, agents, set, go, events, until }) => {
      await go()
      await until(() => agents.now === 2, 'a full tree')
      await set(1)
      await harness.bridge.request('session/interrupt', { sessionId: SESSION })
      await until(() => events('turn/end').length > 0, 'the turn to end')
      await new Promise(resolve => setTimeout(resolve, 600))
      assert.equal(agents.seen, 2, 'no agent started after the interrupt')
    }))
})
