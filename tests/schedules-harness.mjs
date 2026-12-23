// Opt-in pinned-Harness contract suite for schedules in `/work` and for
// watching with a background script (docs/adr/0022).
//
//   DSHRS_PINNED_RUNTIME=target/pinned node --test tests/schedules-harness.mjs
//
// A loopback model makes the tool calls. Isolated homes, synthetic keys.
import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import fs from 'node:fs'
import path from 'node:path'
import { test } from 'node:test'
import { startMockLlm } from './mock-llm-endpoint.mjs'
import { openHarness, scratch, seedProfile, skip, turn } from './pinned-harness.mjs'

const SESSION = 'schedule-session'
const utc = date => date.toISOString().slice(0, 19).replaceAll(/[-:]/g, '')

/** Runs `body` with a model that answers the prompt `word` with one tool call. */
async function withHarness(word, call, body) {
  const root = scratch()
  let called = false
  const llm = await startMockLlm({
    key: 'synthetic',
    toolCall: record => {
      // Harness adds context messages after the prompt.
      if (called || !JSON.stringify(record.body.messages).includes(word)) return undefined
      called = true
      return call()
    },
  })
  seedProfile(root, { mock: {
    api: 'openai-completions', baseURL: `${llm.url}/v1`, apiKeyEnv: 'SYNTHETIC_KEY',
    models: [{ id: 'mock/alpha', contextWindow: 200000, maxTokens: 4096 }],
  } })
  let harness
  try {
    harness = await openHarness(root, { provider: 'mock', model: 'mock/alpha', env: { SYNTHETIC_KEY: 'synthetic' } })
    await body({ root, llm, harness, work: (method, params = {}) =>
      harness.bridge.request(method, { sessionId: SESSION, ...params }) })
  } finally {
    await harness?.close()
    await llm.close()
    fs.rmSync(root, { recursive: true, force: true })
  }
}

/** Waits for one event of the session; a timeout says which ones came instead. */
const event = (harness, matches, label) => harness.sdk.waitFor(frame => frame.method === 'session.event'
  && frame.params.sessionId === SESSION && matches(frame.params.event), label).catch(error => {
  const seen = harness.sdk.notes.filter(frame => frame.method === 'session.event')
    .map(({ params: { event: { type, data } } }) => data?.source ? `${type}(${data.source.kind})` : type)
  throw new Error(`${error.message}\nevents: ${seen.join(', ')}\nstderr: ${harness.stderr().slice(-2000)}`)
})

const until = async (read, matches) => {
  for (let attempt = 0; attempt < 100; attempt += 1) {
    const value = await read()
    if (matches(value)) return value
    await new Promise(resolve => setTimeout(resolve, 50))
  }
  assert.fail(`never settled: ${JSON.stringify(await read())}`)
}

