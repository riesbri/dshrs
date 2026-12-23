// Opt-in pinned-Harness contract suite for manual and automatic compaction.
//
//   DSHRS_PINNED_RUNTIME=target/pinned node --test tests/compaction-harness.mjs
//
// Every attempt here is run by pinned Harness's own compaction-basic backend:
// the frontend's /compact is the SDK's `session/query`, automatic attempts
// come from a fixture-only model policy, and the loopback endpoint
// (tests/mock-llm-endpoint.mjs) only answers, delays, fails or holds the
// requests Harness actually sends. No lifecycle event is synthesized. The
// bridge's `session/compaction/cancel` only stops an open standalone attempt.
// See tests/pinned-harness.mjs for the isolation every case gets.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { startMockLlm } from './mock-llm-endpoint.mjs'
import { openHarness, scratch, seedProfile, skip, turn } from './pinned-harness.mjs'

const KEY = 'sk-synthetic-compaction-0001'
const route = (url, contextWindow = 200000, maxTokens = 4096) => ({
  displayName: 'Mock Gateway', api: 'openai-completions', baseURL: `${url}/v1`, apiKeyEnv: 'MOCK_GW_API_KEY',
  models: [{ id: 'mock/alpha', contextWindow, maxTokens }],
})
const SUMMARY = 'SUMMARY_202_CHECKPOINT'
// compaction-basic's own summarization directive, the final user message of
// its auxiliary request (packages/compaction/compaction-basic/src/summarizer.ts).
const isSummary = record => textOf(record.body?.messages?.at(-1)).includes('CONTEXT CHECKPOINT COMPACTION')
const summaryReply = record => isSummary(record) ? SUMMARY : undefined
// Prompt-side usage sized from the request, so measured occupancy is comparable.
const sized = record => Math.ceil(JSON.stringify(record.body).length / 4)
// About a thousand tokens of history per prompt, so fixture budgets have wide margins.
const bulky = label => `${label} ${'history '.repeat(470)}`

/**
 * One isolated Harness on the mock route. `policy` becomes an exact-route
 * compaction-basic override, the documented way to give one small-window
 * route its own pressure budget; production defaults are untouched.
 */
async function open(t, { contextWindow, maxTokens, policy, root = scratch(), ...mockOptions } = {}) {
  const mock = await startMockLlm({ key: KEY, ...mockOptions })
  seedProfile(root, { 'mock-gw': route(mock.url, contextWindow, maxTokens) })
  t.after(() => mock.close())
  const patches = []
  if (policy !== undefined) {
    const patch = path.join(root, 'run/compaction-policy.yml')
    fs.writeFileSync(patch, JSON.stringify([{ id: 'compaction-basic', config: {
      modelPolicies: [{ provider: 'mock-gw', model: 'mock/alpha', ...policy }],
    } }]))
    patches.push(patch)
  }
  const harness = await openHarness(root, {
    provider: 'mock-gw', model: 'mock/alpha', env: { MOCK_GW_API_KEY: KEY }, patches,
  })
  t.after(() => harness.close())
  return { mock, harness, root }
}

function textOf(message) {
  const content = message?.content
  if (typeof content === 'string') return content
  return Array.isArray(content) ? content.map(part => part?.text ?? '').join('') : ''
}

/** Index of the first model-facing message of one OpenAI chat request containing `needle`. */
const position = (record, needle) => (record.body?.messages ?? [])
  .findIndex(message => textOf(message).includes(needle))
const mentions = (record, needle) => position(record, needle) >= 0

/** Both messages are present in `record`, `left` strictly before `right`. */
function ordered(record, left, right) {
  const [l, r] = [position(record, left), position(record, right)]
  assert.ok(l >= 0 && r >= 0 && l < r, `${left} (${l}) before ${right} (${r})`)
}

const sessionEvents = (harness, sessionId, from) => harness.sdk.notes.slice(from)
  .filter(frame => frame.method === 'session.event' && frame.params.sessionId === sessionId)
  .map(frame => frame.params.event)

