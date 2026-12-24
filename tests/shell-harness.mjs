// Opt-in pinned-Harness contract suite for shell mode (docs/adr/0026).
//
//   DSHRS_PINNED_RUNTIME=target/pinned node --test tests/shell-harness.mjs
//
// The commands run in the real Harness shell service. A loopback endpoint
// (tests/mock-llm-endpoint.mjs) counts model requests: a command must make none.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { startMockLlm } from './mock-llm-endpoint.mjs'
import { openHarness, scratch, seedProfile, skip, turn } from './pinned-harness.mjs'

const KEY = 'sk-synthetic-shell-0001'
const route = url => ({
  displayName: 'Mock Gateway', api: 'openai-completions', baseURL: `${url}/v1`, apiKeyEnv: 'MOCK_GW_API_KEY',
  models: [{ id: 'mock/alpha', contextWindow: 200000, maxTokens: 4096, input: ['text'] }],
})
const pause = ms => new Promise(resolve => { setTimeout(resolve, ms) })
const alive = pid => { try { process.kill(pid, 0); return true } catch { return false } }
const inferences = mock => mock.requests.filter(request => request.method === 'POST')

async function start(t, root = scratch(), mock = undefined) {
  mock ??= await startMockLlm({ key: KEY })
  seedProfile(root, { 'mock-gw': route(mock.url) })
  const harness = await openHarness(root, { provider: 'mock-gw', model: 'mock/alpha', env: { MOCK_GW_API_KEY: KEY } })
  t.after(async () => { await harness.close(); await mock.close() })
  const run = (sessionId, id, command) => harness.bridge.request('session/shell/run', { sessionId, run: id, command })
  // As the frontend does before the first prompt: this creates the session.
  const touch = sessionId => harness.sdk.request('session/working-directory/get', { sessionId })
  const recorded = (sessionId, id) => harness.sdk.waitFor(frame => frame.method === 'session.event'
    && frame.params.sessionId === sessionId && frame.params.event.type === 'agent/inbox/spliced'
    && frame.params.event.data.inserted.some(entry => entry.source?.run === id), `run ${id} recorded`)
  return { root, mock, harness, run, touch, recorded }
}

test('a command runs without a model request and is context for the next prompt', { skip }, async t => {
  const { root, mock, harness, run, touch, recorded } = await start(t)
  await touch('s')
  const result = await run('s', 1, 'echo out; echo err >&2; pwd; touch made; exit 3')
  assert.equal(result.output, `out\nerr\n${fs.realpathSync(path.join(root, 'work'))}\n`)
  assert.ok(Number.isInteger(result.durationMs))
  assert.deepEqual({ ...result, output: '', durationMs: 0 },
    { output: '', durationMs: 0, exitCode: 3, signal: null, stopped: false, truncated: false })
  assert.ok(fs.existsSync(path.join(root, 'work/made')))
  await recorded('s', 1)
  await pause(1500)
  assert.equal(inferences(mock).length, 0)
  assert.equal(harness.sdk.notes.some(frame => frame.params?.event?.type === 'turn/start'), false)

  await turn(harness, 's', 'what happened?')
  assert.equal(inferences(mock).length, 1)
  const body = JSON.stringify(inferences(mock)[0].body)
  for (const part of ['exit 3', '\\nerr\\n', '[exit code: 3]', 'what happened?']) assert.ok(body.includes(part), part)
  assert.ok(body.indexOf('[exit code: 3]') < body.indexOf('what happened?'), 'the command precedes the prompt')
})

test('a result that arrives during a turn waits for it to end', { skip }, async t => {
  const { mock, harness, run, recorded } = await start(t)
  await turn(harness, 's', 'warm up')
  let release
  const opened = new Promise(resolve => {
    mock.set({ gate: () => { resolve(); return new Promise(done => { release = done }) } })
  })
  await harness.sdk.request('session/query', { sessionId: 's', contentBlocks: [{ type: 'text', text: 'go' }] })
  await opened
  assert.equal((await run('s', 1, 'echo meanwhile')).output, 'meanwhile\n')
  release()
  await recorded('s', 1)
  await pause(1500)
  assert.equal(inferences(mock).length, 2, 'no extra step or turn')
})

test('output streams, and stopping ends the whole command', { skip }, async t => {
  const { harness, run, touch } = await start(t)
  await touch('s')
  const pending = run('s', 1, 'sleep 300 & echo "pid $!"; wait')
  const live = await harness.bridge.waitFor(frame => frame.method === 'session/shell-output', 'live output')
  assert.equal(live.params.run, 1)
  const pid = Number(/pid (\d+)/.exec(live.params.text)[1])
  assert.ok(alive(pid))
  assert.deepEqual(await harness.bridge.request('session/shell/stop', { run: 1 }), { stopped: true })
  const result = await pending
  assert.equal(result.stopped, true)
  assert.equal(result.output, `pid ${pid}\n`)
  assert.equal(alive(pid), false)
  assert.deepEqual(await harness.bridge.request('session/shell/stop', { run: 1 }), { stopped: false })
})

test('closing Harness ends a running command', { skip }, async t => {
  const { harness, run, touch } = await start(t)
  await touch('s')
  run('s', 1, 'sleep 300 & echo "pid $!"; wait').catch(() => {})
  const live = await harness.bridge.waitFor(frame => frame.method === 'session/shell-output', 'live output')
  const pid = Number(/pid (\d+)/.exec(live.params.text)[1])
  await harness.close()
  assert.equal(alive(pid), false)
})

test('a recorded command survives a restart without starting a turn', { skip }, async t => {
  const first = await start(t)
  await turn(first.harness, 's', 'warm up')
  await first.run('s', 7, 'echo kept')
  await first.recorded('s', 7)
  await first.harness.close()
  const { mock, harness } = await start(t, first.root)
  await harness.sdk.request('session/resume', { sessionId: 's' })
  const { events } = await harness.bridge.request('session/history', { sessionId: 's' })
  const entry = events.filter(event => event.type === 'agent/inbox/spliced')
    .flatMap(event => event.data.inserted).find(message => message.source.run === 7)
  assert.equal(entry.source.kind, 'user-shell')
  assert.equal(entry.source.command, 'echo kept')
  assert.equal(entry.content[1].text, 'kept\n')
  await pause(1500)
  assert.equal(inferences(mock).length, 0)
  await turn(harness, 's', 'go on')
  assert.ok(JSON.stringify(inferences(mock)[0].body).includes('echo kept'))
})
