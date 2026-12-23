// Opt-in pinned-Harness contract suite for `/settings` → Subagents.
//
//   DSHRS_PINNED_RUNTIME=target/pinned \
//     node --test tests/subagent-models-harness.mjs
//
// The model each child really runs on is read from the requests a loopback
// endpoint receives. Isolated homes, synthetic keys, no real provider calls.
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { startMockLlm } from './mock-llm-endpoint.mjs'
import { openHarness, profileDocument, scratch, skip } from './pinned-harness.mjs'

const FLASH = { provider: 'cheap', model: 'flash' }
const NEON = { provider: 'other', model: 'vendor/neon' }
const PLUGIN = '@deepseek-ai/dsh-tool-subagent/model-selection-settings'
const ROW = 'subagent-model-selection-settings'
const TOOL = { provider: 'spawn', toolName: 'subagent' }

/** Run `body` against one isolated Harness whose main session is on `big/lead`. */
async function withHarness({ rows = [], overlay, home }, body) {
  const root = scratch()
  // The delegation the main agent makes once it reads its prompt.
  let next
  let harness
  const llm = await startMockLlm({
    key: 'synthetic',
    toolCall: record => {
      if (next === undefined || !JSON.stringify(record.body.messages).includes(next.prompt)) return undefined
      const { call } = next
      next = undefined
      return call
    },
  })
  const route = (...ids) => ({
    api: 'openai-completions', baseURL: `${llm.url}/v1`, apiKeyEnv: 'SYNTHETIC_KEY',
    models: ids.map(id => ({ id, contextWindow: 200000, maxTokens: 4096 })),
  })
  const providers = { big: route('lead'), cheap: route('flash'), other: route('vendor/neon') }
  const dir = path.join(root, 'dsh/profiles/sdk')
  fs.mkdirSync(dir, { recursive: true })
  fs.writeFileSync(path.join(dir, 'cordis.patch.yml'), JSON.stringify([{ id: 'llm-pi-ai', config: { providers } }, ...rows]))
  if (home !== undefined) fs.writeFileSync(path.join(root, 'dsh/cordis.patch.yml'), JSON.stringify(home))
  const patches = []
  if (overlay !== undefined) {
    patches.push(path.join(root, 'run/overlay.json'))
    fs.writeFileSync(patches[0], JSON.stringify(overlay))
  }
  const open = async layers => {
    harness = await openHarness(root, {
      provider: 'big', model: 'lead', env: { SYNTHETIC_KEY: 'synthetic' }, patches: layers,
    })
  }
  let count = 0
  const read = async () => (await harness.bridge.request('settings/describe', {})).subagents
  try {
    await open(patches)
    await body({
      root, read, llm, harness,
      /** Start Harness again on the same profile, without the overlay unless asked. */
      async reopen({ overlay: keep = false } = {}) {
        await harness.close()
        await open(keep ? patches : [])
      },
      save: params => harness.bridge.request('settings/subagents', params),
      /** Delegate once from the same running session; returns the child's model, or null. */
      async spawn(selection = {}) {
        const id = `call_${++count}`
        const marker = `CHILD_${count}_`
        const prompt = `LEAD_TURN_${count}_`
        const posts = () => llm.requests.filter(request => request.method === 'POST')
        const child = () => posts().find(request => request.body.messages
          .some(message => message.role === 'user' && JSON.stringify(message.content).includes(marker)))
        const result = () => JSON.stringify(posts().flatMap(request => request.body.messages)
          .find(message => message.role === 'tool' && message.tool_call_id === id))
        next = { prompt, call: { id, name: 'subagent', arguments: { description: 'probe', prompt: marker, ...selection } } }
        // A finishing child wakes the main agent for a turn of its own, so wait
        // for this call's outcome rather than for a turn to end.
        await harness.sdk.request('session/query', { sessionId: 'lead-session', contentBlocks: [{ type: 'text', text: prompt }] })
        for (let attempt = 0; attempt < 400; attempt += 1) {
          if (result()?.includes('is not allowed by')) return null
          if (result() !== undefined && child() !== undefined) return child().body.model
          await new Promise(resolve => setTimeout(resolve, 50))
        }
        assert.fail(`no outcome for ${id}: ${result()}`)
      },
    })
  } finally {
    await harness?.close()
    await llm.close()
    fs.rmSync(root, { recursive: true, force: true })
  }
}

const row = config => ({ insert: [{ id: ROW, name: PLUGIN, config }] })