function eventAfter(harness, sessionId, from, type) {
  return harness.sdk.waitFor((frame, index) => index >= from && frame.method === 'session.event'
    && frame.params.sessionId === sessionId && frame.params.event.type === type, type)
    .then(frame => frame.params.event)
}

/** Polls an endpoint-side condition the SDK has no notification for. */
async function until(condition, label, timeoutMs = 10_000) {
  for (const deadline = Date.now() + timeoutMs; !condition();) {
    if (Date.now() > deadline) throw new Error(`timed out: ${label}`)
    await new Promise(resolve => setTimeout(resolve, 20))
  }
}

/**
 * With DSHRS_COMPACTION_EVIDENCE=<file>, appends one JSON line per case with
 * the lifecycle facts (ids, owners, replacement metadata, settlement, context
 * projections) and no conversation content.
 */
function evidence(name, events, extra = {}) {
  const file = process.env.DSHRS_COMPACTION_EVIDENCE
  if (!file) return
  const facts = events.filter(event => /^(compaction|command)\//.test(event.type)
    || event.type === 'turn/start' || event.type === 'turn/end')
    .map(({ seq, type, data }) => ({
      seq, type,
      ...Object.fromEntries(['compactionId', 'sourceCommandId', 'commandId', 'turn', 'kind', 'text',
        'sourceEventSeq', 'shadowedRange', 'shadowedSeqs', 'shadowedTokenCount', 'provider', 'model',
        'maxTokens', 'usage', 'error'].filter(key => data[key] !== undefined).map(key => [key, data[key]])),
      ...type === 'turn/end' ? { reason: data.reason.kind } : {},
    }))
  fs.appendFileSync(file, JSON.stringify({ case: name, facts, ...extra }) + '\n')
}

const ofType = (events, type) => events.filter(event => event.type === type)
const userText = event => event.data.content.map(block => block.text ?? '').join('')
const pressure = (harness, sessionId) => harness.bridge.request('session/info', { sessionId, includeModel: false })
  .then(result => result.contextPressure)

/** Runs `/compact` as the frontend does and returns the SDK's command reply. */
const compact = (harness, sessionId) => harness.sdk.request('session/query',
  { sessionId, contentBlocks: [{ type: 'text', text: '/compact' }] }, 60_000)

/**
 * The one committed attempt in `events`: matched start, summary, surface
 * replacement and error-free end, in that order, all with one compaction id.
 */
function committed(events) {
  const starts = ofType(events, 'compaction/start')
  const summaries = ofType(events, 'compaction/summary')
  const ends = ofType(events, 'compaction/end')
  assert.equal(starts.length, 1, 'exactly one attempt')
  assert.equal(summaries.length, 1)
  assert.equal(ends.length, 1)
  const [start] = starts
  const [summary] = summaries
  const [end] = ends
  const { compactionId } = start.data
  assert.equal(summary.data.compactionId, compactionId)
  assert.equal(end.data.compactionId, compactionId)
  assert.equal(end.data.turn, start.data.turn, 'the end releases the same owner')
  assert.equal(end.data.error, undefined, 'a committed attempt ends without an error')
  assert.deepEqual(summary.data.summary, [{ type: 'text', text: SUMMARY }])
  assert.equal(summary.data.llmStreamCall, true, 'one call through the LLM seam produced it')
  assert.equal(summary.data.provider, 'mock-gw')
  assert.equal(summary.data.model, 'mock/alpha')
  assert.ok(summary.data.shadowedSeqs.length > 0 && summary.data.shadowedTokenCount > 0)
  // The only surface mutation: one checkpoint user/message inside the bracket.
  const checkpoints = events.filter(event => event.type === 'user/message'
    && event.seq > start.seq && event.seq < end.seq)
  assert.equal(checkpoints.length, 1, 'one surface replacement')
  const [checkpoint] = checkpoints
  assert.ok(userText(checkpoint).includes(`<compacted-summary>${SUMMARY}</compacted-summary>`))
  assert.ok(start.seq < summary.seq && summary.seq < checkpoint.seq && checkpoint.seq < end.seq)
  return { start, summary, checkpoint, end }
}

