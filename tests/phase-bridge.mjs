import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdtemp, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'

const bridge = new URL('../src/bridge/dshrs-bridge.mjs', import.meta.url).href

// Runs in a fresh process because the plugin reads DSHRS_PHASE_LOG at module
// load. It checks that the bridge still answers history and interrupt requests.
const probe = `
import { createServer } from 'node:net'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { apply } from ${JSON.stringify(bridge)}

const dir = mkdtempSync(join(tmpdir(), 'dsh-phase-bridge-'))
const socket = join(dir, 'bridge.sock')
const cancelled = []
const agent = {
  status: 'idle',
  session: {
    id: 's',
    seq: 1,
    readEvents: async () => [{ seq: 0, type: 'session/title', data: { title: 'kept' } }],
  },
  cancel: (...args) => cancelled.push(args),
}
const ctx = {
  agents: new Map([['s', agent]]),
  get() {},
  on() { return () => {} },
  effect() {},
}
const server = createServer()
function finish(code) {
  server.close()
  rmSync(dir, { recursive: true, force: true })
  if (code === 0) {
    process.stdout.write('bridge-ok\\n', () => process.exit(0))
  } else {
    process.stderr.write('bridge-failed\\n', () => process.exit(1))
  }
}
server.on('connection', peer => {
  const lines = createInterface({ input: peer })[Symbol.asyncIterator]()
  ;(async () => {
    const ready = JSON.parse((await lines.next()).value)
    if (ready.method !== 'bridge/ready') throw new Error('missing ready')
    const ask = async (id, method, params) => {
      peer.write(JSON.stringify({ id, method, params }) + '\\n')
      return JSON.parse((await lines.next()).value)
    }
    const history = await ask(1, 'session/history', { sessionId: 's' })
    const interrupt = await ask(2, 'session/interrupt', { sessionId: 's' })
    if (history.result?.events?.[0]?.data?.title !== 'kept') throw new Error('history failed')
    if (interrupt.result?.accepted !== true || cancelled.length !== 1) throw new Error('interrupt failed')
    peer.destroy()
    finish(0)
  })().catch(error => {
    process.stderr.write(String(error?.stack ?? error) + '\\n')
    finish(1)
  })
})
server.listen(socket, () => apply(ctx, { socket }))
`

function runProbe(t, phaseLog) {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, ['--input-type=module', '--eval', probe], {
      env: { ...process.env, DSHRS_PHASE_LOG: phaseLog },
      stdio: ['ignore', 'pipe', 'pipe'],
    })
    let stdout = ''
    let stderr = ''
    let settled = false
    const done = (callback, value) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      callback(value)
    }
    const timer = setTimeout(() => {
      child.kill('SIGKILL')
      done(reject, new Error(`bridge probe timed out: ${stderr}`))
    }, 5000)
    t.after(() => {
      if (!settled) child.kill('SIGKILL')
    })
    child.stdout.setEncoding('utf8')
    child.stderr.setEncoding('utf8')
    child.stdout.on('data', chunk => { stdout += chunk })
    child.stderr.on('data', chunk => { stderr += chunk })
    child.on('error', error => done(reject, error))
    child.on('close', (code, signal) => done(resolve, { code, signal, stdout, stderr }))
  })
}

async function withDir(t) {
  const dir = await mkdtemp(join(tmpdir(), 'dsh-phase-log-'))
  t.after(() => rm(dir, { recursive: true, force: true }))
  return dir
}

test('an unusable phase log path degrades to a no-op without breaking the bridge', { timeout: 10000 }, async t => {
  const dir = await withDir(t)
  // Missing parent directory (ENOENT) and an existing directory (EISDIR).
  for (const bad of [join(dir, 'missing', 'phase.log'), dir]) {
    const result = await runProbe(t, bad)
    assert.equal(result.code, 0, `${bad}: ${result.stderr}`)
    assert.equal(result.stdout, 'bridge-ok\n')
  }
})

test('a writable phase log still records plugin markers', { timeout: 10000 }, async t => {
  const dir = await withDir(t)
  const log = join(dir, 'phase.log')
  const result = await runProbe(t, log)
  assert.equal(result.code, 0, result.stderr)
  assert.equal(result.stdout, 'bridge-ok\n')
  const lines = (await readFile(log, 'utf8')).trim().split('\n')
  for (const line of lines) {
    const fields = line.split('\t')
    assert.equal(fields[0], 'plugin', line)
    assert.match(fields[1], /^\d+$/, line)
    assert.match(fields[2], /^[a-z_]+$/, line)
    assert.match(fields[3], /^\d+$/, line)
    assert.match(fields[4], /^\d+$/, line)
  }
  const names = lines.map(line => line.split('\t')[2])
  assert.ok(names.includes('plugin_ready'), lines.join('\n'))
  assert.ok(lines.some(line => line.includes('\tplugin_reply\t') && line.includes('id=1')), lines.join('\n'))
  assert.ok(lines.some(line => line.includes('\tplugin_reply\t') && line.includes('id=2')), lines.join('\n'))
})
