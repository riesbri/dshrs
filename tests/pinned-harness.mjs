// Helpers for opt-in suites that drive the pinned Harness SDK and the real
// embedded bridge plugin over its socket (see tests/custom-provider-harness.mjs).
//
// The runtime is an `npm install` of the manifest-pinned @deepseek-ai/dsh (see
// tests/pty-harness.md). Each case gets a fresh DSH_HOME/HOME/TMPDIR, a
// deterministic loopback endpoint (tests/mock-llm-endpoint.mjs) and synthetic
// keys; no inherited environment, profile, credential or network is used. The
// real embedded bridge plugin is loaded exactly as the Rust frontend loads it,
// so bridge methods run against the pinned in-process services.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import fs from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const here = path.dirname(fileURLToPath(import.meta.url))
// Read the pin from the single source of truth so a manifest bump cannot leave
// the opt-in suites silently validating the previous version.
const VERSION = JSON.parse(fs.readFileSync(path.join(here, '../distribution/compatibility.json'), 'utf8')).harness_version
// DSHRS_BRIDGE_PLUGIN runs a suite against another bridge build (regression checks).
const PLUGIN = process.env.DSHRS_BRIDGE_PLUGIN ?? path.join(here, '../src/bridge/dshrs-bridge.mjs')
const RUNTIME = process.env.DSHRS_PINNED_RUNTIME
const DSH = RUNTIME && path.resolve(RUNTIME, 'node_modules/.bin/dsh')
export const skip = DSH && fs.existsSync(DSH) ? false : `set DSHRS_PINNED_RUNTIME to a pinned dsh ${VERSION} install`
if (!skip) {
  const found = JSON.parse(fs.readFileSync(path.resolve(RUNTIME, 'node_modules/@deepseek-ai/dsh/package.json'), 'utf8')).version
  assert.equal(found, VERSION, `pinned runtime must be dsh ${VERSION}`)
}

/** Fresh isolated directories; short root so the bridge socket fits sockaddr limits. */
export function scratch() {
  const root = fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()), 'cp-'))
  for (const dir of ['home', 'dsh', 'work', 'run']) fs.mkdirSync(path.join(root, dir))
  return root
}

/** Seed the SDK profile's own patch, which is where Harness settings writes land. */
export function seedProfile(root, providers) {
  const dir = path.join(root, 'dsh/profiles/sdk')
  fs.mkdirSync(dir, { recursive: true })
  fs.writeFileSync(path.join(dir, 'cordis.patch.yml'), JSON.stringify([{ id: 'llm-pi-ai', config: { providers } }]))
}

/**
 * Declare `providers` in a bundle layer beneath the SDK profile, the way an
 * organisation's shared bundle would: Harness reports it as `base`, not `user`.
 */
export function seedInheritedBundle(root, providers) {
  const dir = path.join(root, 'dsh/profiles/sdk')
  const bundle = path.join(dir, 'node_modules/dshrs-test-inherited')
  fs.mkdirSync(bundle, { recursive: true })
  fs.writeFileSync(path.join(bundle, 'package.json'), JSON.stringify({
    name: 'dshrs-test-inherited', version: '0.0.0', dsh: { bundle: { patch: './cordis.patch.yml' } },
  }))
  fs.writeFileSync(path.join(bundle, 'cordis.patch.yml'), JSON.stringify([{ id: 'llm-pi-ai', config: { providers } }]))
  fs.writeFileSync(path.join(dir, 'package.json'), JSON.stringify({
    name: 'dsh-profile-sdk', private: true, dependencies: {},
    dsh: { profile: { bundles: ['@deepseek-ai/dsh-base', '@deepseek-ai/dsh-sdk-app', 'dshrs-test-inherited'] } },
  }))
}

export function profileDocument(root) {
  const file = path.join(root, 'dsh/profiles/sdk/cordis.patch.yml')
  return fs.existsSync(file) ? fs.readFileSync(file, 'utf8') : ''
}

function lines(stream, onLine) {
  let buffer = ''
  stream.setEncoding('utf8')
  stream.on('data', chunk => {
    buffer += chunk
    for (let index = buffer.indexOf('\n'); index >= 0; index = buffer.indexOf('\n')) {
      const line = buffer.slice(0, index)
      buffer = buffer.slice(index + 1)
      if (line.trim() !== '') onLine(JSON.parse(line))
    }
  })
}