/** The durable user/message seq whose text contains `needle`. */
function promptSeq(events, needle) {
  const found = events.filter(event => event.type === 'user/message' && userText(event).includes(needle))
  assert.equal(found.length, 1, `one durable prompt ${needle}`)
  return found[0].seq
}

test('cancel stops exactly the open manual compaction and /compact settles once as cancelled', { skip }, async t => {
  const { mock, harness } = await open(t)
  const sessionId = 's-compact-cancel'
  for (let index = 0; index < 4; index += 1) await turn(harness, sessionId, `history ${index} `.repeat(40))

  // Nothing is open yet: a cancel is a no-op.
  assert.deepEqual(await harness.bridge.request('session/compaction/cancel', { sessionId, compactionId: 'none' }),
    { compactionId: 'none', cancelled: false })

  mock.set({ hold: () => true })
  const before = harness.sdk.notes.length
  const reply = harness.sdk.request('session/query', { sessionId, contentBlocks: [{ type: 'text', text: '/compact' }] }, 60_000)
  const start = await eventAfter(harness, sessionId, before, 'compaction/start')
  assert.equal(start.data.turn, null, 'manual compaction is a standalone bracket')
  const run = sessionEvents(harness, sessionId, before).find(event => event.type === 'command/run')
  assert.equal(start.data.sourceCommandId, run.data.commandId)
  // The summary request is in flight and held open.
  await until(() => mock.requests.some(request => request.held), 'the summary request is held open')

  // Another attempt's id cannot cancel it.
  assert.deepEqual(await harness.bridge.request('session/compaction/cancel', { sessionId, compactionId: 'other' }),
    { compactionId: 'other', cancelled: false })
  const { compactionId } = start.data
  assert.deepEqual(await harness.bridge.request('session/compaction/cancel', { sessionId, compactionId }),
    { compactionId, cancelled: true })

  const result = await reply
  assert.deepEqual(result, { kind: 'command', execution: {
    commandId: run.data.commandId, result: { kind: 'error', text: 'Compaction cancelled.' } } })
  const events = sessionEvents(harness, sessionId, before)
  const end = events.filter(event => event.type === 'compaction/end')
  assert.equal(end.length, 1)
  assert.equal(end[0].data.compactionId, compactionId)
  assert.equal(end[0].data.sourceCommandId, run.data.commandId)
  assert.ok(end[0].data.error, 'the cancelled attempt ends with an error, never a summary')
  assert.equal(events.some(event => event.type === 'compaction/summary'), false)
  assert.deepEqual(events.filter(event => event.type === 'command/done').map(event => event.data),
    [{ commandId: run.data.commandId, kind: 'error', text: 'Compaction cancelled.' }])
  // The end precedes the reply, so the frontend holds it for the command's own result.
  assert.ok(harness.sdk.notes.findIndex(frame => frame.params?.event?.type === 'compaction/end')
    < harness.sdk.notes.findIndex(frame => frame.method === 'session.query.completed'))

  // Idempotent once it has ended.
  assert.deepEqual(await harness.bridge.request('session/compaction/cancel', { sessionId, compactionId }),
    { compactionId, cancelled: false })

  // The session still works, and a later /compact runs to completion.
  mock.set({ hold: undefined })
  await turn(harness, sessionId, 'after the cancel')
  const done = await harness.sdk.request('session/query', { sessionId, contentBlocks: [{ type: 'text', text: '/compact' }] }, 60_000)
  assert.equal(done.execution.result.kind, 'success', JSON.stringify(done))
  assert.match(done.execution.result.text, /^Compacted \d+ history items/)
})

test('cancel never stops a running model turn', { skip }, async t => {
  const { mock, harness } = await open(t)
  const sessionId = 's-compact-turn'
  await turn(harness, sessionId, 'first')
  mock.set({ hold: () => true })
  const before = harness.sdk.notes.length
  await harness.sdk.request('session/query', { sessionId, contentBlocks: [{ type: 'text', text: 'held turn' }] })
  await harness.sdk.waitFor((frame, index) => index >= before && frame.method === 'session.status'
    && frame.params.sessionId === sessionId && frame.params.status === 'running', 'running')
  await new Promise(resolve => setTimeout(resolve, 200))
  assert.deepEqual(await harness.bridge.request('session/compaction/cancel', { sessionId, compactionId: 'any' }),
    { compactionId: 'any', cancelled: false })
  await new Promise(resolve => setTimeout(resolve, 300))
  assert.equal(sessionEvents(harness, sessionId, before).some(event => event.type === 'turn/end'), false,
    'the turn is still running')
  await harness.bridge.request('session/interrupt', { sessionId })
  const end = await eventAfter(harness, sessionId, before, 'turn/end')
  assert.equal(end.data.reason.kind, 'aborted', JSON.stringify(end.data))
})

