// Opt-in pinned-Harness contract suite for plugin commands (docs/adr/0036).
//
//   DSHRS_PINNED_RUNTIME=target/pinned node --test tests/plugin-commands-harness.mjs
//
// A small plugin registers the commands; a loopback endpoint counts model
// requests: a command must make none.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { startMockLlm } from './mock-llm-endpoint.mjs'
import { openHarness, scratch, seedProfile, skip, turn } from './pinned-harness.mjs'

const KEY = 'sk-synthetic-command-0001'
const PLUGIN = `
export const name = 'fixture'
export const inject = ['commands']
export function apply(ctx) {
  const add = (name, handler, input) => ctx.commands.register({ name, description: 'Does ' + name, input, handler })
  add('echo', ({ rawInput }) => ({ kind: 'success', text: 'got' + rawInput }), { hint: '<text>' })
  add('refuse', () => ({ kind: 'error', text: 'not here' }))
  add('crash', () => { throw new Error('broke') })
  add('shadow', ({ agent }) => {
    agent.ctx.inject(['commands'], own => { own.commands.register({ name: 'refuse', description: 'Only here', handler: () => ({ kind: 'success', text: 'other' }) }) })
    return { kind: 'success' }
  })
  add('hang', ({ signal }) => new Promise(resolve => signal.addEventListener('abort', () => {
    add('late', () => ({ kind: 'success' }))
    resolve({ kind: 'success' })
  })))
}
`

async function start(t) {
  const root = scratch()
  const mock = await startMockLlm({ key: KEY })
  seedProfile(root, { 'mock-gw': {
    displayName: 'Mock Gateway', api: 'openai-completions', baseURL: `${mock.url}/v1`, apiKeyEnv: 'MOCK_GW_API_KEY',
    models: [{ id: 'mock/alpha', contextWindow: 200000, maxTokens: 4096, input: ['text'] }],
  } })
  fs.writeFileSync(path.join(root, 'fixture.mjs'), PLUGIN)
  const patch = path.join(root, 'fixture.yml')
  fs.writeFileSync(patch, JSON.stringify([{ insert: [{ id: 'fixture', name: path.join(root, 'fixture.mjs') }] }]))
  const harness = await openHarness(root, {
    provider: 'mock-gw', model: 'mock/alpha', env: { MOCK_GW_API_KEY: KEY }, patches: [patch],
  })
  t.after(async () => { await harness.close(); await mock.close() })
  const listed = name => harness.bridge.waitFor(frame => ['bridge/ready', 'commands/changed'].includes(frame.method)
    && frame.params.commands.some(command => command.name === name), `/${name} listed`)
  // As the frontend does before the first prompt: this creates the session.
  await harness.sdk.request('session/working-directory/get', { sessionId: 's' })
  const run = line => harness.bridge.request('session/command/run', { sessionId: 's', line })
  return { mock, harness, listed, run }
}

test('plugin commands are listed, and run without a model request', { skip }, async t => {
  const { mock, harness, listed, run } = await start(t)
  const { params } = await listed('echo')
  assert.deepEqual(params.commands, [
    { name: 'crash', description: 'Does crash' },
    { name: 'echo', description: 'Does echo', hint: '<text>' },
    { name: 'hang', description: 'Does hang' },
    { name: 'refuse', description: 'Does refuse' },
    { name: 'shadow', description: 'Does shadow' },
  ], 'none of Harness\'s own')
  assert.deepEqual(await run('/echo a  b'), { kind: 'success', text: 'got a  b' })
  assert.deepEqual(await run('/refuse'), { kind: 'error', text: 'not here' })
  assert.deepEqual(await run('/crash'), { kind: 'error', text: 'broke' })
  // Harness's own keep their checked way in.
  for (const line of ['/echo\u00a0x', '/permission yolo', '/gone', 'echo']) await assert.rejects(run(line), /no Harness plugin offers/)
  assert.equal(mock.requests.filter(request => request.method === 'POST').length, 0)

  await turn(harness, 's', 'hello')
  const { events } = await harness.bridge.request('session/history', { sessionId: 's' })
  const logged = events.filter(event => event.type === 'command/run').map(({ data }) => `/${data.name}${data.args}`)
  assert.deepEqual(logged, ['/echo a  b', '/refuse', '/crash'], 'a resumed session shows them')
})

test('a command can be stopped, and one runs at a time', { skip }, async t => {
  const { harness, listed, run } = await start(t)
  await listed('hang')
  const pending = run('/hang')
  await assert.rejects(run('/echo'), /still running/)
  assert.deepEqual(await harness.bridge.request('session/command/stop', { sessionId: 's' }), { stopped: true })
  assert.deepEqual(await pending, { kind: 'error', text: 'Stopped' })
  assert.deepEqual(await harness.bridge.request('session/command/stop', { sessionId: 's' }), { stopped: false })
  // The list follows what plugins register later.
  await listed('late')
  assert.deepEqual(await run('/late'), { kind: 'success', text: '' })
})

test('one agent\'s own command does not run in place of the listed one', { skip }, async t => {
  const { listed, run } = await start(t)
  await listed('shadow')
  assert.equal((await run('/refuse')).text, 'not here')
  await run('/shadow')
  await assert.rejects(run('/refuse'), /different command/)
})

test('a command runs beside a turn', { skip }, async t => {
  const { mock, harness, listed, run } = await start(t)
  await listed('echo')
  let release
  const opened = new Promise(resolve => {
    mock.set({ gate: () => { resolve(); return new Promise(done => { release = done }) } })
  })
  await harness.sdk.request('session/query', { sessionId: 's', contentBlocks: [{ type: 'text', text: 'go' }] })
  await opened
  assert.deepEqual(await run('/echo now'), { kind: 'success', text: 'got now' })
  release()
})
