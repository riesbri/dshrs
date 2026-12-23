#!/usr/bin/env node
// Compact Harness-upgrade compatibility gate.
//
// Runs real SDK/bridge contract checks against an installed pinned Harness
// runtime (fresh isolated scratch HOME/DSH_HOME/XDG/TMPDIR/workspace per
// process, deterministic loopback provider only) and, unless --skip-pty, the
// startup/first-prompt/memory PTY benchmark. Contract/file/budget failures
// exit 1. Synthetic keys and prompt bodies are never logged.
import crypto from 'node:crypto'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { spawn } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { parseArgs } from 'node:util'

const here = path.dirname(fileURLToPath(import.meta.url))
const repoRoot = path.resolve(here, '..')
const MANIFEST_FILE = path.join(repoRoot, 'distribution/compatibility.json')
const SNAPSHOT_FILE = path.join(repoRoot, 'distribution/harness-gate.json')
const OVERLAY_FILE = path.join(repoRoot, 'src/sdk-optimizations.patch.yml')
const BENCH_SCRIPT = path.join(here, 'bench-startup-resume.py')
const GATE_VERSION = 1

// Synthetic loopback material. Never emitted in reports or diagnostics.
const KEY = 'sk-synthetic-gateway-0001'
const PROMPTS = {
  tool: 'MOCK_TOOL gate tools/provider turn',
  permissionWarmup: 'GATE_PERMISSION_WARMUP hello',
  approvalReject: 'MOCK_GATE_APPROVAL_REJECT status check',
  approvalAllow: 'MOCK_GATE_APPROVAL_ALLOW status check',
  question: 'MOCK_GATE_ASK status check',
  resume: 'GATE_RESUME_PROMPT_ALPHA remember the gate',
  resumeFollowup: 'GATE_RESUME_FOLLOWUP_PROMPT now',
  cancel: 'MOCK_GATE_HOLD status check',
}
const REPLY_ALPHA = 'GATE_RESUME_REPLY_ALPHA'
const REPLY_FOLLOWUP = 'GATE_RESUME_REPLY_FOLLOWUP'
const QUESTION = { id: 'gate-q1', header: 'Gate question', question: 'Proceed with the gate check?' }
const BASH_REJECT = 'printf REJECTED_RAN > gate-rejected.txt'
const BASH_ALLOW = 'printf ALLOWED_RAN > gate-allowed.txt'
const REDACTIONS = [KEY, ...Object.values(PROMPTS), REPLY_ALPHA, REPLY_FOLLOWUP, QUESTION.header, QUESTION.question,
  BASH_REJECT, BASH_ALLOW, 'REJECTED_RAN', 'ALLOWED_RAN'].sort((a, b) => b.length - a.length)

const USAGE = `Usage: node tests/harness-gate.mjs --runtime DIR [options]
  --runtime DIR       installed pinned Harness runtime (or DSHRS_PINNED_RUNTIME)
  --binary PATH       frontend binary for the startup/turn benchmark
  --runs N            benchmark runs per scenario (default 1)
  --out FILE          also write the JSON report to FILE
  --skip-pty          skip the PTY benchmark; metrics recorded as skipped
  --strict-perf       enforce regression ratios from --compare
  --compare FILE      prior gate report or snapshot for baseline metrics
  --python PATH       Python interpreter with pyte (default python3)
  --help              show this help
`

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))

function sanitize(value) {
  let text = String(value ?? '')
  for (const secret of REDACTIONS) {
    if (secret) text = text.split(secret).join('[redacted]')
  }
  return text.replace(/sk-[A-Za-z0-9_-]{6,}/g, '[redacted-key]').slice(0, 4000)
}

function parseNodeVersion(version) {
  const match = /^v?(\d+)\.(\d+)\.(\d+)/.exec(version)
  return match ? { major: Number(match[1]), minor: Number(match[2]), patch: Number(match[3]) } : undefined
}

function nodeAcceptable(version) {
  if (String(version).includes('-')) return false
  const parsed = parseNodeVersion(version)
  if (parsed === undefined) return false
  if (parsed.major === 24) return parsed.minor > 9 || parsed.minor === 9
  if (parsed.major === 26) return true
  return false
}

function sha256File(file) {
  const hash = crypto.createHash('sha256')
  hash.update(fs.readFileSync(file))
  return hash.digest('hex')
}

function pidAlive(pid) {
  try {
    process.kill(pid, 0)
    return true
  } catch (error) {
    return error?.code === 'EPERM'
  }
}

function textOf(content) {
  if (typeof content === 'string') return content
  if (Array.isArray(content)) return content.map(part => part?.text ?? '').join('')
  return ''
}

function promptIndex(messages, marker) {
  for (let index = messages.length - 1; index >= 0; index -= 1) {
    if (messages[index]?.role === 'user' && textOf(messages[index].content).includes(marker)) return index
  }
  return -1
}

/** Scripted OpenAI-chat tool call: fires until a tool result follows that prompt. */
function toolCallFor(rules) {
  return record => {
    const messages = record.body?.messages ?? []
    for (const [marker, call] of rules) {
      const index = promptIndex(messages, marker)
      if (index < 0) continue
      if (messages.slice(index + 1).some(message => message.role === 'tool')) continue
      return call
    }
    return undefined
  }
}

function stats(values) {
  const sorted = [...values].sort((a, b) => a - b)
  const median = sorted.length % 2 === 1
    ? sorted[(sorted.length - 1) / 2]
    : (sorted[sorted.length / 2 - 1] + sorted[sorted.length / 2]) / 2
  const round = value => Math.round(value * 1000) / 1000
  return {
    n: sorted.length,
    median: round(median),
    min: round(sorted[0]),
    max: round(sorted[sorted.length - 1]),
    values: values.map(round),
  }
}

function isFiniteNumber(value) {
  return typeof value === 'number' && Number.isFinite(value)
}

function providerRoute(url) {
  return {
    displayName: 'Mock Gateway',
    api: 'openai-completions',
    baseURL: `${url}/v1`,
    apiKeyEnv: 'MOCK_GW_API_KEY',
    models: [{ id: 'mock/alpha', contextWindow: 200000, maxTokens: 4096 }],
  }
}

function baseResult() {
  return {
    schema_version: GATE_VERSION,
    status: 'failed',
    manifest: null,
    provenance: {},
    contract: {},
    metrics: { skipped: true, reason: 'not-run', runs: null, startup: null, first_prompt: null, memory: null },
    thresholds: { strict_perf: false, absolute_budgets: [], regression_ratios: {} },
    comparison: { status: 'not-run' },
    cleanup: { allProcessesExited: null, allScratchRemoved: null },
    failures: [],
    warnings: [],
  }
}

function addUnique(list, message) {
  const clean = sanitize(message)
  if (!list.includes(clean)) list.push(clean)
}

async function queryPython(python, env) {
  return await new Promise(resolve => {
    let settled = false
    const done = value => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      resolve(value)
    }
    let stdout = ''
    let stderr = ''
    let child
    try {
      child = spawn(python, ['-c', 'import sys; print(sys.version.split()[0])'], {
        env, stdio: ['ignore', 'pipe', 'pipe'],
      })
    } catch (error) {
      done({ ok: false, version: null, error: sanitize(error?.message ?? error) })
      return
    }
    const timer = setTimeout(() => {
      try { child.kill('SIGKILL') } catch {}
      done({ ok: false, version: null, error: 'python version query timed out' })
    }, 5000)
    child.stdout.setEncoding('utf8')
    child.stderr.setEncoding('utf8')
    child.stdout.on('data', chunk => { stdout += chunk })
    child.stderr.on('data', chunk => { stderr += chunk })
    child.on('error', error => done({ ok: false, version: null, error: sanitize(error?.message ?? error) }))
    child.on('close', code => {
      if (code === 0 && stdout.trim() !== '') done({ ok: true, version: stdout.trim().split(/\s+/).at(-1) })
      else done({ ok: false, version: null, error: sanitize(stderr.trim() || `exit ${code}`) })
    })
  })
}