const ORIGINALS = ['ORIGINAL_202_A', 'ORIGINAL_202_B', 'ORIGINAL_202_C']
// The fixture summary inside its checkpoint framing, not just the opening tag.
const CHECKPOINT = `<compacted-summary>${SUMMARY}</compacted-summary>`
// Any checkpoint at all, for the cases that must not write one.
const CHECKPOINT_TAG = '<compacted-summary>'

/** Three closed turns of bulky, compactable history. */
async function seedHistory(harness, sessionId) {
  for (const label of ORIGINALS) await turn(harness, sessionId, bulky(label))
}

test('manual /compact at idle commits a checkpoint that later requests use, across a restart', { skip }, async t => {
  const root = scratch()
  const sessionId = 's-compact-manual'
  // Stock policy: manual compaction selects with a zero retained budget
  // (compactNow in compaction-basic), so it shadows every closed span it can.
  const options = { root, reply: summaryReply, promptTokens: sized }
  const { mock, harness } = await open(t, options)
  await seedHistory(harness, sessionId)
  const recent = await turn(harness, sessionId, 'RECENT_202_PROMPT')
  const recentReply = ofType(recent, 'assistant/message').at(-1)
  const before = await pressure(harness, sessionId)

  // The summary answer is delayed so a prompt can be queued behind the attempt.
  mock.set({ delayMs: record => isSummary(record) ? 1000 : 0 })
  const from = harness.sdk.notes.length
  const sent = mock.requests.length
  const reply = compact(harness, sessionId)
  await eventAfter(harness, sessionId, from, 'compaction/start')
  await harness.sdk.request('session/query', { sessionId, contentBlocks: [{ type: 'text', text: 'QUEUED_202_PROMPT' }] })
  const result = await reply
  await eventAfter(harness, sessionId, from, 'turn/end')
  const events = sessionEvents(harness, sessionId, from)
  const { start, summary, checkpoint, end } = committed(events)

  // The command and its standalone attempt settle once, as success.
  const runs = ofType(events, 'command/run')
  assert.equal(runs.length, 1)
  const { commandId } = runs[0].data
  assert.equal(runs[0].data.name, 'compact')
  assert.ok(runs[0].seq < start.seq)
  assert.equal(start.data.turn, null, 'manual compaction is a standalone bracket')
  for (const event of [start, summary, end]) assert.equal(event.data.sourceCommandId, commandId)
  assert.equal(result.kind, 'command')
  assert.equal(result.execution.commandId, commandId)
  assert.equal(result.execution.result.kind, 'success')
  assert.match(result.execution.result.text, /^Compacted \d+ history items/)
  assert.equal(result.execution.result.sourceEventSeq, summary.seq)
  const done = ofType(events, 'command/done')
  assert.equal(done.length, 1)
  assert.deepEqual(done[0].data, { commandId, kind: 'success', text: result.execution.result.text, sourceEventSeq: summary.seq })
  assert.ok(end.seq < done[0].seq)
  assert.equal(checkpoint.data.role, 'user')

  // Exactly one auxiliary request, replaying the shadowed history only.
  const requests = mock.requests.slice(sent)
  assert.deepEqual(requests.map(isSummary), [true, false], 'the summary, then the queued turn')
  const [summaryRequest, queuedRequest] = requests
  assert.equal(summaryRequest.body.messages[0].role, 'system')
  for (const label of [...ORIGINALS, 'RECENT_202_PROMPT']) assert.ok(mentions(summaryRequest, label), `${label} is summarized`)

  // The durable replacement shadows every prompt and keeps the latest reply.
  const history = sessionEvents(harness, sessionId, 0)
  for (const label of [...ORIGINALS, 'RECENT_202_PROMPT']) {
    assert.ok(summary.data.shadowedSeqs.includes(promptSeq(history, label)), `${label} is shadowed`)
  }
  assert.ok(!summary.data.shadowedSeqs.includes(recentReply.seq), 'the latest reply stays verbatim')

  // The queued prompt waited for the attempt, then saw checkpoint + recent tail.
  const queuedStart = ofType(events, 'turn/start')
  assert.equal(queuedStart.length, 1)
  assert.ok(queuedStart[0].seq > end.seq, 'queued work starts after the attempt closes')
  const effective = request => {
    for (const label of [...ORIGINALS, 'RECENT_202_PROMPT']) assert.ok(!mentions(request, label), `${label} stays shadowed`)
    const messages = request.body.messages
    const at = position(request, CHECKPOINT)
    assert.equal(messages[0].role, 'system')
    assert.ok(at > 0, 'the checkpoint replaces the shadowed span')
    const replyText = recentReply.data.message.content.filter(block => block.type === 'text').map(block => block.text).join('')
    assert.deepEqual([messages[at + 1].role, textOf(messages[at + 1])], ['assistant', replyText],
      'the retained reply follows the checkpoint verbatim')
  }
  effective(queuedRequest)
  ordered(queuedRequest, CHECKPOINT, 'QUEUED_202_PROMPT')
  // The native command never reached the model as a prompt.
  assert.ok(!mock.requests.some(request => request.body.messages.some(message => textOf(message).trim() === '/compact')))
  assert.ok(!history.some(event => event.type === 'user/message' && userText(event).trim() === '/compact'))

  // Same route and capacity; the next measured prompt is smaller than the last one before.
  const after = await pressure(harness, sessionId)
  assert.equal(after.contextWindow, before.contextWindow)
  assert.ok(after.pressureTokens < before.pressureTokens, `${after.pressureTokens} < ${before.pressureTokens}`)
  assert.ok(after.projectedTokens < before.projectedTokens, `${after.projectedTokens} < ${before.projectedTokens}`)
  evidence('manual', events, { before, after })

  // A cancel arriving after completion changes nothing.
  const { compactionId } = start.data
  assert.deepEqual(await harness.bridge.request('session/compaction/cancel', { sessionId, compactionId }),
    { compactionId, cancelled: false })

  // A fresh Harness process reads the same durable bracket and keeps using the checkpoint.
  await harness.close()
  const reopened = await open(t, { ...options, root })
  await reopened.harness.sdk.request('session/resume', { sessionId }, 60_000)
  const { events: durable } = await reopened.harness.bridge.request('session/history', { sessionId })
  for (const event of [runs[0], start, summary, checkpoint, end, done[0]]) {
    assert.deepEqual(durable.find(row => row.seq === event.seq)?.data, event.data, `durable ${event.type}`)
  }
  await turn(reopened.harness, sessionId, 'RESUMED_202_PROMPT')
  const resumed = reopened.mock.requests.at(-1)
  effective(resumed)
  ordered(resumed, CHECKPOINT, 'QUEUED_202_PROMPT')
  ordered(resumed, 'QUEUED_202_PROMPT', 'RESUMED_202_PROMPT')
})