test('a stock profile gains subagent models, and edits reach the running session', { skip, timeout: 60_000 }, async context => {
  await withHarness({}, async ({ root, read, save, spawn }) => {
    let state = await read()
    assert.deepEqual({ ...state, revision: '' }, { allowed: [], default: null, revision: '', editable: true })
    assert.equal(await spawn(), 'lead')
    const before = profileDocument(root)

    const timings = []
    const saved = async (allowed, fallback) => {
      const started = performance.now()
      const reply = await save({ allowed, default: fallback, revision: state.revision })
      timings.push(Math.round(performance.now() - started))
      assert.equal(reply.outcome, 'updated', JSON.stringify(reply))
      state = reply.subagents
      assert.deepEqual(state, await read())
      assert.deepEqual([state.allowed, state.default], [allowed, fallback])
    }

    // Allowing models leaves an unnamed subagent on the main session's model.
    await saved([FLASH, NEON], null)
    assert.notEqual(profileDocument(root), before)
    assert.equal(await spawn(), 'lead')
    assert.equal(await spawn(FLASH), 'flash')
    assert.equal(await spawn(NEON), 'vendor/neon')

    await saved([FLASH, NEON], FLASH)
    assert.equal(await spawn(), 'flash')
    await saved([FLASH], FLASH)
    assert.equal(await spawn(NEON), null)
    await saved([FLASH], null)
    assert.equal(await spawn(), 'lead')

    // No models is off, not an enabled empty list, which Harness rejects.
    await saved([], null)
    assert.equal(await spawn(), 'lead')
    assert.equal(await spawn(FLASH), null)
    context.diagnostic(`save latency ms: ${timings.join(', ')}`)
  })
})