test('a schedule is listed, runs, pauses, resumes and is deleted', { skip, timeout: 60_000 }, async () => {
  const create = () => ({ name: 'schedule_create', arguments: {
    title: 'Watch PRs', prompt: 'Look at the pull requests.', target: 'this_session',
    rrule: `DTSTART:${utc(new Date(Date.now() + 3000))}Z\nRRULE:FREQ=MINUTELY;INTERVAL=5;COUNT=24`,
  } })
  await withHarness('SOON', create, async ({ root, harness, work }) => {
    await turn(harness, SESSION, 'SOON')
    await work('work/watch', { active: true })
    const list = async () => (await work('work/snapshot')).schedules ?? []
    const [item] = await until(list, items => items.length === 1)
    assert.equal(item.title, 'Watch PRs')
    assert.equal(item.repeat, 'every 5 minutes, 24 times')
    assert.deepEqual([item.here, item.target], [true, 'this-session'])

    const { params } = await event(harness, ({ type, data }) => type === 'user/message'
      && data.source.kind === 'schedule', 'the scheduled run')
    // What src/sdk/schedules.rs reads.
    assert.match(params.event.data.content[0].text, /^reminders_json: \[\{.*"reminder_prompt":"Look at the pull requests\."/m)
    await until(list, ([ran]) => ran?.lastText !== undefined && ran.state === 'waiting')

    const stored = () => Object.values(JSON.parse(
      fs.readFileSync(path.join(root, 'dsh/storages/schedule.json'), 'utf8')).tables.tasks)
    const change = async (action, expectedUpdatedAt) => work('work/schedule', {
      id: item.id, action, expectedUpdatedAt: expectedUpdatedAt ?? (await list())[0].updatedAt,
    })
    // The run above changed the task, so what was read before it is out of date.
    assert.notEqual((await list())[0].updatedAt, item.updatedAt)
    for (const action of ['pause', 'delete']) {
      const refused = await change(action, item.updatedAt)
      assert.equal(refused.status, 'failed', JSON.stringify(refused))
      assert.match(refused.message, /changed meanwhile/)
    }
    assert.equal(stored()[0].status, 'active')
    assert.equal((await change('pause')).status, 'requested')
    await until(list, ([now]) => now.state === 'paused')
    assert.equal(stored()[0].status, 'paused')
    assert.equal((await work('work/watch', { active: true })).counts.schedules, 0)
    assert.equal((await change('resume')).status, 'requested')
    await until(list, ([now]) => now.state === 'waiting')
    assert.equal((await change('delete')).status, 'requested')
    await until(list, items => items.length === 0)
    assert.deepEqual(stored(), [])
  })
})

/**
 * The parts of Harness's notice that a background job ended. Its first line
 * repeats the command; the output follows, stdout first and then, if there is
 * any, stderr under its own heading. Sandboxes write their warnings there.
 */
function jobNotice(text) {
  const mark = '. Output:\n'
  const at = text.indexOf(mark)
  const head = at < 0 ? text : text.slice(0, at)
  const output = at < 0 ? '' : text.slice(at + mark.length)
  const heading = /^\[stderr\]\n/m.exec(output)
  return {
    status: / finished \[status: (.*)\](?:\. No new output\.)?$/s.exec(head)?.[1],
    stdout: (heading === null ? output : output.slice(0, heading.index)).replace(/\n$/, ''),
    stderr: heading === null ? '' : output.slice(heading.index + heading[0].length),
  }
}

test('a job notice is read as status, stdout and stderr', () => {
  const head = 'background job bash-1 (bash: cat change) finished [status: completed, exit code: 0]'
  const status = 'completed, exit code: 0'
  for (const [output, stdout, stderr] of [
    ['. Output:\ntoken', 'token', ''],
    ['. Output:\ntoken\n[stderr]\nsandbox: a warning\nand more', 'token', 'sandbox: a warning\nand more'],
    // Only on stderr, or beside other text: not the expected output.
    ['. Output:\n[stderr]\ntoken', '', 'token'],
    ['. Output:\ntoken\nextra\n[stderr]\nwarning', 'token\nextra', 'warning'],
    ['. No new output.', '', ''],
  ]) {
    assert.deepEqual(jobNotice(head + output), { status, stdout, stderr }, output)
  }
  const refused = jobNotice(`${head.replace('code: 0', 'code: 71; [sandbox: it did not run]')}. Output:\n[stderr]\nno`)
  assert.equal(refused.status, 'completed, exit code: 71; [sandbox: it did not run]')
})

test('the model is told how to watch, and a script that exits wakes it', { skip, timeout: 60_000 }, async () => {
  // The script prints what the test writes once the session is idle, so the
  // text can come only from running it: the notice also repeats the command.
  const found = `commit-${randomUUID()}`
  const watch = () => ({ name: 'bash', arguments: {
    command: 'until [ -e change ]; do sleep 0.1; done; cat change && echo a warning >&2',
    description: 'Watch the PR', run_in_background: true,
  } })
  await withHarness('WATCH', watch, async ({ root, llm, harness }) => {
    await turn(harness, SESSION, 'WATCH')
    const system = JSON.stringify(llm.requests.find(request => request.method === 'POST').body.messages[0])
    assert.match(system, /When the user asks you to watch something/)
    // The session is idle now. No prompt follows; only the script's exit does.
    const asked = llm.requests.length
    const change = path.join(root, 'work/change')
    fs.writeFileSync(`${change}.new`, found)
    fs.renameSync(`${change}.new`, change)

    const { params } = await event(harness, ({ type, data }) => type === 'user/message'
      && data.source.kind === 'tool-jobs', 'the notice that the script ended')
    const notice = params.event.data.content.map(block => block.text).join('\n')
    const { status, stdout, stderr } = jobNotice(notice)
    assert.equal(status, 'completed, exit code: 0', `the script did not succeed: ${notice}`)
    assert.equal(stdout, found, `the script's stdout is not what it read: ${notice}`)
    // A sandbox may add warnings of its own.
    assert.ok(stderr.split('\n').includes('a warning'), `the script's stderr is missing: ${notice}`)
    await event(harness, ({ type, data }) => type === 'turn/end' && data.turn === 2, 'the turn the notice starts')
    const woken = llm.requests.slice(asked).filter(request => request.method === 'POST')
    assert.ok(woken.some(request => JSON.stringify(request.body.messages).includes(found)),
      `the model was not told; it got ${woken.length} requests after the script ended`)
  })
})