// A fixture-only small window: W 17200, reserved output 1024 and headroom 1024
// give a threshold of floor(min(0.8 W, W - 1024 - 1024)) = 13760 tokens. The
// seeded history (about 13.2k with Harness 0.3's tool schemas) stays under it;
// the bulky tool call of the next step pushes about a thousand over.
const PRESSURE = {
  contextWindow: 17200, maxTokens: 1024, policy: { headroomTokens: 1024, maxTokens: 512, retainTokens: 200 },
  promptTokens: sized, todos: [{ content: `AUTO_202_TODO ${'detail '.repeat(850)}`, status: 'in_progress' }],
}

test('pressure compaction at a tool step continues the same turn and queues later work', { skip }, async t => {
  const { mock, harness } = await open(t, { ...PRESSURE, reply: summaryReply })
  const sessionId = 's-compact-pressure'
  await seedHistory(harness, sessionId)
  assert.equal(sessionEvents(harness, sessionId, 0).some(event => event.type.startsWith('compaction/')), false)
  const before = await pressure(harness, sessionId)

  mock.set({ delayMs: record => isSummary(record) ? 1000 : 0 })
  const from = harness.sdk.notes.length
  const sent = mock.requests.length
  await harness.sdk.request('session/query', { sessionId, contentBlocks: [{ type: 'text', text: 'MOCK_TOOL AUTO_202_PROMPT' }] })
  await eventAfter(harness, sessionId, from, 'compaction/start')
  await harness.sdk.request('session/query', { sessionId, contentBlocks: [{ type: 'text', text: 'QUEUED_202_PROMPT' }] })
  await harness.sdk.waitFor((frame, index) => index >= from && frame.method === 'session.event'
    && frame.params.sessionId === sessionId && frame.params.event.type === 'turn/end'
    && frame.params.event.data.turn === 5, 'the queued turn ends', 60_000)
  const events = sessionEvents(harness, sessionId, from)
  const { start, summary, checkpoint, end } = committed(events)

  // The attempt belongs to turn 4, between its tool step and the next step.
  assert.deepEqual(ofType(events, 'turn/start').map(event => event.data.turn), [4, 5])
  assert.deepEqual(ofType(events, 'turn/end').map(event => [event.data.turn, event.data.reason.kind]),
    [[4, 'completed'], [5, 'completed']])
  assert.equal(start.data.turn, 4, 'an automatic attempt is owned by its open turn')
  assert.equal(start.data.sourceCommandId, undefined)
  assert.equal(ofType(events, 'command/run').length, 0, 'no native command was involved')
  const [toolResult] = ofType(events, 'tool/result')
  const steps = ofType(events, 'step/start').filter(event => event.data.turn === 4)
  assert.deepEqual(steps.map(event => event.data.step), [1, 2])
  assert.ok(toolResult.seq < start.seq && end.seq < steps[1].seq, 'compacted after step 1, before step 2')
  const turnEnd = ofType(events, 'turn/end')[0]
  const answers = ofType(events, 'assistant/message').filter(event => event.data.turn === 4)
  assert.deepEqual(answers.map(event => event.data.step), [1, 2])
  assert.ok(end.seq < answers[1].seq && answers[1].seq < turnEnd.seq, 'the same turn continued')

  // Regions keep tool pairs, not whole turns: everything before the open
  // turn's indivisible tool call/result pair is shadowed, the pair is not.
  const history = sessionEvents(harness, sessionId, 0)
  for (const label of [...ORIGINALS, 'AUTO_202_PROMPT']) {
    assert.ok(summary.data.shadowedSeqs.includes(promptSeq(history, label)), `${label} is shadowed`)
  }
  assert.ok(!summary.data.shadowedSeqs.includes(answers[0].seq), 'the tool call stays verbatim')
  assert.ok(!summary.data.shadowedSeqs.includes(toolResult.seq), 'the tool result stays verbatim')

  // Requests: step 1, the summary, step 2, then the queued turn.
  const requests = mock.requests.slice(sent)
  assert.deepEqual(requests.map(isSummary), [false, true, false, false])
  const [, summaryRequest, step2, queued] = requests
  for (const label of [...ORIGINALS, 'AUTO_202_PROMPT']) assert.ok(mentions(summaryRequest, label))
  const messages = step2.body.messages
  const call = messages.findIndex(message => message.role === 'assistant' && message.tool_calls?.length === 1)
  const result = messages.findIndex(message => message.role === 'tool')
  const at = position(step2, CHECKPOINT)
  assert.ok(at > 0 && call === at + 1 && result === call + 1, 'checkpoint, then the intact tool pair')
  assert.equal(messages[result].tool_call_id, messages[call].tool_calls[0].id)
  assert.match(messages[call].tool_calls[0].function.arguments, /AUTO_202_TODO/)
  for (const request of [step2, queued]) {
    for (const label of [...ORIGINALS, 'AUTO_202_PROMPT']) assert.ok(!mentions(request, label), `${label} stays shadowed`)
  }
  assert.ok(!mentions(step2, 'QUEUED_202_PROMPT'), 'queued work did not join the running turn')
  ordered(queued, CHECKPOINT, 'QUEUED_202_PROMPT')

  // No ordinary prompt besides the two submitted ones and the checkpoint.
  const prompts = ofType(events, 'user/message').map(userText)
    .filter(text => !text.startsWith('<system-reminder>') && !text.startsWith('Time sampled'))
  assert.equal(prompts.length, 3, JSON.stringify(prompts.map(text => text.slice(0, 40))))
  assert.ok(prompts[0] === 'MOCK_TOOL AUTO_202_PROMPT' && prompts[1] === userText(checkpoint)
    && prompts[2] === 'QUEUED_202_PROMPT')

  const after = await pressure(harness, sessionId)
  assert.equal(after.contextWindow, 17200)
  assert.equal(before.contextWindow, 17200)
  assert.ok(after.pressureTokens < before.pressureTokens, `${after.pressureTokens} < ${before.pressureTokens}`)
  evidence('pressure', events, { before, after, thresholdTokens: 13760 })
})

