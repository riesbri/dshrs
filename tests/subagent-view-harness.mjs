// Opt-in pinned-Harness contract suite for subagent conversations in /work.
//
//   DSHRS_PINNED_RUNTIME=target/pinned node --test tests/subagent-view-harness.mjs
//
// A loopback model streams reasoning and is held in the middle of a step, so a
// conversation can be opened there. See tests/pinned-harness.mjs for the
// isolation every case gets.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { once } from 'node:events'
import http from 'node:http'
import { openHarness, scratch, seedProfile, skip, turn } from './pinned-harness.mjs'

const KEY = 'sk-synthetic-view-0001'
const textOf = content => typeof content === 'string' ? content : (content ?? []).map(part => part?.text ?? '').join('')

/** Replies by the last `ROLE:<name>` in the prompts; `gate` holds a reply after its first reasoning. */
async function model({ calls, gate }) {
  const server = http.createServer((request, response) => {
    let body = ''
    request.on('data', chunk => { body += chunk })
    request.on('end', async () => {
      if (request.method === 'GET') return response.end(JSON.stringify({ data: [{ id: 'mock/alpha' }] }))
      const { messages } = JSON.parse(body)
      const at = messages.findLastIndex(message => message.role === 'user' && /ROLE:/.test(textOf(message.content)))
      const role = textOf(messages[at]?.content).match(/ROLE:(\w+)/g)?.at(-1).slice(5)
      const answered = messages.slice(at).some(message => message.role === 'tool')
      response.writeHead(200, { 'content-type': 'text/event-stream' })
      const send = (delta, finish = null) => response.write(`data: ${JSON.stringify({
        id: 'x', object: 'chat.completion.chunk', model: 'mock/alpha', choices: [{ index: 0, delta, finish_reason: finish }],
      })}\n\n`)
      send({ role: 'assistant', reasoning_content: `${role} thinks ` })
      if (answered) await gate(role)
      send({ reasoning_content: 'it through.' })
      const tools = answered ? [] : calls[role] ?? []
      tools.forEach(([name, args], index) => send({ tool_calls: [
        { index, id: `call_${role}_${index}`, type: 'function', function: { name, arguments: JSON.stringify(args) } },
      ] }))
      // The copy's reply alone is over the 2 MiB an opening may take.
      if (tools.length === 0) send({ content: `${role === 'copy' ? '界'.repeat(1024 * 1024) : ''}${role} is done.` })
      send({}, tools.length === 0 ? 'stop' : 'tool_calls')
      response.end('data: [DONE]\n\n')
    })
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  return { url: `http://127.0.0.1:${server.address().port}/v1`, close: () => { server.close(); server.closeAllConnections() } }
}

test('a subagent is followed live from the middle of a step, and read after it finished', { skip }, async t => {
  let release
  const held = new Promise(resolve => { release = resolve })
  const mock = await model({
    calls: {
      root: [
        ['subagent', { description: 'worker', prompt: 'ROLE:worker look around' }],
        ['subagent_fork', { description: 'copy', prompt: 'ROLE:copy go on' }],
      ],
      worker: [['bash', { command: 'echo from-the-worker', description: 'print' }]],
    },
    gate: role => role === 'worker' ? held : undefined,
  })
  t.after(mock.close)
  const root = scratch()
  seedProfile(root, { 'mock-gw': {
    displayName: 'Mock', api: 'openai-completions', baseURL: mock.url, apiKeyEnv: 'MOCK_GW_API_KEY',
    models: [{ id: 'mock/alpha', contextWindow: 200000, maxTokens: 4096 }],
  } })
  const options = { provider: 'mock-gw', model: 'mock/alpha', env: { MOCK_GW_API_KEY: KEY } }
  let harness = await openHarness(root, options)
  t.after(() => harness.close())
  const sessionId = 's-view'
  await turn(harness, sessionId, 'ROLE:warm hello')
  await harness.bridge.request('work/watch', { sessionId, active: true })
  await harness.sdk.request('session/query', { sessionId, contentBlocks: [{ type: 'text', text: 'ROLE:root start' }] })

  // The worker's second step has begun and is held there.
  const thinking = () => harness.bridge.notes.filter(frame => frame.method === 'session/stream'
    && frame.params.kind === 'reasoning' && frame.params.text === 'worker thinks ')
  await harness.bridge.waitFor(() => thinking().length === 2, 'the held step')
  const worker = thinking()[0].params.sessionId
  const open = async childId => {
    const from = harness.bridge.notes.length
    assert.equal((await harness.bridge.request('work/conversation', { sessionId, childId, active: true })).active, true)
    const frame = harness.bridge.notes.slice(from).find(note => note.method === 'work/conversation')
    assert.ok(Buffer.byteLength(JSON.stringify(frame)) < 2 * 1024 * 1024, 'the opening is over its limit')
    return frame.params
  }
  const live = await open(worker)
  assert.equal(live.running, true)
  assert.equal(live.inherited, false)
  assert.deepEqual(live.unfinished, { reasoning: 'worker thinks ', text: '' })
  const shown = JSON.stringify(live.events)
  assert.match(shown, /look around/)
  assert.match(shown, /worker thinks it through\./)
  assert.match(shown, /from-the-worker/)
  assert.doesNotMatch(shown, /system-reminder/)
  release()
  await harness.sdk.waitFor(frame => frame.method === 'subagent.finished' && frame.params.childSessionId === worker, 'the end')
  const later = harness.bridge.notes.filter(note => note.params?.childId === worker)
  const streamed = live.unfinished.reasoning + later
    .filter(note => note.method === 'work/conversation-stream' && note.params.kind === 'reasoning')
    .map(note => note.params.text).join('')
  assert.equal(streamed, 'worker thinks it through.')
  const events = [...live.events, ...later.filter(note => note.method === 'work/conversation-event').map(note => note.params.event)]
  assert.equal(events.at(-1).type, 'turn/end')

  // Harness has unloaded it; the stored conversation is the one followed live.
  assert.deepEqual((await open(worker)).events, events)
  const others = async () => (await harness.bridge.request('work/snapshot', { sessionId })).others ?? []
  let fork
  for (let tries = 0; fork === undefined && tries < 100; tries += 1) {
    fork = (await others()).find(other => other.id !== worker && !other.running)
    if (fork === undefined) await new Promise(resolve => setTimeout(resolve, 50))
  }
  const copy = await open(fork.id)
  assert.equal(copy.inherited, true)
  assert.doesNotMatch(JSON.stringify(copy.events), /ROLE:warm/)
  const reply = copy.events.findLast(event => event.type === 'assistant/message').data.message.content.at(-1).text
  assert.match(reply, /^\[Earlier output left out\]\n界+copy is done\.$/)

  // Another session cannot be read, in either direction.
  await turn(harness, 's-stranger', 'ROLE:stranger hello')
  await assert.rejects(open('s-stranger'), /does not belong to this session/)

  // After a restart nothing is in memory.
  await harness.close()
  harness = await openHarness(root, options)
  await harness.sdk.request('session/resume', { sessionId })
  await harness.bridge.request('work/watch', { sessionId, active: true })
  assert.deepEqual((await open(worker)).events, events)
})