function validateSnapshot(snapshot) {
  if (snapshot === null || typeof snapshot !== 'object') return 'gate snapshot must be a JSON object'
  if (snapshot.schema_version !== 1) return `gate snapshot schema_version must be 1 (found ${JSON.stringify(snapshot.schema_version)})`
  const contract = snapshot.contract
  if (contract === null || typeof contract !== 'object') return 'gate snapshot missing contract'
  if (!Array.isArray(contract.tools) || contract.tools.length === 0) return 'gate snapshot missing contract.tools'
  if (!contract.provider || typeof contract.provider.provider !== 'string') return 'gate snapshot missing contract.provider'
  if (!Array.isArray(contract.permissions?.options)) return 'gate snapshot missing contract.permissions.options'
  if (!Array.isArray(contract.approvals?.outcomes)) return 'gate snapshot missing contract.approvals.outcomes'
  if (typeof contract.questions?.toolName !== 'string') return 'gate snapshot missing contract.questions'
  if (typeof contract.cancellation?.interruptMethod !== 'string') return 'gate snapshot missing contract.cancellation'
  if (!Array.isArray(contract.benchmark?.required_startup_metrics)) return 'gate snapshot missing contract.benchmark'
  if (snapshot.budgets !== undefined && (snapshot.budgets === null || typeof snapshot.budgets !== 'object')) {
    return 'gate snapshot budgets must be an object'
  }
  if (snapshot.regression !== undefined && (snapshot.regression === null || typeof snapshot.regression !== 'object')) {
    return 'gate snapshot regression must be an object'
  }
  return null
}

function extractBaseline(object) {
  if (object === null || typeof object !== 'object') return null
  const normalize = value => {
    if (isFiniteNumber(value)) return value
    if (value && typeof value === 'object' && isFiniteNumber(value.median)) return value.median
    return undefined
  }
  const entries = new Map()
  if (object.baseline_metrics && typeof object.baseline_metrics === 'object') {
    for (const [key, value] of Object.entries(object.baseline_metrics)) {
      const number = normalize(value)
      if (number !== undefined) entries.set(key, number)
    }
  }
  if (object.metrics && typeof object.metrics === 'object') {
    const metrics = object.metrics
    for (const [key, value] of Object.entries(metrics.startup ?? {})) {
      if (key === 'phases_ms' && value && typeof value === 'object') {
        for (const [phase, phaseValue] of Object.entries(value)) {
          const number = normalize(phaseValue)
          if (number !== undefined) entries.set(`startup.phases_ms.${phase}`, number)
        }
        continue
      }
      const number = normalize(value)
      if (number !== undefined) entries.set(`startup.${key}`, number)
    }
    for (const [key, value] of Object.entries(metrics.first_prompt ?? {})) {
      const number = normalize(value)
      if (number !== undefined) entries.set(`first_prompt.${key}`, number)
    }
    for (const [key, value] of Object.entries(metrics.memory ?? {})) {
      const number = normalize(value)
      if (number !== undefined) entries.set(`memory.${key}`, number)
    }
  }
  // A flat baseline map is also accepted when it contains dotted metric keys.
  for (const [key, value] of Object.entries(object)) {
    if (!key.includes('.')) continue
    const number = normalize(value)
    if (number !== undefined) entries.set(key, number)
  }
  return entries.size > 0 ? Object.fromEntries(entries) : null
}

function runBenchmark(args, env) {
  return new Promise(resolve => {
    let child
    try {
      child = spawn(args.python, [
        BENCH_SCRIPT, '--scenarios', 'startup', 'turn', '--runs', String(args.runs),
        '--prepared', args.prepared, '--runtime', args.runtime, '--build', `candidate=${args.binary}`,
        '--out', args.outFile,
      ], {
        cwd: repoRoot,
        env,
        stdio: ['ignore', 'pipe', 'pipe'],
        detached: process.platform !== 'win32',
      })
    } catch (error) {
      resolve({ code: null, signal: null, error: sanitize(error?.message ?? error), stdout: '', stderr: '' })
      return
    }
    let stdout = ''
    let stderr = ''
    let settled = false
    const finish = value => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      resolve(value)
    }
    const timer = setTimeout(() => {
      try {
        if (process.platform !== 'win32') process.kill(-child.pid, 'SIGKILL')
        else child.kill('SIGKILL')
      } catch {}
      finish({ code: null, signal: 'TIMEOUT', error: 'benchmark timed out', stdout, stderr })
    }, 180_000)
    child.stdout.setEncoding('utf8')
    child.stderr.setEncoding('utf8')
    child.stdout.on('data', chunk => { stdout += chunk })
    child.stderr.on('data', chunk => { stderr += chunk })
    child.on('error', error => finish({ code: null, signal: null, error: sanitize(error?.message ?? error), stdout, stderr }))
    child.on('close', (code, signal) => finish({ code, signal, stdout, stderr }))
  })
}