test('a failed pressure summary closes its attempt and the turn continues uncompacted', { skip }, async t => {
  const { mock, harness } = await open(t, {
    ...PRESSURE, fail: record => isSummary(record) ? { status: 400, message: 'scripted summary failure' } : undefined,
  })
  const sessionId = 's-compact-pressure-failure'
  await seedHistory(harness, sessionId)
  const sent = mock.requests.length
  const events = await turn(harness, sessionId, 'MOCK_TOOL AUTO_202_PROMPT')
  const starts = ofType(events, 'compaction/start')
  const ends = ofType(events, 'compaction/end')
  assert.equal(starts.length, 1)
  assert.equal(ends.length, 1)
  assert.equal(starts[0].data.turn, 4)
  assert.equal(ends[0].data.turn, 4)
  assert.equal(ends[0].data.compactionId, starts[0].data.compactionId)
  assert.match(ends[0].data.error, /scripted summary failure/)
  assert.equal(ofType(events, 'compaction/summary').length, 0)
  assert.ok(!ofType(events, 'user/message').some(event => userText(event).includes(CHECKPOINT_TAG)))
  assert.deepEqual(ofType(events, 'turn/end').map(event => event.data.reason.kind), ['completed'])
  const requests = mock.requests.slice(sent)
  assert.deepEqual(requests.map(isSummary), [false, true, false], 'step 1, the failed summary, step 2')
  for (const label of ORIGINALS) assert.ok(mentions(requests[2], label), `${label} is still in context`)
  evidence('pressure-summary-failure', events)
})