/** A JSON-RPC peer with id correlation and an observable notification log. */
function peer(write) {
  let next = 1
  let requestHandler
  const pending = new Map()
  const notes = []
  const waiters = new Set()
  const api = {
    notes,
    setRequestHandler(handler) { requestHandler = handler },
    respond(id, result) { write({ jsonrpc: '2.0', id, result }) },
    respondError(id, code, message, data) {
      write({ jsonrpc: '2.0', id, error: { code, message, ...(data === undefined ? {} : { data }) } })
    },
    receive(frame) {
      if (frame.id !== undefined && pending.has(frame.id) && frame.method === undefined) {
        const { resolve, reject } = pending.get(frame.id)
        pending.delete(frame.id)
        if (frame.error) reject(Object.assign(new Error(frame.error.message), { data: frame.error.data }))
        else resolve(frame.result)
        return
      }
      notes.push(frame)
      for (const waiter of waiters) waiter()
      if (frame.id !== undefined && frame.method !== undefined && requestHandler !== undefined) {
        const id = frame.id
        Promise.resolve().then(() => requestHandler(frame)).then(
          result => api.respond(id, result),
          error => api.respondError(id, -32000, String(error?.message ?? error)),
        )
      }
    },
    request(method, params = {}, timeoutMs = 30_000) {
      const id = next++
      write({ jsonrpc: '2.0', id, method, params })
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => {
          pending.delete(id)
          reject(new Error(`${method} timed out`))
        }, timeoutMs)
        pending.set(id, {
          resolve: value => { clearTimeout(timer); resolve(value) },
          reject: error => { clearTimeout(timer); reject(error) },
        })
      })
    },
    waitFor(predicate, label, timeoutMs = 30_000) {
      return new Promise((resolve, reject) => {
        const check = () => {
          const hit = notes.find(predicate)
          if (hit === undefined) return
          waiters.delete(check)
          clearTimeout(timer)
          resolve(hit)
        }
        const timer = setTimeout(() => {
          waiters.delete(check)
          reject(new Error(`timed out waiting for ${label}`))
        }, timeoutMs)
        waiters.add(check)
        check()
      })
    },
  }
  return api
}

/**
 * Launch pinned Harness (`--profile sdk`) with the embedded bridge plugin.
 * `onRequest` answers server-to-client JSON-RPC requests (`approval/request`,
 * `user-question/ask`) by returning the result value (or a promise for it).
 * `close` resolves with the child's `{ code, signal }` after it is reaped.
 * @returns {Promise<{sdk, bridge, pid: number, stderr: () => string, close: () => Promise<{code: number | null, signal: string | null}>}>}
 */
export async function openHarness(root, { provider, model, env = {}, patches = [], onRequest }) {
  const socketPath = path.join(root, 'run/b.sock')
  const pluginPath = path.join(root, 'run/dshrs-bridge.mjs')
  fs.copyFileSync(PLUGIN, pluginPath)
  const bridgePatch = path.join(root, 'run/bridge.yml')
  fs.writeFileSync(bridgePatch, JSON.stringify([{ insert: [{ id: 'dshrs-bridge', name: pluginPath, config: { socket: socketPath } }] }]))
  let bridgeSocket
  const bridge = peer(frame => bridgeSocket.write(JSON.stringify(frame) + '\n'))
  const connected = new Promise(resolve => {
    const server = net.createServer(socket => {
      bridgeSocket = socket
      lines(socket, frame => bridge.receive(frame))
      server.close()
      resolve()
    })
    server.listen(socketPath)
  })
  const childEnv = {
    PATH: process.env.PATH,
    HOME: path.join(root, 'home'),
    DSH_HOME: path.join(root, 'dsh'),
    XDG_CONFIG_HOME: path.join(root, 'home/config'),
    XDG_DATA_HOME: path.join(root, 'home/data'),
    XDG_CACHE_HOME: path.join(root, 'home/cache'),
    XDG_STATE_HOME: path.join(root, 'home/state'),
    XDG_RUNTIME_DIR: path.join(root, 'run'),
    TMPDIR: path.join(root, 'run'),
    LC_ALL: 'C.UTF-8',
    ...env,
  }
  const args = ['--profile', 'sdk', '--patch', bridgePatch]
  for (const patch of patches) args.push('--patch', patch)
  const child = spawn(DSH, args, { cwd: path.join(root, 'work'), env: childEnv, stdio: ['pipe', 'pipe', 'pipe'] })
  let stderr = ''
  child.stderr.setEncoding('utf8')
  child.stderr.on('data', chunk => { stderr += chunk })
  const sdk = peer(frame => child.stdin.write(JSON.stringify(frame) + '\n'))
  if (onRequest !== undefined) sdk.setRequestHandler(onRequest)
  lines(child.stdout, frame => sdk.receive(frame))
  const exited = new Promise(resolve => child.once('exit', (code, signal) => resolve({ code, signal })))
  const close = async () => {
    bridgeSocket?.destroy()
    child.stdin.end()
    if (child.exitCode === null && child.signalCode === null) child.kill('SIGTERM')
    const force = setTimeout(() => {
      if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL')
    }, 5000)
    const result = await exited
    clearTimeout(force)
    return result
  }
  try {
    await sdk.request('initialize', {
      cwd: path.join(root, 'work'), provider, model, approvalRequests: true, capabilities: { userQuestions: true },
    }, 60_000)
    await connected
    await bridge.waitFor(frame => frame.method === 'bridge/ready', 'bridge/ready')
  } catch (error) {
    await close()
    throw new Error(`${error.message}\n${stderr.slice(-2000)}`)
  }
  return { sdk, bridge, pid: child.pid, stderr: () => stderr, close }
}

/** Submit one prompt and wait for its turn to settle; returns that session's events. */
export async function turn(harness, sessionId, text, method = 'session/query') {
  const before = harness.sdk.notes.length
  await harness.sdk.request(method, method === 'session/query'
    ? { sessionId, contentBlocks: [{ type: 'text', text }] }
    : { sessionId })
  await harness.sdk.waitFor(
    (frame, index) => index >= before && frame.method === 'session.event'
      && frame.params.sessionId === sessionId && frame.params.event.type === 'turn/end',
    `turn/end for ${sessionId}`, 60_000,
  )
  return harness.sdk.notes.slice(before)
    .filter(frame => frame.method === 'session.event' && frame.params.sessionId === sessionId)
    .map(frame => frame.params.event)
}