async function run() {
  const result = baseResult()
  const warnings = result.warnings
  const failures = result.failures
  let outPath = null
  const emit = () => {
    result.status = failures.length === 0 ? 'passed' : 'failed'
    if (outPath !== null) {
      try {
        fs.writeFileSync(outPath, JSON.stringify(result, null, 2) + '\n')
      } catch (error) {
        addUnique(failures, `out: failed to write ${outPath}: ${error?.message ?? error}`)
        result.status = 'failed'
      }
    }
    const summary = humanSummary(result)
    process.stderr.write(summary)
    process.stdout.write(JSON.stringify(result, null, 2) + '\n')
    return result.status === 'passed' ? 0 : 1
  }

  let options
  try {
    options = parseArgs({
      args: process.argv.slice(2),
      allowPositionals: false,
      strict: true,
      options: {
        runtime: { type: 'string' },
        binary: { type: 'string' },
        runs: { type: 'string' },
        out: { type: 'string' },
        'skip-pty': { type: 'boolean', default: false },
        'strict-perf': { type: 'boolean', default: false },
        compare: { type: 'string' },
        python: { type: 'string' },
        help: { type: 'boolean', default: false },
      },
    })
  } catch (error) {
    addUnique(failures, `arguments: ${error?.message ?? error}`)
    return emit()
  }
  if (options.values.help) {
    process.stdout.write(USAGE)
    return 0
  }
  const skipPty = options.values['skip-pty'] === true
  const strictPerf = options.values['strict-perf'] === true
  const runs = options.values.runs === undefined ? 1 : Number(options.values.runs)
  if (!Number.isSafeInteger(runs) || runs < 1) {
    addUnique(failures, 'arguments: --runs must be a positive integer')
    return emit()
  }
  outPath = options.values.out === undefined ? null : path.resolve(options.values.out)
  const python = options.values.python ?? 'python3'
  const comparePath = options.values.compare === undefined ? null : path.resolve(options.values.compare)
  const runtimeArg = options.values.runtime ?? process.env.DSHRS_PINNED_RUNTIME
  const binaryArg = options.values.binary
  result.thresholds = {
    strict_perf: strictPerf,
    absolute_budgets: [],
    regression_ratios: {},
    mode: strictPerf ? 'absolute+strict-regression' : 'absolute',
  }

  // --- manifest, snapshot, node, runtime validation -------------------------
  let manifest = null
  let snapshot = null
  let runtime = null
  let binary = null
  let pythonInfo = null
  const provenance = {
    os: {
      platform: process.platform,
      release: os.release(),
      arch: process.arch,
      cpus: os.cpus().length,
    },
    node: { execPath: process.execPath, version: process.version },
    python: { path: python, version: null },
    binary: { path: null, sha256: null },
    runtime: { path: null, version: null },
  }
  result.provenance = provenance

  try {
    manifest = JSON.parse(fs.readFileSync(MANIFEST_FILE, 'utf8'))
  } catch (error) {
    addUnique(failures, `manifest: cannot read distribution/compatibility.json: ${error?.message ?? error}`)
  }
  if (manifest !== null) {
    result.manifest = {
      schema_version: manifest.schema_version,
      github_repository: manifest.github_repository,
      frontend_version: manifest.frontend_version,
      harness_package: manifest.harness_package,
      harness_version: manifest.harness_version,
      harness_source_commit: manifest.harness_source_commit,
      node_requirement: manifest.node_requirement,
      sdk_bridge_compatibility: manifest.sdk_bridge_compatibility,
      release_channel: manifest.release_channel,
    }
  }
  try {
    snapshot = JSON.parse(fs.readFileSync(SNAPSHOT_FILE, 'utf8'))
    const problem = validateSnapshot(snapshot)
    if (problem !== null) {
      addUnique(failures, `snapshot: ${problem}`)
      snapshot = null
    }
  } catch (error) {
    addUnique(failures, `snapshot: cannot read distribution/harness-gate.json: ${error?.message ?? error}`)
  }
  if (!nodeAcceptable(process.version)) {
    addUnique(failures, `node: Node 24.9+ (24.x) or 26.x required; found ${process.version} at ${process.execPath}`)
  }
  if (runtimeArg === undefined || runtimeArg === '') {
    addUnique(failures, 'runtime: pass --runtime DIR or set DSHRS_PINNED_RUNTIME')
  } else {
    const runtimeResolved = path.resolve(runtimeArg)
    const dshBin = path.join(runtimeResolved, 'node_modules/.bin/dsh')
    const pkgFile = path.join(runtimeResolved, 'node_modules/@deepseek-ai/dsh/package.json')
    if (!fs.existsSync(dshBin) || !fs.existsSync(pkgFile)) {
      addUnique(failures, `runtime: missing pinned Harness runtime at ${runtimeResolved}`)
    } else {
      try {
        const pkg = JSON.parse(fs.readFileSync(pkgFile, 'utf8'))
        if (manifest !== null && pkg.version !== manifest.harness_version) {
          addUnique(failures, `runtime mismatch: found ${pkg.name ?? '@deepseek-ai/dsh'}@${pkg.version} at ${runtimeResolved}, manifest pins ${manifest.harness_package}@${manifest.harness_version}`)
        } else if (manifest !== null && manifest.harness_package !== undefined && pkg.name !== manifest.harness_package) {
          addUnique(failures, `runtime mismatch: expected package ${manifest.harness_package}, found ${pkg.name}`)
        } else {
          runtime = { path: runtimeResolved, version: pkg.version }
          provenance.runtime = { path: runtimeResolved, version: pkg.version }
          if (result.manifest !== null) {
            result.manifest.runtime_version = pkg.version
            result.manifest.runtime_matches_pin = true
            result.manifest.gate_snapshot_schema_version = snapshot?.schema_version ?? null
          }
        }
      } catch (error) {
        addUnique(failures, `runtime: cannot read pinned Harness package.json: ${error?.message ?? error}`)
      }
    }
  }
  if (binaryArg !== undefined) {
    const resolved = path.resolve(binaryArg)
    if (fs.existsSync(resolved) && fs.statSync(resolved).isFile()) {
      binary = { path: resolved, sha256: sha256File(resolved), bytes: fs.statSync(resolved).size }
      provenance.binary = { path: resolved, sha256: binary.sha256, bytes: binary.bytes }
    } else if (!skipPty) {
      addUnique(failures, `binary: frontend binary not found at ${resolved}`)
    } else {
      warnings.push('binary: path does not exist; benchmark skipped')
    }
  } else if (!skipPty) {
    warnings.push('binary: --binary not provided; benchmark category will fail')
  }
  const pyQuery = await queryPython(python, { PATH: process.env.PATH ?? '' })
  pythonInfo = pyQuery
  provenance.python = { path: python, version: pyQuery.version, ...(pyQuery.ok ? {} : { available: false }) }
  if (!pyQuery.ok && !skipPty) {
    warnings.push(`python: ${python} could not report a version; benchmark will attempt it anyway`)
  }

  // The contract checks run the same native frontend profile the frontend
  // launches: the official SDK profile plus dshrs's embedded optimization
  // overlay. A future Harness bump that makes a disabled row necessary fails
  // here, not only in the startup timing.
  let overlayPatch = null
  if (fs.existsSync(OVERLAY_FILE) && fs.statSync(OVERLAY_FILE).isFile()) {
    overlayPatch = OVERLAY_FILE
    provenance.overlay = {
      path: 'src/sdk-optimizations.patch.yml',
      sha256: sha256File(overlayPatch),
    }
  } else {
    addUnique(failures, `overlay: cannot read src/sdk-optimizations.patch.yml`)
  }
  if (failures.length > 0 || snapshot === null || runtime === null) {
    // Node/runtime/manifest/snapshot validation failed: no contract can run.
    result.metrics = { skipped: true, reason: 'validation-failed', runs, startup: null, first_prompt: null, memory: null }
    result.comparison = { status: 'not-run', reason: 'validation-failed' }
    if (skipPty) warnings.push('metrics skipped (--skip-pty)')
    return emit()
  }

  // --- pinned helpers (env must be set before import) ----------------------
  process.env.DSHRS_PINNED_RUNTIME = runtime.path
  let startMockLlm, openHarness, scratch, seedProfile, turn, TOOL_TODOS
  try {
    ({ startMockLlm, TOOL_TODOS } = await import('./mock-llm-endpoint.mjs'))
    ;({ openHarness, scratch, seedProfile, turn } = await import('./pinned-harness.mjs'))
  } catch (error) {
    addUnique(failures, `helpers: pinned-harness rejected runtime: ${error?.message ?? error}`)
    result.metrics = { skipped: true, reason: 'helpers-failed', runs, startup: null, first_prompt: null, memory: null }
    return emit()
  }
  const baseHarnessOptions = {
    provider: 'mock-gw', model: 'mock/alpha', env: { MOCK_GW_API_KEY: KEY },
    ...(overlayPatch === null ? {} : { patches: [overlayPatch] }),
  }

  const tracked = { roots: new Set(), children: [] }
  const categoryRunner = async (name, fn) => {
    const facts = {}
    let error = null
    try {
      await fn(facts)
    } catch (caught) {
      error = caught
    }
    if (error !== null) {
      const message = sanitize(error?.message ?? error)
      result.contract[name] = { pass: false, facts, error: message }
      addUnique(failures, `${name}: ${message}`)
    } else {
      result.contract[name] = { pass: true, facts }
    }
  }

  const cleanupRoot = (root, facts, label) => {
    let removed = false
    try {
      fs.rmSync(root, { recursive: true, force: true })
      removed = !fs.existsSync(root)
    } catch (error) {
      facts.cleanupError = sanitize(error?.message ?? error)
    }
    if (removed) tracked.roots.delete(root)
    else addUnique(failures, `${label}: scratch directory was not removed`)
    return removed
  }

  const closeHarnessVerify = async (harness, facts, label) => {
    let exit = { code: null, signal: null }
    let closeError = null
    try {
      exit = await harness.close()
    } catch (error) {
      closeError = sanitize(error?.message ?? error)
    }
    let alive = pidAlive(harness.pid)
    for (let attempt = 0; attempt < 40 && alive; attempt += 1) {
      await sleep(25)
      alive = pidAlive(harness.pid)
    }
    if (alive) {
      try { process.kill(harness.pid, 'SIGKILL') } catch {}
      await sleep(100)
      alive = pidAlive(harness.pid)
    }
    const info = {
      pid: harness.pid,
      exit_code: exit?.code ?? null,
      exit_signal: exit?.signal ?? null,
      pid_alive_after_close: alive,
      reaped: !alive,
      ...(closeError === null ? {} : { close_error: closeError }),
    }
    tracked.children.push({ label, pid: harness.pid, reaped: !alive })
    if (alive) addUnique(failures, `${label}: child ${harness.pid} still alive after close`)
    if (closeError !== null) addUnique(failures, `${label}: close failed: ${closeError}`)
    return info
  }

  const withIsolatedCase = async (label, options, facts, body) => {
    const root = scratch()
    tracked.roots.add(root)
    let mock = null
    let harness = null
    let error = null
    try {
      mock = await startMockLlm({ key: KEY, ...(options.mock ?? {}) })
      seedProfile(root, { 'mock-gw': providerRoute(mock.url) })
      harness = await openHarness(root, {
        ...baseHarnessOptions, ...(options.harness ?? {}),
      })
      await body({ root, mock, harness })
    } catch (caught) {
      error = caught
    }
    const cleanup = {}
    if (harness !== null) {
      cleanup.harness = await closeHarnessVerify(harness, facts, label)
      if (cleanup.harness.pid_alive_after_close && error === null) error = new Error('Harness child still alive after close')
    }
    if (mock !== null) {
      try { await mock.close() } catch (caught) {
        cleanup.mock_close_error = sanitize(caught?.message ?? caught)
        if (error === null) error = caught
      }
    }
    cleanup.scratch_removed = cleanupRoot(root, facts, label)
    if (!cleanup.scratch_removed && error === null) error = new Error('scratch directory was not removed')
    facts.cleanup = cleanup
    if (error !== null) throw error
  }

  const snapshotContract = snapshot.contract
  const sessionId = id => id

  // 1. Tools and providers ---------------------------------------------------
  await categoryRunner('tools-providers', async facts => {
    await withIsolatedCase('tools-providers', {}, facts, async ({ mock, harness }) => {
      const expected = snapshotContract.provider
      const providers = await harness.bridge.request('providers/list')
      const row = providers.rows.find(entry => entry.provider === expected.provider)
      if (row === undefined) throw new Error(`declared provider ${expected.provider} missing from providers/list`)
      if (row.credentialRef !== expected.credentialRef) throw new Error('providers/list credentialRef mismatch')
      if (row.displayName !== expected.displayName) throw new Error('providers/list displayName mismatch')
      if (row.state !== expected.state) throw new Error('providers/list state mismatch')
      if (row.custom !== expected.custom) throw new Error('providers/list custom flag mismatch')
      if (row.key?.configured !== true) throw new Error('providers/list key not configured')
      if (JSON.stringify(providers).includes(KEY)) throw new Error('providers/list leaked the synthetic key')

      const models = await harness.bridge.request('models/list')
      const modelRow = models.providers.find(entry => entry.provider === expected.provider)
      if (modelRow === undefined) throw new Error('declared provider missing from models/list')
      const modelIds = modelRow.models.map(entry => entry.id)
      if (JSON.stringify(modelIds) !== JSON.stringify(expected.models)) {
        throw new Error(`models/list mismatch: got ${JSON.stringify(modelIds)}`)
      }

      const events = await turn(harness, sessionId('gate-tools-session'), PROMPTS.tool)
      const request = mock.requests.find(entry => entry.path === '/v1/chat/completions' && entry.method === 'POST')
      if (request === undefined) throw new Error('no provider inference request captured')
      const tools = (request.body?.tools ?? []).map(entry => entry?.function?.name ?? entry?.name)
      const expectedTools = snapshotContract.tools
      if (JSON.stringify(tools) !== JSON.stringify(expectedTools)) {
        const missing = expectedTools.filter(name => !tools.includes(name))
        const extra = tools.filter(name => !expectedTools.includes(name))
        throw new Error(`provider-visible tools mismatch: missing=${JSON.stringify(missing)} extra=${JSON.stringify(extra)}`)
      }
      if (request.body?.model !== expected.model) throw new Error('provider request model mismatch')
      if (request.authorization !== `Bearer ${KEY}`) throw new Error('provider request did not use the synthetic bearer key')
      if (harness.stderr().includes(KEY)) throw new Error('Harness diagnostics leaked the synthetic key')

      const call = events.find(event => event.type === 'tool/call')
      if (call?.data?.name !== 'todo_write') throw new Error('scripted todo_write tool call missing')
      const todo = events.find(event => event.type === 'todo/write')
      if (JSON.stringify(todo?.data?.todos) !== JSON.stringify(TOOL_TODOS)) throw new Error('todo_write result mismatch')
      if (!events.some(event => event.type === 'tool/result')) throw new Error('tool/result missing')
      const replyText = events.filter(event => event.type === 'assistant/message')
        .flatMap(event => event.data.message.content).filter(part => part.type === 'text').map(part => part.text).join('')
      if (!replyText.includes('MOCK_REPLY mock/alpha')) throw new Error('assistant reply missing from tool turn')
      const end = events.find(event => event.type === 'turn/end')
      if (end?.data?.reason?.kind !== 'completed') throw new Error(`tool turn ended ${JSON.stringify(end?.data?.reason?.kind)}`)
      facts.provider = {
        provider: row.provider, displayName: row.displayName, state: row.state, custom: row.custom,
        credential_ref: row.credentialRef, key_configured: row.key.configured, models: modelIds,
      }
      facts.provider_request = { model: expected.model, tools_visible: tools.length, tools_match: true, bearer_key_used: true }
      facts.tool_turn = {
        tool_call: 'todo_write', tool_result: true, todo_write_events_match: true,
        assistant_reply_present: true, turn_end: 'completed',
      }
      facts.secret_redaction = { provider_listing_clean: true, harness_stderr_clean: true }
    })
  })

  // 2. Permissions -----------------------------------------------------------
  await categoryRunner('permissions', async facts => {
    await withIsolatedCase('permissions', {}, facts, async ({ harness }) => {
      const expected = snapshotContract.permissions
      const session = 'gate-permissions-session'
      await turn(harness, session, PROMPTS.permissionWarmup)
      const listing = await harness.bridge.request('permissions/list', { sessionId: session })
      const options = listing.options.map(({ value, sandbox, approval }) => ({ value, sandbox, approval }))
      if (JSON.stringify(options) !== JSON.stringify(expected.options)) {
        throw new Error('permissions/list presets mismatch')
      }
      if (listing.current !== expected.initialCurrent) {
        throw new Error(`permissions/list current mismatch: ${JSON.stringify(listing.current)}`)
      }
      if (typeof listing.revision !== 'string' || listing.revision === '') throw new Error('permissions/list missing revision')
      const initialInfo = await harness.bridge.request('session/info', { sessionId: session, includeModel: false })
      if (initialInfo.permissions?.currentValue !== expected.initialCurrent) throw new Error('session/info initial permission mismatch')

      const transition = await harness.sdk.request('session/query', {
        sessionId: session, contentBlocks: [{ type: 'text', text: expected.transition.command }],
      }, 60_000)
      if (transition?.kind !== 'command' || transition?.execution?.result?.kind !== 'success') {
        throw new Error('native permission transition command failed')
      }
      if (transition.execution.result.text !== expected.transition.resultText) throw new Error('native permission transition text mismatch')
      const completion = harness.sdk.notes.find(frame => frame.method === 'session.query.completed'
        && frame.params?.sessionId === session && frame.params?.commandId === transition.execution.commandId)
      if (completion === undefined) throw new Error('session.query.completed notification missing')
      const afterListing = await harness.bridge.request('permissions/list', { sessionId: session })
      if (afterListing.current !== expected.transition.preset) throw new Error('permissions/list current after transition mismatch')
      const afterInfo = await harness.bridge.request('session/info', { sessionId: session, includeModel: false })
      if (afterInfo.permissions?.currentValue !== expected.transition.preset) throw new Error('session/info current after transition mismatch')
      const historyAfter = await harness.bridge.request('session/history', { sessionId: session })
      const eventsAfter = historyAfter.events
      const lastPresetAfter = eventsAfter.filter(event => event.type === 'permission/preset').at(-1)
      const lastSandboxAfter = eventsAfter.filter(event => event.type === 'sandbox/mode').at(-1)
      const lastApprovalAfter = eventsAfter.filter(event => event.type === 'approval/policy').at(-1)
      if (lastPresetAfter?.data?.preset !== expected.transition.preset
        || lastSandboxAfter?.data?.mode !== expected.transition.sandbox) {
        throw new Error('durable permission transition events missing or wrong')
      }

      const restore = await harness.sdk.request('session/query', {
        sessionId: session, contentBlocks: [{ type: 'text', text: expected.restore.command }],
      }, 60_000)
      if (restore?.kind !== 'command' || restore?.execution?.result?.kind !== 'success') {
        throw new Error('native permission restore command failed')
      }
      if (restore.execution.result.text !== expected.restore.resultText) throw new Error('native permission restore text mismatch')
      const restoredListing = await harness.bridge.request('permissions/list', { sessionId: session })
      if (restoredListing.current !== expected.restore.preset) throw new Error('permissions/list current after restore mismatch')
      const restoredInfo = await harness.bridge.request('session/info', { sessionId: session, includeModel: false })
      if (restoredInfo.permissions?.currentValue !== expected.restore.preset) throw new Error('session/info after restore mismatch')
      const historyRestored = await harness.bridge.request('session/history', { sessionId: session })
      const lastPreset = historyRestored.events.filter(event => event.type === 'permission/preset').at(-1)
      const lastSandbox = historyRestored.events.filter(event => event.type === 'sandbox/mode').at(-1)
      if (lastPreset?.data?.preset !== expected.restore.preset || lastSandbox?.data?.mode !== expected.restore.sandbox) {
        throw new Error('durable restored permission events missing or wrong')
      }
      facts.presets = options.map(option => option.value)
      facts.initial_current = listing.current
      facts.transition = {
        command: expected.transition.command, result: 'success',
        current: afterListing.current, info_current: afterInfo.permissions.currentValue,
        durable_preset: lastPresetAfter.data.preset, durable_sandbox: lastSandboxAfter.data.mode,
        approval_policy: lastApprovalAfter?.data?.policy ?? null,
      }
      facts.restore = {
        command: expected.restore.command, result: 'success',
        current: restoredListing.current, info_current: restoredInfo.permissions.currentValue,
        durable_preset: lastPreset.data.preset, durable_sandbox: lastSandbox.data.mode,
      }
      facts.session_query_completed = true
    })
  })

  // 3. Approvals -------------------------------------------------------------
  await categoryRunner('approvals', async facts => {
    const expected = snapshotContract.approvals
    const approvalRequests = []
    const mockOptions = {
      toolCall: toolCallFor([
        [PROMPTS.approvalReject, { name: 'bash', arguments: {
          description: 'Gate approval rejection check', command: BASH_REJECT,
          sandbox_permissions: expected.escalationTarget, justification: 'exercise approval rejection',
        } }],
        [PROMPTS.approvalAllow, { name: 'bash', arguments: {
          description: 'Gate approval allowance check', command: BASH_ALLOW,
          sandbox_permissions: expected.escalationTarget, justification: 'exercise approval allowance',
        } }],
      ]),
    }
    const harnessOptions = {
      onRequest: frame => {
        if (frame.method !== 'approval/request') throw new Error(`unexpected SDK request ${frame.method}`)
        approvalRequests.push(frame.params)
        return { outcome: approvalRequests.length === 1 ? 'rejected' : 'allowed-once' }
      },
    }
    await withIsolatedCase('approvals', { mock: mockOptions, harness: harnessOptions }, facts, async ({ root, harness }) => {
      const session = 'gate-approvals-session'
      const rejectedEvents = await turn(harness, session, PROMPTS.approvalReject)
      if (approvalRequests.length !== 1) throw new Error(`expected one approval/request after reject turn, got ${approvalRequests.length}`)
      const first = approvalRequests[0]
      if (first.toolName !== expected.toolName || first.sessionId !== session) throw new Error('approval/request identity mismatch')
      if (typeof first.callId !== 'string' || first.callId === '') throw new Error('approval/request missing callId')
      if (typeof first.reason !== 'string' || !first.reason.includes(`escalate sandbox to ${expected.escalationTarget}:`)) {
        throw new Error('approval/request reason does not name escalation target')
      }
      if (!rejectedEvents.some(event => event.type === 'tool/call' && event.data?.name === 'bash')) throw new Error('bash tool/call missing in reject turn')
      const rejectedResult = rejectedEvents.find(event => event.type === 'tool/result')
      if (rejectedResult === undefined) throw new Error('tool/result missing in reject turn')
      if (rejectedResult.data?.error?.code !== expected.rejectedErrorCode) throw new Error('rejected tool result error code mismatch')
      const rejectedEnd = rejectedEvents.find(event => event.type === 'turn/end')
      if (rejectedEnd?.data?.reason?.kind !== 'completed') throw new Error('rejected approval turn did not complete')
      const rejectedFile = path.join(root, 'work', 'gate-rejected.txt')
      if (fs.existsSync(rejectedFile) !== expected.rejectedExecuted) throw new Error('rejected command execution mismatch')

      const allowedEvents = await turn(harness, session, PROMPTS.approvalAllow)
      if (approvalRequests.length !== 2) throw new Error(`expected two approval/request calls, got ${approvalRequests.length}`)
      const second = approvalRequests[1]
      if (second.toolName !== expected.toolName || second.sessionId !== session) throw new Error('second approval/request identity mismatch')
      if (!second.reason?.includes(`escalate sandbox to ${expected.escalationTarget}:`)) throw new Error('second approval/request reason missing target')
      if (!allowedEvents.some(event => event.type === 'tool/call' && event.data?.name === 'bash')) throw new Error('bash tool/call missing in allow turn')
      const allowedResult = allowedEvents.find(event => event.type === 'tool/result')
      if (allowedResult === undefined) throw new Error('tool/result missing in allow turn')
      if (allowedResult.data?.error !== undefined && allowedResult.data?.error !== null) throw new Error('allowed tool result unexpectedly has an error')
      const allowedEnd = allowedEvents.find(event => event.type === 'turn/end')
      if (allowedEnd?.data?.reason?.kind !== 'completed') throw new Error('allowed approval turn did not complete')
      const allowedFile = path.join(root, 'work', 'gate-allowed.txt')
      const allowedExecuted = fs.existsSync(allowedFile) && fs.readFileSync(allowedFile, 'utf8').includes('ALLOWED_RAN')
      if (allowedExecuted !== expected.allowedExecuted) throw new Error('allowed command execution mismatch')

      const history = await harness.bridge.request('session/history', { sessionId: session })
      const asked = history.events.filter(event => event.type === 'approval/asked')
      const decided = history.events.filter(event => event.type === 'approval/decided')
      const outcomes = decided.map(event => event.data?.outcome)
      if (JSON.stringify(outcomes) !== JSON.stringify(expected.outcomes)) {
        throw new Error(`persisted approval outcomes mismatch: ${JSON.stringify(outcomes)}`)
      }
      if (asked.length !== 2 || decided.length !== 2) throw new Error('persisted approval audit pair count mismatch')
      if (!asked.every(event => event.data?.toolName === expected.toolName)) throw new Error('persisted approval toolName mismatch')
      if (asked.some((event, index) => decided[index]?.data?.id !== event.data?.id)) throw new Error('persisted approval audit ids do not pair')
      const initialPreset = history.events.filter(event => event.type === 'permission/preset').at(-1)?.data?.preset
      const approvalPolicy = history.events.filter(event => event.type === 'approval/policy').at(-1)?.data?.policy
      if (initialPreset !== expected.preset) throw new Error(`approval session preset mismatch: ${JSON.stringify(initialPreset)}`)
      if (approvalPolicy !== expected.approvalPolicy) throw new Error(`approval session policy mismatch: ${JSON.stringify(approvalPolicy)}`)

      facts.permission_preset = initialPreset
      facts.approval_policy = approvalPolicy
      facts.requests = {
        count: approvalRequests.length, method: 'approval/request', tool_name: expected.toolName,
        call_ids_unique: new Set(approvalRequests.map(request => request.callId)).size === 2,
        reason_names_escalation_target: true,
      }
      facts.outcomes = {
        answered: approvalRequests.length === 2, persisted: outcomes,
        audit_pairs: decided.length, audit_ids_paired: true,
      }
      facts.rejected_turn = {
        tool_call: 'bash', error_code: rejectedResult.data.error.code,
        executed: fs.existsSync(rejectedFile), turn_end: 'completed',
      }
      facts.allowed_turn = {
        tool_call: 'bash', error: null, executed: allowedExecuted, turn_end: 'completed',
      }
    })
  })

  // 4. Questions -------------------------------------------------------------
  await categoryRunner('questions', async facts => {
    const expected = snapshotContract.questions
    const asked = []
    const mockOptions = {
      toolCall: toolCallFor([
        [PROMPTS.question, { name: expected.toolName, arguments: {
          questions: [{
            id: expected.questionId, header: QUESTION.header, question: QUESTION.question,
            options: [
              { label: expected.optionLabels[0], description: 'Continue' },
              { label: expected.optionLabels[1], description: 'Stop' },
            ],
          }],
        } }],
      ]),
    }
    const harnessOptions = {
      onRequest: frame => {
        if (frame.method !== expected.requestMethod) throw new Error(`unexpected SDK request ${frame.method}`)
        asked.push(frame.params)
        return { answers: [{ id: expected.questionId, selected: expected.answerSelected }] }
      },
    }
    await withIsolatedCase('questions', { mock: mockOptions, harness: harnessOptions }, facts, async ({ harness }) => {
      const session = 'gate-questions-session'
      const events = await turn(harness, session, PROMPTS.question)
      if (asked.length !== 1) throw new Error(`expected one ${expected.requestMethod}, got ${asked.length}`)
      const request = asked[0]
      if (request.sessionId !== session) throw new Error('question request sessionId mismatch')
      if (typeof request.requestId !== 'string' || request.requestId === '') throw new Error('question requestId missing')
      if (!Array.isArray(request.questions) || request.questions.length !== 1) throw new Error('question payload count mismatch')
      const question = request.questions[0]
      if (question.id !== expected.questionId) throw new Error('question id mismatch')
      const labels = (question.options ?? []).map(option => option.label)
      if (JSON.stringify(labels) !== JSON.stringify(expected.optionLabels)) throw new Error('question option labels mismatch')
      const call = events.find(event => event.type === 'tool/call')
      if (call?.data?.name !== expected.toolName) throw new Error('ask_user_question tool/call missing')
      const result = events.find(event => event.type === 'tool/result')
      if (result === undefined) throw new Error('question tool/result missing')
      const resultContent = result.data?.message?.content ?? result.data?.content ?? result.data?.result?.content ?? []
      const resultText = (Array.isArray(resultContent) ? resultContent : []).map(part => part?.text ?? '').join('')
      let parsed
      try { parsed = JSON.parse(resultText) } catch { throw new Error('question tool/result is not the expected JSON answer') }
      if (JSON.stringify(parsed) !== JSON.stringify({ answers: [{ id: expected.questionId, selected: expected.answerSelected }] })) {
        throw new Error('question tool/result answer mismatch')
      }
      const replyText = events.filter(event => event.type === 'assistant/message')
        .flatMap(event => event.data.message.content).filter(part => part.type === 'text').map(part => part.text).join('')
      if (!replyText.includes('MOCK_REPLY')) throw new Error('assistant reply missing after question answer')
      const end = events.find(event => event.type === 'turn/end')
      if (end?.data?.reason?.kind !== 'completed') throw new Error('question turn did not complete')
      if (harness.sdk.notes.some(frame => frame.method === 'user-question.cancelled')) throw new Error('unexpected user-question.cancelled')
      const history = await harness.bridge.request('session/history', { sessionId: session })
      const durableResult = history.events.find(event => event.type === 'tool/result')
      if (durableResult === undefined) throw new Error('question tool/result not durable')
      facts.request = {
        method: expected.requestMethod, count: asked.length, request_id_present: true,
        questions: request.questions.length, option_labels: labels,
      }
      facts.tool = {
        name: expected.toolName, tool_call: true, tool_result_answer_matches: true,
        assistant_reply_present: true, turn_end: 'completed',
      }
      facts.cancelled_notification = false
      facts.durable_tool_result = true
    })
  })

  // 5. Session resume and history -------------------------------------------
  await categoryRunner('resume-history', async facts => {
    const expected = snapshotContract.resume
    const session = expected.sessionId
    const root = scratch()
    tracked.roots.add(root)
    let mock = null
    let harness1 = null
    let harness2 = null
    let error = null
    try {
      mock = await startMockLlm({
        key: KEY,
        reply: record => {
          const messages = record.body?.messages ?? []
          const joined = messages.map(message => textOf(message.content)).join('\n')
          if (joined.includes(PROMPTS.resumeFollowup)) return REPLY_FOLLOWUP
          if (joined.includes(PROMPTS.resume)) return REPLY_ALPHA
          return undefined
        },
      })
      seedProfile(root, { 'mock-gw': providerRoute(mock.url) })
      harness1 = await openHarness(root, baseHarnessOptions)
      const firstEvents = await turn(harness1, session, PROMPTS.resume)
      const firstEnd = firstEvents.find(event => event.type === 'turn/end')
      if (firstEnd?.data?.reason?.kind !== 'completed') throw new Error('resume seed turn did not complete')
      const firstReply = firstEvents.filter(event => event.type === 'assistant/message')
        .flatMap(event => event.data.message.content).filter(part => part.type === 'text').map(part => part.text).join('')
      if (!firstReply.includes(REPLY_ALPHA)) throw new Error('resume seed reply mismatch')
      // Graceful protocol shutdown drains persistence to quiescence before close.
      try {
        await harness1.sdk.request('shutdown', undefined, 15_000)
      } catch (caught) {
        error = caught
        throw new Error(`protocol shutdown failed: ${caught?.message ?? caught}`)
      }
      facts.process1 = await closeHarnessVerify(harness1, facts, 'resume-history')
      harness1 = null
      harness2 = await openHarness(root, baseHarnessOptions)
      await harness2.sdk.request('session/resume', { sessionId: session }, 60_000)
      const history = await harness2.bridge.request('session/history', { sessionId: session })
      const promptOccurrences = history.events.filter(event => {
        if (event.type !== 'user/message') return false
        return textOf(event.data?.content).includes(PROMPTS.resume)
      }).length
      const replyOccurrences = history.events.filter(event => {
        if (event.type !== 'assistant/message') return false
        return textOf(event.data?.message?.content).includes(REPLY_ALPHA)
      }).length
      if (promptOccurrences !== expected.historyPromptOccurrences) {
        throw new Error(`resumed history prompt occurrences ${promptOccurrences}, expected ${expected.historyPromptOccurrences}`)
      }
      if (replyOccurrences !== expected.historyReplyOccurrences) {
        throw new Error(`resumed history reply occurrences ${replyOccurrences}, expected ${expected.historyReplyOccurrences}`)
      }
      const followupEvents = await turn(harness2, session, PROMPTS.resumeFollowup)
      const followupEnd = followupEvents.find(event => event.type === 'turn/end')
      if (followupEnd?.data?.reason?.kind !== 'completed') throw new Error('resume follow-up turn did not complete')
      const followupReply = followupEvents.filter(event => event.type === 'assistant/message')
        .flatMap(event => event.data.message.content).filter(part => part.type === 'text').map(part => part.text).join('')
      if (!followupReply.includes(REPLY_FOLLOWUP)) throw new Error('resume follow-up reply mismatch')
      const providerRequests = mock.requests.filter(request => request.path === '/v1/chat/completions' && request.method === 'POST')
      if (providerRequests.length < 2) throw new Error('resume follow-up provider request missing')
      const last = providerRequests.at(-1)
      const messages = last.body?.messages ?? []
      const joined = messages.map(message => textOf(message.content)).join('\n')
      const priorPromptPresent = joined.includes(PROMPTS.resume)
      const priorReplyPresent = joined.includes(REPLY_ALPHA)
      const newPromptPresent = joined.includes(PROMPTS.resumeFollowup)
      if (priorPromptPresent !== expected.followupContainsPriorPrompt) throw new Error('follow-up request missing prior prompt')
      if (priorReplyPresent !== expected.followupContainsPriorReply) throw new Error('follow-up request missing prior reply')
      if (newPromptPresent !== expected.followupContainsNewPrompt) throw new Error('follow-up request missing new prompt')
      const order = [PROMPTS.resume, REPLY_ALPHA, PROMPTS.resumeFollowup].map(needle => joined.indexOf(needle))
      if (!(order[0] >= 0 && order[1] > order[0] && order[2] > order[1])) throw new Error('follow-up context order mismatch')
      if (last.body?.model !== 'mock/alpha') throw new Error('follow-up provider model mismatch')
      facts.resume = {
        session_id_matches: true, accepted: true, history_events: history.events.length,
        prior_prompt_occurrences: promptOccurrences, prior_reply_occurrences: replyOccurrences,
      }
      facts.followup = {
        turn_end: 'completed', contains_prior_prompt: priorPromptPresent,
        contains_prior_reply: priorReplyPresent, contains_new_prompt: newPromptPresent,
        context_order_preserved: true, provider_requests: providerRequests.length,
      }
    } catch (caught) {
      error = caught
    }
    const cleanup = {}
    if (harness1 !== null) cleanup.harness1 = await closeHarnessVerify(harness1, facts, 'resume-history')
    if (harness2 !== null) cleanup.harness2 = await closeHarnessVerify(harness2, facts, 'resume-history')
    if (mock !== null) {
      try { await mock.close() } catch (caught) {
        cleanup.mock_close_error = sanitize(caught?.message ?? caught)
        if (error === null) error = caught
      }
    }
    cleanup.scratch_removed = cleanupRoot(root, facts, 'resume-history')
    facts.cleanup = cleanup
    if (error !== null) throw error
  })

  // 6. Cancellation and cleanup ---------------------------------------------
  await categoryRunner('cancellation-cleanup', async facts => {
    const expected = snapshotContract.cancellation
    let held = false
    const mockOptions = {
      hold: record => {
        const messages = record.body?.messages ?? []
        const hit = messages.some(message => textOf(message.content).includes(PROMPTS.cancel))
        if (hit) held = true
        return hit
      },
    }
    await withIsolatedCase('cancellation-cleanup', { mock: mockOptions }, facts, async ({ harness, mock }) => {
      const session = 'gate-cancel-session'
      const notesBefore = harness.sdk.notes.length
      await harness.sdk.request('session/query', {
        sessionId: session, contentBlocks: [{ type: 'text', text: PROMPTS.cancel }],
      })
      const deadline = Date.now() + 15_000
      while (!(held && mock.requests.some(request => request.held)) && Date.now() < deadline) await sleep(25)
      if (!mock.requests.some(request => request.held)) throw new Error('provider request was not held open')
      const requestsAtInterrupt = mock.requests.length
      const interrupt = await harness.bridge.request(expected.interruptMethod, { sessionId: session })
      if (interrupt?.accepted !== true) throw new Error('session/interrupt did not accept')
      const endFrame = await harness.sdk.waitFor(
        (frame, index) => index >= notesBefore && frame.method === 'session.event'
          && frame.params.sessionId === session && frame.params.event.type === 'turn/end',
        'turn/end after interrupt', 15_000,
      )
      const reason = endFrame.params.event.data?.reason
      const reasonKind = reason?.kind
      if (!expected.turnEndReasonKinds.includes(reasonKind)) {
        throw new Error(`cancelled turn end reason ${JSON.stringify(reasonKind)} not in expected set`)
      }
      await sleep(600)
      const requestsAfter = mock.requests.length
      const retries = Math.max(0, requestsAfter - requestsAtInterrupt)
      if (retries !== expected.providerRequestRetries) {
        throw new Error(`provider retried after interrupt: ${retries} extra requests`)
      }
      const turnEnds = harness.sdk.notes.filter(frame => frame.method === 'session.event'
        && frame.params.sessionId === session && frame.params.event.type === 'turn/end')
      if (turnEnds.length !== 1) throw new Error(`expected one turn/end, found ${turnEnds.length}`)
      const idle = harness.sdk.notes.some(frame => frame.method === 'session.status'
        && frame.params?.sessionId === session && frame.params?.status === 'idle')
      facts.interrupt_method = expected.interruptMethod
      facts.interrupt_accepted = true
      facts.turn_end = { kind: reasonKind, reason_user: reason?.reason?.kind === 'user', count: turnEnds.length }
      facts.provider = {
        held_requests: 1, requests_at_interrupt: requestsAtInterrupt,
        requests_after_wait: requestsAfter, retries,
      }
      facts.session_idle_after = idle
    })
  })

  // 7. Startup, first prompt, memory ----------------------------------------
  await categoryRunner('startup-memory', async facts => {
    if (skipPty) {
      facts.skipped = true
      facts.reason = '--skip-pty'
      result.metrics = {
        skipped: true, reason: '--skip-pty', runs,
        startup: { skipped: true }, first_prompt: { skipped: true }, memory: { skipped: true },
      }
      result.comparison = { status: 'skipped', reason: '--skip-pty' }
      warnings.push('metrics skipped (--skip-pty)')
      facts.budgets = []
      return
    }
    if (binary === null) throw new Error('--binary PATH is required unless --skip-pty')
    if (!pythonInfo?.ok) throw new Error(`python interpreter unavailable: ${python}`)
    const benchRoot = scratch()
    tracked.roots.add(benchRoot)
    const prepared = path.join(benchRoot, 'prepared')
    const tmp = path.join(benchRoot, 'tmp')
    fs.mkdirSync(prepared, { recursive: true })
    fs.mkdirSync(tmp, { recursive: true })
    const outFile = path.join(benchRoot, 'bench.jsonl')
    const benchEnv = {
      PATH: process.env.PATH ?? '',
      LC_ALL: 'C.UTF-8',
      HOME: path.join(benchRoot, 'home'),
      TMPDIR: tmp,
      XDG_CONFIG_HOME: path.join(benchRoot, 'home/config'),
      XDG_DATA_HOME: path.join(benchRoot, 'home/data'),
      XDG_CACHE_HOME: path.join(benchRoot, 'home/cache'),
      XDG_STATE_HOME: path.join(benchRoot, 'home/state'),
      XDG_RUNTIME_DIR: path.join(benchRoot, 'run'),
      PYTHONDONTWRITEBYTECODE: '1',
      DSHRS_PINNED_RUNTIME: runtime.path,
    }
    let error = null
    const cleanup = {}
    try {
      const bench = await runBenchmark({
        python, runs, prepared, runtime: runtime.path, binary: binary.path, outFile,
      }, benchEnv)
      cleanup.bench_exit = { code: bench.code, signal: bench.signal }
      if (bench.error !== undefined || bench.code !== 0) {
        const detail = sanitize((bench.stderr || bench.stdout || '').trim().split('\n').slice(-6).join('\n'))
        throw new Error(`bench-startup-resume.py failed (code=${bench.code}, signal=${bench.signal})${detail ? `: ${detail}` : ''}`)
      }
      let records
      if (!fs.existsSync(outFile)) throw new Error('benchmark output JSONL missing')
      try {
        records = fs.readFileSync(outFile, 'utf8').split('\n').filter(line => line.trim() !== '').map(line => JSON.parse(line))
      } catch (caught) {
        throw new Error(`benchmark output JSONL invalid: ${caught?.message ?? caught}`)
      }
      const benchmarkContract = snapshotContract.benchmark
      const startupRecords = records.filter(record => record.scenario === 'startup')
      const turnRecords = records.filter(record => record.scenario === 'turn')
      if (startupRecords.length !== runs) throw new Error(`expected ${runs} startup records, found ${startupRecords.length}`)
      if (turnRecords.length !== runs) throw new Error(`expected ${runs} turn records, found ${turnRecords.length}`)
      for (const record of records) {
        if (record.binary_sha256 !== binary.sha256) throw new Error('benchmark binary sha256 mismatch')
        if (record.runtime_version !== runtime.version) throw new Error('benchmark runtime version mismatch')
        if (record.node?.version !== process.version) throw new Error('benchmark node version mismatch')
      }
      const startupValues = {}
      const phaseValues = {}
      const turnValues = {}
      const memoryValues = { frontend_peak_kib: [], runtime_peak_kib: [] }
      for (const metric of benchmarkContract.required_startup_metrics) {
        startupValues[metric] = startupRecords.map(record => record.metrics?.[metric])
      }
      for (const metric of benchmarkContract.required_phase_metrics) {
        phaseValues[metric] = startupRecords.map(record => record.metrics?.[metric])
      }
      for (const metric of benchmarkContract.required_turn_metrics) {
        turnValues[metric] = turnRecords.map(record => record.metrics?.[metric])
      }
      const invalid = []
      const checkPositive = (label, values) => {
        for (const value of values) if (!isFiniteNumber(value) || value <= 0) invalid.push(label)
      }
      const checkNonNegative = (label, values) => {
        for (const value of values) if (!isFiniteNumber(value) || value < 0) invalid.push(label)
      }
      for (const [metric, values] of Object.entries(startupValues)) checkPositive(`startup.${metric}`, values)
      for (const [metric, values] of Object.entries(phaseValues)) checkNonNegative(`startup.phases_ms.${metric}`, values)
      for (const [metric, values] of Object.entries(turnValues)) {
        if (metric === 'provider_requests') checkNonNegative(`first_prompt.${metric}`, values)
        else checkPositive(`first_prompt.${metric}`, values)
      }
      for (const record of [...startupRecords, ...turnRecords]) {
        for (const sample of benchmarkContract.required_memory_samples) {
          const [owner, field] = sample.split('.')
          const value = record.sample?.[owner]?.[field]
          if (!isFiniteNumber(value) || value <= 0) invalid.push(`memory.${owner}_${field}`)
          else if (owner === 'frontend') memoryValues.frontend_peak_kib.push(value)
          else memoryValues.runtime_peak_kib.push(value)
        }
      }
      if (invalid.length > 0) {
        throw new Error(`missing or invalid required metrics: ${[...new Set(invalid)].join(', ')}`)
      }
      const memorySummary = {
        frontend_peak_kib: stats(memoryValues.frontend_peak_kib),
        runtime_peak_kib: stats(memoryValues.runtime_peak_kib),
      }
      const startupSummary = {}
      for (const [metric, values] of Object.entries(startupValues)) startupSummary[metric] = stats(values)
      const phasesSummary = {}
      for (const [metric, values] of Object.entries(phaseValues)) phasesSummary[metric] = stats(values)
      const turnSummary = {}
      for (const [metric, values] of Object.entries(turnValues)) turnSummary[metric] = stats(values)
      result.metrics = {
        skipped: false,
        runs,
        scenarios: ['startup', 'turn'],
        startup: { ...startupSummary, phases_ms: phasesSummary },
        first_prompt: turnSummary,
        memory: memorySummary,
        records: { startup: startupRecords.length, turn: turnRecords.length },
      }

      // Observed max per flattened metric for absolute budgets.
      const observedMax = {}
      const observedMedian = {}
      for (const [metric, value] of Object.entries(startupSummary)) {
        observedMax[`startup.${metric}`] = value.max
        observedMedian[`startup.${metric}`] = value.median
      }
      for (const [metric, value] of Object.entries(phasesSummary)) {
        observedMax[`startup.phases_ms.${metric}`] = value.max
        observedMedian[`startup.phases_ms.${metric}`] = value.median
      }
      for (const [metric, value] of Object.entries(turnSummary)) {
        observedMax[`first_prompt.${metric}`] = value.max
        observedMedian[`first_prompt.${metric}`] = value.median
      }
      for (const [metric, value] of Object.entries(memorySummary)) {
        observedMax[`memory.${metric}`] = value.max
        observedMedian[`memory.${metric}`] = value.median
      }
      facts.metrics_summary = {
        startup_ready_frame_ms: startupSummary.ready_frame_ms ?? null,
        prompt1_reply_frame_ms: turnSummary.prompt1_reply_frame_ms ?? null,
        prompt1_idle_frame_ms: turnSummary.prompt1_idle_frame_ms ?? null,
        prompt2_idle_frame_ms: turnSummary.prompt2_idle_frame_ms ?? null,
        frontend_peak_kib: memorySummary.frontend_peak_kib,
        runtime_peak_kib: memorySummary.runtime_peak_kib,
      }
      facts.runs = runs
      facts.benchmark_cleanup = {}
      const budgets = snapshot.budgets ?? {}
      result.thresholds.regression_ratios = snapshot.regression?.ratios ?? {}
      result.thresholds.default_regression_ratio = snapshot.regression?.default_ratio ?? null
      const budgetEntries = []
      if (Object.keys(budgets).length === 0) {
        warnings.push('no absolute performance budgets declared in distribution/harness-gate.json; metrics recorded only')
      }
      for (const [metric, budget] of Object.entries(budgets)) {
        if (!isFiniteNumber(budget) || budget <= 0) {
          throw new Error(`invalid budget for ${metric}`)
        }
        const observed = observedMax[metric]
        if (!isFiniteNumber(observed)) throw new Error(`budget metric ${metric} has no measured value`)
        const passed = observed <= budget
        budgetEntries.push({ metric, budget, observed_max: observed, status: passed ? 'pass' : 'fail' })
        if (!passed) addUnique(failures, `budget: ${metric} max ${observed} exceeds ${budget}`)
      }
      result.thresholds.absolute_budgets = budgetEntries
      facts.budgets = budgetEntries.map(entry => ({ metric: entry.metric, status: entry.status }))

      // Optional comparison (regression ratios only enforced with --strict-perf).
      if (comparePath !== null) {
        let parsedCompare
        try {
          parsedCompare = JSON.parse(fs.readFileSync(comparePath, 'utf8'))
        } catch (caught) {
          throw new Error(`compare: cannot read baseline ${comparePath}: ${caught?.message ?? caught}`)
        }
        const baseline = extractBaseline(parsedCompare)
        if (baseline === null) throw new Error(`compare: no baseline metrics found in ${comparePath}`)
        const ratios = snapshot.regression?.ratios ?? {}
        const entries = []
        let exceeded = 0
        for (const [metric, limit] of Object.entries(ratios)) {
          const base = baseline[metric]
          const current = observedMedian[metric]
          if (!isFiniteNumber(base) || base <= 0) {
            entries.push({ metric, baseline: base ?? null, current: current ?? null, ratio: null, limit, status: 'missing-baseline' })
            warnings.push(`comparison: baseline metric ${metric} missing`)
            continue
          }
          if (!isFiniteNumber(current)) {
            entries.push({ metric, baseline: base, current: null, ratio: null, limit, status: 'missing-current' })
            if (strictPerf) throw new Error(`comparison: current metric ${metric} missing`)
            warnings.push(`comparison: current metric ${metric} missing`)
            continue
          }
          const ratio = Math.round((current / base) * 1000) / 1000
          const bad = ratio > limit
          if (bad) exceeded += 1
          const status = bad ? (strictPerf ? 'fail' : 'warning') : 'pass'
          entries.push({ metric, baseline: base, current, ratio, limit, status })
          if (bad && strictPerf) addUnique(failures, `regression: ${metric} ratio ${ratio} exceeds ${limit}`)
          if (bad && !strictPerf) warnings.push(`comparison: ${metric} ratio ${ratio} exceeds ${limit} (informational)`)
        }
        result.comparison = {
          requested: true,
          strict_perf: strictPerf,
          baseline_file: comparePath,
          status: strictPerf ? (exceeded > 0 ? 'fail' : 'pass') : 'informational',
          entries,
        }
      } else {
        if (strictPerf) warnings.push('strict-perf: no --compare FILE supplied; regression ratios not enforced')
        result.comparison = {
          requested: false, strict_perf: strictPerf,
          status: strictPerf ? 'not-enforced' : 'not-requested', entries: [],
        }
      }
      // Any budget failure recorded above must fail this category too.
      if (budgetEntries.some(entry => entry.status === 'fail')) {
        error = new Error('absolute performance budget exceeded')
      }
      if (strictPerf && result.comparison.status === 'fail') {
        error = new Error('strict performance regression threshold exceeded')
      }
    } catch (caught) {
      if (error === null) error = caught
    }
    // Verify the benchmark left no scratch directories under our TMPDIR.
    let tmpLeftovers = []
    try { tmpLeftovers = fs.readdirSync(tmp) } catch {}
    if (tmpLeftovers.length > 0) {
      const message = `benchmark left ${tmpLeftovers.length} scratch entries under TMPDIR`
      addUnique(failures, message)
      if (error === null) error = new Error(message)
      for (const entry of tmpLeftovers) {
        try { fs.rmSync(path.join(tmp, entry), { recursive: true, force: true }) } catch {}
      }
    }
    cleanup.scratch_removed = cleanupRoot(benchRoot, facts, 'startup-memory')
    facts.cleanup = cleanup
    if (error !== null) throw error
  })

  // Global cleanup verification.
  const leakedRoots = [...tracked.roots].filter(root => fs.existsSync(root))
  for (const root of leakedRoots) {
    try { fs.rmSync(root, { recursive: true, force: true }) } catch {}
    addUnique(failures, `cleanup: scratch directory left behind (${path.basename(root)})`)
  }
  const children = tracked.children.map(child => ({
    label: child.label, pid: child.pid, reaped: !pidAlive(child.pid),
  }))
  for (const child of children) {
    if (!child.reaped) addUnique(failures, `cleanup: process ${child.pid} from ${child.label} still alive`)
  }
  const allScratchRemoved = leakedRoots.length === 0 && tracked.roots.size === 0
  const allProcessesExited = children.every(child => child.reaped)
  result.cleanup = {
    allProcessesExited,
    allScratchRemoved,
    processes: children,
  }

  // Attach global cleanup facts to cancellation-cleanup for easy reading.
  if (result.contract['cancellation-cleanup'] !== undefined) {
    result.contract['cancellation-cleanup'].facts.global = { all_processes_exited: allProcessesExited, all_scratch_removed: allScratchRemoved }
  }
  return emit()
}