test('a context-overflow rejection compacts inside the turn and retries it once', { skip }, async t => {
  let rejected = 0
  const overflow = record => !isSummary(record) && mentions(record, 'OVERFLOW_202_PROMPT') && rejected++ === 0
    ? { status: 400, message: "This model's maximum context length is 200000 tokens. Your messages resulted in 250000 tokens." }
    : undefined
  // Stock policy: confirmed overflow bypasses the threshold and retained tail.
  const { mock, harness } = await open(t, { reply: summaryReply, promptTokens: sized, fail: overflow })
  const sessionId = 's-compact-overflow'
  await seedHistory(harness, sessionId)
  const sent = mock.requests.length
  const events = await turn(harness, sessionId, 'OVERFLOW_202_PROMPT')
  const { start, end } = committed(events)
  const [attempt] = ofType(events, 'assistant/attempt')
  assert.ok(attempt.seq < start.seq, 'the rejected call is recorded before recovery')
  assert.equal(start.data.turn, ofType(events, 'turn/start')[0].data.turn)
  const [answer] = ofType(events, 'assistant/message')
  assert.ok(end.seq < answer.seq)
  assert.equal(ofType(events, 'turn/end')[0].data.reason.kind, 'completed')
  const requests = mock.requests.slice(sent)
  assert.deepEqual(requests.map(isSummary), [false, true, false], 'rejected, summary, one retry')
  const retry = requests[2]
  ordered(retry, CHECKPOINT, 'OVERFLOW_202_PROMPT')
  for (const label of ORIGINALS) assert.ok(!mentions(retry, label))
  evidence('overflow', events)
})