test('a hand-written row keeps the tool options beside it and can lose its default', { skip, timeout: 60_000 }, async () => {
  const rows = [
    row({ enabled: true, allowedModels: [FLASH, NEON], defaultModel: FLASH }),
    { id: 'tool-subagent', config: { ...TOOL, maxDepth: 0 } },
  ]
  await withHarness({ rows }, async ({ root, read, save }) => {
    const state = await read()
    assert.deepEqual([state.allowed, state.default, state.editable], [[FLASH, NEON], FLASH, true])
    const reply = await save({ allowed: [NEON], default: null, revision: state.revision })
    assert.equal(reply.outcome, 'updated')
    assert.deepEqual([reply.subagents.allowed, reply.subagents.default], [[NEON], null])
    assert.match(profileDocument(root), /maxDepth"?: 0/)
    assert.match(profileDocument(root), /modelSelection"?: true/)
  })
})

test('a stale window is refused without a write, and shown what another window saved', { skip, timeout: 60_000 }, async () => {
  await withHarness({ rows: [row({ enabled: true, allowedModels: [FLASH] })] }, async ({ root, read, save, reopen }) => {
    const { revision } = await read()
    const file = path.join(root, 'dsh/profiles/sdk/cordis.patch.yml')
    const rows = JSON.parse(fs.readFileSync(file, 'utf8'))
    rows[1].insert[0].config.allowedModels = [NEON]
    const elsewhere = JSON.stringify(rows)
    fs.writeFileSync(file, elsewhere)
    const reply = await save({ allowed: [FLASH, NEON], default: null, revision })
    assert.equal(reply.outcome, 'conflict', JSON.stringify(reply))
    assert.deepEqual([reply.subagents.allowed, reply.subagents.editable], [[NEON], true])
    assert.equal(profileDocument(root), elsewhere)
    await reopen()
    assert.deepEqual((await read()).allowed, [NEON])
    assert.equal(profileDocument(root), elsewhere)
    const retry = await save({ allowed: [FLASH, NEON], default: null, revision: reply.subagents.revision })
    assert.equal(retry.outcome, 'updated')
  })
})

const own = row({ enabled: true, allowedModels: [FLASH] })
const tool = { id: 'tool-subagent', config: { ...TOOL, maxDepth: 0 } }
const choice = { id: ROW, config: { enabled: true, allowedModels: [FLASH] } }
for (const [title, layers, allowed] of [
  ['adds the models', { overlay: [own] }, [FLASH]],
  ['replaces the user\'s models', { rows: [own], overlay: [{ id: ROW, config: { enabled: true, allowedModels: [NEON] } }] }, [NEON]],
  ['holds the tool options', { rows: [own], overlay: [{ id: 'tool-subagent', config: { ...TOOL, maxDepth: 0 } }] }, [FLASH]],
  ['holds the same tool options as the profile', { rows: [tool], overlay: [tool] }, []],
  ['holds the same models as the profile', { rows: [own], overlay: [choice] }, [FLASH]],
  ['would replace models the profile does not have yet', { overlay: [choice] }, []],
  ['is the shared home patch adding the models', { home: [own] }, [FLASH]],
]) {
  test(`a higher layer that ${title} is read-only from the start and never written past`, { skip, timeout: 60_000 }, async () => {
    await withHarness(layers, async ({ root, read, save, reopen }) => {
      const home = path.join(root, 'dsh/cordis.patch.yml')
      const files = () => [profileDocument(root), fs.existsSync(home) ? fs.readFileSync(home, 'utf8') : null]
      const before = files()
      const state = await read()
      // Saved as a window would that had not noticed: this is what must not write.
      const reply = await save({ allowed: [NEON, FLASH], default: null, revision: state.revision })
      assert.equal(reply.outcome, 'read-only', JSON.stringify(reply))
      assert.deepEqual(files(), before)
      assert.deepEqual([state.allowed, state.editable, reply.subagents.editable], [allowed, false, false])
      assert.ok(state.reason)
      await reopen({ overlay: true })
      assert.deepEqual(await read(), state)
      await reopen()
      assert.deepEqual(files(), before)
    })
  })
}

test('an overlay that only mentions the rows leaves them editable', { skip, timeout: 60_000 }, async () => {
  const overlay = [{ id: 'llm-pi-ai', name: `not ${ROW} or tool-subagent` }, { id: 'tool-subagent', disabled: false }]
  await withHarness({ rows: [own], overlay }, async ({ read, save }) => {
    const state = await read()
    assert.equal(state.editable, true)
    const reply = await save({ allowed: [NEON], default: null, revision: state.revision })
    assert.equal(reply.outcome, 'updated', JSON.stringify(reply))
  })
})

// Makes the second write of a first save fail. With `newer`, another window's
// save lands after that failure, right before the bridge's next write.
const fault = newer => `
export const inject = ['configEditor']
export function apply(ctx) {
  const editor = ctx.get('configEditor').constructor.prototype
  const { edit, remove } = editor
  let failed = false
  const lands = async (self, entry) => {
    if (!failed || entry.options.id !== '${ROW}') return
    failed = false
    const newer = ${JSON.stringify(newer ?? null)}
    if (newer !== null) await edit.call(self, entry, () => newer)
  }
  editor.edit = async function (entry, change) {
    await lands(this, entry)
    return edit.call(this, entry, (...args) => {
      const next = change(...args)
      if (entry.options.id !== 'tool-subagent') return next
      failed = true
      throw new Error('injected')
    })
  }
  editor.remove = async function (entry) {
    await lands(this, entry)
    return remove.call(this, entry)
  }
}`

for (const [title, newer, allowed] of [
  ['is switched off again', undefined, []],
  ['keeps what another window saved meanwhile', { enabled: true, allowedModels: [NEON] }, [NEON]],
]) {
  test(`a first save that fails halfway ${title}`, { skip, timeout: 60_000 }, async () => {
    const dir = scratch()
    const plugin = path.join(dir, 'fault.mjs')
    fs.writeFileSync(plugin, fault(newer))
    try {
      await withHarness({ overlay: [{ insert: [{ id: 'test-fault', name: plugin }] }] }, async ({ root, read, save, reopen }) => {
        const { revision } = await read()
        await assert.rejects(save({ allowed: [FLASH], default: null, revision }))
        assert.deepEqual((await read()).allowed, allowed)
        assert.doesNotMatch(profileDocument(root), /modelSelection/)
        await reopen()
        const state = await read()
        assert.deepEqual([state.allowed, state.editable], [allowed, true])
        const retry = await save({ allowed: [FLASH], default: null, revision: state.revision })
        assert.equal(retry.outcome, 'updated', JSON.stringify(retry))
      })
    } finally {
      fs.rmSync(dir, { recursive: true, force: true })
    }
  })
}

test('the agent is told what it may spawn, and each child names its model', { skip, timeout: 60_000 }, async () => {
  await withHarness({}, async ({ read, save, spawn, llm, harness }) => {
    const { bridge } = harness
    const HINT = 'Models the user allows for the `subagent` tool'
    // The newest request from the main agent, or from a child on `model`.
    const sent = model => llm.requests.filter(request => request.body?.model === model)
      .map(request => JSON.stringify(request.body.messages))
      .findLast(messages => messages.includes('LEAD_TURN') === (model === 'lead'))
    const models = () => bridge.notes.filter(note => note.method === 'subagent/model').map(note => note.params)
    const until = async count => {
      for (let attempt = 0; attempt < 400 && models().length < count; attempt += 1) {
        await new Promise(resolve => setTimeout(resolve, 50))
      }
      return models()
    }
    await spawn()
    assert.ok(!sent('lead').includes(HINT))

    let state = await read()
    state = (await save({ allowed: [FLASH, NEON], default: FLASH, revision: state.revision })).subagents
    await spawn(NEON)
    await spawn()
    assert.ok(sent('lead').includes('- provider `other`, model `vendor/neon`'), sent('lead'))
    assert.ok(sent('lead').includes('a subagent runs on provider `cheap`, model `flash`'))
    // A child cannot delegate, so it is not told.
    assert.ok(!sent('vendor/neon').includes(HINT))

    // Named by what ran, whether chosen, defaulted or inherited.
    const live = await until(3)
    assert.deepEqual(live.map(params => params.model), ['lead', 'vendor/neon', 'flash'])
    assert.ok(live.every(params => params.sessionId === 'lead-session'))

    // Reopened history names finished children again, newest first.
    const history = await bridge.request('session/history', { sessionId: 'lead-session' })
    const children = history.events.filter(event => event.type === 'subagent/catalog').map(event => event.data.childId)
    assert.deepEqual(live.map(params => params.childId), children)
    assert.deepEqual((await until(6)).slice(3), live.toReversed())

    await save({ allowed: [], default: null, revision: state.revision })
    await spawn()
    const latest = sent('lead')
    assert.ok(latest.lastIndexOf('It replaces earlier versions of this context') > latest.lastIndexOf(HINT), latest)
  })
})