function humanSummary(result) {
  const lines = []
  const categories = Object.entries(result.contract)
  const passed = categories.filter(([, value]) => value.pass)
  lines.push(`harness-gate: ${result.status.toUpperCase()} (${passed.length}/${categories.length} categories passed)`)
  for (const [name, value] of categories) {
    const label = value.pass ? (value.skipped ? 'skipped' : 'pass') : `FAIL${value.error ? ` (${value.error})` : ''}`
    lines.push(`  ${name}: ${label}`)
  }
  if (result.metrics?.skipped === false) {
    const ready = result.metrics.startup?.ready_frame_ms?.median
    const p1 = result.metrics.first_prompt?.prompt1_idle_frame_ms?.median
    const mem = result.metrics.memory?.runtime_peak_kib?.max
    lines.push(`  metrics: startup ready ${ready ?? '?'} ms, prompt1 idle ${p1 ?? '?'} ms, runtime peak ${mem ?? '?'} KiB (runs=${result.metrics.runs})`)
    const budgets = result.thresholds?.absolute_budgets ?? []
    if (budgets.length > 0) {
      const failed = budgets.filter(entry => entry.status !== 'pass')
      lines.push(`  budgets: ${failed.length === 0 ? `all ${budgets.length} within budget` : `${failed.length} exceeded`}`)
    }
    if (result.comparison?.status && result.comparison.status !== 'not-run') {
      lines.push(`  comparison: ${result.comparison.status}`)
    }
  } else if (result.metrics?.skipped) {
    lines.push(`  metrics: skipped (${result.metrics.reason ?? 'reason unknown'})`)
  }
  if (result.failures.length > 0) {
    lines.push(`  failures: ${result.failures.length}`)
    for (const failure of result.failures.slice(0, 8)) lines.push(`    - ${failure}`)
  }
  if (result.warnings.length > 0) {
    lines.push(`  warnings: ${result.warnings.length}`)
    for (const warning of result.warnings.slice(0, 8)) lines.push(`    - ${warning}`)
  }
  return lines.join('\n') + '\n'
}

run().then(code => {
  process.exitCode = code
}).catch(error => {
  const failure = {
    schema_version: GATE_VERSION,
    status: 'failed',
    manifest: null,
    provenance: {},
    contract: {},
    metrics: { skipped: true, reason: 'internal-error', runs: null, startup: null, first_prompt: null, memory: null },
    thresholds: { strict_perf: false, absolute_budgets: [], regression_ratios: {} },
    comparison: { status: 'not-run' },
    cleanup: { allProcessesExited: null, allScratchRemoved: null },
    failures: [sanitize(error?.message ?? error)],
    warnings: [],
  }
  process.stderr.write(`harness-gate: FAILED (internal error)\n`)
  process.stdout.write(JSON.stringify(failure, null, 2) + '\n')
  process.exitCode = 1
})