test('a failed summary is never reported as success and leaves history intact', { skip }, async t => {
  const { mock, harness } = await open(t, {
    promptTokens: sized,
    fail: record => isSummary(record) ? { status: 400, message: 'scripted summary failure' } : undefined,
  })
  const sessionId = 's-compact-failure'
  await seedHistory(harness, sessionId)
  await turn(harness, sessionId, 'RECENT_202_PROMPT')
  const before = await pressure(harness, sessionId)
  const from = harness.sdk.notes.length
  const sent = mock.requests.length
  const result = await compact(harness, sessionId)
  const events = sessionEvents(harness, sessionId, from)
  const [run] = ofType(events, 'command/run')
  assert.equal(result.execution.commandId, run.data.commandId)
  assert.equal(result.execution.result.kind, 'error')
  assert.doesNotMatch(result.execution.result.text, /^Compacted/)
  assert.deepEqual(ofType(events, 'command/done').map(event => event.data),
    [{ commandId: run.data.commandId, kind: 'error', text: result.execution.result.text }])
  const starts = ofType(events, 'compaction/start')
  const ends = ofType(events, 'compaction/end')
  assert.equal(starts.length, 1)
  assert.equal(ends.length, 1)
  assert.equal(ends[0].data.compactionId, starts[0].data.compactionId)
  assert.equal(ends[0].data.turn, null)
  assert.match(ends[0].data.error, /scripted summary failure/)
  assert.equal(ofType(events, 'compaction/summary').length, 0)
  assert.equal(ofType(events, 'user/message').length, 0, 'no surface replacement')
  assert.deepEqual(mock.requests.slice(sent).map(isSummary), [true], 'one summary request, no retry')
  assert.deepEqual(await pressure(harness, sessionId), before, 'occupancy is unchanged')
  evidence('summary-failure', events, { before })
  await turn(harness, sessionId, 'AFTER_FAILURE_202')
  const next = mock.requests.at(-1)
  for (const label of ORIGINALS) assert.ok(mentions(next, label), `${label} is still in context`)
  assert.ok(!mentions(next, CHECKPOINT_TAG))
})

test('/compact during a running turn is refused without an attempt or a model prompt', { skip }, async t => {
  const { mock, harness } = await open(t, { promptTokens: sized })
  const sessionId = 's-compact-busy'
  await seedHistory(harness, sessionId)
  mock.set({ delayMs: record => mentions(record, 'SLOW_202_PROMPT') ? 1500 : 0 })
  const from = harness.sdk.notes.length
  const sent = mock.requests.length
  await harness.sdk.request('session/query', { sessionId, contentBlocks: [{ type: 'text', text: 'SLOW_202_PROMPT' }] })
  await harness.sdk.waitFor((frame, index) => index >= from && frame.method === 'session.status'
    && frame.params.sessionId === sessionId && frame.params.status === 'running', 'running')
  const result = await compact(harness, sessionId)
  assert.equal(result.execution.result.kind, 'error')
  assert.match(result.execution.result.text, /unavailable/)
  const end = await eventAfter(harness, sessionId, from, 'turn/end')
  assert.equal(end.data.reason.kind, 'completed', 'the running turn is undisturbed')
  const events = sessionEvents(harness, sessionId, from)
  assert.equal(events.some(event => event.type.startsWith('compaction/')), false)
  const [run] = ofType(events, 'command/run')
  assert.deepEqual(ofType(events, 'command/done').map(event => event.data),
    [{ commandId: run.data.commandId, kind: 'error', text: result.execution.result.text }])
  assert.ok(!ofType(events, 'user/message').some(event => userText(event).includes('/compact')))
  const requests = mock.requests.slice(sent)
  assert.equal(requests.length, 1, 'only the running turn reached the model')
  assert.ok(!isSummary(requests[0]))
  evidence('busy', events)
})
