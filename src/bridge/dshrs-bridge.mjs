// Work helper logic in this file is adapted from the MIT-licensed dshline
// project; see the repository NOTICE for the source commit, paths and notice.
//
// dshrs bridge: a Harness profile plugin with named operations the
// stdio SDK lacks at Harness 0.3.0-rc.5, over a private Unix socket owned by
// the frontend. It never exposes a generic proxy.
//
//   session/interrupt {sessionId} -> {accepted: true}
//   session/compaction/cancel {sessionId, compactionId} -> {compactionId, cancelled}
//     Cancels only that standalone (between-turn) compaction while it is open;
//     otherwise a no-op reporting cancelled: false. Never stops a model turn.
//   session/queue/clear {sessionId, allowUnmaterialized?} -> {cleared, missing, error?, cleanup?}
//     Removes, by identity, the user prompts pending for later turns when the
//     request runs, through the Agent Inbox's own remove (a durable `canceled`
//     splice). Steers, injected context and later arrivals stay. `missing`
//     counts snapshot entries no longer pending; `error` follows a partial run,
//     with `cleanup: true` when a counted removal's upload retirement failed. A
//     Remote prompt (one with an `rpcId`) is never removed without a callable
//     upload service; that prompt and later entries stay queued instead.
//   session/queue/recall {sessionId, steers?} -> {texts, steers, kept, error?}
//     Takes the text-only user prompts pending for later turns out of the Inbox
//     for editing, oldest first, and withdraws the pending steers whose message
//     ids are listed. Prompts with attachments and Remote prompts stay queued
//     and are counted in `kept`; `error` follows a partial run, whose removed
//     texts are still returned.
//   session/history {sessionId, throughSeq?, maxEvents?} -> {events, hasMore, cursor}
//   session/older {sessionId, beforeSeq, limit?} -> {events, hasMore, cursor, logEnd}
//     Exclusive beforeSeq; cursor is the oldest event returned (or null).
//     logEnd is the observed exclusive log end; MAX_SAFE_INTEGER reads up to it.
//   session/turns {sessionId, beforeTurn?, limit?} -> {asOfSeq, turns, hasMore}
//     Both review reads accept allowUnmaterialized only for the frontend's
//     fresh current ID; a live Agent always takes precedence.
//     Turns are ascending; beforeTurn is exclusive. changesSeq is the newest
//     workspace/changes announcement, not the turn/start seq. Counts may be null
//     even with an announcement: a restarted Host cannot serve the comparison.
//   session/changes {sessionId, seq} -> {summary} (Harness file order, or null)
//   session/diff {sessionId, seq, index} -> {diff} (Harness comparison, or null)
//   sessions/search {query, cursor?, limit?} -> {hits, nextCursor} (Harness rank)
//
//   commands/changed {commands: [{name, description, hint?}]} (notification)
//     The slash commands plugins registered, without Harness's own ones, sent
//     whenever the list changes. bridge/ready carries the first list.
//   session/command/run {sessionId, line} -> {kind: "success"|"error", text}
//     Runs one of those commands through Harness's own executor, which logs it
//     and does not ask the model. No time limit; one at a time per session.
//   session/command/stop {sessionId} -> {stopped}
//     Aborts its signal and stops waiting for it.
//
// Provider and model operations mirror dshline's /connect and /model through
// the seams that own each fact (llm directory, settings, credentials,
// authorization); secrets go only through ctx.credentials and settings writes
// carry the revision they were read at:
//
//   providers/list | set-key {provider, key, sharedWith?} | clear-key {provider, expectRef?, sharedWith?} | activate | deactivate | forget
//     rows carry `custom` for routes the adapter declares outside its catalog.
//   providers/custom/describe {provider?} -> schema-derived protocols, levels and
//     modalities, the namespace revision and, for a route, its editor projection
//     (effective values with origins, header names, key state, never secrets).
//   providers/custom/save {mode, provider, revision, fields, models?, key?, credential?,
//     expectRef?, confirmed?} -> saved | partial | conflict | needs-confirmation
//     Path-level ops on the composed configuration; settings before credential.
//   providers/custom/discover {generation, baseURL, api?, key?, provider?, useSaved?, confirmed?}
//     -> bounded candidates; providers/custom/cancel {generation} aborts it.
//   providers/custom/remove {provider, revision} -> removed (credential retained)
//   settings/describe {} -> {capable, reason?, settings: [{id, value, baseValue,
//     baseSource, source, revision, editable, reason?}], subagents?}; only
//     reviewed settings from a static allowlist, never raw descriptors, schemas
//     or credentials. `subagents` is {allowed: [{provider, model}], default,
//     revision, editable, reason?} when this profile can give subagents models.
//   settings/update {id, action: "set"|"reset", value?, revision} ->
//     {outcome: "updated"|"unchanged"|"conflict"|"read-only"|"unavailable",
//     id, setting?, revision?, reason?}; settings.mutate with the expected
//     revision is authoritative: it reconciles disk state under the profile
//     lock, so cross-process stale writes return conflict with the refreshed
//     setting while command-line overlays return read-only, and unset removes
//     only the override. Harness 0.3 edits an existing home-patch override in
//     place, so home-patch values are editable here.
//     `value` is a number: milliseconds, or how many subagents may be active.
//   settings/subagents {allowed, default, revision} -> {outcome: "updated"|
//     "conflict"|"read-only"|"unavailable", subagents?, reason?}; replaces the
//     whole choice, and turns on model selection for the `subagent` tool.
//   providers/sign-in {attempt, key, method?} -> {attempt, status}
//   auth/notice, auth/prompt and auth/prompt-withdrawn carry that attempt id.
//   providers/answer {attempt, prompt, value} -> {attempt, prompt, accepted}
//   providers/cancel {attempt} -> {attempt, accepted}, not a sign-in outcome
//   models/list -> {providers: [{provider, models}]}
//   session/model {sessionId, provider, model, reasoningEffort?}
//   permissions/list {sessionId} -> live preset catalog, effective current value,
//     sandbox/approval metadata and a single-use revision
//   permissions/apply {sessionId, revision, value, sandbox, approval} -> the native
//     command execution after rechecking the same live policy and definition
//   session/info {sessionId, includeModel?} -> projections (usage, context, title, todos…) and
//     the model's metadata (context window, reasoning efforts)
//   session/route {sessionId} -> {current} from the live Agent or, before resume,
//     from Harness's persisted modelSelection projection (`next`); null when the
//     session records no selection. Read-only and never materializes a session.
//   session/steer {sessionId, text} -> agent.steer, joining the running turn
//   session/shell/run {sessionId, run, command} -> {output, exitCode, signal, stopped, truncated, spillPath?, durationMs?, unrecorded?}
//     Runs a command the user typed through Harness's shell service, outside
//     the agent's sandbox, approvals and jobs (docs/adr/0026). It never starts
//     a model turn: once the agent is idle the result is injected as context
//     for the next one, whose source (`user-shell`) also lets a resume show it.
//     `session/shell-output {sessionId, run, text}` carries the newest output
//     while it runs.
//   session/shell/stop {run} -> {stopped}; false once it has ended
//   sessions/list {limit?, opened?: {sessionId: ms}} -> roots capped at `limit`
//     (default 200) plus a separate 200 delegated rows for displayed roots, with
//     lineage, title hints, openedAt and root/delegated totals; display order is
//     last-opened-descending. Rows carry only cheap live/cached title hints;
//     exact titles load lazily for the rows the picker shows. Harness has no
//     persisted session-opened field, so `openedAt` is the latest of creation,
//     this process's session/created time, and the frontend's per-attachment
//     open timestamps; restarts fall back to creation until a session is opened
//     again. Each side retains at most the newest 1024 open timestamps, so older
//     entries can also be forgotten within a long-running process. `createdAt`
//     stays in the wire shape for older clients. The corpus comes only from
//     Harness's sessionQuery service, never by reading persistence files.
//   sessions/titles {ids} -> {sessions: [{id, title?, titleUnavailable?}]}
//     Exact titles for up to 100 requested session ids, in request order. Each
//     id is observed through Harness's advertised `sessionQuery.observeSession`
//     and only its `title` projection is read, with bounded concurrency and a
//     6s batch deadline; no corpus listing or session-file read is involved.
//     A session without a logged title has no `title`; an unreadable or
//     rejected session carries `titleUnavailable: true`. The picker requests
//     only rows it is about to draw, or all unloaded rows while a filter is
//     active.
//   skills/list {sessionId, allowUnmaterialized?} -> skills a person may invoke
//     with /name; when allowed, a session Harness has not created yet lists the
//     launch directory's skills rather than being created by the read
//   files/complete {sessionId, query} -> {files: [{path, kind}]}, Harness's own
//     ranked `@file` candidates (ctx.fileReferences); paths only, never contents
//   files/attach {sessionId, path} -> a durable file attachment reference, read
//     through ctx.fs in bounded windows and committed through ctx.attachments
//
// `work/conversation {sessionId, childId, active}` follows the conversation of
// one subagent of the watched session, running or finished, as `work/*`
// notifications (docs/adr/0021).
//
// `work/facts {sessionId, childId, includeModel?}` is `session/info` for one
// subagent of the watched session, running or finished, with `requestWindow`,
// what the model of its last request holds, and
// `work/select-model {sessionId, childId, provider, model, reasoningEffort?}`
// chooses what it runs on from its next step (docs/adr/0035).
//
// `work/schedule {sessionId, id, action: pause | resume | delete,
// expectedUpdatedAt}` changes one scheduled task of the watched session, if it
// is still the revision the snapshot showed (docs/adr/0022).
//
// `subagent/model {sessionId, childId, model}` names the model a direct child
// of a session runs on, which Harness's own start event omits. It follows each
// start, and session/history for the newest children on that page.
//
// It also forwards live model output, which the SDK only sends once a step
// settles, as provisional `session/stream` notifications scoped to an attempt.
// (kind: start | text | reasoning | tool | end). Committed events stay authoritative.
// `tool` reports a tool call whose arguments are still streaming
// (`tool-call-delta`) as facts only: `{index, name?, bytes}`, where `index`
// is the call's block index in the attempt, `name` is sent once Harness has
// named the call, and `bytes` is the UTF-8 length of the arguments so far.
// Argument text never crosses the bridge. Frames are coalesced per attempt
// and call: the first, and any that names the call, go at once; later ones
// at most every TOOL_STREAM_MS, with a trailing frame for the latest size.
// An attempt's `end`, or any `start` in its session, drops its pending
// trailing frames, so none follows the `end`, and a text or reasoning delta drops them too, so a stale
// size never arrives after newer output.
import { createHash, randomUUID } from 'node:crypto'
import { openSync, writeSync } from 'node:fs'
import net from 'node:net'
import { join } from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'

export const name = 'dshrs-bridge'
export const inject = ['agents', 'llm']

// Opt-in phase markers for the startup/reopen benchmark. With no
// usable DSHRS_PHASE_LOG this is a no-op closure; fields are fixed numbers
// only. Marker logging is diagnostic and must never prevent the plugin from
// loading, so an unwritable path degrades to no logging.
const PHASE_LOG = process.env.DSHRS_PHASE_LOG
const PHASE_START = performance.now()
const PHASE_FD = (() => {
  if (PHASE_LOG === undefined) return undefined
  try {
    return openSync(PHASE_LOG, 'a')
  } catch {
    return undefined
  }
})()
const phase = PHASE_FD === undefined
  ? () => {}
  : (name, fields = '') => {
    const now = performance.now()
    const wallUs = Math.round((performance.timeOrigin + now) * 1000)
    const elapsedUs = Math.round((now - PHASE_START) * 1000)
    try {
      writeSync(PHASE_FD, `plugin\t${process.pid}\t${name}\t${wallUs}\t${elapsedUs}\t${fields}\n`)
    } catch {}
  }

const MAX_EVENTS = 5000
const MAX_OLDER_EVENTS = 500
const MAX_TURNS = 500
const MAX_SEARCH_HITS = 100
const MAX_TITLE_IDS = 100
const WORK_COALESCE_MS = 100
const TOOL_STREAM_MS = 100
const WORK_MAX_INACTIVE_TRACKERS = 8
const WORK_OUTPUT_TAIL = 256
const WORK_JOB_CHUNK_BYTES = 16 * 1024
const WORK_JOB_RETAIN_BYTES = 32 * 1024
const WORK_JOB_MAX_CHUNKS = 64
// One subagent conversation as it opens: the newest events within both bounds.
const WORK_CONVERSATION_EVENTS = 1000
const WORK_CONVERSATION_BYTES = 2 * 1024 * 1024
// A longer event is shortened, so that one cannot displace the rest.
const WORK_CONVERSATION_EVENT_BYTES = 256 * 1024
// Each of the unfinished step's reasoning and text.
const WORK_CONVERSATION_UNFINISHED_BYTES = 256 * 1024
const WORK_LEFT_OUT = '[Earlier output left out]\n'
const WORK_CONVERSATION_READ_MS = 12_000
// Unfinished output kept per running subagent, so its conversation can open
// in the middle of a step.
const WORK_ATTEMPT_CHARS = 256 * 1024
const WORK_OTHER_SUBAGENTS = 50
// Finished workflows and jobs listed, newest first.
const WORK_FINISHED = 20
// A workflow's agents in a snapshot: every active one, and the newest finished.
const WORK_SETTLED_MEMBERS = 50
// Of a subagent's task and of its last reply.
const WORK_RESULT_CHARS = 2048
const OPENED_SESSION_LIMIT = 1024
// dshrs runs the first four itself and cannot run the others.
const HARNESS_COMMANDS = new Set(['compact', 'goal', 'permission', 'plan', 'export', 'feedback'])
// Naming a finished child's model reads its whole log.
const MAX_REPLAYED_CHILDREN = 20

function requireInteger(name, value, min) {
  if (!Number.isSafeInteger(value) || value < min) {
    throw new Error(`${name} must be an integer ≥ ${min}`)
  }
  return value
}

// Live output of a user's shell command: how often, and how much of its end.
const SHELL_OUTPUT_MS = 100
const SHELL_OUTPUT_BYTES = 8 * 1024

/**
 * What the model reads of a command the user ran. The second block is the
 * output alone, which the frontend shows again when the session is resumed.
 */
function shellMessage(run, command, result) {
  const { output, exitCode, signal, stopped, truncated, spillPath, durationMs } = result
  const status = stopped ? '[stopped by the user]'
    : signal !== null ? `[killed by signal: ${signal}]` : `[exit code: ${exitCode}]`
  const cut = truncated ? `\n[earlier output truncated; full output: ${spillPath ?? '(unavailable)'}]` : ''
  const summary = `The user ran: ${command.replace(/\s+/g, ' ')}`
  const blocks = [
    'The user ran this shell command. It is context, not a request.\n'
      + `<user-shell-command>\n${command}\n</user-shell-command>\n<user-shell-output>\n`,
    output === '' ? '(no output)' : output,
    `\n</user-shell-output>${cut}\n${status}`,
  ]
  return Object.freeze({
    id: randomUUID(),
    role: 'user',
    content: blocks.map(text => ({ type: 'text', text })),
    source: {
      kind: 'user-shell', form: 'notice', summary: summary.length > 120 ? `${summary.slice(0, 119)}…` : summary,
      run, command, exitCode, signal, stopped, truncated, durationMs, ...spillPath === undefined ? {} : { spillPath },
    },
  })
}

function requireString(name, value) {
  if (typeof value !== 'string' || value === '') {
    throw new Error(`${name} must be a non-empty string`)
  }
  return value
}

function pageLimit(value, fallback, max) {
  return value === undefined ? fallback : Math.min(requireInteger('limit', value, 1), max)
}

// ---------------------------------------------------------------------------
// `/work` bridge internals.
//
// A tracker is a narrow adapter over Harness's optional work authorities for
// one session. It folds only the lifecycle edges and durable records Harness
// publishes. The process keeps a bounded LRU of trackers so returning to a
// still-live session retains its open epochs and owned runs; at most one tracker
// is current, and only the current tracker sends notifications. Every observer,
// timer and subscription is disposed with its tracker or when the socket
// closes. Trackers are created lazily by `work/watch`; a profile without jobs,
// subagents or workflows still loads and reports the missing capabilities.
// ---------------------------------------------------------------------------

function finiteNumber(value) {
  return typeof value === 'number' && Number.isFinite(value) ? value : undefined
}

function utf8Bytes(text) {
  return Buffer.byteLength(text, 'utf8')
}

/**
 * A session's parameters as `session/info` and `work/facts` report them.
 * `llm` may throw: without its answer the model's own facts are left out.
 */
async function describeSession(llm, current, values, includeModel) {
  let model
  if (includeModel && current !== undefined && current !== null) {
    try {
      const info = await llm().resolveModelInfo(current.provider, current.model)
      model = {
        contextWindow: info?.context?.contextWindow,
        efforts: info?.reasoning?.efforts ?? [],
        defaultEffort: info?.reasoning?.defaultEffort,
      }
    } catch {
      model = undefined
    }
  }
  return {
    current,
    model,
    title: values.title,
    tokenUsage: values.tokenUsage,
    contextPressure: values.contextPressure,
    contextBreakdown: values.contextBreakdown,
    todos: values.todos,
    permissions: values.permissions,
    workingDirectory: values.workingDirectory,
    goal: values.goal,
    plan: values.plan,
  }
}

/** The provider and model a live child really runs on. */
function routeOf(child) {
  const session = child?.session
  let logged
  try {
    logged = session?.requestHeader?.()?.config
  } catch {
    logged = undefined
  }
  if (logged !== undefined && logged !== null) {
    const provider = typeof logged.provider === 'string' ? logged.provider : ''
    const model = typeof logged.model === 'string' ? logged.model : ''
    if (provider !== '' && model !== '') {
      return {
        provider,
        model,
        ...typeof logged.reasoningEffort === 'string' && logged.reasoningEffort !== ''
          ? { reasoningEffort: logged.reasoningEffort } : {},
      }
    }
  }
  const created = child?.options
  if (created !== undefined && created !== null
    && typeof created.provider === 'string' && created.provider !== ''
    && typeof created.model === 'string' && created.model !== '') {
    return {
      provider: created.provider,
      model: created.model,
      ...typeof created.reasoningEffort === 'string' && created.reasoningEffort !== ''
        ? { reasoningEffort: created.reasoningEffort } : {},
    }
  }
  return undefined
}

/** Bound one presentation string at the bridge boundary. Identities stay exact. */
function workText(value, fallback = '', limit = 4096) {
  const text = typeof value === 'string' ? value : fallback
  if (text.length <= limit) return text
  let end = limit
  const last = text.charCodeAt(end - 1)
  // Never split an astral code point at the retention boundary.
  if (last >= 0xd800 && last <= 0xdbff) end -= 1
  return text.slice(0, end)
}

/** The newest `limit` UTF-16 units, never starting on an orphaned low surrogate. */
function newestWithin(text, limit) {
  if (limit <= 0) return ''
  let start = Math.max(0, text.length - limit)
  const first = text.charCodeAt(start)
  if (first >= 0xdc00 && first <= 0xdfff) start += 1
  return text.slice(start)
}

function appendOutputTail(current, delta, limit = WORK_OUTPUT_TAIL) {
  if (limit <= 0) return ''
  if (delta.length >= limit) return newestWithin(delta, limit)
  return newestWithin(current + delta, limit)
}

function skipUtf8Bytes(text, skip) {
  if (skip <= 0) return text
  const raw = Buffer.from(text, 'utf8')
  if (skip >= raw.length) return ''
  let start = skip
  while (start < raw.length && (raw[start] & 0xc0) === 0x80) start += 1
  return raw.subarray(start).toString('utf8')
}

function newestWithinBytes(text, maxBytes) {
  if (maxBytes <= 0) return { text: '', bytes: 0 }
  const raw = Buffer.from(text, 'utf8')
  if (raw.length <= maxBytes) return { text, bytes: raw.length }
  let start = raw.length - maxBytes
  while (start < raw.length && (raw[start] & 0xc0) === 0x80) start += 1
  const tail = raw.subarray(start)
  return { text: tail.toString('utf8'), bytes: tail.length }
}

/** Split a chunk at a UTF-8-safe prefix of at most `maxBytes`. */
function splitUtf8Prefix(text, maxBytes) {
  const raw = Buffer.from(text, 'utf8')
  if (raw.length <= maxBytes) return { prefix: text, rest: '', bytes: raw.length }
  let cut = Math.max(0, maxBytes)
  while (cut > 0 && (raw[cut] & 0xc0) === 0x80) cut -= 1
  if (cut === 0) {
    // The budget is smaller than one code point. Send one whole code point so
    // the caller always makes progress; production budgets are far larger.
    cut = 1
    while (cut < raw.length && (raw[cut] & 0xc0) === 0x80) cut += 1
  }
  const prefix = raw.subarray(0, cut)
  return { prefix: prefix.toString('utf8'), rest: raw.subarray(cut).toString('utf8'), bytes: cut }
}

function toolActivity(view) {
  if (view === undefined || view === null) return 'working'
  if (view.card === 'terminal') return 'running'
  if (view.card === 'diff') return 'editing'
  if (view.card !== 'generic') return 'working'
  switch (view.kind) {
    case 'read': return 'reading'
    case 'search': return 'searching'
    case 'fetch': return 'fetching'
    case 'edit':
    case 'delete':
    case 'move': return 'editing'
    case 'execute': return 'running'
    default: return 'working'
  }
}

function modelPhaseAfter(phase, event) {
  switch (event?.type) {
    case 'turn/start':
    case 'step/start':
    case 'step/end':
    case 'assistant/message':
    case 'assistant/attempt':
    case 'turn/end':
      return 'waiting'
    default:
      return phase
  }
}

function modelPhaseAfterFrame(phase, frame) {
  if (frame?.type !== 'chunk') return 'waiting'
  const chunk = frame.chunk
  if (chunk?.type === 'block-start') {
    if (chunk.blockType === 'reasoning') return 'thinking'
    if (chunk.blockType === 'text') return 'responding'
    return phase
  }
  if (chunk?.type === 'reasoning-delta' && chunk.text !== '') return 'thinking'
  if (chunk?.type === 'text-delta' && chunk.text !== '') return 'responding'
  return phase
}

function parseArguments(raw) {
  try {
    return JSON.parse(raw)
  } catch {
    return undefined
  }
}

/** Consume-side attempt identity gate (start/chunk/end within one attempt). */
class AssistantAttemptGate {
  constructor() {
    this.attempt = undefined
    this.adopted = false
  }

  accept(frame) {
    if (frame?.type === 'start') {
      this.adopted = true
      if (this.attempt === frame.attemptId) return { current: true, reset: false }
      this.attempt = frame.attemptId
      return { current: true, reset: true }
    }
    if (this.attempt === undefined) {
      if (this.adopted) return { current: false, reset: false }
      this.attempt = frame?.attemptId
      this.adopted = true
      return { current: true, reset: false }
    }
    if (this.attempt !== frame?.attemptId) return { current: false, reset: false }
    return { current: true, reset: false }
  }

  end() {
    this.attempt = undefined
  }
}

/** One local child's semantic activity and bounded output tail. */
class ChildActivityObserver {
  constructor({ ctx, child, resolveCall, onChange, onDisposed }) {
    this.ctx = ctx
    this.child = child
    this.resolveCall = resolveCall
    this.onChange = onChange
    this.onDisposed = onDisposed
    this.phase = 'waiting'
    this.output = ''
    this.pending = new Map()
    this.gate = new AssistantAttemptGate()
    this.status = child?.status === 'running' ? 'running' : child?.status === 'idle' ? 'idle' : undefined
    this.disposed = false
    this.disposers = []
    this.subscribe()
    this.seed()
  }

  subscribe() {
    const add = disposer => {
      if (typeof disposer === 'function') this.disposers.push(disposer)
    }
    try {
      add(this.ctx.on('session/event', (session, event) => {
        if (this.disposed || session !== this.child.session) return
        this.foldEvent(event)
        this.onChange()
      }))
    } catch {
      // Session events are optional enrichment; the seed and agent status remain.
    }
    const childCtx = this.child?.ctx
    if (childCtx?.on !== undefined) {
      try {
        add(childCtx.on('agent/assistant-stream', payload => this.handleFrame(payload)))
      } catch {
        this.phase = 'waiting'
      }
      try {
        add(childCtx.on('agent/status', payload => this.handleStatus(payload)))
      } catch {}
      try {
        add(childCtx.on('agent/disposed', payload => this.handleDisposed(payload)))
      } catch {}
    }
  }

  seed() {
    const session = this.child?.session
    const end = session !== undefined && Number.isSafeInteger(session.seq) ? session.seq : undefined
    const floor = session !== undefined && Number.isSafeInteger(session.inheritedEventCount)
      ? session.inheritedEventCount : 0
    if (end === undefined || typeof session?.eventAt !== 'function') return
    const suffix = []
    // The open turn is normally short; cap a pathological one so attaching an
    // observer never turns into a full session scan.
    for (let seq = end - 1, scanned = 0; seq >= floor && scanned < 512; seq -= 1, scanned += 1) {
      let event
      try {
        event = session.eventAt(seq)
      } catch {
        break
      }
      if (event === undefined) break
      if (event.type === 'turn/start' || event.type === 'turn/end') break
      suffix.push(event)
    }
    for (let index = suffix.length - 1; index >= 0; index -= 1) this.foldEvent(suffix[index])
  }

  foldEvent(event) {
    if (this.disposed || event === undefined || event === null) return
    const data = event.data ?? {}
    if (event.type === 'tool/call') {
      if (this.pending.size === 0) this.phase = 'waiting'
      const callId = String(data.callId ?? '')
      if (callId !== '') {
        const args = parseArguments(data.arguments)
        let view
        try {
          view = this.resolveCall?.(String(data.name ?? ''), args)
        } catch {
          view = undefined
        }
        const title = typeof view?.title === 'string' && view.title !== '' ? view.title : undefined
        this.pending.set(callId, { activity: toolActivity(view), ...title === undefined ? {} : { title } })
      }
    } else if (event.type === 'tool/result') {
      const callId = String(data.message?.toolCallId ?? '')
      if (callId !== '') this.pending.delete(callId)
    } else if (event.type === 'turn/end') {
      this.pending.clear()
      this.output = ''
      this.gate.end()
    }
    this.phase = modelPhaseAfter(this.phase, event)
  }

  handleFrame(payload) {
    if (this.disposed || payload?.agent !== this.child) return
    const frame = payload.frame
    if (frame === undefined) return
    const decision = this.gate.accept(frame)
    if (!decision.current) return
    if (decision.reset) this.output = ''
    if (frame.type === 'end') {
      this.output = ''
      this.gate.end()
    } else if (frame.type === 'chunk' && frame.chunk?.type === 'text-delta') {
      this.output = appendOutputTail(this.output, String(frame.chunk.text ?? ''))
    }
    this.phase = modelPhaseAfterFrame(this.phase, frame)
    this.onChange()
  }

  handleStatus(payload) {
    if (this.disposed || payload?.agent !== this.child) return
    this.status = payload.status === 'running' ? 'running' : payload.status === 'idle' ? 'idle' : this.status
    this.onChange()
  }

  handleDisposed(payload) {
    if (payload?.agent !== this.child) return
    this.output = ''
    this.gate.end()
    this.pending.clear()
    const onDisposed = this.onDisposed
    this.onDisposed = undefined
    // The tracker owns disposal, so the listener teardown happens exactly once
    // (a disposed observer cannot leak its plugin-ctx subscription).
    onDisposed?.()
  }

  pendingActivity() {
    let activity
    for (const call of this.pending.values()) {
      if (activity === undefined) activity = call.activity
      else if (activity !== call.activity) return 'working'
    }
    return activity
  }

  latestTitle() {
    if (this.pendingActivity() === 'working') return undefined
    let latest
    for (const call of this.pending.values()) latest = call
    return latest?.title
  }

  reading() {
    if (this.disposed) return { busy: false }
    const pending = this.pendingActivity()
    const word = pending === undefined ? this.phase : pending
    const title = this.latestTitle()
    return {
      word,
      ...title === undefined ? {} : { title },
      ...this.output === '' ? {} : { outputTail: this.output },
      busy: this.status === 'running',
      ...this.status === undefined ? {} : { status: this.status },
    }
  }

  dispose() {
    if (this.disposed) return
    this.disposed = true
    this.output = ''
    this.pending.clear()
    for (const disposer of this.disposers.splice(0)) {
      try {
        disposer()
      } catch {}
    }
  }
}

/**
 * One non-consuming Job output observation, with its own absolute byte cursor.
 * `readAt` is the only read member it ever names; the consuming `read` and
 * `wait` belong to the model and must stay untouched.
 */
class JobOutputObservation {
  constructor(tracker, jobs, jobId, caller) {
    this.tracker = tracker
    this.jobs = jobs
    this.jobId = jobId
    this.caller = caller
    this.cursor = 0
    this.reportedCursor = 0
    this.total = 0
    this.chunks = []
    this.retainedBytes = 0
    this.unattachedGap = false
    this.wantFinal = false
    this.flushTimer = undefined
    this.disposed = false
    this.unsubscribe = undefined
    // SUBSCRIBE FIRST, then anchor with `get`, then read from byte 0. Starting
    // at zero makes a truncated head report `lossy` rather than look complete.
    try {
      this.unsubscribe = jobs.events.subscribe({ owner: caller }, event => this.handleEvent(event))
    } catch {
      this.disposed = true
      return
    }
    let view
    try {
      view = jobs.get(jobId, caller)
    } catch {
      this.dispose()
      return
    }
    if (view === undefined || view === null) {
      this.dispose()
      return
    }
    // A finished job still has the end of its output.
    this.wantFinal = view.status !== 'running' && view.status !== 'stopping'
    this.updateTotal(view)
    this.pull()
    if (this.chunks.length > 0 || this.unattachedGap || this.wantFinal) this.schedule()
  }

  get dead() {
    return this.disposed
  }

  handleEvent(event) {
    if (this.disposed || event === undefined || event === null) return
    const changed = event.type === 'output' ? event.id : event.job?.id
    if (String(changed ?? '') !== this.jobId) return
    if (event.type === 'output') {
      const total = finiteNumber(event.total)
      if (total !== undefined) this.total = Math.max(this.total, total)
      this.pull()
      if (this.chunks.length > 0 || this.unattachedGap) this.schedule()
      return
    }
    this.updateTotal(event.job)
    if (event.type === 'settled' || event.type === 'removed') {
      this.wantFinal = true
      this.pull()
      this.schedule()
    }
  }

  updateTotal(view) {
    const total = finiteNumber(view?.output?.total)
    if (total !== undefined) this.total = Math.max(this.total, total)
  }

  pull() {
    if (this.disposed) return
    let read
    try {
      read = this.jobs.readAt(this.jobId, this.cursor, this.caller)
    } catch {
      // A settled/removed job, or a transient registry failure, must not fail
      // the watch; a final push still reports the output already retained.
      return
    }
    if (read === undefined || read === null) return
    const chunks = Array.isArray(read.chunks) ? read.chunks : []
    const lossy = read.lossy === true
    if (lossy || chunks.length > 0) this.absorb(chunks, lossy)
    const next = finiteNumber(read.next)
    if (next !== undefined && next >= this.cursor) this.cursor = next
  }

  absorb(chunks, lossy) {
    let gapPending = lossy || this.unattachedGap
    for (const chunk of chunks) {
      const at = finiteNumber(chunk?.at)
      const original = typeof chunk?.text === 'string' ? chunk.text : ''
      if (at === undefined) continue
      const gap = gapPending || chunk.gapBefore === true
      const text = this.unseenText(chunk, original, at)
      if (text === '') {
        if (gap) gapPending = true
        continue
      }
      const bytes = utf8Bytes(text)
      if (bytes === 0) {
        if (gap) gapPending = true
        continue
      }
      gapPending = false
      this.unattachedGap = false
      this.chunks.push({
        at: at + utf8Bytes(original) - bytes,
        text,
        bytes,
        ...chunk.channel === 'stdout' || chunk.channel === 'stderr' || chunk.channel === 'log'
          ? { channel: chunk.channel } : {},
        ...gap ? { gapBefore: true } : {},
      })
      this.retainedBytes += bytes
    }
    this.unattachedGap = gapPending
    this.trim()
  }

  unseenText(chunk, text, at) {
    if (at + utf8Bytes(text) <= this.cursor) return ''
    return skipUtf8Bytes(text, Math.max(0, this.cursor - at))
  }

  trim() {
    let evicted = false
    while (this.retainedBytes > WORK_JOB_RETAIN_BYTES && this.chunks.length > 1) {
      const dropped = this.chunks.shift()
      this.retainedBytes -= dropped.bytes
      evicted = true
    }
    if (this.chunks.length === 1 && this.chunks[0].bytes > WORK_JOB_RETAIN_BYTES) {
      const single = this.chunks[0]
      const tail = newestWithinBytes(single.text, WORK_JOB_RETAIN_BYTES)
      this.chunks[0] = {
        ...single,
        at: single.at + single.bytes - tail.bytes,
        text: tail.text,
        bytes: tail.bytes,
      }
      this.retainedBytes = tail.bytes
      evicted = true
    }
    if (evicted && this.chunks[0] !== undefined && this.chunks[0].gapBefore !== true) {
      this.chunks[0] = { ...this.chunks[0], gapBefore: true }
    }
  }

  trimForFinal() {
    let evicted = false
    while (this.chunks.length > WORK_JOB_MAX_CHUNKS) {
      this.retainedBytes -= this.chunks.shift().bytes
      evicted = true
    }
    while (this.retainedBytes > WORK_JOB_CHUNK_BYTES && this.chunks.length > 0) {
      if (this.chunks.length === 1) {
        const single = this.chunks[0]
        const tail = newestWithinBytes(single.text, WORK_JOB_CHUNK_BYTES)
        if (tail.bytes === 0) {
          this.chunks.length = 0
          this.retainedBytes = 0
          this.unattachedGap = true
        } else {
          this.chunks[0] = {
            ...single,
            at: single.at + single.bytes - tail.bytes,
            text: tail.text,
            bytes: tail.bytes,
          }
          this.retainedBytes = tail.bytes
        }
        evicted = true
        break
      }
      this.retainedBytes -= this.chunks.shift().bytes
      evicted = true
    }
    if (evicted) {
      if (this.chunks[0] === undefined) this.unattachedGap = true
      else if (this.chunks[0].gapBefore !== true) this.chunks[0] = { ...this.chunks[0], gapBefore: true }
    }
  }

  takeForSend(maxBytes) {
    const selected = []
    let bytes = 0
    while (this.chunks.length > 0 && selected.length < WORK_JOB_MAX_CHUNKS) {
      const front = this.chunks[0]
      if (bytes + front.bytes <= maxBytes) {
        selected.push(front)
        bytes += front.bytes
        this.chunks.shift()
        this.retainedBytes -= front.bytes
        continue
      }
      if (selected.length === 0) {
        const split = splitUtf8Prefix(front.text, maxBytes)
        if (split.bytes === 0) break
        selected.push({ ...front, text: split.prefix, bytes: split.bytes })
        bytes += split.bytes
        if (split.rest === '') {
          this.chunks.shift()
          this.retainedBytes -= front.bytes
        } else {
          // The missing region is before the FIRST piece only; carrying
          // `gapBefore` onto the unsent remainder would report it twice.
          this.chunks[0] = {
            at: front.at + split.bytes,
            text: split.rest,
            bytes: front.bytes - split.bytes,
            ...front.channel === undefined ? {} : { channel: front.channel },
          }
          this.retainedBytes -= split.bytes
        }
      }
      break
    }
    return selected
  }

  schedule() {
    if (this.disposed || this.flushTimer !== undefined) return
    if (!this.wantFinal && this.chunks.length === 0 && !this.unattachedGap) return
    this.flushTimer = setTimeout(() => this.flush(), WORK_COALESCE_MS)
    this.flushTimer?.unref?.()
  }

  flush() {
    this.flushTimer = undefined
    if (this.disposed) return
    if (this.wantFinal) this.trimForFinal()
    const selected = this.takeForSend(WORK_JOB_CHUNK_BYTES)
    const final = this.wantFinal
    const gap = selected.length > 0
      ? selected[0].gapBefore === true
      : this.unattachedGap === true
    if (selected.length === 0 && !gap && !final) return
    const last = selected.at(-1)
    const from = selected.length > 0 ? selected[0].at : this.reportedCursor
    const next = last === undefined ? this.cursor : last.at + last.bytes
    if (next > this.total) this.total = next
    const params = {
      jobId: this.jobId,
      from,
      next,
      total: this.total,
      gap,
      chunks: selected.map(chunk => ({
        at: chunk.at,
        text: chunk.text,
        ...chunk.channel === undefined ? {} : { channel: chunk.channel },
        ...chunk.gapBefore === true ? { gapBefore: true } : {},
      })),
      settled: final,
    }
    if (!this.tracker.deliverJobOutput(this, params)) {
      this.dispose()
      return
    }
    if (selected.length > 0) {
      this.reportedCursor = next
    } else if (gap) {
      this.reportedCursor = this.cursor
      this.unattachedGap = false
    }
    if (final) {
      this.tracker.releaseJobOutput(this)
      return
    }
    if (this.chunks.length > 0 || this.unattachedGap) this.schedule()
  }

  dispose() {
    if (this.disposed) return
    this.disposed = true
    if (this.flushTimer !== undefined) {
      clearTimeout(this.flushTimer)
      this.flushTimer = undefined
    }
    try {
      this.unsubscribe?.()
    } catch {}
    this.chunks.length = 0
    this.retainedBytes = 0
  }
}

/**
 * A message as its author wrote it: Harness puts who sent it, and how a task's
 * answer is delivered, in blocks of their own for the model.
 */
function writtenContent({ source, content }) {
  if (source?.kind !== 'agent-message' || !Array.isArray(content)) return content
  const text = block => block?.type === 'text' ? String(block.text) : ''
  return content.filter((block, index) => !(index === 0 && /^Agent \S+ sent a message: $/.test(text(block)))
    && !(index > 0 && index === content.length - 1 && text(block).startsWith('Your final answer is delivered automatically')))
}

/**
 * What `/work` shows of one conversation event; `undefined` for the rest.
 * `nameOf` names the agent that wrote a message, from its session id.
 */
function conversationEvent(event, nameOf) {
  const { type, seq } = event ?? {}
  const data = event?.data ?? {}
  switch (type) {
    case 'user/message':
      // Context Harness injects is not part of what the subagent was told.
      return ['user', 'agent-message'].includes(data.source?.kind) && event.surfaceOp?.op !== 'replace'
        ? { type, seq, data: {
          ...data.id === undefined ? {} : { id: data.id },
          ...data.source.kind === 'agent-message' && nameOf !== undefined ? { from: nameOf(data.source.senderSessionId) } : {},
          content: writtenContent(data),
        } } : undefined
    case 'assistant/message': {
      const content = Array.isArray(data.message?.content) ? data.message.content : []
      return { type, seq, data: { message: { content: content
        .filter(block => block?.type === 'text' || block?.type === 'reasoning')
        .map(block => ({ type: block.type, text: block.text })) } } }
    }
    case 'tool/call':
      return { type, seq, data: { callId: data.callId, name: data.name, arguments: data.arguments } }
    case 'tool/result': {
      const { toolCallId, isError, content } = data.message ?? {}
      return { type, seq, data: {
        message: { toolCallId, isError, content },
        ...data.error?.name === undefined ? {} : { error: { name: data.error.name } },
        ...data.meta?.diffs === undefined ? {} : { meta: { diffs: data.meta.diffs } },
      } }
    }
    case 'turn/end':
      return { type, seq, data: { reason: data.reason } }
    case 'assistant/attempt':
    case 'turn/start':
      return { type, seq, data: {} }
    default:
      return undefined
  }
}

/** The size of `value` as the bridge writes it. */
const jsonBytes = value => utf8Bytes(JSON.stringify(value))

/** `text`, or a note and as much of its end as fits `budget` bytes of JSON. */
function endOfText(text, budget, cut = false) {
  if (!cut && text.length <= budget && jsonBytes(text) <= budget) return text
  // Every character takes at least one byte.
  let fits = 0
  let over = Math.min(text.length, Math.max(budget, 0)) + 1
  while (over - fits > 1) {
    const middle = Math.floor((fits + over) / 2)
    if (jsonBytes(WORK_LEFT_OUT + text.slice(text.length - middle)) <= budget) fits = middle
    else over = middle
  }
  // Never start with the second half of a character.
  return WORK_LEFT_OUT + text.slice(text.length - fits).replace(/^[\udc00-\udfff]/, '')
}

/** The end of a message's content within about `budget` bytes. */
function endOfContent(content, budget) {
  const blocks = typeof content === 'string' ? [{ type: 'text', text: content }] : Array.isArray(content) ? content : []
  const kept = []
  let left = budget
  for (const block of blocks.toReversed()) {
    const bytes = jsonBytes(block) + 1
    if (bytes > left) {
      const text = typeof block?.text === 'string' ? endOfText(block.text, left - 64) : WORK_LEFT_OUT
      kept.push({ type: block?.type === 'reasoning' ? 'reasoning' : 'text', text })
      break
    }
    left -= bytes
    kept.push(block)
  }
  return kept.reverse()
}

/** A tool call's arguments with their long values cut, still JSON if they were. */
function shortArguments(text, budget) {
  try {
    const short = JSON.stringify(JSON.parse(text, (_, value) => typeof value === 'string' ? endOfText(value, budget / 8) : value))
    if (jsonBytes(short) <= budget) return short
  } catch {}
  return endOfText(String(text), budget)
}

/**
 * A conversation event of at most WORK_CONVERSATION_EVENT_BYTES that says what
 * it leaves out; `undefined` when that is impossible.
 */
function shortConversationEvent(event) {
  if (jsonBytes(event) <= WORK_CONVERSATION_EVENT_BYTES) return event
  const { type, seq, data } = event
  // The rest is for ids, names and the notes.
  const budget = WORK_CONVERSATION_EVENT_BYTES - 8 * 1024
  let short = {}
  if (type === 'user/message') short = { ...data, content: endOfContent(data.content, budget) }
  if (type === 'assistant/message') short = { message: { content: endOfContent(data.message.content, budget) } }
  if (type === 'tool/call') short = { ...data, arguments: shortArguments(data.arguments, budget) }
  if (type === 'tool/result') {
    const { meta, message, ...rest } = data
    const keepsDiff = meta !== undefined && jsonBytes(meta) <= budget / 2
    const content = endOfContent(message.content, keepsDiff ? budget / 2 : budget)
    if (meta !== undefined && !keepsDiff) content.unshift({ type: 'text', text: '[Diff left out]' })
    short = { ...rest, message: { ...message, content }, ...keepsDiff ? { meta } : {} }
  }
  if (type === 'turn/end') {
    const { kind, reason, error } = data.reason ?? {}
    short = { reason: { kind, reason: { kind: reason?.kind }, error: { message: endOfText(String(error?.message ?? ''), budget) } } }
  }
  const result = { type, seq, data: short }
  return jsonBytes(result) <= WORK_CONVERSATION_EVENT_BYTES ? result : undefined
}

const RRULE_UNITS = {
  MINUTELY: 'minute', HOURLY: 'hour', DAILY: 'day', WEEKLY: 'week', MONTHLY: 'month', YEARLY: 'year',
}

/** How often a scheduled task repeats; a rule without a short name is shown as written. */
function scheduleRepeat(task) {
  const every = (count, unit) => count === 1 ? `every ${unit}` : `every ${count} ${unit}s`
  switch (task.kind) {
    case 'after':
    case 'at':
      return 'once'
    case 'every': {
      const seconds = task.everySeconds
      if (seconds % 3600 === 0) return every(seconds / 3600, 'hour')
      return seconds % 60 === 0 ? every(seconds / 60, 'minute') : every(seconds, 'second')
    }
    case 'daily':
      return `every day at ${task.time.slice(0, 5)} (${task.timeZone})`
    case 'weekly': {
      const days = task.weekdays.map(day => ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'][day - 1])
      return `every ${days.join(', ')} at ${task.time.slice(0, 5)} (${task.timeZone})`
    }
    case 'cron':
      return `cron ${task.expression} (${task.timeZone})`
    case 'rrule': {
      const rule = /^RRULE:(.*)$/m.exec(task.rrule)?.[1] ?? task.rrule
      const parts = new Map(rule.split(';').map(part => part.split('=')))
      const unit = RRULE_UNITS[parts.get('FREQ')]
      if (unit === undefined || [...parts.keys()].some(key => !['FREQ', 'INTERVAL', 'COUNT'].includes(key))) return rule
      const times = parts.get('COUNT')
      if (times === '1') return 'once'
      return every(Number(parts.get('INTERVAL') ?? 1), unit) + (times === undefined ? '' : `, ${times} times`)
    }
    default:
      return ''
  }
}

const SCHEDULE_TIME = new Intl.DateTimeFormat('en-GB', {
  weekday: 'short', day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit',
})

/** Longest instruction `/work` shows of a scheduled task. */
const WORK_SCHEDULE_PROMPT = 2048

const WATCHING_PROMPT = [
  'When the user asks you to watch something that changes on its own, such as a pull request, CI, a deployment or a log, start `bash` with `run_in_background`: a script that reads the state every 30 to 60 seconds (every second for local files), prints what changed and exits as soon as there is something to act on, failures included. Give it the state you have already handled to compare with, let a failed read neither end it nor count as a change, and make it give up after the time the user gave, or two hours.',
  'Then say what you are watching and that it lasts only while this session is open, and end your turn. Do not wait for it with `job_output`: its exit wakes you. Act on what it found, and start it again while there is more to watch.',
  'Use `schedule_create` instead when the user names a time or an interval, or wants it to outlast this session. It runs a whole turn each time, even when nothing changed.',
].join('\n')

const WORK_FLOW_STATES = new Set(['completed', 'cancelled', 'error'])
/** How a subagent's run ended, by Harness's stop reason; a failure otherwise. */
const WORK_OUTCOMES = { completed: 'completed', aborted: 'stopped' }

const textBlocks = content => typeof content === 'string' ? content
  : (Array.isArray(content) ? content : []).filter(block => block?.type === 'text').map(block => String(block.text ?? '')).join('\n')

/** What an observer reads, as a snapshot has it. */
const activityOf = reading => reading?.word === undefined ? {}
  : { activity: { word: reading.word, ...reading.title === undefined ? {} : { title: reading.title } } }

/** What a live subagent was told first, without what it copied from its parent. */
function taskOf(child) {
  const session = child?.session
  if (typeof session?.eventAt !== 'function' || !Number.isSafeInteger(session.seq)) return undefined
  const from = Number.isSafeInteger(session.inheritedEventCount) ? session.inheritedEventCount : 0
  try {
    for (let seq = from; seq < Math.min(session.seq, from + 64); seq += 1) {
      const event = session.eventAt(seq)
      const text = event?.type === 'user/message' ? textBlocks(conversationEvent(event)?.data.content).trim() : ''
      if (text !== '') return workText(text, '', WORK_RESULT_CHARS)
    }
  } catch {}
  return undefined
}

/** Folds the watched session's durable workflow records and live enrichment. */
class WorkTracker {
  constructor({ ctx, sessionId, sendFrame, unfinished }) {
    this.ctx = ctx
    this.sessionId = sessionId
    this.sendFrame = sendFrame
    /** The output a running subagent has not committed yet, by session id. */
    this.unfinished = unfinished
    /** Subagents without an open run here: finished ones, and nested ones. */
    this.others = []
    /** Harness's scheduled tasks that have not ended, this session's first. */
    this.schedules = []
    this.scheduleRead = 0
    this.conversation = undefined
    this.active = false
    this.current = false
    this.disposed = false
    this.revision = 0
    this.epochs = new Map()
    this.nested = new Map()
    this.discovered = new Map()
    this.runs = new Map()
    /** Workflows that ended here, newest first. */
    this.endedRuns = []
    /** How each child's last run here ended, by its session id. */
    this.outcomes = new Map()
    /** A workflow whose background job Harness may be about to register. */
    this.startingRun = undefined
    this.observers = new Map()
    this.jobObservation = undefined
    this.disposers = []
    this.dirtyRoster = false
    this.dirtyActivity = false
    this.dirtyTimer = undefined
    this.listing = undefined
    this.listingAgain = false
    this.discoveryOwed = false
    this.listingGeneration = 0
    this.listingAbort = undefined
    this.rootSession = this.rootAgent()?.session
    this.bind()
  }

  service(name) {
    try {
      return this.ctx.get(name)
    } catch {
      return undefined
    }
  }

  rootAgent() {
    try {
      return this.service('agents')?.get?.(this.sessionId)
    } catch {
      return undefined
    }
  }

  on(event, listener) {
    try {
      const disposer = this.ctx.on(event, (...args) => {
        if (this.disposed) return
        try {
          listener(...args)
        } catch {
          // A malformed Harness payload degrades one row; it must not unwind
          // the caller's event dispatch.
        }
      })
      if (typeof disposer === 'function') this.disposers.push(disposer)
    } catch {}
  }

  bind() {
    this.on('subagent/start', info => this.handleStart(info))
    this.on('subagent/end', info => this.handleEnd(info))
    this.on('session/event', (session, event) => this.handleRootEvent(session, event))
    this.on('session/event', (session, event) => this.handleConversationEvent(session, event))
    this.on('session/event', (session, event) => this.noteTask(session, event))
    this.on('agent/created', payload => this.handleAgentCreated(payload))
    this.on('agent/disposed', payload => this.handleAgentDisposed(payload))
    const jobs = this.service('jobs')
    if (jobs?.events?.subscribe !== undefined) {
      try {
        const disposer = jobs.events.subscribe({ owner: this.sessionId }, event => {
          if (this.disposed || event === undefined) return
          switch (event.type) {
            case 'registered':
              this.claimJob(event.job)
              this.invalidateRoster()
              break
            case 'stopping':
            case 'settled':
            case 'removed':
              this.invalidateRoster()
              break
            case 'progress':
              // Progress is a roster fact but the watch is closed while inactive.
              // Bump the revision silently so `snapshot {since}` still notices
              // the change, without sending a `work/changed` frame.
              if (this.active) this.invalidateRoster()
              else this.noteSilentChange()
              break
            default:
              break
          }
        })
        if (typeof disposer === 'function') this.disposers.push(disposer)
      } catch {}
    }
    this.on('schedule/changed', () => this.refreshSchedules())
    if (this.service('workflowEngine') !== undefined) {
      this.on('workflow/phase', (info, title) => this.enrichWorkflow(info, 'phase', title))
      this.on('workflow/log', (info, message) => this.enrichWorkflow(info, 'log', message))
      this.on('workflow/agent-start', info => this.enrichWorkflow(info, 'meta'))
      this.on('workflow/end', (info, result) => this.enrichWorkflow(info, 'end', result))
    }
  }

  isRootSession(session) {
    if (this.rootSession === undefined) this.rootSession = this.rootAgent()?.session
    if (this.rootSession !== undefined) return session === this.rootSession
    return session !== undefined && session !== null && String(session.id) === this.sessionId
  }

  handleRootEvent(session, event) {
    if (!this.isRootSession(session) || event === undefined) return
    const data = event.data ?? {}
    switch (event.type) {
      case 'tool-workflow/run-start': {
        const runId = String(data.runId ?? '')
        if (runId === '' || this.runs.has(runId)) return
        this.runs.set(runId, {
          runId,
          name: workText(data.name, 'workflow'),
          startedAt: Number.isFinite(event.time) ? event.time : Date.now(),
          members: new Map(),
          state: 'running',
        })
        this.startingRun = runId
        queueMicrotask(() => {
          if (this.startingRun === runId) this.startingRun = undefined
        })
        this.invalidateRoster()
        return
      }
      case 'tool-workflow/agent-start': {
        const run = this.runs.get(String(data.runId ?? ''))
        if (run === undefined) return
        const seq = Number.isSafeInteger(data.seq) ? data.seq : undefined
        if (seq === undefined || run.members.has(seq)) return
        run.members.set(seq, {
          seq,
          label: workText(data.label, ''),
          childId: String(data.childId ?? ''),
          ...data.phase === undefined ? {} : { phase: workText(data.phase, '') },
        })
        this.invalidateRoster()
        return
      }
      case 'tool-workflow/agent-end': {
        const run = this.runs.get(String(data.runId ?? ''))
        if (run === undefined) return
        const member = run.members.get(data.seq)
        if (member === undefined) return
        member.outcome = data.outcome
        this.invalidateRoster()
        return
      }
      case 'tool-workflow/run-end': {
        const runId = String(data.runId ?? '')
        const run = this.runs.get(runId)
        if (run === undefined) return
        this.runs.delete(runId)
        run.state = WORK_FLOW_STATES.has(data.stopReason) ? data.stopReason : 'error'
        run.endedAt = Number.isFinite(event.time) ? event.time : Date.now()
        this.endedRuns = [run, ...this.endedRuns].slice(0, WORK_FINISHED)
        this.invalidateRoster()
        return
      }
      case 'subagent/catalog':
        this.refreshDiscovery()
        return
      default:
        return
    }
  }

  /**
   * A background workflow is also a job, which is what can cancel it. Harness
   * registers that job in the same synchronous step that records the run.
   */
  claimJob(job) {
    const run = this.runs.get(this.startingRun)
    if (run === undefined || job?.kind !== 'workflow') return
    run.jobId = String(job.id)
    this.startingRun = undefined
  }

  enrichWorkflow(info, kind, payload) {
    const runId = String(info?.id ?? '')
    const run = this.runs.get(runId)
    if (run === undefined) return
    let changed = false
    const description = info?.meta?.description
    if (typeof description === 'string' && run.description !== workText(description)) {
      run.description = workText(description)
      changed = true
    }
    if (kind === 'phase' && typeof payload === 'string' && run.phase !== workText(payload)) {
      run.phase = workText(payload)
      changed = true
    } else if (kind === 'log' && typeof payload === 'string' && run.log !== workText(payload)) {
      run.log = workText(payload)
      changed = true
    } else if (kind === 'end' && payload !== undefined && payload !== null) {
      if (WORK_FLOW_STATES.has(payload.stopReason) && run.state !== payload.stopReason) {
        run.state = payload.stopReason
        changed = true
      }
      if (Number.isSafeInteger(payload.agentsStarted) && run.agentsStarted !== payload.agentsStarted) {
        run.agentsStarted = payload.agentsStarted
        changed = true
      }
    }
    if (changed) this.invalidateRoster()
  }

  handleStart(info) {
    if (info === undefined) return
    const runId = String(info.runId ?? '')
    if (runId === '') return
    if (String(info.parentSessionId) !== this.sessionId) {
      this.handleNestedStart(runId, info)
      return
    }
    const previous = this.epochs.get(runId)
    if (previous !== undefined) this.detachObserver(runId)
    const epoch = {
      runId,
      id: String(info.id ?? ''),
      parentSessionId: String(info.parentSessionId),
      provider: typeof info.provider === 'string' && info.provider !== '' ? info.provider : 'subagent',
      local: info.local === true,
      startedAt: Date.now(),
    }
    // Overlapping epochs for one durable child are not a supported Harness
    // state; each open epoch keeps its own observer so no row borrows another
    // epoch's activity. Both observers dispose with their epoch.
    // A finished subagent that goes on still has the task it was given first.
    epoch.task = this.outcomes.get(epoch.id)?.task
    this.epochs.set(runId, epoch)
    this.outcomes.delete(epoch.id)
    this.attachObserver(epoch)
    this.refreshDiscovery()
    this.noteChange({ roster: true, activity: this.observers.has(runId) })
  }

  /**
   * A run that another subagent of this session started. Its activity and its
   * outcome are kept: discovery lists it, and its own parent controls it.
   */
  handleNestedStart(runId, info) {
    if (!this.isDescendant(String(info.parentSessionId))) return
    const id = String(info.id ?? '')
    const epoch = { runId, id, local: info.local === true, startedAt: Date.now(), task: this.outcomes.get(id)?.task }
    this.nested.set(runId, epoch)
    this.outcomes.delete(id)
    this.attachObserver(epoch)
    this.refreshDiscovery()
  }

  isDescendant(id) {
    const has = epochs => [...epochs.values()].some(epoch => epoch.id === id)
    return has(this.epochs) || has(this.nested) || this.outcomes.has(id)
      || this.others.some(other => other.id === id)
  }

  /** Keeps what a subagent was told first: Harness unloads it when it ends. */
  noteTask(session, event) {
    if (event?.type !== 'user/message') return
    const id = String(session?.id)
    const epoch = this.firstEpochForChild(id) ?? [...this.nested.values()].find(nested => nested.id === id)
    if (epoch !== undefined) epoch.task ??= taskOf({ session })
  }

  handleEnd(info) {
    if (info === undefined) return
    const runId = String(info.runId ?? '')
    const own = info.parentSessionId === undefined || String(info.parentSessionId) === this.sessionId
    const epoch = (own ? this.epochs : this.nested).get(runId)
    if (epoch === undefined) return
    const { task } = epoch
    const result = textBlocks(info.lastAssistantMessage).trim()
    this.outcomes.delete(epoch.id)
    this.outcomes.set(epoch.id, {
      runId,
      outcome: WORK_OUTCOMES[info.stopReason] ?? 'failed',
      startedAt: epoch.startedAt,
      endedAt: Date.now(),
      ...task === undefined ? {} : { task },
      ...result === '' ? {} : { result: workText(result, '', WORK_RESULT_CHARS) },
    })
    if (this.outcomes.size > WORK_OTHER_SUBAGENTS) this.outcomes.delete(this.outcomes.keys().next().value)
    this.detachObserver(runId)
    ;(own ? this.epochs : this.nested).delete(runId)
    // Drop any discovery facts for an id that no longer has an open epoch.
    if (this.service('subagents') !== undefined) this.refreshDiscovery()
    this.invalidateRoster()
  }

  handleAgentCreated(payload) {
    const agent = payload?.agent ?? payload
    const id = String(agent?.session?.id ?? '')
    if (id === '') return
    // A replacement Agent under the watched durable id must become the new
    // ownership carrier for live workflow records. It is also a new execution
    // lifetime: do not carry epochs or owned runs from the prior Agent.
    if (id === this.sessionId) {
      if (this.rootSession !== undefined && this.rootSession !== agent.session) {
        this.resetRoot(agent.session)
      } else {
        this.rootSession = agent.session
      }
    }
    for (const epoch of this.openRuns()) {
      if (epoch.local && epoch.id === id && !this.observers.has(epoch.runId)) this.attachObserver(epoch)
    }
  }

  resetRoot(session) {
    this.rootSession = session
    for (const [runId] of this.observers) this.detachObserver(runId)
    this.stopJobOutput()
    this.stopConversation()
    this.abortListing()
    this.others = []
    this.epochs.clear()
    this.nested.clear()
    this.runs.clear()
    this.endedRuns = []
    this.outcomes.clear()
    this.discovered.clear()
    this.discoveryOwed = false
    this.revision += 1
    this.invalidateRoster()
  }

  handleAgentDisposed(payload) {
    const agent = payload?.agent ?? payload
    if (agent === undefined) return
    for (const epoch of this.openRuns()) {
      if (epoch.child === agent) {
        this.detachObserver(epoch.runId)
        epoch.child = undefined
      }
    }
  }

  attachObserver(epoch) {
    if (this.disposed || !this.active || !epoch.local || this.observers.has(epoch.runId)) return
    let child
    try {
      child = this.service('agents')?.get?.(epoch.id)
    } catch {
      child = undefined
    }
    if (child === undefined) return
    epoch.child = child
    const tools = this.service('tools')
    const resolveCall = (name, args) => {
      try {
        return tools?.get?.(name, child)?.presentCall?.(args)
      } catch {
        return undefined
      }
    }
    try {
      const observer = new ChildActivityObserver({
        ctx: this.ctx,
        child,
        resolveCall,
        onChange: () => this.invalidateActivity(),
        onDisposed: () => this.releaseObserver(epoch.runId, child),
      })
      this.observers.set(epoch.runId, observer)
      this.noteChange({ roster: true, activity: true })
    } catch {
      epoch.child = undefined
    }
  }

  releaseObserver(runId, child) {
    const observer = this.observers.get(runId)
    if (observer === undefined) return
    this.observers.delete(runId)
    observer.dispose()
    const epoch = this.openRun(runId)
    if (epoch?.child === child) epoch.child = undefined
    this.noteChange({ roster: true, activity: true })
  }

  detachObserver(runId) {
    const observer = this.observers.get(runId)
    if (observer === undefined) return
    this.observers.delete(runId)
    observer.dispose()
    const epoch = this.openRun(runId)
    if (epoch !== undefined) epoch.child = undefined
  }

  /** A run that has not ended, whoever started it. */
  openRun(runId) {
    return this.epochs.get(runId) ?? this.nested.get(runId)
  }

  openRuns() {
    return [...this.epochs.values(), ...this.nested.values()]
  }

  attachEligibleObservers() {
    for (const epoch of this.openRuns()) {
      if (epoch.local && !this.observers.has(epoch.runId)) this.attachObserver(epoch)
    }
  }

  refreshDiscovery() {
    if (this.disposed) return
    const subagents = this.service('subagents')
    if (subagents === undefined || typeof subagents.listDescendants !== 'function') return
    // Discovery enriches the open dashboard, not the footer counts. A closed
    // watch records that a walk is owed instead of walking storage.
    if (!this.active) {
      this.discoveryOwed = true
      return
    }
    this.listingGeneration += 1
    if (this.listing !== undefined) {
      this.listingAgain = true
      return
    }
    this.startListing(subagents)
  }

  startListing(subagents) {
    const generation = this.listingGeneration
    const abort = new AbortController()
    this.listingAbort = abort
    const listing = Promise.resolve()
      .then(() => subagents.listDescendants(this.sessionId, abort.signal))
      .then(entries => {
        if (this.disposed || generation !== this.listingGeneration) return
        const next = new Map()
        for (const entry of Array.isArray(entries) ? entries : []) this.remember(entry, next)
        // Discovery enriches OPEN epochs only. Pruning keeps a long-lived
        // session with many historical children from accumulating labels.
        const live = new Set([...this.epochs.values()].map(epoch => epoch.id))
        for (const childId of [...next.keys()]) {
          if (!live.has(childId)) next.delete(childId)
        }
        const others = this.otherSubagents(Array.isArray(entries) ? entries : [], live)
        const changed = this.discoverySignature(next) !== this.discoverySignature(this.discovered)
          || JSON.stringify(others) !== JSON.stringify(this.others)
        this.discovered = next
        this.others = others
        this.attachEligibleObservers()
        if (changed) this.invalidateRoster()
      }, () => {
        // Discovery is optional enrichment. The lifecycle edges remain useful
        // when a catalog is unavailable; the next edge asks again.
      })
      .then(() => {
        // Deactivation/disposal may have aborted this walk and a later
        // activation may already own a newer listing.
        if (this.listing !== listing) return
        this.listing = undefined
        this.listingAbort = undefined
        if (!this.listingAgain) return
        this.listingAgain = false
        if (!this.disposed && this.active) this.startListing(subagents)
        else this.discoveryOwed = true
      })
    this.listing = listing
  }

  /** Newest first; each has a stored conversation even after it finished. */
  otherSubagents(entries, live) {
    return entries
      .filter(entry => entry?.kind !== 'diagnostic' && entry?.mode !== 'external'
        && typeof entry?.id === 'string' && entry.id !== '' && !live.has(entry.id))
      .slice(-WORK_OTHER_SUBAGENTS)
      .reverse()
      .map(entry => {
        const label = [entry.label, entry.name].find(text => typeof text === 'string' && text !== '')
        return {
          id: entry.id,
          ...label === undefined ? {} : { label: workText(label) },
          ...typeof entry.parentId === 'string' ? { parentId: entry.parentId } : {},
          ...entry.mode === undefined ? {} : { mode: entry.mode },
          depth: Number.isSafeInteger(entry.depth) ? entry.depth : 1,
          running: entry.activity === 'running',
        }
      })
  }

  remember(entry, target) {
    if (entry === undefined || entry === null) return
    if (entry.kind === 'diagnostic') return
    if (entry.depth !== 1) return
    const id = String(entry.id ?? '')
    if (id === '') return
    if (entry.mode === 'external') {
      target.set(id, {
        mode: 'external',
        ...typeof entry.label === 'string' && entry.label !== '' ? { label: workText(entry.label) } : {},
      })
      return
    }
    const mode = entry.mode === 'one-shot' || entry.mode === 'continuable' ? entry.mode : undefined
    target.set(id, {
      ...mode === undefined ? {} : { mode },
      residency: entry.activity === 'running' ? 'resident' : 'stored',
      hasChildren: entry.hasChildren === true,
      ...typeof entry.label === 'string' && entry.label !== '' ? { label: workText(entry.label) } : {},
    })
  }

  discoverySignature(map) {
    const rows = []
    for (const [id, facts] of map) {
      rows.push([id, facts.mode, facts.label, facts.residency, facts.hasChildren])
    }
    rows.sort((left, right) => left[0] < right[0] ? -1 : left[0] > right[0] ? 1 : 0)
    return JSON.stringify(rows)
  }

  noteChange({ roster = false, activity = false }) {
    if (this.disposed) return
    if (activity && !this.active) activity = false
    if (!roster && !activity) return
    if (roster) this.dirtyRoster = true
    if (activity) this.dirtyActivity = true
    // The revision is the SNAPSHOT watermark, not a notification counter.
    // Every observed change advances it even while a notification is already
    // coalescing; otherwise a snapshot taken mid-window plus `snapshot(since)`
    // could return "unchanged" after a later change in that same window.
    this.revision += 1
    // Inactive trackers keep folding for a later return, but have no reader to
    // notify. Advancing the watermark is enough; do not schedule timer churn.
    if (!this.current) return
    if (this.dirtyTimer === undefined) {
      this.dirtyTimer = setTimeout(() => this.flushChanged(), WORK_COALESCE_MS)
      this.dirtyTimer?.unref?.()
    }
  }

  invalidateRoster() {
    this.noteChange({ roster: true })
  }

  invalidateActivity() {
    this.noteChange({ activity: true })
  }

  noteSilentChange() {
    if (this.disposed) return
    if (!this.dirtyRoster && !this.dirtyActivity && this.dirtyTimer === undefined) this.revision += 1
  }

  flushChanged() {
    this.dirtyTimer = undefined
    if (this.disposed) return
    // A non-current tracker keeps folding so a later return sees live state,
    // but it must not notify the frontend while another session is watched.
    // The revision already advanced, so the return snapshot still notices.
    if (!this.current) {
      this.dirtyRoster = false
      this.dirtyActivity = false
      return
    }
    if (!this.active) this.dirtyActivity = false
    if (!this.dirtyRoster && !this.dirtyActivity) return
    const activity = this.dirtyActivity
    this.dirtyRoster = false
    this.dirtyActivity = false
    this.send('work/changed', {
      revision: this.revision,
      ...this.statusPayload(),
      activity,
    })
  }

  send(method, params) {
    if (this.disposed || !this.current) return
    try {
      this.sendFrame({ method, params: { sessionId: this.sessionId, ...params } })
    } catch {}
  }

  statusPayload() {
    return {
      available: this.available(),
      capabilities: this.capabilities(),
      counts: this.counts(),
    }
  }

  available() {
    return this.service('jobs') !== undefined || this.service('subagents') !== undefined
      || this.service('schedule') !== undefined
  }

  capabilities() {
    const jobs = this.service('jobs') !== undefined
    const subagents = this.service('subagents') !== undefined
    return {
      jobs,
      subagents,
      workflows: this.service('workflowEngine') !== undefined,
      interrupt: subagents,
      jobStop: jobs,
      message: typeof this.service('subagents')?.prompt === 'function',
      conversations: subagents && this.service('sessionQuery') !== undefined,
      facts: subagents && this.service('sessionQuery') !== undefined && this.service('sessionProjections') !== undefined,
      selectModel: typeof this.service('subagents')?.selectModelByUser === 'function',
      schedules: this.service('schedule') !== undefined,
    }
  }

  setCurrent(current) {
    this.current = current === true
    if (this.current || this.disposed) return
    this.stopConversation()
    // Queued notifications from the outgoing tracker must not leak into the new
    // watch window. State and revision below are preserved.
    this.dirtyRoster = false
    this.dirtyActivity = false
    if (this.dirtyTimer !== undefined) {
      clearTimeout(this.dirtyTimer)
      this.dirtyTimer = undefined
    }
  }

  setActive(active) {
    if (this.disposed) return this.watchResult()
    // Changes made while another session was current were not read.
    this.refreshSchedules()
    const resumed = active === true && !this.active
    this.active = active === true
    if (this.active) {
      this.attachEligibleObservers()
      // A return may have missed catalog changes; discovery is an enrichment
      // walk, never a session-history read. A repeated active watch is a no-op.
      if (resumed || this.discoveryOwed) {
        this.discoveryOwed = false
        this.refreshDiscovery()
      }
    } else {
      this.dirtyActivity = false
      for (const [runId] of this.observers) this.detachObserver(runId)
      this.stopJobOutput()
      this.stopConversation()
      this.abortListing()
    }
    return this.watchResult()
  }

  abortListing() {
    const listing = this.listing
    this.listingGeneration += 1
    this.listingAgain = false
    if (listing === undefined) return
    this.listing = undefined
    try {
      this.listingAbort?.abort()
    } catch {}
    this.listingAbort = undefined
    // The walk was cut short, so the next activation owes a fresh one.
    this.discoveryOwed = true
  }

  watchResult() {
    return {
      sessionId: this.sessionId,
      revision: this.revision,
      ...this.statusPayload(),
    }
  }

  jobViews() {
    const jobs = this.service('jobs')
    if (jobs === undefined || typeof jobs.list !== 'function') return []
    let views
    try {
      views = jobs.list(this.sessionId)
    } catch {
      return []
    }
    if (!Array.isArray(views)) return []
    // A workflow's own job is shown as that workflow.
    const claimed = new Set([...this.runs.values(), ...this.endedRuns].map(run => run.jobId))
    return views.filter(view => view !== undefined && view !== null && !claimed.has(String(view.id)))
  }

  activeJobViews() {
    return this.jobViews().filter(view => view.status === 'running' || view.status === 'stopping')
  }

  finishedJobViews() {
    return this.jobViews().filter(view => ['completed', 'killed', 'failed'].includes(view.status))
      .sort((left, right) => (right.finishedAt ?? 0) - (left.finishedAt ?? 0))
      .slice(0, WORK_FINISHED)
  }

  jobView(jobId) {
    const jobs = this.service('jobs')
    if (jobs === undefined || typeof jobs.get !== 'function') return undefined
    try {
      const view = jobs.get(jobId, this.sessionId)
      return view ?? undefined
    } catch {
      return undefined
    }
  }

  firstEpochForChild(childId) {
    for (const epoch of this.epochs.values()) {
      if (epoch.id === childId) return epoch
    }
    return undefined
  }

  claimedChildren() {
    const claimed = new Set()
    for (const run of this.runs.values()) {
      for (const member of run.members.values()) {
        if (member.outcome !== undefined) continue
        if (this.firstEpochForChild(member.childId) === undefined) continue
        claimed.add(member.childId)
      }
    }
    return claimed
  }

  looseEpochs() {
    const claimed = this.claimedChildren()
    return [...this.epochs.values()].filter(epoch => !claimed.has(epoch.id))
  }

  counts() {
    // Count exactly the rows the overview can show. The loose list already
    // excludes every child claimed by an owned workflow; a second epoch under
    // one durable id must not make the footer disagree with the roster.
    return {
      workflows: this.runs.size,
      subagents: this.looseEpochs().length,
      jobs: this.activeJobViews().length,
      schedules: this.schedules.filter(item => item.here && item.state !== 'paused').length,
    }
  }

  /**
   * Harness answers from memory; only the newest read may land. The footer
   * needs the current session's schedules even while `/work` is closed; the
   * others are read when they are watched again.
   */
  async refreshSchedules() {
    if (this.disposed || !this.current) return
    const read = ++this.scheduleRead
    let tasks
    try {
      tasks = await this.service('schedule')?.catalog() ?? []
    } catch {
      return
    }
    if (this.disposed || read !== this.scheduleRead) return
    const items = tasks.filter(task => task?.status === 'active' || task?.status === 'paused')
      .map(task => this.scheduleItem(task))
      .filter(item => item !== undefined)
      .sort((a, b) => b.here - a.here || (a.state === 'paused') - (b.state === 'paused') || a.next - b.next)
    if (JSON.stringify(items) === JSON.stringify(this.schedules)) return
    this.schedules = items
    this.invalidateRoster()
  }

  scheduleItem(task) {
    try {
      const time = instant => ({ at: Date.parse(instant), text: SCHEDULE_TIME.format(new Date(instant)) })
      const next = time(task.scheduledAt)
      const last = task.lastDelivery === undefined ? undefined : time(task.lastDelivery.deliveredAt)
      const { target } = task
      return {
        id: String(task.id),
        title: workText(task.title),
        prompt: workText(task.prompt, '', WORK_SCHEDULE_PROMPT),
        state: task.status === 'paused' ? 'paused' : task.executionActive === true ? 'running' : 'waiting',
        repeat: workText(scheduleRepeat(task)),
        next: next.at,
        nextText: next.text,
        ...last === undefined ? {} : { lastText: last.text },
        target: target.kind === 'session' ? target.sessionId === this.sessionId ? 'this-session' : 'other-session' : target.kind,
        here: this.ownsSchedule(task),
        // `null`, as Harness's edit expects it, for a task stored before revisions.
        updatedAt: task.updatedAt ?? null,
      }
    } catch {
      return undefined
    }
  }

  /** Whether the task was made in, changed by or delivers to this session. */
  ownsSchedule(task) {
    return task.involvedSessionIds?.includes(this.sessionId) === true
  }

  async changeSchedule(id, action, expectedUpdatedAt) {
    const result = (status, message) => ({ sessionId: this.sessionId, id, status, message })
    const schedule = this.service('schedule')
    if (schedule === undefined) return result('unsupported', 'Schedules are not installed in this profile.')
    try {
      const task = (await schedule.catalog()).find(entry => entry.id === id)
      if (task === undefined || task.status === 'ended') return result('unsupported', 'That schedule has already ended.')
      // Another Harness process may hold this task in memory, and its next
      // write would undo a change made here.
      if (!this.ownsSchedule(task)) return result('unsupported', 'Open the session of that schedule to change it.')
      const reply = await schedule.edit(action === 'delete'
        ? { id, action, expectedUpdatedAt }
        : { id, action: 'update', patch: { active: action === 'resume' }, expectedUpdatedAt })
      if (reply?.code !== undefined) {
        // The next snapshot must show what it is now.
        await this.refreshSchedules()
        return reply.code === 'schedule_not_found'
          ? result('unsupported', 'That schedule has already ended.')
          : result('failed', 'The schedule changed meanwhile. Review it, then try again.')
      }
      return result('requested', { pause: 'Schedule paused.', resume: 'Schedule resumed.', delete: 'Schedule deleted.' }[action])
    } catch (error) {
      return result('failed', workText(`Could not change the schedule: ${String(error?.message ?? error)}`))
    }
  }

  /** `cost` adds tokens and active time, `detail` also what only its own panel shows. */
  subagentItem(epoch, detail, cost = detail) {
    const discovered = this.discovered.get(epoch.id) ?? {}
    const reading = this.observers.get(epoch.runId)?.reading()
    const item = {
      id: epoch.id,
      runId: epoch.runId,
      backend: epoch.provider,
      local: epoch.local,
      startedAt: epoch.startedAt,
      // Harness publishes nothing of what an external agent does; its open
      // run is all there is to say that it works.
      busy: !epoch.local || reading?.busy === true,
      interruptible: discovered.mode === 'continuable' || discovered.mode === 'external',
      ...discovered.label === undefined ? {} : { label: discovered.label },
      ...discovered.mode === undefined ? {} : { mode: discovered.mode },
      ...discovered.residency === undefined ? {} : { residency: discovered.residency },
      ...discovered.hasChildren === undefined ? {} : { hasChildren: discovered.hasChildren },
      ...activityOf(reading),
    }
    const child = epoch.local ? this.liveChild(epoch.id) : undefined
    if (cost && child !== undefined) {
      const projected = this.projectionSnapshot(child)
      const timing = this.timingOf(projected)
      if (timing !== undefined) item.timing = timing
      const tokens = this.tokensOf(child, projected)
      if (tokens !== undefined) item.tokens = tokens
    }
    if (!detail) return item
    const route = child === undefined ? undefined : routeOf(child)
    if (route !== undefined) item.route = route
    epoch.task ??= taskOf(child)
    if (epoch.task !== undefined) item.task = epoch.task
    if (reading?.outputTail !== undefined) item.outputTail = reading.outputTail
    if (reading?.status !== undefined) item.agentStatus = reading.status
    const membership = this.membershipOf(epoch.id, epoch.runId)
    if (membership !== undefined) item.membership = membership
    return item
  }

  liveChild(childId) {
    try {
      return this.service('agents')?.get?.(childId)
    } catch {
      return undefined
    }
  }

  projectionSnapshot(child) {
    const projections = this.service('sessionProjections')
    if (projections === undefined || typeof projections.getProjections !== 'function') return undefined
    try {
      return projections.getProjections(child.session, ['subagentTiming', 'tokenUsage'])
    } catch {
      return undefined
    }
  }

  timingOf(projected) {
    const timing = projected?.values?.subagentTiming
    if (timing === undefined || timing === null) return undefined
    const settledMs = finiteNumber(timing.settledMs)
    if (settledMs === undefined) return undefined
    const active = timing.active
    if (active === undefined || active === null) return { settledMs }
    const since = finiteNumber(active.since)
    const through = finiteNumber(active.through)
    if (since === undefined || through === undefined) return { settledMs }
    return { settledMs, active: { since, through } }
  }

  tokensOf(child, projected) {
    const usage = projected?.values?.tokenUsage
    if (usage === undefined || usage === null) return undefined
    if (Number(child?.session?.inheritedEventCount) > 0) return undefined
    const parts = [
      finiteNumber(usage.uncachedInputTokens),
      finiteNumber(usage.outputTokens),
      finiteNumber(usage.cacheReadTokens),
      finiteNumber(usage.cacheWriteTokens),
    ]
    if (parts.some(part => part === undefined)) return undefined
    return parts.reduce((sum, part) => sum + part, 0)
  }

  membershipOf(childId, runId) {
    // Only the first open epoch is the live member; a later epoch under the
    // same durable id is a different activation and must not inherit it.
    if (this.firstEpochForChild(childId)?.runId !== runId) return undefined
    for (const run of this.runs.values()) {
      for (const member of run.members.values()) {
        // A settled participation no longer owns the durable child id; a new
        // epoch under that id is loose, exactly as claimedChildren() treats it.
        if (member.outcome !== undefined) continue
        if (member.childId !== childId) continue
        return {
          workflowId: run.runId,
          workflowLabel: run.name,
          ...member.phase === undefined ? {} : { phase: member.phase },
          memberLabel: member.label,
          seq: member.seq,
        }
      }
    }
    return undefined
  }

  workflowRoster(run) {
    let active = 0
    let executing = 0
    for (const member of run.members.values()) {
      if (member.outcome !== undefined) continue
      active += 1
      const child = this.firstEpochForChild(member.childId)
      if (child !== undefined && (!child.local || this.observers.get(child.runId)?.reading()?.busy === true)) {
        executing += 1
      }
    }
    return {
      id: run.runId,
      label: run.name,
      startedAt: run.startedAt,
      state: run.state,
      ...run.endedAt === undefined ? {} : { endedAt: run.endedAt },
      stoppable: run.state === 'running' && run.jobId !== undefined,
      membersStarted: run.members.size,
      membersActive: active,
      membersExecuting: executing,
      ...run.phase === undefined ? {} : { phase: run.phase },
      ...run.log === undefined ? {} : { log: run.log },
      ...run.agentsStarted === undefined ? {} : { agentsStarted: run.agentsStarted },
    }
  }

  /** A workflow with its agents; `detail` adds what each of them costs to read. */
  workflowDetail(run, detail, cost = detail, whole = detail) {
    const all = [...run.members.values()].sort((left, right) => left.seq - right.seq)
    const settled = all.filter(member => member.outcome !== undefined).slice(-WORK_SETTLED_MEMBERS)
    const members = (whole ? all : all.filter(member => member.outcome === undefined || settled.includes(member)))
      .map(member => {
        const child = member.outcome === undefined ? this.firstEpochForChild(member.childId) : undefined
        return {
          seq: member.seq,
          label: member.label,
          childId: member.childId,
          ...member.phase === undefined ? {} : { phase: member.phase },
          ...member.outcome === undefined ? {} : { outcome: member.outcome },
          ...child === undefined ? {} : { subagent: this.subagentItem(child, detail, cost) },
        }
      })
    return {
      ...this.workflowRoster(run),
      ...run.description === undefined ? {} : { description: run.description },
      members,
    }
  }

  jobRoster(view) {
    return {
      id: String(view.id),
      kind: typeof view.kind === 'string' && view.kind !== '' ? workText(view.kind) : 'job',
      label: typeof view.label === 'string' && view.label !== '' ? workText(view.label) : 'job',
      state: view.status,
      startedAt: finiteNumber(view.startedAt) ?? 0,
      ...finiteNumber(view.finishedAt) === undefined ? {} : { endedAt: view.finishedAt },
      ...finiteNumber(view.exitCode) === undefined ? {} : { exitCode: view.exitCode },
      ...view.progress === undefined ? {} : { progress: workText(view.progress) },
      ...view.detail === undefined ? {} : { detail: workText(view.detail) },
      ownership: view.owner === this.sessionId ? 'this-session' : 'unowned',
    }
  }

  /**
   * `costs` adds each running subagent's tokens, which Harness has to fold;
   * the workflows in `whole` come with every agent that finished.
   */
  snapshot(since, costs = false, whole = []) {
    const base = {
      sessionId: this.sessionId,
      revision: this.revision,
      now: Date.now(),
      ...this.statusPayload(),
    }
    if (since !== undefined && since === this.revision) return { ...base, unchanged: true }
    const finishedJobs = this.finishedJobViews()
    return {
      ...base,
      ...this.slots(),
      workflows: [...this.runs.values()].map(run => this.workflowDetail(run, false, costs, whole.includes(run.runId))),
      subagents: this.looseEpochs().map(epoch => this.subagentItem(epoch, false, costs)),
      jobs: this.activeJobViews().map(view => this.jobRoster(view)),
      ...this.endedRuns.length === 0 ? {} : { endedWorkflows: this.endedRuns.map(run => this.workflowDetail(run, false, false, whole.includes(run.runId))) },
      ...finishedJobs.length === 0 ? {} : { finishedJobs: finishedJobs.map(view => this.jobRoster(view)) },
      ...this.schedules.length === 0 ? {} : { schedules: this.schedules },
      ...this.others.length === 0 ? {} : {
        others: this.others.map(other => {
          const run = [...this.runs.values(), ...this.endedRuns]
            .find(run => [...run.members.values()].some(member => member.childId === other.id))
          const outcome = this.outcomes.get(other.id)
          const nested = [...this.nested.values()].find(nested => nested.id === other.id)
          // Harness lists one as running while it is loaded, also after its run;
          // the list may also be older than the run.
          const works = outcome === undefined && this.liveChild(other.id)?.status === 'running'
          return {
            ...other,
            running: nested !== undefined || (other.running && works),
            ...works ? { busy: true } : {},
            ...activityOf(this.observers.get(nested?.runId)?.reading()),
            ...nested === undefined ? {} : { startedAt: nested.startedAt },
            ...run === undefined ? {} : { workflowId: run.runId },
            ...outcome,
          }
        }),
      },
    }
  }

  /** How many subagents of this session run, and how many may at once. */
  slots() {
    const root = this.rootAgent()
    try {
      const { running, limit } = this.service('subagents').capacityOf(root)
      return { slots: { running, limit } }
    } catch {
      return {}
    }
  }

  detail(kind, id) {
    const base = { sessionId: this.sessionId, kind, id }
    if (kind === 'workflow') {
      const run = this.runs.get(id) ?? this.endedRuns.find(ended => ended.runId === id)
      return run === undefined
        ? { ...base, found: false }
        : { ...base, found: true, item: this.workflowDetail(run, true) }
    }
    if (kind === 'subagent') {
      const epoch = this.epochs.get(id)
      return epoch === undefined
        ? { ...base, found: false }
        : { ...base, found: true, item: this.subagentItem(epoch, true) }
    }
    if (kind === 'job') {
      const view = this.jobView(id)
      return view === undefined
        ? { ...base, found: false }
        : { ...base, found: true, item: this.jobRoster(view) }
    }
    return { ...base, found: false }
  }

  interrupt(runId) {
    const result = (status, message) => ({ sessionId: this.sessionId, runId, status, message })
    const epoch = this.epochs.get(runId)
    if (epoch === undefined || epoch.parentSessionId !== this.sessionId) {
      return result('unsupported', 'That subagent is no longer active.')
    }
    if (this.firstEpochForChild(epoch.id) !== epoch) {
      return result('unsupported', 'That activation is no longer the live execution epoch.')
    }
    const mode = this.discovered.get(epoch.id)?.mode
    if (mode !== 'continuable' && mode !== 'external') {
      return result('unsupported', 'This subagent cannot be stopped here.')
    }
    const subagents = this.service('subagents')
    if (subagents === undefined || typeof subagents.interrupt !== 'function') {
      return result('unsupported', 'Subagents are not installed in this profile.')
    }
    try {
      subagents.interrupt(epoch.id, { kind: 'user' })
      // Harness reports the end to whoever started it: the main agent, or a
      // workflow's script.
      const told = this.membershipOf(epoch.id, runId) === undefined
      return result('requested', told ? 'Stopping · the main agent will be told.' : 'Stopping.')
    } catch (error) {
      return result('failed', workText(`Could not stop the subagent: ${String(error?.message ?? error)}`))
    }
  }

  /**
   * Harness's entry for a subagent of this session. Its own catalogs decide
   * what belongs here, so nothing reaches any other session.
   */
  async descendant(childId, signal) {
    return (await this.service('subagents').listDescendants(this.sessionId, signal)).find(entry => entry.id === childId)
  }

  /**
   * Why the user can neither message a subagent of this session nor change its
   * model; undefined when they can. The last two say it for one that runs
   * outside Harness, and for one that does a single task.
   */
  async refusal(childId, signal, external, oneTask) {
    const entry = await this.descendant(childId, signal)
    if (entry === undefined || entry.kind === 'diagnostic') return 'That subagent does not belong to this session.'
    if (entry.mode === 'continuable') return undefined
    return entry.mode === 'external' ? external : oneTask
  }

  /**
   * Sends the user's message to a subagent of this session. A running one
   * reads it at its next step (`steer`) or in its next turn (`queue`); a
   * finished one is started again. The signal bounds the wait until Harness
   * accepts it: after an abort it was not delivered.
   */
  async message(childId, text, delivery) {
    const result = (status, message, more = {}) => ({ sessionId: this.sessionId, childId, status, message, ...more })
    const subagents = this.service('subagents')
    if (typeof subagents?.prompt !== 'function' || typeof subagents.listDescendants !== 'function') {
      return result('unsupported', 'Subagents are not installed in this profile.')
    }
    const signal = AbortSignal.timeout(WORK_CONVERSATION_READ_MS)
    try {
      const refusal = await this.refusal(childId, signal,
        'This subagent runs outside Harness and takes no messages.', 'This subagent takes no messages: it does one task.')
      if (refusal !== undefined) return result('unsupported', refusal)
      const { messageId } = await subagents.prompt({
        requestId: randomUUID(), childSessionId: childId, delivery, content: [{ type: 'text', text }],
      }, signal)
      return result('requested', 'Sent.', { messageId: String(messageId) })
    } catch (error) {
      const reason = {
        'subagent/not-resumable': 'Harness cannot continue this subagent.',
        'subagent/delivery-unavailable': 'As many subagents run as may at once. Try again when one has finished.',
      }[error?.code] ?? `Not sent: ${String(error?.message ?? error)}`
      return result('failed', workText(reason))
    }
  }

  /**
   * What a subagent of this session runs on and has used. A finished one is no
   * longer loaded: Harness reads it from its log without starting it again.
   */
  async facts(childId, includeModel) {
    const signal = AbortSignal.timeout(WORK_CONVERSATION_READ_MS)
    const entry = await this.descendant(childId, signal)
    if (entry === undefined) throw new Error('that subagent does not belong to this session')
    if (entry.kind === 'diagnostic') throw new Error('Harness cannot read that subagent')
    if (entry.mode === 'external') throw new Error('this subagent runs outside Harness, which knows nothing of its model')
    const agent = this.liveChild(childId)
    let current
    let values
    let inherited
    if (typeof agent?.model?.current === 'function') {
      values = this.service('sessionProjections').getProjections(agent.session)?.values ?? {}
      current = agent.model.current()
      inherited = agent.session.inheritedEventCount
    } else {
      const observation = await this.service('sessionQuery').observeSession(childId, { projectionMode: 'all', signal })
      try {
        values = observation.projections?.values ?? {}
        current = values.modelSelection?.next ?? undefined
        inherited = observation.inheritedEventCount
      } finally {
        observation[Symbol.dispose]?.()
      }
    }
    // A copy of its parent's history counts what the parent used as well.
    if (Number(inherited) > 0) values = { ...values, tokenUsage: undefined }
    // Harness records a window with each request. Until the next one it is that
    // of the model before: no measure for this one, but how large the context
    // may be that this one takes over.
    const requestWindow = values.contextPressure?.contextWindow
    const used = values.modelSelection?.lastUsed
    if (used && current && (used.provider !== current.provider || used.model !== current.model)) {
      values = { ...values, contextPressure: { ...values.contextPressure, contextWindow: undefined } }
    }
    return {
      sessionId: this.sessionId,
      childId,
      requestWindow,
      ...await describeSession(() => this.service('llm'), current, values, includeModel),
    }
  }

  /** Chooses what a subagent of this session runs on from its next step. */
  async selectModel(childId, selection) {
    const result = (status, message) => ({ sessionId: this.sessionId, childId, status, message })
    const subagents = this.service('subagents')
    if (typeof subagents?.selectModelByUser !== 'function' || typeof subagents.listDescendants !== 'function') {
      return result('unsupported', 'This Harness cannot change the model of a subagent.')
    }
    const signal = AbortSignal.timeout(WORK_CONVERSATION_READ_MS)
    try {
      const refusal = await this.refusal(childId, signal,
        'This subagent runs outside Harness.', 'This subagent does one task and keeps the model it started with.')
      if (refusal !== undefined) return result('unsupported', refusal)
      await subagents.selectModelByUser({ childSessionId: childId, ...selection }, signal)
      return result('requested', 'Selected.')
    } catch (error) {
      return result('failed', workText(String(error?.message ?? error)))
    }
  }

  /** Cancels a workflow that runs in the background, through its job. */
  stopWorkflow(runId) {
    const result = (status, message) => ({ sessionId: this.sessionId, runId, status, message })
    const run = this.runs.get(runId)
    if (run === undefined) return result('requested', 'That workflow has already finished.')
    if (run.jobId === undefined) {
      return result('unsupported', 'The main agent waits for this workflow. Interrupt the main agent to stop it.')
    }
    const { status, message } = this.stopJob(run.jobId)
    return result(status, message)
  }

  stopJob(jobId) {
    const result = (status, message) => ({ sessionId: this.sessionId, jobId, status, message })
    const jobs = this.service('jobs')
    if (jobs === undefined || typeof jobs.get !== 'function' || typeof jobs.kill !== 'function') {
      return result('unsupported', 'Jobs are not installed in this profile.')
    }
    let view
    try {
      view = jobs.get(jobId, this.sessionId)
    } catch (error) {
      return result('failed', workText(`Stop failed: ${String(error?.message ?? error)}`))
    }
    if (view?.status === 'stopping') {
      return result('unsupported', 'This job is already stopping.')
    }
    if (view?.status !== 'running') {
      return result('requested', 'That job has already finished.')
    }
    try {
      const outcome = jobs.kill(jobId, this.sessionId, 'cancelled by the user')
      this.invalidateRoster()
      return outcome === 'already-finished'
        ? result('requested', 'That job has already finished.')
        : result('requested', 'Stop requested.')
    } catch (error) {
      this.invalidateRoster()
      return result('failed', workText(`Stop failed: ${String(error?.message ?? error)}`))
    }
  }

  jobOutput(jobId, active) {
    if (active !== true) {
      if (this.jobObservation?.jobId === jobId) this.stopJobOutput()
      return { sessionId: this.sessionId, jobId, active: false }
    }
    const jobs = this.service('jobs')
    if (jobs === undefined || typeof jobs.get !== 'function' || typeof jobs.readAt !== 'function'
      || jobs.events?.subscribe === undefined || !this.active) {
      return { sessionId: this.sessionId, jobId, active: false }
    }
    if (this.jobObservation?.jobId === jobId) {
      return { sessionId: this.sessionId, jobId, active: true, cursor: this.jobObservation.cursor }
    }
    this.stopJobOutput()
    const observation = new JobOutputObservation(this, jobs, jobId, this.sessionId)
    if (observation.dead) {
      return { sessionId: this.sessionId, jobId, active: false }
    }
    this.jobObservation = observation
    return { sessionId: this.sessionId, jobId, active: true, cursor: observation.cursor }
  }

  deliverJobOutput(observer, params) {
    if (this.disposed || this.jobObservation !== observer) return false
    this.send('work/job-output', params)
    return true
  }

  releaseJobOutput(observer) {
    if (this.jobObservation !== observer) return
    this.jobObservation = undefined
    observer.dispose()
  }

  stopJobOutput() {
    const observation = this.jobObservation
    this.jobObservation = undefined
    if (observation !== undefined) observation.dispose()
  }

  /**
   * Follow one subagent's conversation; at most one at a time. Everything goes
   * out as notifications on the one ordered socket: `work/conversation` with
   * the log so far and the unfinished step, then each later event and delta.
   * The snapshot is sent in the same synchronous block that starts forwarding,
   * so nothing is missed or repeated. The reply only says whether it opened.
   */
  async openConversation(childId) {
    this.stopConversation()
    const abort = new AbortController()
    const conversation = { childId, abort, held: [], live: false }
    this.conversation = conversation
    const signal = AbortSignal.any([abort.signal, AbortSignal.timeout(WORK_CONVERSATION_READ_MS)])
    const reply = active => ({ sessionId: this.sessionId, childId, active })
    try {
      const subagents = this.service('subagents')
      if (typeof subagents?.listDescendants !== 'function') throw new Error('subagents are not installed in this profile')
      const entry = await this.descendant(childId, signal)
      if (this.conversation !== conversation) return reply(false)
      if (entry === undefined) throw new Error('that subagent does not belong to this session')
      if (entry.kind === 'diagnostic') throw new Error('Harness cannot read that subagent')
      if (entry.mode === 'external') throw new Error('this subagent runs outside Harness, which has no conversation for it')
      const log = await this.readConversation(childId, signal)
      if (this.conversation !== conversation) return reply(false)
      const seen = log.events.at(-1)?.seq ?? -1
      const all = [...log.events, ...conversation.held.filter(event => event.seq > seen)]
      conversation.held = []
      conversation.live = true
      const last = all.findLast(event => event.type === 'turn/start' || event.type === 'turn/end')
      const step = this.unfinished(childId)
      const part = field => endOfText(step[field], WORK_CONVERSATION_UNFINISHED_BYTES, step.cut.has(field))
      const opening = {
        childId,
        events: [],
        truncated: log.truncated,
        inherited: log.inherited,
        running: last?.type === 'turn/start',
        ...step === undefined ? {} : { unfinished: { reasoning: part('reasoning'), text: part('text') } },
      }
      // The limit is on the line as written: envelope, commas and newline too.
      const events = []
      let bytes = jsonBytes({ jsonrpc: '2.0', method: 'work/conversation', params: { sessionId: this.sessionId, ...opening } }) + 1
      for (let index = all.length - 1; index >= 0; index -= 1) {
        const full = conversationEvent(all[index], this.senderName)
        if (full === undefined) continue
        const event = shortConversationEvent(full)
        if (event === undefined) {
          opening.truncated = true
          continue
        }
        bytes += jsonBytes(event) + 1
        if (events.length >= WORK_CONVERSATION_EVENTS || bytes > WORK_CONVERSATION_BYTES) {
          opening.truncated = true
          break
        }
        events.push(event)
      }
      this.send('work/conversation', { ...opening, events: events.reverse() })
      return reply(true)
    } catch (error) {
      if (this.conversation !== conversation) return reply(false)
      this.stopConversation()
      throw error
    }
  }

  /** An agent of this session as the list under the prompt names it. */
  senderName = id => id === this.sessionId ? 'main'
    : this.discovered.get(id)?.label ?? this.others.find(other => other.id === id)?.label ?? 'another agent'

  /** The newest events of a subagent's own log, running or finished. */
  async readConversation(childId, signal) {
    const bounds = (end, inherited) => {
      const from = Math.max(inherited, end - MAX_EVENTS, 0)
      return { from, inherited: inherited > 0, truncated: from > inherited }
    }
    const session = this.liveChild(childId)?.session
    if (session !== undefined) {
      const { from, ...facts } = bounds(session.seq, session.inheritedEventCount ?? 0)
      return { ...facts, events: await session.readEvents(from, session.seq) }
    }
    const query = this.service('sessionQuery')
    if (typeof query?.observeSession !== 'function') throw new Error('Harness cannot read finished subagents in this profile')
    const observation = await query.observeSession(childId, { projectionMode: 'none', signal })
    try {
      const { from, ...facts } = bounds(observation.events.length, observation.inheritedEventCount ?? 0)
      return { ...facts, events: observation.events.slice(from) }
    } finally {
      observation[Symbol.dispose]?.()
    }
  }

  handleConversationEvent(session, event) {
    const conversation = this.conversation
    if (conversation === undefined || String(session?.id) !== conversation.childId) return
    if (!conversation.live) {
      conversation.held.push(event)
      return
    }
    const shown = conversationEvent(event, this.senderName)
    if (shown !== undefined) this.send('work/conversation-event', { childId: conversation.childId, event: shown })
  }

  /** Takes a stream frame of the open conversation; false leaves it to others. */
  conversationStream(childId, facts) {
    if (this.conversation?.childId !== childId || !this.conversation.live) return false
    this.send('work/conversation-stream', { childId, ...facts })
    return true
  }

  closeConversation(childId) {
    if (this.conversation?.childId === childId) this.stopConversation()
    return { sessionId: this.sessionId, childId, active: false }
  }

  stopConversation() {
    const conversation = this.conversation
    this.conversation = undefined
    conversation?.abort.abort()
  }

  dispose() {
    if (this.disposed) return
    this.disposed = true
    this.stopConversation()
    this.listingGeneration += 1
    this.listingAgain = false
    try {
      this.listingAbort?.abort()
    } catch {}
    this.listingAbort = undefined
    this.listing = undefined
    if (this.dirtyTimer !== undefined) {
      clearTimeout(this.dirtyTimer)
      this.dirtyTimer = undefined
    }
    this.stopJobOutput()
    for (const observer of this.observers.values()) observer.dispose()
    this.observers.clear()
    for (const disposer of this.disposers.splice(0)) {
      try {
        disposer()
      } catch {}
    }
    for (const epoch of this.epochs.values()) epoch.child = undefined
    this.epochs.clear()
    this.discovered.clear()
    this.runs.clear()
    this.dirtyRoster = false
    this.dirtyActivity = false
  }
}

export function apply(ctx, config) {
  const socket = net.connect(config.socket)
  socket.setEncoding('utf8')
  let workTracker
  // Per-session projections live for the process so a return to a still-live
  // session keeps its open epochs and owned runs. At most one is current;
  // insertion order is activation order, making the oldest inactive the LRU.
  const workTrackers = new Map()
  function dropWorkTracker(tracker) {
    if (tracker === undefined) return
    if (workTracker === tracker) workTracker = undefined
    if (workTrackers.get(tracker.sessionId) === tracker) workTrackers.delete(tracker.sessionId)
    tracker.dispose()
  }
  function disposeWork() {
    workTracker = undefined
    for (const tracker of workTrackers.values()) tracker.dispose()
    workTrackers.clear()
  }
  function trimInactiveWork() {
    let inactive = 0
    for (const tracker of workTrackers.values()) if (tracker !== workTracker) inactive += 1
    let excess = inactive - WORK_MAX_INACTIVE_TRACKERS
    if (excess <= 0) return
    for (const tracker of workTrackers.values()) {
      if (excess <= 0) break
      if (tracker === workTracker) continue
      workTrackers.delete(tracker.sessionId)
      tracker.dispose()
      excess -= 1
    }
  }
  function workTrackerStale(tracker) {
    // Object identity is the ownership boundary for epochs and durable
    // workflow records. A replacement Agent under the same durable id starts a
    // fresh projection, and a root Agent disposed while the tracker was away
    // must not resurrect dead epochs or runs on return.
    const current = tracker.rootAgent()?.session
    if (current === undefined) return tracker.rootSession !== undefined
    if (tracker.rootSession === undefined) {
      tracker.rootSession = current
      return false
    }
    return current !== tracker.rootSession
  }
  // Streaming tool calls by session and attempt, then by call index:
  // `{name, bytes, sentAt, timer}`. Only sizes are kept, never arguments.
  const toolStreams = new Map()
  function dropToolStream(key) {
    for (const call of toolStreams.get(key)?.values() ?? []) clearTimeout(call.timer)
    toolStreams.delete(key)
  }
  // A text or reasoning delta is newer than any size still waiting in the
  // coalescing window: drop the trailing frame so it cannot arrive after it
  // and present the call as the latest output again. The sizes are kept; the
  // call's next delta reports them.
  function cancelToolTrailing(key) {
    for (const call of toolStreams.get(key)?.values() ?? []) {
      clearTimeout(call.timer)
      call.timer = undefined
    }
  }
  function disposeToolStreams() {
    for (const key of [...toolStreams.keys()]) dropToolStream(key)
  }
  function toolDelta(key, chunk, stream) {
    if (!Number.isSafeInteger(chunk.index) || chunk.index < 0) return
    let calls = toolStreams.get(key)
    if (calls === undefined) toolStreams.set(key, calls = new Map())
    let call = calls.get(chunk.index)
    const first = call === undefined
    if (first) calls.set(chunk.index, call = { name: undefined, bytes: 0, sentAt: 0, timer: undefined })
    const named = typeof chunk.name === 'string' && chunk.name !== '' && chunk.name !== call.name
    if (named) call.name = chunk.name
    if (typeof chunk.argumentsDelta === 'string') call.bytes += Buffer.byteLength(chunk.argumentsDelta, 'utf8')
    const flush = () => {
      clearTimeout(call.timer)
      call.timer = undefined
      call.sentAt = performance.now()
      stream('tool', { index: chunk.index, ...call.name === undefined ? {} : { name: call.name }, bytes: call.bytes })
    }
    const since = performance.now() - call.sentAt
    if (first || named || since >= TOOL_STREAM_MS) {
      flush()
    } else if (call.timer === undefined) {
      call.timer = setTimeout(flush, TOOL_STREAM_MS - since)
      call.timer.unref?.()
    }
  }
  // Harness persists no session-open timestamp, so remember this process's
  // actual opens/resumes (session/created fires when a cold session becomes
  // live). The listing uses the later of creation and this time; across
  // restarts creation is the only timestamp left. Only the newest
  // OPENED_SESSION_LIMIT opens are retained, so older opens can also be
  // evicted within a long-running process.
  const openedSessions = new Map()
  ctx.on('session/created', session => {
    const id = String(session.id)
    openedSessions.delete(id)
    openedSessions.set(id, Date.now())
    if (openedSessions.size > OPENED_SESSION_LIMIT) {
      openedSessions.delete(openedSessions.keys().next().value)
    }
  })
  const readLifetime = new AbortController()
  socket.once('close', () => {
    disposeWork()
    disposeToolStreams()
    readLifetime.abort()
  })
  const readSignal = timeout => AbortSignal.any([readLifetime.signal, AbortSignal.timeout(timeout)])
  let buffer = ''
  const phaseRequests = PHASE_FD === undefined ? undefined : new Map()
  const send = frame => {
    if (socket.destroyed) return
    const meta = frame.id === undefined ? undefined : phaseRequests?.get(frame.id)
    const started = meta === undefined ? 0 : performance.now()
    const line = JSON.stringify({ jsonrpc: '2.0', ...frame }) + '\n'
    if (meta !== undefined) {
      phase('plugin_reply', `id=${frame.id} bytes=${line.length} handler_us=${meta.handlerUs ?? 0} serialize_us=${Math.round((performance.now() - started) * 1000)}`)
      phaseRequests.delete(frame.id)
    }
    socket.write(line)
  }
  let sentCommands // undefined until bridge/ready
  function sendCommands() {
    if (sentCommands === undefined) return
    const commands = pluginCommands()
    const listed = JSON.stringify(commands)
    if (listed === sentCommands) return
    sentCommands = listed
    send({ method: 'commands/changed', params: { commands } })
  }
  // Every registration reports a change, so a loading profile reports many.
  let listing
  ctx.on('commands/change', () => {
    listing ??= setImmediate(() => {
      listing = undefined
      sendCommands()
    })
  })
  socket.on('connect', () => {
    phase('plugin_ready', '-')
    const commands = pluginCommands()
    sentCommands = JSON.stringify(commands)
    send({ method: 'bridge/ready', params: { version: 6, commands } })
  })
  socket.on('error', error => ctx.logger?.warn?.(`dshrs bridge: ${error.message}`))
  socket.on('data', chunk => {
    buffer += chunk
    for (let index = buffer.indexOf('\n'); index >= 0; index = buffer.indexOf('\n')) {
      const line = buffer.slice(0, index)
      buffer = buffer.slice(index + 1)
      if (line.trim() !== '') handle(line)
    }
  })
  ctx.effect(() => () => {
    disposeWork()
    disposeToolStreams()
    socket.destroy()
  }, 'dshrs-bridge.socket')
  // What each running subagent has written of its current step. The log has it
  // only once the step commits, and a conversation may open before that.
  const unfinishedSteps = new Map()
  function noteUnfinished(sessionId, frame) {
    if (frame.type === 'start') {
      unfinishedSteps.set(sessionId, { reasoning: '', text: '', cut: new Set() })
      return
    }
    if (frame.type === 'end') {
      unfinishedSteps.delete(sessionId)
      return
    }
    const step = unfinishedSteps.get(sessionId)
    const field = { 'text-delta': 'text', 'reasoning-delta': 'reasoning' }[frame.chunk?.type]
    if (step === undefined || field === undefined || typeof frame.chunk.text !== 'string') return
    step[field] += frame.chunk.text
    if (step[field].length > WORK_ATTEMPT_CHARS) {
      step[field] = step[field].slice(-WORK_ATTEMPT_CHARS / 2)
      step.cut.add(field)
    }
  }
  ctx.on('agent/disposed', payload => unfinishedSteps.delete(String((payload?.agent ?? payload)?.session?.id)))
  ctx.on('agent/assistant-stream', ({ agent, frame }) => {
    const sessionId = String(agent.session.id)
    const { attemptId } = frame
    const stream = (kind, facts) => {
      if (workTracker?.conversationStream(sessionId, { attemptId, kind, ...facts })) return
      send({ method: 'session/stream', params: { sessionId, attemptId, kind, ...facts } })
    }
    if (agent.session.header?.origin === 'subagent') noteUnfinished(sessionId, frame)
    const key = `${sessionId}\n${attemptId}`
    if (frame.type === 'start') {
      // A new attempt supersedes every earlier one of this session.
      for (const other of [...toolStreams.keys()]) {
        if (other.startsWith(`${sessionId}\n`)) dropToolStream(other)
      }
      // Session.seq is the next durable append offset, sampled before any
      // chunk or settlement of this attempt. Equality with a later terminal
      // event therefore means the attempt is already over.
      stream('start', { startOffset: agent.session.seq })
    } else if (frame.type === 'end') {
      dropToolStream(key)
      stream('end', { outcome: frame.outcome })
    } else if (frame.chunk?.type === 'tool-call-delta') {
      toolDelta(key, frame.chunk, stream)
    } else if (frame.chunk?.type === 'text-delta' && frame.chunk.text) {
      cancelToolTrailing(key)
      stream('text', { text: frame.chunk.text })
    } else if (frame.chunk?.type === 'reasoning-delta' && frame.chunk.text) {
      cancelToolTrailing(key)
      stream('reasoning', { text: frame.chunk.text })
    }
  })

  async function sendSubagentModel(sessionId, childId, route) {
    let name
    try {
      name = (await seam('llm').resolveModelInfo(route.provider, route.model, readSignal(3000))).name
    } catch {
      // The model still ran; its id names it.
    }
    send({ method: 'subagent/model', params: { sessionId, childId, model: workText(name, route.model, 200) } })
  }
  ctx.on('subagent/start', info => {
    const route = routeOf(ctx.get('agents')?.get?.(info.id))
    if (route !== undefined) void sendSubagentModel(String(info.parentSessionId), String(info.id), route)
  })

  /** Names the models of children in replayed history, newest first. */
  async function replaySubagentModels(sessionId, events) {
    const children = events.filter(event => event.type === 'subagent/catalog' && event.data?.mode !== 'external')
      .map(event => String(event.data?.childId ?? '')).filter(id => id !== '')
    for (const childId of [...new Set(children.reverse())].slice(0, MAX_REPLAYED_CHILDREN)) {
      if (readLifetime.signal.aborted) return
      try {
        let route = routeOf(ctx.get('agents')?.get?.(childId))
        if (route === undefined) {
          const { events: stored } = await seam('sessionQuery').readSession(childId)
          route = routeOf({ options: stored.findLast(event => event.type === 'request/header')?.data.header.config })
        }
        if (route !== undefined) await sendSubagentModel(sessionId, childId, route)
      } catch {
        // A deleted or unreadable child stays unnamed.
      }
    }
  }

  // Open standalone compactions by session id. Harness runs a manual
  // compaction as the Agent's idle maintenance task between its durable
  // `compaction/start` (turn: null) and its one `compaction/end`; an attempt
  // inside a turn names that turn and is stopped by `session/interrupt`.
  const openCompactions = new Map()
  ctx.on('session/event', (session, event) => {
    const id = String(session.id)
    if (event.type === 'assistant/message' || event.type === 'assistant/attempt') unfinishedSteps.delete(id)
    if (event.type === 'compaction/start' && event.data?.turn === null) {
      openCompactions.set(id, { compactionId: event.data.compactionId, session: permissionIdentity(session) })
    } else if (event.type === 'compaction/end' && openCompactions.get(id)?.compactionId === event.data?.compactionId) {
      openCompactions.delete(id)
    }
  })

  function handle(line) {
    let request
    try {
      request = JSON.parse(line)
    } catch {
      return
    }
    const { id, method, params = {} } = request
    const meta = phaseRequests !== undefined && id !== undefined
      ? { start: performance.now(), handlerUs: 0 }
      : undefined
    if (meta !== undefined) phaseRequests.set(id, meta)
    const finish = () => {
      if (meta !== undefined) meta.handlerUs = Math.round((performance.now() - meta.start) * 1000)
    }
    Promise.resolve()
      .then(() => dispatch(method, params, id))
      .then(result => { finish(); send({ id, result }) })
      // Also a result too large to serialize: unhandled, it would end Harness.
      .catch(
        error => { finish(); send({ id, error: {
          code: -32000,
          message: error?.code === 'SESSION_QUERY_SEARCH_DISABLED'
            ? 'Harness full-text session search is disabled in this profile'
            : workText(error?.message ?? error, 'bridge request failed'),
          ...typeof error?.code === 'string' && error.code.startsWith('SESSION_QUERY_')
            ? { data: { serviceCode: error.code } }
            : ['providers/sign-in', 'providers/answer', 'providers/cancel'].includes(method)
                && Number.isSafeInteger(params?.attempt) && params.attempt > 0
              ? { data: { attempt: params.attempt } }
              : {},
        } }) },
      )
  }

  // Says whether this booted Harness may wait for a window (docs/adr/0020),
  // and reads the start model's listing so `initialize` need not.
  async function prepareSpare({ provider, model }) {
    const loader = seam('loader')
    await loader.await()
    // Harness keeps reminders in memory and rewrites the whole file, so an idle
    // process with a due one would hold it, and could drop newer reminders.
    const tasks = await ctx.get('schedule')?.catalog() ?? []
    if (tasks.some(task => task.status === 'active')) return { refused: 'reminders are scheduled' }
    // Installed packages are versioned; a plugin file may be edited any time.
    const local = [...loader.entries()].find(({ options }) =>
      /^(\.|\/|file:)/.test(options.name) && !['dshrs-bridge', 'dshrs-catalog'].includes(options.id))
    if (local !== undefined) return { refused: 'the profile loads a plugin from a local file' }
    let timer
    await Promise.race([
      seam('llm').resolveModelInfo(provider, model).catch(() => {}),
      new Promise(resolve => { timer = setTimeout(resolve, 10_000) }),
    ])
    clearTimeout(timer)
    return { accepted: true }
  }

  // Only Agents live in this runtime are reachable; the SDK created them.
  function agentFor(sessionId, allowUnmaterialized = false) {
    const validId = typeof sessionId === 'string' && sessionId !== ''
    const agent = validId ? ctx.agents.get(sessionId) : undefined
    if (agent === undefined && !(validId && allowUnmaterialized === true)) {
      throw new Error(`no live session ${JSON.stringify(sessionId)} in this runtime`)
    }
    return agent
  }

  // The SDK profile mounts no session controller, so this mirrors its queue
  // `remove` action: Inbox.remove (never clear(), which also drops steers and
  // injected context), then retire upload receipts a Remote prompt bound.
  function clearQueue(agent) {
    if (agent === undefined) return { cleared: 0, missing: 0 }
    const isUser = message => message?.source?.kind === 'user'
    const ids = agent.inbox.nextTurn.filter(isUser).map(message => message.id)
    let cleared = 0
    let missing = 0
    for (const id of ids) {
      // Revalidate against the live Inbox: listeners of an earlier removal
      // run synchronously and could already have claimed or moved it.
      const message = agent.inbox.nextTurn.find(pending => pending.id === id)
      const rpcId = message?.source?.rpcId
      const uploads = ctx.get('fileUploads')
      if (isUser(message) && typeof rpcId === 'string' && typeof uploads?.retirePrompt !== 'function') {
        // Removing it would orphan its upload receipts: keep it and later entries.
        return { cleared, missing, error: 'upload cleanup is unavailable in this Harness profile' }
      }
      try {
        if (!isUser(message) || !agent.inbox.remove(id)) {
          missing += 1
          continue
        }
      } catch (error) {
        return { cleared, missing, error: workText(error?.message ?? error, 'queue removal failed') }
      }
      cleared += 1
      try {
        if (typeof rpcId === 'string') uploads.retirePrompt(agent, rpcId)
      } catch (error) {
        // The removal is durable and counted; only its upload cleanup failed.
        return { cleared, missing, error: workText(error?.message ?? error, 'upload cleanup failed'), cleanup: true }
      }
    }
    return { cleared, missing }
  }

  // The same Inbox removal, for prompts the user wants back in the composer.
  function recallQueue(agent, steerIds) {
    const texts = []
    let steers = 0
    let kept = 0
    const mine = message => message?.source?.kind === 'user' && message.source.rpcId === undefined
    const plain = message => Array.isArray(message.content) && message.content.length > 0
      && message.content.every(block => block?.type === 'text' && typeof block.text === 'string')
    try {
      for (const { id } of [...agent.inbox.nextTurn]) {
        // Revalidate: an earlier removal's listeners may have claimed it.
        const message = agent.inbox.nextTurn.find(pending => pending.id === id)
        if (message?.source?.kind !== 'user') continue
        if (!mine(message) || !plain(message)) {
          kept += 1
          continue
        }
        const text = message.content.map(block => block.text).join('\n')
        if (agent.inbox.remove(id)) texts.push(text)
      }
      const wanted = new Set(Array.isArray(steerIds) ? steerIds : [])
      for (const { id } of [...agent.inbox.nextStep]) {
        const message = agent.inbox.nextStep.find(pending => pending.id === id)
        if (wanted.has(id) && mine(message) && agent.inbox.remove(id)) steers += 1
      }
    } catch (error) {
      return { texts, steers, kept, error: workText(error?.message ?? error, 'queue removal failed') }
    }
    return { texts, steers, kept }
  }

  function seam(name) {
    const service = ctx.get(name)
    if (service === undefined) throw new Error(`this Harness profile mounts no ${name} service`)
    return service
  }

  // Only what is not scoped to one Agent; Harness's own commands have their
  // own way in, with the checks they need.
  function pluginCommands() {
    try {
      return (ctx.get('commands')?.list(undefined) ?? [])
        .filter(({ name }) => !HARNESS_COMMANDS.has(name))
        .map(({ name, description, input }) => ({ name, description, ...input === undefined ? {} : { hint: input.hint } }))
    } catch (error) {
      ctx.logger?.warn?.(`dshrs bridge: commands not listed: ${error?.message ?? error}`)
      return []
    }
  }

  const commandRuns = new Map()

  async function runCommand({ sessionId, line }) {
    const agent = agentFor(sessionId)
    const name = /^\/([a-z][a-z0-9_-]*)(?=$|[\t\n\r ])/.exec(requireString('line', line))?.[1] // Harness's own grammar
    if (!pluginCommands().some(command => command.name === name)) {
      throw new Error(`no Harness plugin offers /${name ?? ''} any more`)
    }
    // The list shows what every agent has; this one may have its own by that name.
    const service = seam('commands')
    if (service.find(agent, name) !== service.find(undefined, name)) {
      throw new Error(`/${name} is a different command in this session`)
    }
    if (commandRuns.has(sessionId)) throw new Error('another command is still running in this session')
    const controller = new AbortController()
    commandRuns.set(sessionId, controller)
    try {
      const signal = AbortSignal.any([controller.signal, readLifetime.signal])
      const ran = await service.execute(agent, line, [], signal)
      if (ran === undefined) throw new Error('Harness did not run it')
      const { kind, text } = ran.result
      return { kind, text: text ?? '' }
    } catch (error) {
      // Harness logged the command and this outcome.
      return { kind: 'error', text: controller.signal.aborted ? 'Stopped' : workText(error?.message ?? error, 'the command failed') }
    } finally {
      commandRuns.delete(sessionId)
    }
  }

  const shellRuns = new Map()

  async function runShell({ sessionId, run, command }) {
    const agent = agentFor(sessionId)
    requireString('command', command)
    requireInteger('run', run, 1)
    if (shellRuns.has(run)) throw new Error('this command is already running')
    const controller = new AbortController()
    const signal = AbortSignal.any([controller.signal, readLifetime.signal])
    shellRuns.set(run, controller)
    let timer
    try {
      const shell = ctx.get('agentPresets')?.serviceFor(agent, 'shell') ?? seam('shell')
      const workdir = await seam('workingDirectory').ensure(agent, signal)
      const started = performance.now()
      const running = await shell.execute(shell.resolve({
        // One stream keeps the order the command wrote its output in.
        command: `exec 2>&1\n${command}`,
        workdir,
        onExpiry: 'none',
        signal,
        dshEnv: ctx.get('shellEnv')?.collect({ agent, signal }),
        sandboxPolicy: { mode: 'danger-full-access', workspaceRoot: workdir, sessionId: agent.session.id },
      }))
      let offset = 0
      let tail = ''
      timer = setInterval(() => {
        const read = running.observed.stdout.readFrom(offset)
        offset = read.nextOffset
        if (read.text === '') return
        tail = newestWithinBytes(tail + read.text, SHELL_OUTPUT_BYTES).text
        send({ method: 'session/shell-output', params: { sessionId, run, text: tail } })
      }, SHELL_OUTPUT_MS)
      const { stdout, exitCode, signal: killed, aborted } = await running.result()
      const result = {
        output: stdout.text, exitCode, signal: killed, stopped: aborted, truncated: stdout.truncated,
        durationMs: Math.round(performance.now() - started),
        ...stdout.spillPath === undefined ? {} : { spillPath: stdout.spillPath },
      }
      if (!readLifetime.signal.aborted) {
        const idle = agent.status !== 'running'
        const recorded = recordShell(agent, shellMessage(run, command, result))
        if (idle && !await recorded) result.unrecorded = true
      }
      return result
    } catch (error) {
      if (controller.signal.aborted) return { output: '', exitCode: null, signal: null, stopped: true, truncated: false }
      throw error
    } finally {
      clearInterval(timer)
      shellRuns.delete(run)
    }
  }

  // Input that reaches a running turn makes Harness take another model step,
  // so the result waits for the end of a turn something else started.
  async function recordShell(agent, message) {
    try {
      while (agent.status === 'running') await agent.whenIdle()
      agent.inject(message)
      // Harness saves an idle session only when asked to.
      if (!await seam('sessions').flush(agent.session)) throw new Error('the session was not saved')
      return true
    } catch (error) {
      ctx.logger?.warn?.(`dshrs bridge: shell result not recorded: ${error?.message ?? error}`)
      return false
    }
  }

  // One read fence per live Agent, not a copy of Harness policy. Recompose can
  // replace the preset service and native definition while a picker is open.
  const permissionReads = new WeakMap()
  // Cordis creates a fresh tracing proxy per lookup. Keep the underlying
  // provider/Agent identity for the fence, but call through its scoped proxy.
  const permissionIdentity = value => value?.[Symbol.for('cordis.original')] ?? value
  function nativePermission(agent, commands) {
    const definition = commands?.find(agent, 'permission')
    return definition?.definitionId === '@deepseek-ai/dsh-permission-presets' ? definition : undefined
  }

  function watchedWork(params) {
    if (workTracker === undefined || workTracker.disposed) {
      throw new Error('no session is being watched by /work')
    }
    if (params.sessionId !== workTracker.sessionId) {
      throw new Error(`session ${JSON.stringify(params.sessionId)} is not the watched session`)
    }
    return workTracker
  }

  function workWatch(params) {
    const sessionId = requireString('sessionId', params.sessionId)
    if (typeof params.active !== 'boolean') throw new Error('active must be a boolean')
    let tracker = workTrackers.get(sessionId)
    if (tracker !== undefined && (tracker.disposed || workTrackerStale(tracker))) {
      // A dead carrier cannot contribute live rows. Recreate an empty tracker
      // and let the activation-time discovery walk repopulate labels.
      dropWorkTracker(tracker)
      tracker = undefined
    }
    if (tracker === undefined) {
      tracker = new WorkTracker({
        ctx,
        sessionId,
        sendFrame: frame => send(frame),
        unfinished: childId => unfinishedSteps.get(childId),
      })
      workTrackers.set(sessionId, tracker)
    } else {
      // Re-activation is the LRU touch: move the tracker to the newest slot.
      workTrackers.delete(sessionId)
      workTrackers.set(sessionId, tracker)
    }
    if (workTracker !== tracker) {
      const previous = workTracker
      workTracker = tracker
      if (previous !== undefined && !previous.disposed) {
        // Keep folding the outgoing session, but make it non-current before
        // activating the new one so no stale notification can leave.
        previous.setCurrent(false)
        previous.setActive(false)
      }
      tracker.setCurrent(true)
      trimInactiveWork()
    }
    return tracker.setActive(params.active)
  }

  async function selectSessionModel({ sessionId, provider, model, reasoningEffort }) {
    const agent = agentFor(sessionId)
    const llm = seam('llm')
    const selection = { provider, model, ...reasoningEffort === undefined ? {} : { reasoningEffort } }
    const route = `${provider}/${model}`
    const signal = readSignal(6000)
    // Match Harness's validated session-control path, without saving a new
    // profile default. Resolution alone can accept unlisted adapter fallbacks.
    const validate = async () => {
      if (!llm.listProviders().some(item => item.id === provider)) {
        throw new Error(`Provider ${provider} is unavailable`)
      }
      const models = await llm.listModels(provider)
      signal.throwIfAborted()
      if (!models.some(item => item.id === model)) {
        throw new Error(`Model ${route} is unavailable`)
      }
      await llm.resolveCallConfig(selection, signal)
    }
    let onAbort
    const deadline = new Promise((_, reject) => {
      onAbort = () => reject(new Error(`Model validation for ${route} timed out or was cancelled`))
      if (signal.aborted) onAbort()
      else signal.addEventListener('abort', onAbort, { once: true })
    })
    try {
      await Promise.race([validate(), deadline])
      signal.throwIfAborted()
      if (agentFor(sessionId) !== agent) throw new Error('The session changed while validating its model')
      agent.model.select(selection)
      return { current: agent.model.current() }
    } finally {
      signal.removeEventListener('abort', onAbort)
    }
  }

  // The selection Harness has recorded for one session, without resuming or
  // materializing it: a live Agent reports its current choice; a persisted
  // session reads Harness's own modelSelection projection from the stored log.
  function routeSelection(value) {
    if (value === null || value === undefined) return null
    const selection = {
      provider: requireString('provider', value.provider),
      model: requireString('model', value.model),
    }
    if (value.reasoningEffort !== undefined) {
      selection.reasoningEffort = requireString('reasoningEffort', value.reasoningEffort)
    }
    return selection
  }

  async function readSessionRoute(params) {
    const sessionId = requireString('sessionId', params.sessionId)
    const agent = ctx.agents.get(sessionId)
    if (agent !== undefined) return { current: routeSelection(agent.model.current()) }
    const query = seam('sessionQuery')
    if (typeof query?.observeSession !== 'function') {
      throw new Error('this Harness profile cannot read a persisted session route')
    }
    const observation = await query.observeSession(sessionId, {
      projectionMode: 'all', signal: readSignal(6000),
    })
    try {
      const values = observation.projections?.values
      if (values?.modelSelection === undefined) {
        throw new Error('this Harness profile exposes no model selection projection')
      }
      return { current: routeSelection(values.modelSelection?.next) }
    } finally {
      observation[Symbol.dispose]?.()
    }
  }

  // A query observation is an immutable read cut, not a resume. Don't let a
  // live-session read fall through to a persisted substitute or outlive its Agent.
  async function readAttached(query, agent, read) {
    const sessionId = agent.session.id
    const observation = await query.observeSession(sessionId, {
      projectionMode: 'none', signal: readSignal(6000),
    })
    try {
      if (observation.source !== 'live' || ctx.agents.get(sessionId) !== agent) {
        throw new Error(`session ${JSON.stringify(sessionId)} is no longer attached to this runtime`)
      }
      return read(observation)
    } finally {
      observation[Symbol.dispose]()
    }
  }

  async function readTurns(params) {
    const agent = agentFor(params.sessionId, params.allowUnmaterialized)
    const limit = pageLimit(params.limit, 200, MAX_TURNS)
    const before = params.beforeTurn === undefined
      ? Infinity : requireInteger('beforeTurn', params.beforeTurn, 1)
    const registry = seam('sessionProjections')
    // A known fresh ID has no Session yet, so it has no turns. Harness 0.3
    // offers no registration probe without a Session, so whether the profile
    // registers the optional outline is only checked once the session exists.
    if (agent === undefined) return { asOfSeq: -1, turns: [], hasMore: false }
    const { asOfSeq, values } = registry.getProjections(agent.session, ['turnOutline'])
    const outline = values.turnOutline
    if (outline === undefined) throw new Error('this Harness profile registers no turnOutline projection')
    let end = outline.length
    while (end > 0 && outline[end - 1].turn >= before) end -= 1
    const start = Math.max(0, end - limit)
    const page = outline.slice(start, end)
    const workspace = ctx.get('workspaceChanges')
    const query = ctx.get('sessionQuery')
    const announcements = page.length > 0 && workspace !== undefined && typeof query?.observeSession === 'function'
      ? await readAttached(query, agent, observation => {
          const wanted = new Set(page.map(entry => entry.turn))
          const found = new Map()
          const events = observation.events
          // Correlate only authoritative announcements at this projection cut.
          // A newer announcement may supersede one made during the turn.
          for (let i = Math.min(asOfSeq, observation.cursor); i >= page[0].seq && wanted.size > 0; i -= 1) {
            const event = events[i]
            const turn = event.type === 'workspace/changes' ? event.data.turn : undefined
            if (wanted.delete(turn)) found.set(turn, event.seq)
          }
          return found
        })
      : new Map()
    return {
      asOfSeq,
      turns: page.map(({ turn, seq, prompt, response }) => {
        const changesSeq = announcements.get(turn) ?? null
        const summary = changesSeq === null ? undefined : workspace.summary(agent.session.id, changesSeq)
        return {
          turn, seq, prompt, response, changesSeq,
          changes: summary === undefined ? null : { total: summary.total, added: summary.added, deleted: summary.deleted },
        }
      }),
      hasMore: start > 0,
    }
  }

  // Settings schemas are {uid, refs} graphs: objects name fields in `dict`,
  // records and arrays keep their value node in `inner`, unions list alternatives.
  function schemaNode(schema, path) {
    const refs = schema?.refs ?? {}
    let node = refs[schema?.uid]
    for (const segment of path) node = descend(node, segment, refs)
    return { node, refs }
  }
  function descend(node, segment, refs) {
    if (node === undefined) return undefined
    if (node.type === 'object' && node.dict?.[segment] !== undefined) return refs[node.dict[segment]]
    if (node.type === 'dict') return refs[node.inner]
    if (node.type === 'array' && /^(0|[1-9][0-9]*)$/u.test(segment)) return refs[node.inner]
    if (node.type === 'union') {
      for (const id of node.list ?? []) {
        const found = descend(refs[id], segment, refs)
        if (found !== undefined) return found
      }
    }
    return undefined
  }
  function namesCredential(node, refs) {
    if (node === undefined) return false
    if (node.meta?.role === 'credential-ref') return true
    return node.type === 'union' && (node.list ?? []).some(id => namesCredential(refs[id], refs))
  }
  function credentialField({ node, refs }) {
    if (node?.type === 'union') {
      for (const id of node.list ?? []) {
        const field = credentialField({ node: refs[id], refs })
        if (field !== undefined) return field
      }
    }
    if (node?.type !== 'object') return undefined
    return Object.keys(node.dict ?? {}).find(key => namesCredential(refs[node.dict[key]], refs))
  }
  function valueAt(value, path) {
    let current = value
    for (const segment of path) {
      if (current === null || typeof current !== 'object') return undefined
      current = current[segment]
    }
    return current
  }
  // Character for character the rule dshline and the web Models page share, so
  // every surface reads the same reference for a route that records none.
  function derivedRef(provider) {
    const candidate = `${provider.toUpperCase().replace(/[^A-Z0-9]+/gu, '_')}_API_KEY`
    return /^[A-Za-z_][A-Za-z0-9_]*$/u.test(candidate) ? candidate : undefined
  }

  async function providerRows() {
    const llm = ctx.get('llm')
    const settings = ctx.get('settings')
    const credentials = ctx.get('credentials')
    const authorization = ctx.get('authorization')
    const registered = new Set(llm.listProviders().map(provider => provider.id))
    const descriptors = new Map((settings?.describe({ redactSecrets: true }) ?? []).map(d => [d.ns, d]))
    const flows = new Map((authorization?.list() ?? []).map(flow => [flow.key, flow]))
    const rows = []
    for (const entry of llm.listConfigurableProviders()) {
      const descriptor = descriptors.get(entry.settingsNs)
      const profile = valueAt(descriptor?.value, entry.settingsPath)
      const field = credentialField(schemaNode(descriptor?.schema, entry.settingsPath))
      const ref = field === undefined ? undefined : valueAt(profile, [field])
      let key
      if (typeof ref === 'string' && ref !== '' && credentials !== undefined) {
        try {
          const info = await credentials.describe(ref)
          key = { configured: info.configured, masked: info.masked, source: info.source }
        } catch {
          key = undefined
        }
      }
      const flow = flows.get(`llm-pi-ai/${entry.provider}`)
      let signedIn
      if (flow !== undefined && credentials !== undefined) {
        try {
          signedIn = (await credentials.describeRecord(flow.key))?.configured
        } catch {
          signedIn = undefined
        }
      }
      rows.push({
        provider: entry.provider,
        displayName: entry.displayName,
        state: registered.has(entry.provider) ? 'active' : profile !== undefined ? 'configured' : 'dormant',
        settingsNs: entry.settingsNs,
        settingsPath: entry.settingsPath,
        inherited: entry.settingsPath.length > 0 && valueAt(descriptor?.base, entry.settingsPath) !== undefined,
        revision: descriptor?.revision,
        credentialField: field,
        credentialRef: typeof ref === 'string' && ref !== '' ? ref : undefined,
        key,
        envAuth: entry.nativeAuth?.env ?? [],
        signIn: flow === undefined ? undefined : { key: flow.key, label: flow.label, methods: flow.methods, signedIn },
        defaultBaseURL: entry.defaultBaseURL,
        custom: entry.declared === true,
        error: entry.error,
      })
    }
    // Whoever else reads the key that this route reads, or would be given.
    for (const row of rows) {
      const ref = row.credentialRef ?? derivedRef(row.provider)
      row.sharedWith = sharersOf(rows, ref, row.provider)
    }
    return { rows }
  }

  /**
   * The other providers that read `ref`: by naming it, or, when their profile
   * names none, because pi-ai looks its own names up in Harness's key store.
   */
  function sharersOf(rows, ref, provider) {
    if (ref === undefined) return []
    return rows.filter(row => row.provider !== provider && (row.credentialRef === undefined
      ? row.state !== 'dormant' && row.envAuth.includes(ref)
      : row.credentialRef === ref)).map(row => row.provider).sort()
  }

  /** A shared key changes only for the providers the person was shown. */
  function requireSharers(row, shown) {
    if (JSON.stringify(shown ?? []) === JSON.stringify(row.sharedWith)) return
    throw new Error(row.sharedWith.length === 0
      ? `${row.provider} no longer shares its key; reload`
      : `${row.sharedWith.join(', ')} also use this key; reload to see who is affected`)
  }

  async function rowFor(provider) {
    const row = (await providerRows()).rows.find(candidate => candidate.provider === provider)
    if (row === undefined) throw new Error(`unknown provider ${JSON.stringify(provider)}`)
    return row
  }

  // -------------------------------------------------------------------------
  // Custom (hand-declared) providers. Harness owns every fact: the adapter's
  // own schema names the protocols, levels and modalities; settings writes are
  // path-level, revision-checked and validated by the adapter; secrets go only
  // through ctx.credentials; discovery is ctx.llm.discoverModels. The bridge
  // projects only what the editor shows, never secret or header values, and
  // composes narrow path ops against the authoritative composed configuration
  // inside Harness, so untouched, inherited and unknown fields are never
  // re-serialized from a frontend projection.
  // -------------------------------------------------------------------------
  const CUSTOM_ID = /^[a-z][a-z0-9]*(?:-[a-z0-9]+)*$/u
  const CUSTOM_FIELDS = ['displayName', 'baseURL', 'api']
  const MODEL_FIELDS = ['id', 'name', 'contextWindow', 'maxTokens', 'input', 'reasoningEfforts']
  const MAX_CUSTOM_MODELS = 5000
  const MAX_EDIT_TEXT = 4096
  const MAX_CANDIDATES = 2000
  const DISCOVERY_TIMEOUT_MS = 20_000
  const discoveries = new Map()
  const PROBE = '\u0000probe'

  function unionValues(schema, path) {
    const { node, refs } = schemaNode(schema, path)
    const target = node?.type === 'array' ? refs[node.inner] : node
    if (target?.type !== 'union') return []
    return (target.list ?? []).map(id => refs[id]).filter(entry => entry?.type === 'const' && typeof entry.value === 'string')
      .map(entry => entry.value)
  }
  function reasoningLevels(schema) {
    // reasoningEfforts: false | dict<level, wire|null>; the dict's key union is the level list.
    const { node, refs } = schemaNode(schema, ['providers', PROBE, 'models', '0', 'reasoningEfforts'])
    for (const id of node?.type === 'union' ? node.list ?? [] : []) {
      const alternative = refs[id]
      if (alternative?.type !== 'dict') continue
      const keys = refs[alternative.sKey]
      if (keys?.type === 'union') {
        return (keys.list ?? []).map(key => refs[key]).filter(entry => typeof entry?.value === 'string').map(entry => entry.value)
      }
    }
    return []
  }
  /** The settings namespace whose schema accepts hand-declared routes, read from the schema itself. */
  function customNamespace() {
    const settings = ctx.get('settings')
    if (settings === undefined) return { reason: 'this Harness profile mounts no settings service' }
    if (ctx.get('credentials') === undefined) return { reason: 'this Harness profile mounts no credentials service' }
    const descriptor = (settings.describe({ redactSecrets: true }) ?? []).find(candidate =>
      unionValues(candidate.schema, ['providers', PROBE, 'api']).length > 0
      && schemaNode(candidate.schema, ['providers', PROBE, 'baseURL']).node !== undefined
      && schemaNode(candidate.schema, ['providers', PROBE, 'models']).node?.type === 'array')
    if (descriptor === undefined) return { reason: 'no mounted adapter accepts hand-declared providers' }
    return { descriptor }
  }
  function textFits(value) {
    return value === undefined || typeof value !== 'string' || value.length <= MAX_EDIT_TEXT
  }
  function origin(descriptor, provider, path) {
    if (valueAt(descriptor.user, ['providers', provider, ...path]) !== undefined) return 'profile'
    if (valueAt(descriptor.base, ['providers', provider, ...path]) !== undefined) return 'inherited'
    return 'default'
  }
  /**
   * A reference's state. A failed inspection is `unknown`, never "missing":
   * security decisions treat unknown as possibly configured.
   */
  async function keyState(ref) {
    if (ref === undefined) return undefined
    try {
      const info = await seam('credentials').describe(ref)
      return { state: info.configured ? 'configured' : 'missing', masked: info.masked, source: info.source }
    } catch {
      return { state: 'unknown' }
    }
  }
  function maybeSet(info) {
    return info !== undefined && info.state !== 'missing'
  }
  function isCustom(provider) {
    return seam('llm').listConfigurableProviders().some(entry => entry.provider === provider && entry.declared === true)
  }
  function isEmptyDefault(value) {
    return value !== null && typeof value === 'object' && Object.keys(value).length === 0
  }
  function endpointOf(url) {
    return typeof url === 'string' ? url.replace(/\/+$/u, '') : undefined
  }

  /** Editor projection of one route: effective values with origins, header names only. */
  async function customSnapshot(descriptor, provider) {
    const profile = valueAt(descriptor.value, ['providers', provider])
    if (profile === undefined || !isCustom(provider)) return undefined
    const models = Array.isArray(profile.models) ? profile.models : []
    if (models.length > MAX_CUSTOM_MODELS) {
      throw new Error(`${provider} declares ${models.length} models; edit it in its settings file`)
    }
    const editable = [profile.displayName, profile.baseURL, profile.api,
      ...models.flatMap(model => [model?.id, model?.name])]
    if (!editable.every(textFits)) throw new Error(`${provider} has a value too long to edit safely here`)
    const ref = typeof profile.apiKeyEnv === 'string' && profile.apiKeyEnv !== '' ? profile.apiKeyEnv : undefined
    const userModels = valueAt(descriptor.user, ['providers', provider, 'models'])
    const raw = Array.isArray(userModels) && userModels.length === models.length ? userModels : undefined
    return {
      provider,
      inherited: valueAt(descriptor.base, ['providers', provider]) !== undefined,
      displayName: profile.displayName,
      baseURL: profile.baseURL,
      api: profile.api,
      keyRef: ref,
      // Unsetting an inherited reference writes it back, so it cannot be dropped here.
      keyRefInherited: valueAt(descriptor.base, ['providers', provider, 'apiKeyEnv']) !== undefined,
      key: await keyState(ref).then(info => info === undefined ? undefined : {
        configured: info.state === 'configured',
        ...info.state === 'unknown' ? { unknown: true } : {},
        ...info.masked === undefined ? {} : { masked: info.masked },
        ...info.source === undefined ? {} : { source: info.source },
      }),
      // As `clear-key` will compare it.
      sharedWith: ref === undefined ? [] : (await rowFor(provider)).sharedWith,
      headers: Object.keys(profile.headers ?? {}).sort(),
      origins: Object.fromEntries([...CUSTOM_FIELDS, 'apiKeyEnv'].map(field => [field, origin(descriptor, provider, [field])])),
      models: models.map((model, index) => {
        // Show the raw layer where it exists: the effective value materializes
        // schema defaults (an absent `input` reads as []), which mean "inherit".
        const shown = raw?.[index] ?? model
        return {
          id: model.id,
          ...shown.name === undefined ? {} : { name: shown.name },
          ...shown.contextWindow === undefined ? {} : { contextWindow: shown.contextWindow },
          ...shown.maxTokens === undefined ? {} : { maxTokens: shown.maxTokens },
          ...Array.isArray(shown.input) && shown.input.length > 0 ? { input: shown.input } : {},
          ...shown.reasoningEfforts === undefined ? {} : { reasoningEfforts: shown.reasoningEfforts },
          // Fields this editor does not show but preserves; materialized empty defaults are not fields.
          extra: Object.keys(shown).filter(key => !MODEL_FIELDS.includes(key) && !isEmptyDefault(shown[key])).sort(),
        }
      }),
    }
  }

  async function describeCustom(params) {
    const { descriptor, reason } = customNamespace()
    if (descriptor === undefined) return { capable: false, reason }
    const result = {
      capable: true,
      revision: descriptor.revision,
      protocols: unionValues(descriptor.schema, ['providers', PROBE, 'api']),
      levels: reasoningLevels(descriptor.schema),
      modalities: unionValues(descriptor.schema, ['providers', PROBE, 'models', '0', 'input']),
      discovery: typeof seam('llm').discoverModels === 'function',
    }
    if (params.provider !== undefined) {
      const snapshot = await customSnapshot(descriptor, requireString('provider', params.provider))
      if (snapshot === undefined) throw new Error(`${params.provider} is not a custom provider in this profile`)
      result.route = snapshot
    }
    return result
  }

  /**
   * Everything one operation needs approved, as one bound object, or nothing.
   *
   * - A stored (or unknown) credential reaches an endpoint it was not bound
   *   to: the route moves, or the reference is newly attached to it. A typed
   *   key does not waive this for saves: settings are written before the key
   *   (upstream order), so the old value serves the new endpoint until the key
   *   is stored, or for good if storing it fails.
   * - Saved headers move with the route to a new endpoint.
   * - A typed key replaces a reference other routes share.
   * - Create adopts an already-set derived reference.
   * The bridge re-derives this on every call; see `confirmedFor` for what an
   * answer binds.
   */
  function approvalFor({ provider, baseURL, api, revision, previousURL, savedRef, ref, refInfo, headers,
    sharers = [], typed = false, reuse }) {
    const stays = previousURL !== undefined && endpointOf(previousURL) === endpointOf(baseURL)
    const exposeRef = ref !== undefined && maybeSet(refInfo) && !(savedRef === ref && stays)
    const movedHeaders = previousURL !== undefined && !stays ? headers : []
    const overwrite = typed && sharers.length > 0 ? ref : undefined
    if (!exposeRef && movedHeaders.length === 0 && overwrite === undefined && reuse === undefined) return undefined
    return {
      provider, baseURL, api, revision,
      ...previousURL === undefined ? {} : { previousURL },
      ...ref === undefined ? {} : { ref },
      exposeRef,
      ...exposeRef && typed ? { interim: true } : {},
      ...refInfo?.state === 'unknown' ? { unknown: true } : {},
      ...refInfo?.source === undefined ? {} : { source: refInfo.source },
      headers: movedHeaders,
      ...overwrite === undefined ? {} : { overwrite, sharedWith: sharers },
      ...reuse === undefined ? {} : { reuse },
    }
  }
  // Every field the editor shows is bound: the answer counts only for what was
  // displayed, re-derived at write time. It cannot prove the text was read, and
  // credential state outside settings revisions can still change afterwards.
  const BOUND = ['provider', 'baseURL', 'api', 'revision', 'previousURL', 'ref', 'exposeRef', 'interim',
    'unknown', 'source', 'overwrite', 'reuse']
  const BOUND_LISTS = ['headers', 'sharedWith']
  function confirmedFor(required, confirmed) {
    if (required === undefined) return true
    if (confirmed === null || typeof confirmed !== 'object') return false
    return BOUND.every(key => (confirmed[key] ?? undefined) === required[key])
      && BOUND_LISTS.every(key => JSON.stringify(confirmed[key] ?? []) === JSON.stringify(required[key] ?? []))
  }
  function scrubbed(error, secrets) {
    let message = String(error?.message ?? error)
    for (const secret of secrets) if (secret) message = message.split(secret).join('[redacted]')
    const failure = new Error(message)
    if (error?.code !== undefined) failure.code = error.code
    return failure
  }
  function cleanModelValue(field, value) {
    if (value === null) return null
    if (field === 'id' || field === 'name') return requireString(field, value)
    if (field === 'contextWindow' || field === 'maxTokens') return requireInteger(field, value, 1)
    if (field === 'input') {
      if (!Array.isArray(value) || value.some(item => typeof item !== 'string')) throw new Error('input must list modalities')
      return [...value]
    }
    if (value === false) return false
    if (value === null || typeof value !== 'object' || Array.isArray(value)) throw new Error('reasoningEfforts must be false or levels')
    return Object.fromEntries(Object.entries(value).map(([level, wire]) => [level, wire === null ? null : String(wire)]))
  }

  /** The configured models as written, with nothing redacted or defaulted; never sent to the frontend. */
  function writtenModels(ns, provider, current) {
    const descriptor = seam('settings').describe().find(candidate => candidate.ns === ns)
    return [descriptor?.user, descriptor?.base, descriptor?.value]
      .map(layer => valueAt(layer, ['providers', provider, 'models']))
      .find(models => Array.isArray(models) && models.length === current.length
        && models.every((model, index) => model?.id === current[index]?.id))
  }

  /**
   * Path ops for a model list edit, addressed by index in the composed
   * configuration. `written()` gives the same models as written there.
   */
  function modelOps(base, current, models, written) {
    const ops = []
    const indexOf = new Map(current.map((model, index) => [model?.id, index]))
    const kept = new Set()
    const ids = new Set()
    let next = current.length
    for (const entry of models) {
      const id = requireString('model id', entry?.id)
      if (ids.has(id)) throw new Error(`model ${id} is listed twice`)
      ids.add(id)
      const patch = entry.patch ?? {}
      for (const field of Object.keys(patch)) {
        if (!MODEL_FIELDS.includes(field) || field === 'id') throw new Error(`model field ${field} is not editable here`)
      }
      if (entry.from !== undefined) {
        const index = indexOf.get(entry.from)
        if (index === undefined) throw new Error(`model ${entry.from} is no longer configured; reload`)
        if (kept.has(index)) throw new Error(`model ${entry.from} is edited twice`)
        kept.add(index)
        const edits = Object.entries(patch).map(([field, value]) => [field, cleanModelValue(field, value)])
        if (id !== entry.from) edits.push(['id', id])
        if (edits.some(([, value]) => value === null)) {
          // Harness answers an unset with the inherited value at that index,
          // which may be another model's: write the whole model instead.
          const model = { ...written()?.[index] }
          if (model.id === undefined) throw new Error(`model ${entry.from} cannot be read as written; edit it in its settings file`)
          for (const [field, value] of edits) {
            if (value === null) delete model[field]
            else model[field] = value
          }
          ops.push({ op: 'set', path: [...base, String(index)], value: model })
        } else {
          for (const [field, value] of edits) ops.push({ op: 'set', path: [...base, String(index), field], value })
        }
      } else {
        const created = { id }
        for (const [field, value] of Object.entries(patch)) {
          const clean = cleanModelValue(field, value)
          if (clean !== null) created[field] = clean
        }
        ops.push({ op: 'set', path: [...base, String(next++)], value: created })
      }
    }
    // Remove from the end so earlier indexes, and the appended rows, stay put.
    for (let index = current.length - 1; index >= 0; index -= 1) {
      if (!kept.has(index)) ops.push({ op: 'unset', path: [...base, String(index)] })
    }
    return ops
  }

  async function saveCustom(params) {
    const { descriptor, reason } = customNamespace()
    if (descriptor === undefined) throw new Error(reason)
    const provider = requireString('provider', params.provider)
    const create = params.mode === 'create'
    const typed = params.key === undefined ? undefined : normalizedKey(params.key)
    const secrets = [typed]
    try {
      if (descriptor.revision !== params.revision) {
        return { outcome: 'conflict', revision: descriptor.revision }
      }
      const ns = descriptor.ns
      const fields = params.fields ?? {}
      for (const field of Object.keys(fields)) {
        if (!CUSTOM_FIELDS.includes(field)) throw new Error(`${field} is not editable here`)
        if (fields[field] !== null) requireString(field, fields[field])
      }
      const llm = seam('llm')
      let profile
      if (create) {
        if (!CUSTOM_ID.test(provider)) {
          throw new Error('provider IDs are lowercase letters and digits in hyphen-separated words, starting with a letter')
        }
        const taken = valueAt(descriptor.value, ['providers', provider]) !== undefined
          || valueAt(descriptor.base, ['providers', provider]) !== undefined
          || llm.listConfigurableProviders().some(entry => entry.provider === provider)
          || llm.listProviders().some(entry => entry.id === provider)
        if (taken) throw new Error(`${provider} is already a provider ID in this profile`)
      } else {
        profile = valueAt(descriptor.value, ['providers', provider])
        if (profile === undefined || !isCustom(provider)) throw new Error(`${provider} is no longer a custom provider; reload`)
      }
      const savedRef = typeof profile?.apiKeyEnv === 'string' && profile.apiKeyEnv !== '' ? profile.apiKeyEnv : undefined
      if (params.expectRef !== undefined && params.expectRef !== (savedRef ?? null)) {
        throw new Error('the credential reference changed since this editor loaded; reload')
      }
      const baseURL = fields.baseURL === undefined ? profile?.baseURL : fields.baseURL ?? undefined
      const api = fields.api === undefined ? profile?.api : fields.api ?? undefined
      // keep (edit), none (keyless) or ref (create: reference an existing credential).
      const credential = params.credential ?? (create ? 'none' : 'keep')
      if (!['keep', 'none', 'ref'].includes(credential)) throw new Error('unknown credential choice')
      let ref
      if (typed !== undefined) ref = savedRef ?? derivedRef(provider)
      else if (credential === 'keep') ref = savedRef
      else if (credential === 'ref') ref = derivedRef(provider)
      if ((typed !== undefined || credential === 'ref') && ref === undefined) {
        throw new Error(`no credential reference can be derived from ${provider}`)
      }
      const headers = Object.keys(profile?.headers ?? {}).sort()
      if (!create && credential === 'none' && typed === undefined && savedRef !== undefined
        && valueAt(descriptor.base, ['providers', provider, 'apiKeyEnv']) !== undefined) {
        // Harness would write the inherited reference back, and the route would
        // keep sending it, now without any approval for a new endpoint.
        throw new Error(`${savedRef} is named by an inherited configuration layer and cannot be removed here; keep or replace the key`)
      }
      if (create && typed === undefined && credential === 'none') {
        // Offer an already-set derived reference instead of creating keyless;
        // the approval covers the operation the person would then confirm.
        const derived = derivedRef(provider)
        const derivedInfo = await keyState(derived)
        if (maybeSet(derivedInfo)) {
          return { outcome: 'needs-confirmation', confirm: approvalFor({
            provider, baseURL, api, revision: descriptor.revision, ref: derived, refInfo: derivedInfo,
            headers: [], reuse: derived,
          }) }
        }
      }
      const required = approvalFor({
        provider, baseURL, api, revision: descriptor.revision, previousURL: profile?.baseURL, savedRef, ref,
        refInfo: await keyState(ref), headers, typed: typed !== undefined,
        sharers: typed === undefined ? [] : sharersOf((await providerRows()).rows, ref, provider),
        reuse: create && credential === 'ref' ? ref : undefined,
      })
      if (!confirmedFor(required, params.confirmed)) {
        return { outcome: 'needs-confirmation', confirm: required }
      }

      const route = ['providers', provider]
      const before = new Set((Array.isArray(profile?.models) ? profile.models : []).map(model => model?.id))
      let ops = []
      if (create) {
        const models = modelOps([...route, 'models'], [], params.models ?? [])
          .map(op => op.value)
        const value = { api, baseURL, models }
        if (fields.displayName) value.displayName = fields.displayName
        if (ref !== undefined) value.apiKeyEnv = ref
        ops.push({ op: 'set', path: route, value })
      } else {
        for (const [field, value] of Object.entries(fields)) {
          ops.push(value === null ? { op: 'unset', path: [...route, field] } : { op: 'set', path: [...route, field], value })
        }
        if (credential === 'none' && savedRef !== undefined && typed === undefined) {
          ops.push({ op: 'unset', path: [...route, 'apiKeyEnv'] })
        } else if (typed !== undefined && savedRef === undefined) {
          ops.push({ op: 'set', path: [...route, 'apiKeyEnv'], value: ref })
        }
        if (params.models !== undefined) {
          const current = Array.isArray(profile.models) ? profile.models : []
          ops = ops.concat(modelOps([...route, 'models'], current, params.models,
            () => writtenModels(ns, provider, current)))
        }
      }
      let settingsOutcome = 'unchanged'
      if (ops.length > 0) {
        try {
          await seam('settings').mutate(ns, ops, descriptor.revision)
        } catch (error) {
          if (error?.code === 'SETTINGS_CONFLICT') {
            return { outcome: 'conflict', revision: error.actual }
          }
          throw error
        }
        settingsOutcome = 'applied'
      }
      let credentialOutcome = 'skipped'
      let credentialError
      if (typed !== undefined) {
        try {
          await seam('credentials').set(ref, typed)
          credentialOutcome = 'applied'
        } catch (error) {
          credentialOutcome = 'failed'
          credentialError = scrubbed(error, secrets).message
        }
      }
      const after = customNamespace().descriptor ?? descriptor
      const routeAfter = await customSnapshot(after, provider).catch(() => undefined)
      const remaining = new Set((routeAfter?.models ?? []).map(model => model.id))
      return {
        outcome: credentialOutcome === 'failed' ? 'partial' : 'saved',
        settings: settingsOutcome,
        credential: credentialOutcome,
        ...credentialError === undefined ? {} : { error: credentialError },
        revision: after.revision,
        route: routeAfter,
        removedRoutes: [...before].filter(model => !remaining.has(model)).map(model => `${provider}/${model}`),
      }
    } catch (error) {
      throw scrubbed(error, secrets)
    }
  }

  async function discoverCustom(params) {
    const generation = requireInteger('generation', params.generation, 1)
    const { descriptor, reason } = customNamespace()
    if (descriptor === undefined) throw new Error(reason)
    const llm = seam('llm')
    if (typeof llm.discoverModels !== 'function') throw new Error('this Harness build offers no model discovery')
    const baseURL = requireString('baseURL', params.baseURL)
    const typed = params.key === undefined ? undefined : normalizedKey(params.key)
    const secrets = [typed]
    const provider = typeof params.provider === 'string' && params.provider !== '' ? params.provider : undefined
    const profile = provider === undefined ? undefined : valueAt(descriptor.value, ['providers', provider])
    const custom = profile !== undefined && isCustom(provider)
    const ref = custom && typeof profile.apiKeyEnv === 'string' && profile.apiKeyEnv !== '' ? profile.apiKeyEnv : undefined
    const headers = custom ? Object.keys(profile.headers ?? {}).sort() : []
    // Naming the saved route lets Harness add its stored key and headers;
    // without a stored key to use, or a header to send, there is no reason to.
    const wantsSaved = custom && params.useSaved === true && (typed === undefined ? ref !== undefined || headers.length > 0 : headers.length > 0)
    if (wantsSaved) {
      // A typed key wins inside Harness, so only the stored key is at stake without one.
      const usesRef = typed === undefined ? ref : undefined
      const required = approvalFor({
        provider, baseURL, api: params.api, revision: descriptor.revision, previousURL: profile.baseURL,
        savedRef: usesRef, ref: usesRef, refInfo: await keyState(usesRef), headers,
      })
      if (!confirmedFor(required, params.confirmed)) {
        return { generation, outcome: 'needs-confirmation', confirm: required }
      }
    }
    discoveries.get(generation)?.abort()
    const controller = new AbortController()
    discoveries.set(generation, controller)
    try {
      const signal = AbortSignal.any([controller.signal, readSignal(DISCOVERY_TIMEOUT_MS)])
      const found = await llm.discoverModels(descriptor.ns, {
        baseURL,
        ...params.api === undefined ? {} : { api: requireString('api', params.api) },
        ...typed === undefined ? {} : { apiKey: typed },
        ...wantsSaved ? { provider } : {},
      }, signal)
      const candidates = found.slice(0, MAX_CANDIDATES).map(model => ({
        id: model.id,
        ...model.name === undefined ? {} : { name: workText(model.name, '', 256) },
        ...model.contextWindow === undefined ? {} : { contextWindow: model.contextWindow },
        ...model.maxTokens === undefined ? {} : { maxTokens: model.maxTokens },
        ...model.inputModalities === undefined ? {} : { input: model.inputModalities.slice(0, 8) },
      })).filter(model => model.id.length <= MAX_EDIT_TEXT)
      return { generation, outcome: 'ok', candidates, truncated: found.length > MAX_CANDIDATES, total: found.length }
    } catch (error) {
      if (controller.signal.aborted) return { generation, outcome: 'cancelled' }
      throw scrubbed(error, secrets)
    } finally {
      if (discoveries.get(generation) === controller) discoveries.delete(generation)
    }
  }

  async function removeCustom(params) {
    const { descriptor, reason } = customNamespace()
    if (descriptor === undefined) throw new Error(reason)
    const provider = requireString('provider', params.provider)
    if (descriptor.revision !== params.revision) return { outcome: 'conflict', revision: descriptor.revision }
    const profile = valueAt(descriptor.value, ['providers', provider])
    if (profile === undefined || !isCustom(provider)) throw new Error(`${provider} is no longer a custom provider; reload`)
    if (valueAt(descriptor.base, ['providers', provider]) !== undefined) {
      // Unsetting an inherited path would copy the inherited value back into the profile.
      throw new Error(`${provider} is declared by an inherited configuration layer; remove it there`)
    }
    try {
      await seam('settings').mutate(descriptor.ns, [{ op: 'unset', path: ['providers', provider] }], descriptor.revision)
    } catch (error) {
      if (error?.code === 'SETTINGS_CONFLICT') return { outcome: 'conflict', revision: error.actual }
      throw error
    }
    const after = customNamespace().descriptor ?? descriptor
    return {
      outcome: 'removed',
      revision: after.revision,
      keyRef: typeof profile.apiKeyEnv === 'string' ? profile.apiKeyEnv : undefined,
      removedRoutes: (Array.isArray(profile.models) ? profile.models : []).map(model => `${provider}/${model?.id}`),
    }
  }

  let activeAuth
  let lastAttempt = 0

  async function signIn(params) {
    const attempt = requireInteger('attempt', params.attempt, 1)
    if (attempt <= lastAttempt) throw new Error('that sign-in attempt id was already used')
    if (activeAuth !== undefined) throw new Error('a sign-in is already pending')
    const authorization = seam('authorization')
    const controller = new AbortController()
    const signal = AbortSignal.any([controller.signal, readLifetime.signal])
    const prompts = new Map()
    const answers = []
    let nextPrompt = 0
    lastAttempt = attempt
    activeAuth = { attempt, controller, prompts }
    const accepting = () => activeAuth?.attempt === attempt && !signal.aborted
    try {
      const outcome = await authorization.begin({
        key: params.key,
        ...params.method === undefined ? {} : { method: params.method },
        signal,
        interaction: {
          notify: notice => {
            if (accepting()) send({ method: 'auth/notice', params: { ...notice, attempt } })
          },
          prompt: ({ signal: ownSignal, ...shown }) => new Promise((resolve, reject) => {
            const promptSignal = ownSignal === undefined ? signal : AbortSignal.any([signal, ownSignal])
            promptSignal.throwIfAborted()
            if (!accepting()) throw new Error('sign-in is no longer active')
            const prompt = ++nextPrompt
            const cleanup = () => {
              promptSignal.removeEventListener('abort', withdraw)
              return prompts.delete(prompt)
            }
            const withdraw = () => {
              if (!cleanup()) return
              send({ method: 'auth/prompt-withdrawn', params: { attempt, prompt } })
              reject(new Error('prompt withdrawn'))
            }
            prompts.set(prompt, {
              withdraw,
              answer: value => { if (cleanup()) { answers.push(value); resolve(value) } },
            })
            promptSignal.addEventListener('abort', withdraw, { once: true })
            send({ method: 'auth/prompt', params: { ...shown, attempt, prompt } })
          }),
        },
      })
      return { attempt, status: outcome.status }
    } catch (error) {
      const failure = scrubbed(error, answers)
      failure.message = withoutReply(failure.message)
      throw failure
    } finally {
      activeAuth = undefined
      for (const waiting of prompts.values()) waiting.withdraw()
    }
  }

  /**
   * A sign-in error without the issuer's reply, which many flows quote in their
   * own way and which can hold tokens. What follows the first separator goes,
   * except a standard OAuth error code.
   */
  function withoutReply(message) {
    if (/is not valid JSON/u.test(message)) return 'the provider sent a reply that is not valid JSON'
    const at = message.search(/:(?:\s|$)|\b(?:body|details)=|[{[]\s*"/u)
    if (at === -1) return message
    const code = message.slice(at).match(/\b(?:access_denied|expired_token|invalid_(?:client|grant|request|scope)|unauthorized_client|unsupported_grant_type|server_error|temporarily_unavailable)\b/u)
    return `${message.slice(0, at).trimEnd()}: ${code === null ? '' : `${code[0]} `}[details not shown]`
  }

  function normalizedKey(raw) {
    const key = String(raw ?? '').trim()
    if (key === '') throw new Error('no key was typed')
    if (!/^[\x21-\x7e]+$/.test(key)) throw new Error('that key contains characters no HTTP header can carry')
    return key
  }

  // -------------------------------------------------------------------------
  // Reviewed Harness settings. Only the fields named in this table cross the
  // bridge: ctx.settings.describe() also carries raw values, schema and
  // unrelated provider fields (including non-secret headers), so descriptors,
  // schemas, config layers and raw Harness errors are never returned.
  // -------------------------------------------------------------------------
  const SETTINGS_MAX_MS = 2147483647
  // `provider` rows exist only while that provider is active.
  const SETTINGS_TABLE = [
    {
      id: 'deepseek-official.modelsTimeoutMs', provider: 'deepseek-official',
      ns: 'llm-deepseek', path: ['modelsTimeoutMs'], max: SETTINGS_MAX_MS,
    },
    {
      id: 'deepseek-account.modelsTimeoutMs', provider: 'deepseek-account',
      ns: 'llm-deepseek-account', path: ['modelsTimeoutMs'], max: SETTINGS_MAX_MS,
    },
    {
      id: 'subagent.maxActiveSubagents',
      ns: 'subagent', path: ['maxActiveSubagents'], max: Number.MAX_SAFE_INTEGER, integer: true,
    },
  ]
  const SETTINGS_BY_ID = new Map(SETTINGS_TABLE.map(entry => [entry.id, entry]))
  const SETTINGS_READ_ONLY = 'Overridden by a home patch or command-line overlay'
  // Describe cannot tell a launch/home overlay from another process's disk
  // write that this process has not reconciled yet: descriptor.value is
  // process-local while descriptor.user is re-read from the profile file.
  // Only settings.mutate can attribute the mismatch authoritatively.
  const SETTINGS_EXTERNAL_UNVERIFIED = 'Profile changed externally or overridden by a home patch/command-line overlay; reopening the window may be required'
  const SETTINGS_UNAVAILABLE = 'Harness settings are unavailable in this Harness profile'
  const SETTINGS_READ_FAILED = 'Harness settings could not be read'
  const SETTINGS_UPDATE_FAILED = 'Harness could not update this setting'
  const settingsSafeErrors = new WeakSet()

  function settingsSafeError(message) {
    const error = new Error(message)
    settingsSafeErrors.add(error)
    return error
  }

  function settingsInvalid(message) {
    return settingsSafeError(message)
  }

  function settingsReadError() {
    return settingsSafeError(SETTINGS_READ_FAILED)
  }

  function settingsErrorField(error, field) {
    try {
      return error?.[field]
    } catch {
      return undefined
    }
  }

  function settingsUnavailable() {
    return { capable: false, reason: SETTINGS_UNAVAILABLE, settings: [], views: new Map() }
  }

  function settingsNumber(value, entry) {
    return typeof value === 'number' && Number.isFinite(value) && value > 0 && value <= entry.max
      && (entry.integer !== true || Number.isInteger(value))
  }

  function settingsOwnPath(node, path) {
    let current = node
    for (let index = 0; index < path.length; index++) {
      if (current === null || typeof current !== 'object' || Array.isArray(current)
        || !Object.hasOwn(current, path[index])) return false
      current = current[path[index]]
    }
    return true
  }

  function settingsInherited(entry, configEditor) {
    if (configEditor === undefined || typeof configEditor.configuration !== 'function') return null
    try {
      const rows = configEditor.configuration()
      if (!Array.isArray(rows)) return null
      const row = rows.find(candidate => candidate?.entry?.options?.id === entry.ns)
      if (row === null || typeof row !== 'object') return null
      return settingsOwnPath(row.inherited, entry.path)
    } catch {
      // Detection failure is unknown, not a Default base. Never mislabel a
      // potentially inherited value as the Harness schema default.
      return null
    }
  }

  function settingsView(entry, descriptor, configEditor, forceExternal = false) {
    // Capture the revision once; validation and the projected view must use
    // the same observed value even if a descriptor getter changes on re-read.
    const revision = descriptor.revision
    if (typeof revision !== 'number' || !Number.isSafeInteger(revision) || revision < 0) {
      return undefined
    }
    const value = valueAt(descriptor.value, entry.path)
    const baseValue = valueAt(descriptor.base, entry.path)
    if (!settingsNumber(value, entry) || !settingsNumber(baseValue, entry)) return undefined
    const ownsUser = settingsOwnPath(descriptor.user, entry.path)
    const userValue = ownsUser ? valueAt(descriptor.user, entry.path) : undefined
    const inherited = settingsInherited(entry, configEditor)
    const baseSource = inherited === null ? 'unknown' : inherited ? 'inherited' : 'default'
    // A profile override may hold a non-number (for example `null`); Harness
    // treats that as absent for the effective value and it can still be reset.
    const profileValue = ownsUser && settingsNumber(userValue, entry) ? userValue : baseValue
    let source
    let editable = true
    let reason
    if (forceExternal || value !== profileValue) {
      source = 'external'
      editable = false
      reason = SETTINGS_EXTERNAL_UNVERIFIED
    } else if (ownsUser) {
      source = 'user'
    } else {
      source = baseSource
    }
    return {
      id: entry.id,
      value,
      baseValue,
      baseSource,
      source,
      revision,
      editable,
      ...reason === undefined ? {} : { reason },
    }
  }

  function settingsSnapshot() {
    let settingsForm
    let llm
    try {
      settingsForm = ctx.get('settings')
      llm = ctx.get('llm')
    } catch {
      throw settingsReadError()
    }
    if (settingsForm === undefined || llm === undefined) return settingsUnavailable()
    let descriptors
    let active
    let configurable
    try {
      const list = settingsForm.describe({ redactSecrets: true }) ?? []
      if (!Array.isArray(list)) throw settingsReadError()
      descriptors = new Map()
      for (const descriptor of list) {
        if (descriptor === null || typeof descriptor !== 'object') throw settingsReadError()
        descriptors.set(descriptor.ns, descriptor)
      }
      const providers = llm.listProviders() ?? []
      if (!Array.isArray(providers)) throw settingsReadError()
      active = new Set()
      for (const provider of providers) {
        if (provider === null || typeof provider !== 'object') throw settingsReadError()
        active.add(provider.id)
      }
      configurable = llm.listConfigurableProviders() ?? []
      if (!Array.isArray(configurable)) throw settingsReadError()
    } catch (error) {
      throw settingsSafeErrors.has(error) ? error : settingsReadError()
    }
    let configEditor
    try {
      configEditor = ctx.get('configEditor')
    } catch {
      configEditor = undefined
    }
    const views = []
    const byId = new Map()
    for (const entry of SETTINGS_TABLE) {
      try {
        if (entry.provider !== undefined) {
          const row = configurable.find(candidate => candidate?.provider === entry.provider
            && candidate.settingsNs === entry.ns
            && Array.isArray(candidate.settingsPath) && candidate.settingsPath.length === 0)
          if (row === undefined || !active.has(entry.provider)) continue
        }
        const descriptor = descriptors.get(entry.ns)
        if (descriptor === undefined) continue
        const view = settingsView(entry, descriptor, configEditor)
        if (view === undefined) continue
        views.push(view)
        byId.set(entry.id, view)
      } catch (error) {
        throw settingsSafeErrors.has(error) ? error : settingsReadError()
      }
    }
    return {
      capable: true,
      settings: views,
      views: byId,
      ...views.length === 0 ? { reason: 'No reviewed settings are active in this Harness profile' } : {},
    }
  }

  async function describeSettings() {
    try {
      const snapshot = settingsSnapshot()
      return {
        capable: snapshot.capable,
        ...snapshot.reason === undefined ? {} : { reason: snapshot.reason },
        settings: snapshot.settings,
        ...snapshot.capable ? { subagents: await subagentView() } : {},
      }
    } catch (error) {
      throw settingsSafeErrors.has(error) ? error : settingsReadError()
    }
  }

  async function updateSetting(params) {
    if (params === null || typeof params !== 'object' || Array.isArray(params)) throw settingsInvalid('invalid settings request')
    const entry = typeof params.id === 'string' ? SETTINGS_BY_ID.get(params.id) : undefined
    if (entry === undefined) throw settingsInvalid('unknown or unreviewed setting')
    const action = params.action
    if (action !== 'set' && action !== 'reset') throw settingsInvalid('invalid settings action')
    if (!Number.isSafeInteger(params.revision) || params.revision < 0) throw settingsInvalid('invalid settings revision')
    if (action === 'set') {
      if (!settingsNumber(params.value, entry)) throw settingsInvalid('invalid setting value')
    } else if (Object.hasOwn(params, 'value')) {
      throw settingsInvalid('invalid settings action')
    }
    const before = settingsSnapshot()
    if (!before.capable) return { outcome: 'unavailable', id: entry.id, reason: before.reason }
    const current = before.views.get(entry.id)
    if (current === undefined) {
      return { outcome: 'unavailable', id: entry.id, reason: 'This setting is not active in this Harness profile' }
    }
    if (current.revision !== params.revision) {
      return { outcome: 'conflict', id: entry.id, revision: current.revision, setting: current }
    }
    // An external projection can be a genuine home/CLI overlay or another
    // process's unreconciled profile write (describe's value is process-local
    // while its user layer is read from disk). Harness's revisioned mutate is
    // authoritative: under the profile lock it reconciles disk state, rejects
    // stale revisions with SETTINGS_CONFLICT, and refuses overlays before
    // writing. Only unambiguous editable no-ops return without calling it.
    if (current.editable) {
      if (action === 'reset' && current.source !== 'user') {
        return { outcome: 'unchanged', id: entry.id, setting: current }
      }
      if (action === 'set' && current.value === params.value) {
        return { outcome: 'unchanged', id: entry.id, setting: current }
      }
    }
    const op = action === 'set'
      ? { op: 'set', path: entry.path, value: params.value }
      : { op: 'unset', path: entry.path }
    try {
      const settingsForm = ctx.get('settings')
      if (settingsForm === undefined || typeof settingsForm.mutate !== 'function') {
        throw new Error(SETTINGS_UNAVAILABLE)
      }
      await settingsForm.mutate(entry.ns, [op], params.revision)
    } catch (error) {
      const code = settingsErrorField(error, 'code')
      if (code === 'SETTINGS_CONFLICT') {
        let setting
        try {
          setting = settingsSnapshot().views.get(entry.id)
        } catch {
          setting = undefined
        }
        const errorActual = settingsErrorField(error, 'actual')
        const actual = Number.isSafeInteger(errorActual) && errorActual >= 0 ? errorActual : setting?.revision
        if (actual === undefined && setting === undefined) throw settingsReadError()
        return {
          outcome: 'conflict',
          id: entry.id,
          ...actual === undefined ? {} : { revision: actual },
          ...setting === undefined ? {} : { setting },
        }
      }
      const message = settingsErrorField(error, 'message')
      if (typeof message === 'string'
        && message.includes('overridden by a home patch or command-line overlay')) {
        let found
        try {
          found = settingsSnapshot().views.get(entry.id)
        } catch {
          found = undefined
        }
        const setting = found === undefined
          ? undefined
          : { ...found, source: 'external', editable: false, reason: SETTINGS_READ_ONLY }
        return {
          outcome: 'read-only',
          id: entry.id,
          reason: SETTINGS_READ_ONLY,
          ...setting === undefined ? {} : { setting },
        }
      }
      // Never forward a raw Harness error from a settings write.
      throw new Error(SETTINGS_UPDATE_FAILED)
    }
    let after
    try {
      after = settingsSnapshot()
    } catch (error) {
      if (settingsSafeErrors.has(error)) return { outcome: 'updated', id: entry.id }
      throw settingsReadError()
    }
    const setting = after.views.get(entry.id)
    return { outcome: 'updated', id: entry.id, ...setting === undefined ? {} : { setting } }
  }

  // The models a `subagent` call may run on. Harness keeps them in a settings
  // row its `sdk` profile does not mount, and leaves model selection off on the
  // tool. Both rows are written to the user's own profile through configEditor:
  // a row from a launch overlay would hide the user's and refuse edits.
  const SUBAGENT_ROW = 'subagent-model-selection-settings'
  const SUBAGENT_PLUGIN = '@deepseek-ai/dsh-tool-subagent/model-selection-settings'
  const SUBAGENT_TOOL = 'tool-subagent'
  const SUBAGENT_MAX_ROUTES = 256
  const SUBAGENT_PROMPT_ROUTES = 40
  const SUBAGENT_UNAVAILABLE = 'This Harness profile cannot give subagents their own model'
  const SUBAGENT_UNREADABLE = 'Set by hand in a form dshrs cannot edit; change it in cordis.patch.yml'
  const SUBAGENT_OFF = 'Its settings row is switched off in cordis.patch.yml'
  const SUBAGENT_HALFWAY = 'the save stopped halfway and could not be undone; reopen /settings to see what is allowed'
  // Thrown from an edit callback, which Harness runs before it writes anything.
  const SUBAGENT_STALE = Symbol('stale subagent models')
  const SUBAGENT_OUTRANKED = Symbol('subagent models held by a higher layer')
  const SUBAGENT_VALID = Symbol('valid subagent edit')

  function subagentRoute(value) {
    if (value === null || typeof value !== 'object') return undefined
    const { provider, model } = value
    for (const part of [provider, model]) {
      if (typeof part !== 'string' || part.length === 0 || part.length > 512) return undefined
    }
    return { provider, model }
  }

  function subagentRoutes(value) {
    if (!Array.isArray(value) || value.length > SUBAGENT_MAX_ROUTES) return undefined
    const routes = value.map(subagentRoute)
    return routes.includes(undefined) ? undefined : routes
  }

  /** What a raw row config holds; `undefined` when it is not plain data. */
  function subagentChoice(config = {}) {
    const { enabled = false, allowedModels = [], defaultModel } = config
    const allowed = subagentRoutes(allowedModels)
    const fallback = defaultModel == null ? null : subagentRoute(defaultModel)
    if (typeof enabled !== 'boolean' || allowed === undefined || fallback === undefined) return undefined
    // Harness keeps the list while the switch is off, and then ignores it.
    return { allowed: enabled ? allowed : [], default: fallback }
  }

  function subagentRevision(config) {
    return createHash('sha256').update(JSON.stringify(config ?? null)).digest('hex')
  }

  /** Harness's own patch readers, imported as it imports a plugin; `undefined` without a profile. */
  async function subagentLayers({ row, tool }) {
    if (ctx.get('profileContext') === undefined) return undefined
    return (row ?? tool).parent.tree.import('@deepseek-ai/dsh-app-boot')
  }

  /**
   * Whether a layer above the profile sets this row's config: a launch overlay,
   * or the shared home patch adding the row. Read from the layers themselves,
   * because equal values do not tell which layer they came from. A home patch
   * that only changes the row is where Harness saves, so that stays editable.
   */
  function subagentOutranked(layers, id) {
    if (layers === undefined) return false
    const { home, overlayPaths } = ctx.get('profileContext')
    const lists = rows => Array.isArray(rows) && rows.some(row => row.id === id || (row.group && lists(row.config)))
    const adds = patch => lists(patch.insert) || (patch.insert === undefined && lists(patch.config))
    const sets = patch => adds(patch) || (patch.id === id && patch.insert === undefined && Object.hasOwn(patch, 'config'))
    return overlayPaths.some(file => layers.loadOverlayPatches('dsh', file).some(sets))
      || (layers.loadOptionalPatches('dsh', join(home, layers.PROFILE_PATCH_FILENAME)) ?? []).some(adds)
  }

  /** Whether the `subagent` tool still has to be told to accept a model. */
  function subagentToolOff(tool) {
    const { modelSelection, modelDiscovery } = tool?.options.config ?? {}
    return tool !== undefined && !(modelSelection === true && modelDiscovery === true)
  }

  function subagentRows() {
    const editor = ctx.get('configEditor')
    if (typeof editor?.entries !== 'function') return undefined
    const rows = editor.entries()
    const find = id => rows.find(entry => entry?.options?.id === id)
    const row = find(SUBAGENT_ROW)
    let tool = find(SUBAGENT_TOOL)
    // In a profile with agent presets the presets own the tool, not this row.
    if (tool?.fiber === undefined) tool = undefined
    return row === undefined && tool === undefined ? undefined : { editor, row, tool }
  }

  async function subagentModels() {
    const rows = subagentRows()
    if (rows === undefined) return undefined
    const { editor, row, tool } = rows
    const layers = await subagentLayers(rows)
    const config = row?.options.config
    const choice = subagentChoice(config)
    const reason = choice === undefined ? SUBAGENT_UNREADABLE
      : row !== undefined && row.fiber === undefined ? SUBAGENT_OFF
        : [SUBAGENT_ROW, ...subagentToolOff(tool) ? [SUBAGENT_TOOL] : []]
          .some(id => subagentOutranked(layers, id)) ? SETTINGS_READ_ONLY : undefined
    return {
      editor, row, tool, layers,
      view: {
        ...choice ?? { allowed: [], default: null },
        revision: subagentRevision(config),
        editable: reason === undefined,
        ...reason === undefined ? {} : { reason },
      },
    }
  }

  /** Subagent models are one section: failing to read them must not hide the rest. */
  async function subagentView() {
    try {
      return (await subagentModels())?.view
    } catch {
      return undefined
    }
  }

  // `list_subagent_models` names providers first and models only per provider,
  // so an agent asked for a model by name could not tell where to look.
  // Harness rereads this before each request and resends it only when changed.
  ctx.inject?.(['systemPrompt'], scope => {
    scope.systemPrompt.context({
      name: 'dshrs:subagent-models',
      order: scope.systemPrompt.getContextOrder('SUBAGENT_DELEGATION') + 1,
      interpolate: false,
      text: context => subagentModelsPrompt(context.agent),
    })
  })

  // Harness sizes a workflow by CPU count, not by its subagent limit, and the
  // first agent over that limit ends the whole run. Each run is as wide as the
  // limit instead, and waits when other subagents hold the slots
  // (docs/adr/0026). A run reads both fields only after `start` has returned.
  ctx.inject?.(['workflowEngine', 'subagents'], scope => {
    const engine = permissionIdentity(scope.workflowEngine)
    const start = engine?.start
    if (typeof start !== 'function') return
    const following = function (request) {
      const run = start.call(this, request)
      try {
        followSubagentLimit(run, engine.config?.maxConcurrentAgents, request.parent)
      } catch {
        // The run has started; it keeps Harness's own width.
      }
      return run
    }
    engine.start = following
    scope.effect(() => () => {
      if (engine.start === following) delete engine.start
    })
  })

  // Harness ends a script that has 128 calls pending, and each agent holds one.
  const WORKFLOW_MAX_WIDTH = 120
  const WORKFLOW_SLOT_MS = 200

  function followSubagentLimit(run, configured, parent) {
    const { subagents } = run
    const limits = run.init?.limits
    if (typeof subagents?.startActivation !== 'function' || typeof limits?.maxConcurrentAgents !== 'number') return
    const free = () => {
      const { running, limit } = subagents.capacityOf(parent)
      return limit - running
    }
    // A subagent's own workflow holds a slot itself, so waiting for one could
    // last forever: it gets what is free now and otherwise fails as before.
    const nested = (parent.session.header.delegationDepth ?? 0) > 0
    // A width set in the profile stays; 0 is Harness's automatic one.
    if (configured === 0) {
      const width = nested ? free() : subagents.capacityOf(parent).limit
      limits.maxConcurrentAgents = Math.max(1, Math.min(WORKFLOW_MAX_WIDTH, width))
    }
    if (nested) return
    run.subagents = {
      async startActivation(spec) {
        for (;;) {
          if (free() > 0) {
            try {
              return await subagents.startActivation(spec)
            } catch (error) {
              // Another start took the slot first.
              if (error?.code !== 'ACTIVATION_LIMIT_REACHED') throw error
            }
          }
          await delay(WORKFLOW_SLOT_MS, undefined, { signal: spec.signal })
        }
      },
    }
  }

  // Left to itself, the model watches a pull request with a schedule: a whole
  // turn each time, even when nothing changed. A script that exits on a change
  // wakes it only then (docs/adr/0022).
  ctx.inject?.(['systemPrompt', 'tools'], scope => {
    scope.systemPrompt.section({
      name: 'dshrs:watching',
      order: scope.systemPrompt.getSectionOrder('TOOL_SCHEDULE') + 1,
      interpolate: false,
      text: ({ agent, scope: viewer }) => {
        if (agent === undefined || (agent.session.header.delegationDepth ?? 0) > 0) return ''
        const offered = name => scope.tools.get(name, viewer) !== undefined
        return ['bash', 'job_output', 'schedule_create'].every(offered) ? WATCHING_PROMPT : ''
      },
    })
  })

  function subagentModelsPrompt(agent) {
    // Children cannot delegate under Harness's default depth.
    if (agent === undefined || (agent.session.header.delegationDepth ?? 0) > 0) return ''
    let rows
    try {
      rows = subagentRows()
    } catch {
      return ''
    }
    // The loaded rows only: this runs before every request, so it reads no files.
    const { allowed = [], default: fallback } = subagentChoice(rows?.row?.options.config) ?? {}
    if (rows?.tool?.options.config?.modelSelection !== true || allowed.length === 0) return ''
    const line = ({ provider, model }) => `provider \`${provider}\`, model \`${model}\``
    const more = allowed.length - SUBAGENT_PROMPT_ROUTES
    return [
      'Models the user allows for the `subagent` tool:',
      ...allowed.slice(0, SUBAGENT_PROMPT_ROUTES).map(route => `- ${line(route)}`),
      ...more > 0 ? [`- and ${more} more: call \`list_subagent_models\``] : [],
      'This list is current and may include models you do not know; they exist. When the user describes a subagent by a word that matches a name here, even partly, they mean that model: pass its exact provider and model, and do not search the workspace for the word. If several match, prefer the closest name; if none does, say so instead of using another model.',
      `Without a provider and model, a subagent runs on ${fallback === null ? 'your own model' : line(fallback)}. \`subagent_fork\` always runs on your own model, and so does a \`workflow\` agent() call without a provider and model.`,
    ].join('\n')
  }

  /**
   * Writes the selection row and, when it is still off, model selection on the
   * tool. Harness writes one row at a time, so both edits are first checked
   * under its profile lock without writing. The row that can be stale goes
   * first; should the tool then fail after all, that save is taken back.
   */
  async function writeSubagentModels({ editor, row, tool, layers }, choice, revision) {
    const select = current => {
      // Another window may have saved since; Harness has just read the files.
      if (subagentRevision(current) !== revision) throw SUBAGENT_STALE
      const { defaultModel: _, ...rest } = current
      return { ...rest, ...choice }
    }
    const enable = current => ({ ...current, modelSelection: true, modelDiscovery: true })
    const guarded = (entry, change) => current => {
      const next = change(current)
      if (subagentOutranked(layers, entry.options.id)) throw SUBAGENT_OUTRANKED
      return next
    }
    const edits = [
      ...row === undefined ? [] : [[row, guarded(row, select)]],
      ...subagentToolOff(tool) ? [[tool, guarded(tool, enable)]] : [],
    ]
    for (const [entry, change] of edits) {
      try {
        await editor.edit(entry, current => {
          change(current)
          throw SUBAGENT_VALID
        })
      } catch (error) {
        if (error !== SUBAGENT_VALID) throw error
      }
    }
    // What taking the save back restores. Harness can only remove a row
    // unconditionally, so one this save adds is switched off instead.
    let previous = { enabled: false, allowedModels: [] }
    let saved = choice
    if (row === undefined) await editor.insert({ id: SUBAGENT_ROW, name: SUBAGENT_PLUGIN, config: choice })
    else {
      await editor.edit(row, current => {
        saved = guarded(row, select)(current)
        previous = current
        return saved
      })
    }
    if (!subagentToolOff(tool)) return
    try {
      await editor.edit(tool, guarded(tool, enable))
    } catch (error) {
      const written = editor.entries().find(entry => entry?.options?.id === SUBAGENT_ROW)
      try {
        // Compared under Harness's lock with what it has just read, so a save
        // another window made since is never overwritten.
        if (written !== undefined) {
          await editor.edit(written, current => {
            if (subagentRevision(current) !== subagentRevision(saved)) throw SUBAGENT_STALE
            return previous
          })
        }
      } catch (undo) {
        if (undo !== SUBAGENT_STALE) throw settingsSafeError(SUBAGENT_HALFWAY)
      }
      throw error
    }
  }

  async function updateSubagentModels(params) {
    const allowed = subagentRoutes(params?.allowed)
    const fallback = params?.default === null ? null : subagentRoute(params?.default)
    if (allowed === undefined || fallback === undefined || typeof params.revision !== 'string') {
      throw settingsInvalid('invalid subagent models')
    }
    if (new Set(allowed.map(route => JSON.stringify([route.provider, route.model]))).size !== allowed.length) {
      throw settingsInvalid('a subagent model is listed twice')
    }
    const found = await subagentModels()
    if (found === undefined) return { outcome: 'unavailable', reason: SUBAGENT_UNAVAILABLE }
    const { view } = found
    if (view.revision !== params.revision) return { outcome: 'conflict', subagents: view }
    if (!view.editable) return { outcome: 'read-only', reason: view.reason, subagents: view }
    // Harness rejects an enabled setting without models.
    const choice = {
      enabled: allowed.length > 0,
      allowedModels: allowed,
      ...fallback === null ? {} : { defaultModel: fallback },
    }
    try {
      await writeSubagentModels(found, choice, params.revision)
    } catch (error) {
      if (settingsSafeErrors.has(error)) throw error
      const message = String(settingsErrorField(error, 'message') ?? '')
      const current = await subagentView()
      if (error === SUBAGENT_STALE || message.endsWith('already exists')) {
        if (current === undefined) throw settingsReadError()
        return { outcome: 'conflict', subagents: current }
      }
      if (error === SUBAGENT_OUTRANKED || message.includes('overridden by a home patch or command-line overlay')) {
        return {
          outcome: 'read-only', reason: SETTINGS_READ_ONLY,
          ...current === undefined ? {} : { subagents: { ...current, editable: false, reason: SETTINGS_READ_ONLY } },
        }
      }
      throw new Error(SETTINGS_UPDATE_FAILED)
    }
    return { outcome: 'updated', subagents: await subagentView() }
  }

  /** Runs a settings write; only fixed messages leave the bridge. */
  async function settingsWrite(write, params) {
    try {
      return await write(params)
    } catch (error) {
      // Validation errors carry fixed safe messages; anything else from a
      // service, descriptor or error getter becomes a fixed safe failure.
      if (settingsSafeErrors.has(error)) throw error
      throw new Error(SETTINGS_UPDATE_FAILED)
    }
  }

  function dispatch(method, params, id) {
    switch (method) {
      case 'settings/describe':
        return describeSettings()
      case 'settings/update':
        return settingsWrite(updateSetting, params)
      case 'settings/subagents':
        return settingsWrite(updateSubagentModels, params)
      case 'spare/prepare':
        return prepareSpare(params)
      case 'spare/adopt':
        // What names the terminal differs between windows; the tools of the
        // coming session must see its own. Doubles as the health check.
        for (const [name, value] of Object.entries(params.env)) {
          if (value === null) delete process.env[name]
          else process.env[name] = value
        }
        return { accepted: true }
      case 'providers/list':
        return providerRows()
      case 'providers/set-key':
        return (async () => {
          const row = await rowFor(params.provider)
          requireSharers(row, params.sharedWith)
          const key = normalizedKey(params.key)
          const ref = row.credentialRef ?? derivedRef(row.provider)
          if (ref === undefined) throw new Error(`no credential reference can be derived from ${row.provider}`)
          if (row.credentialRef === undefined) {
            if (row.credentialField === undefined) throw new Error(`nothing in ${row.settingsNs} names a credential reference`)
            // Record the reference first: a stored secret nothing names is never read.
            await seam('settings').mutate(row.settingsNs,
              [{ op: 'set', path: [...row.settingsPath, row.credentialField], value: ref }], row.revision)
          }
          try {
            await seam('credentials').set(ref, key)
          } catch (error) {
            const { message } = scrubbed(error, [key])
            throw new Error(row.credentialRef === undefined
              ? `${row.provider} now reads ${ref}, but the key was not stored: ${message}` : message)
          }
          return { message: `${row.provider}: key stored behind ${ref}` }
        })()
      case 'providers/clear-key':
        return (async () => {
          const row = await rowFor(params.provider)
          if (row.credentialRef === undefined) throw new Error(`${row.provider} names no credential reference`)
          // A confirmed deletion names the reference it was shown; refuse if it moved.
          if (params.expectRef !== undefined && params.expectRef !== row.credentialRef) {
            throw new Error(`${row.provider} now names ${row.credentialRef}, not ${params.expectRef}; reload`)
          }
          requireSharers(row, params.sharedWith)
          await seam('credentials').unset(row.credentialRef)
          // Harness clears only what it stored; the environment may still set it.
          const left = await keyState(row.credentialRef)
          if (left.state === 'configured') {
            throw new Error(`${row.credentialRef} is still set outside Harness's store (${left.source ?? 'unknown source'}); remove it there`)
          }
          if (left.state === 'unknown') {
            throw new Error(`could not check whether ${row.credentialRef} was cleared; open /providers again`)
          }
          return { message: `${row.provider}: ${row.credentialRef} cleared` }
        })()
      case 'providers/activate':
      case 'providers/deactivate':
        return (async () => {
          const row = await rowFor(params.provider)
          if (row.settingsPath.length === 0) {
            throw new Error(`${row.settingsNs} configures this route as its whole section; edit it in settings`)
          }
          const activate = method === 'providers/activate'
          if (activate && row.state !== 'dormant') {
            // Another window may have set it up; an empty profile would erase that.
            return { message: `${row.provider}: already in your ${row.settingsNs} settings` }
          }
          if (!activate && row.inherited) {
            // Harness would copy the inherited profile back.
            throw new Error(`${row.provider} is declared by an inherited configuration layer; remove it there`)
          }
          await seam('settings').mutate(row.settingsNs,
            [activate ? { op: 'set', path: row.settingsPath, value: {} } : { op: 'unset', path: row.settingsPath }],
            row.revision)
          return { message: activate
            ? `${row.provider}: route activated in ${row.settingsNs}`
            : `${row.provider}: profile removed from your ${row.settingsNs} settings` }
        })()
      case 'providers/forget':
        return (async () => {
          await seam('credentials').deleteRecord(params.key)
          return { message: `${params.key}: local sign-in forgotten (the issuer was not told)` }
        })()
      case 'providers/sign-in':
        return signIn(params)
      case 'providers/custom/describe':
        return describeCustom(params)
      case 'providers/custom/save':
        return saveCustom(params)
      case 'providers/custom/discover':
        return discoverCustom(params)
      case 'providers/custom/cancel': {
        const generation = requireInteger('generation', params.generation, 1)
        discoveries.get(generation)?.abort(new Error('discovery cancelled'))
        return { generation, accepted: true }
      }
      case 'providers/custom/remove':
        return removeCustom(params)
      case 'providers/answer': {
        const attempt = requireInteger('attempt', params.attempt, 1)
        const prompt = requireInteger('prompt', params.prompt, 1)
        const waiting = activeAuth?.attempt === attempt ? activeAuth.prompts.get(prompt) : undefined
        if (waiting === undefined) throw new Error('that prompt is no longer waiting')
        waiting.answer(String(params.value ?? ''))
        return { attempt, prompt, accepted: true }
      }
      case 'providers/cancel': {
        const attempt = requireInteger('attempt', params.attempt, 1)
        if (activeAuth?.attempt === attempt) activeAuth.controller.abort(new Error('cancelled by the user'))
        return { attempt, accepted: true }
      }
      case 'models/list':
        return (async () => {
          const llm = seam('llm')
          const providers = []
          await Promise.all(llm.listProviders().map(async (provider, index) => {
            let timer
            try {
              const deadline = new Promise((_, reject) => {
                timer = setTimeout(() => reject(new Error('model listing timed out')), 6000)
                timer.unref()
              })
              const models = await Promise.race([llm.listModels(provider.id), deadline])
              providers[index] = { provider: provider.id, models: models.map(model => ({
                id: model.id, name: model.name,
              })) }
            } catch (error) {
              providers[index] = { provider: provider.id, models: [], error: String(error?.message ?? error) }
            } finally {
              clearTimeout(timer)
            }
            send({ method: 'models/progress', params: { id, providers: providers.filter(Boolean) } })
          }))
          return { providers }
        })()
      case 'permissions/list': {
        const agent = agentFor(params.sessionId)
        const presets = seam('permissionPresets')
        const definition = nativePermission(agent, ctx.get('commands'))
        if (definition === undefined) throw new Error('the native permission command is unavailable in this session')
        const revision = randomUUID()
        const current = presets.current(agent.session)
        const options = presets.catalog().options.map(option => {
          const { sandbox, approval } = presets.resolve(option.value)
          return { ...option, sandbox, approval }
        })
        permissionReads.set(permissionIdentity(agent), {
          revision, current, presets: permissionIdentity(presets), definition: permissionIdentity(definition),
        })
        return { revision, current, options }
      }
      case 'permissions/apply': {
        const agent = agentFor(params.sessionId)
        const identity = permissionIdentity(agent)
        const checked = permissionReads.get(identity)
        const presets = ctx.get('permissionPresets')
        const commands = ctx.get('commands')
        const definition = nativePermission(agent, commands)
        const stale = { rejected: 'Harness permission presets changed; reopen /permission and choose again' }
        const { revision, value } = params
        if (checked === undefined || checked.revision !== revision || checked.presets !== permissionIdentity(presets)
          || definition === undefined || checked.definition !== permissionIdentity(definition)) return stale
        // The matching preflight can be used only once, even on failure.
        permissionReads.delete(identity)
        if (typeof value !== 'string' || value === '' || value.trim() !== value
          || checked.current !== presets.current(agent.session) || !presets.names.includes(value)) return stale
        const { sandbox, approval } = presets.resolve(value)
        if (sandbox !== params.sandbox || approval !== params.approval) return stale
        // Same native executor the SDK uses, but without its asynchronous
        // lookup or prompt fallback. Empty attachments and the pinned handler
        // mean there is no await between this guard and the native mutation.
        return (async () => ({
          execution: await commands.execute(agent, `/permission ${value}`, [], readSignal(5000)),
        }))()
      }
      case 'session/info':
        return (async () => {
          const agent = agentFor(params.sessionId)
          const projections = ctx.get('sessionProjections')
          const values = projections?.getProjections(agent.session)?.values ?? {}
          return describeSession(() => seam('llm'), agent.model.current(), values, params.includeModel !== false)
        })()
      case 'session/route':
        return readSessionRoute(params)
      case 'session/steer': {
        const text = String(params.text ?? '')
        if (text.trim() === '') throw new Error('nothing to steer with')
        const agent = agentFor(params.sessionId)
        // Harness can wake an idle agent via steer; this UI gesture promised
        // an injection into an existing turn, not a replacement/new turn.
        if (agent.status !== 'running') throw new Error('the turn ended before steering; send the draft when ready')
        // The same frozen user message Harness's createUserMessage builds.
        const message = Object.freeze({
          id: randomUUID(),
          role: 'user',
          content: Object.freeze([Object.freeze({ type: 'text', text })]),
          source: Object.freeze({ kind: 'user' }),
        })
        agent.steer(message)
        return { accepted: true }
      }
      case 'sessions/list':
        return (async () => {
          const query = seam('sessionQuery')
          const signal = readSignal(6000)
          const clientOpened = new Map()
          if (params.opened !== null && typeof params.opened === 'object' && !Array.isArray(params.opened)) {
            for (const [id, ms] of Object.entries(params.opened)) {
              if (!Number.isSafeInteger(ms) || ms < 0) continue
              clientOpened.set(id, ms)
              // Bound work from clients that send more than the retention limit.
              if (clientOpened.size >= OPENED_SESSION_LIMIT) break
            }
          }
          // Harness owns the logical corpus merge (persistence plus live
          // sessions and header compatibility); never inspect backend files.
          const records = await query.listSessions(signal)
          signal.throwIfAborted()
          const openedAt = record => Math.max(
            record.header.createdAt ?? 0,
            openedSessions.get(record.header.id) ?? 0,
            clientOpened.get(record.header.id) ?? 0,
          )
          const openedById = new Map(records.map(record => [record.header.id, openedAt(record)]))
          const byId = new Map(records.map(record => [record.header.id, record]))
          const targetFor = record => {
            const seen = new Set()
            while (record?.header.origin === 'subagent') {
              if (seen.has(record.header.id)) return
              seen.add(record.header.id)
              record = byId.get(record.header.parentSession)
            }
            if (record?.persisted || record?.live) return record.header.id
          }
          const titleHint = record => {
            try {
              const session = ctx.get('sessions')?.get(record.header.id)
              if (session !== undefined) return ctx.get('sessionTitle')?.get(session)?.title
              return ctx.get('sessionProjections')?.getProjectionsFromCache?.(record.header, ['title'], { acceptLowerFormatVersion: true })?.values?.title
            } catch {
              // A cache miss leaves the row title unloaded; list stays usable.
              return undefined
            }
          }
          // Independent caps: roots are capped by `params.limit`
          // (default 200), delegated rows belonging to displayed roots (or
          // with no resolvable root) by a separate 200, so children can
          // never displace roots. Display order stays last-opened-descending
          // across the selected subset; at most 400 rows are returned.
          const DELEGATED_LIMIT = 200
          const sorted = [...records].sort((a, b) =>
            (openedById.get(b.header.id) ?? 0) - (openedById.get(a.header.id) ?? 0)
            || (b.header?.createdAt ?? 0) - (a.header?.createdAt ?? 0)
            || String(a.header.id).localeCompare(String(b.header.id)))
          const isDelegated = record => record.header?.origin === 'subagent'
          const rootsAll = sorted.filter(record => !isDelegated(record))
          const displayedRoots = rootsAll
            .slice(0, Math.min(Math.max(Number(params.limit) || 200, 1), 500))
          const displayedRootIds = new Set(displayedRoots.map(record => record.header.id))
          const delegatedAll = sorted.filter(record => {
            if (!isDelegated(record)) return false
            const target = targetFor(record)
            return target === undefined || displayedRootIds.has(target)
          })
          const selected = new Set([
            ...displayedRoots.map(record => record.header.id),
            ...delegatedAll.slice(0, DELEGATED_LIMIT).map(record => record.header.id),
          ])
          const sessions = sorted
            .filter(record => selected.has(record.header.id))
            .map(record => ({
              id: record.header.id,
              // Additive: older clients keep reading createdAt; newer clients
              // prefer openedAt when present.
              createdAt: record.header.createdAt,
              openedAt: openedById.get(record.header.id) ?? record.header.createdAt,
              cwd: record.header.cwd,
              live: record.live === true,
              delegated: record.header.origin === 'subagent',
              resumeId: targetFor(record),
              title: titleHint(record),
            }))
          const totals = { rootTotal: rootsAll.length, delegatedTotal: delegatedAll.length }
          return { sessions, ...totals }
        })()
      case 'sessions/titles':
        return (async () => {
          const raw = params.ids
          if (!Array.isArray(raw)) throw new Error('ids must be an array of session ids')
          const ids = []
          const seen = new Set()
          for (const value of raw) {
            if (typeof value !== 'string' || value === '') {
              throw new Error('session ids must be non-empty strings')
            }
            if (seen.has(value)) continue
            seen.add(value)
            ids.push(value)
          }
          if (ids.length === 0) return { sessions: [] }
          if (ids.length > MAX_TITLE_IDS) {
            throw new Error(`at most ${MAX_TITLE_IDS} session ids may be read at once`)
          }
          const query = ctx.get('sessionQuery')
          const projections = ctx.get('sessionProjections')
          if (typeof query?.observeSession !== 'function'
            || typeof projections?.getProjections !== 'function') {
            return { sessions: ids.map(id => ({ id, titleUnavailable: true })) }
          }
          const signal = readSignal(6000)
          // Race each observation against the batch signal so a source that
          // ignores cancellation cannot outlive the deadline; a lease that
          // arrives after the race is disposed immediately.
          const observed = promise => new Promise((resolve, reject) => {
            let settled = false
            const abort = () => {
              if (settled) return
              settled = true
              signal.removeEventListener('abort', abort)
              reject(signal.reason)
            }
            signal.addEventListener('abort', abort, { once: true })
            if (signal.aborted) abort()
            Promise.resolve(promise).then(lease => {
              if (settled) {
                lease?.[Symbol.dispose]?.()
                return
              }
              settled = true
              signal.removeEventListener('abort', abort)
              if (signal.aborted) {
                lease?.[Symbol.dispose]?.()
                reject(signal.reason)
              } else {
                resolve(lease)
              }
            }, error => {
              if (settled) return
              settled = true
              signal.removeEventListener('abort', abort)
              reject(error)
            })
          })
          const readTitle = async id => {
            if (signal.aborted) return { id, titleUnavailable: true }
            let observation
            try {
              observation = await observed(query.observeSession(id, { projectionMode: 'none', signal }))
              if (observation?.data === undefined) throw new Error('session observation has no data')
              const snapshot = projections.getProjections(observation.data, ['title'])
              if (snapshot?.error !== undefined) throw snapshot.error
              if (snapshot?.meta !== undefined && snapshot.meta.title === undefined) {
                return { id, titleUnavailable: true }
              }
              const title = snapshot?.values?.title
              return typeof title === 'string' && title !== ''
                ? { id, title }
                : { id }
            } catch {
              return { id, titleUnavailable: true }
            } finally {
              observation?.[Symbol.dispose]?.()
            }
          }
          const results = new Array(ids.length)
          let next = 0
          const worker = async () => {
            for (;;) {
              const index = next
              next += 1
              if (index >= ids.length) return
              results[index] = await readTitle(ids[index])
              if (signal.aborted) return
            }
          }
          await Promise.all(Array.from({ length: Math.min(4, ids.length) }, worker))
          return {
            sessions: ids.map((id, index) => results[index] ?? { id, titleUnavailable: true }),
          }
        })()
      case 'skills/list':
        return (async () => {
          const signal = readSignal(6000)
          const catalog = ctx.get('sessionSkillCatalog')
          if (catalog !== undefined && !(params.allowUnmaterialized && agentFor(params.sessionId, true) === undefined)) return catalog.list({ sessionId: params.sessionId }, signal)
          const agent = agentFor(params.sessionId, params.allowUnmaterialized)
          const listed = agent === undefined
            ? await seam('skills').list({ cwd: process.cwd(), signal })
            : await (ctx.get('agentPresets')?.serviceFor(agent, 'skills') ?? seam('skills'))
              .list({ cwd: await seam('workingDirectory').ensure(agent, signal), scope: agent })
          signal.throwIfAborted()
          if (agent !== undefined && agentFor(params.sessionId) !== agent) throw new Error('The session changed while loading skills')
          return {
            skills: listed
              .filter(skill => skill.invocation?.userInvocable !== false)
              .map(skill => ({ name: skill.name, description: skill.description, source: skill.source })),
          }
        })()
      case 'files/complete':
        return (async () => {
          const files = await seam('fileReferences')
            .list(agentFor(params.sessionId), String(params.query ?? ''), readSignal(6000))
          return { files: files.slice(0, 50).map(({ path, kind }) => ({ path, kind })) }
        })()
      case 'files/attach':
        return (async () => {
          const agent = agentFor(params.sessionId)
          const fs = seam('fs')
          const attachments = seam('attachments')
          const signal = AbortSignal.timeout(120_000)
          const values = ctx.get('sessionProjections')?.getProjections(agent.session)?.values ?? {}
          const cwd = values.workingDirectory ?? process.cwd()
          const target = await fs.resolve(String(params.path ?? ''), { cwd, signal })
          const before = await fs.stat(target, signal)
          if (before === undefined) throw new Error(`${params.path}: no such file`)
          if (before.type !== 'file') throw new Error(`${params.path} is not a regular file`)
          const WINDOW = 256 * 1024
          async function* windows() {
            const total = before.size ?? Number.POSITIVE_INFINITY
            for (let offset = 0; offset < total; offset += WINDOW) {
              const length = Math.min(WINDOW, total - offset)
              const chunk = await fs.readByteRange(target, { offset, length }, signal)
              if (chunk.byteLength === 0) return
              yield chunk
              if (chunk.byteLength < length) return
            }
          }
          const name = String(params.path).split('/').filter(Boolean).pop() ?? 'file'
          const attachment = await attachments.saveFileStream({ data: windows(), signal, name })
          const after = await fs.stat(target, signal)
          if (after?.version !== before.version) throw new Error('the file changed while it was being attached')
          return { attachment, name, bytes: before.size }
        })()
      case 'session/model':
        return selectSessionModel(params)
      case 'session/interrupt': {
        // Same call Harness's session controller makes; queued input survives.
        agentFor(params.sessionId).cancel({ kind: 'user' }, { keepInbox: true })
        return { accepted: true }
      }
      case 'session/shell/run':
        return runShell(params)
      case 'session/shell/stop': {
        const running = shellRuns.get(params.run)
        running?.abort()
        return { stopped: running !== undefined }
      }
      case 'session/command/run':
        return runCommand(params)
      case 'session/command/stop': {
        const running = commandRuns.get(params.sessionId)
        running?.abort()
        return { stopped: running !== undefined }
      }
      case 'session/queue/clear':
        return clearQueue(agentFor(params.sessionId, params.allowUnmaterialized))
      case 'session/queue/recall':
        return recallQueue(agentFor(params.sessionId), params.steers)
      case 'session/compaction/cancel': {
        const agent = agentFor(params.sessionId)
        const compactionId = requireString('compactionId', params.compactionId)
        const open = openCompactions.get(String(agent.session.id))
        // Only the exact open attempt of this live Agent (not a resumed
        // replacement under the same id). While it is open the Agent is in its
        // maintenance phase, where cancel aborts that task's signal and
        // compactNow settles as `cancelled`; a running turn is never touched.
        if (open?.compactionId !== compactionId || open.session !== permissionIdentity(agent.session)
          || agent.status === 'running') {
          return { compactionId, cancelled: false }
        }
        agent.cancel({ kind: 'user' }, { keepInbox: true })
        return { compactionId, cancelled: true }
      }
      case 'session/turns':
        return readTurns(params)
      case 'session/changes': {
        const { session } = agentFor(params.sessionId)
        const seq = requireInteger('seq', params.seq, 0)
        const summary = seam('workspaceChanges').summary(session.id, seq)
        if (summary === undefined) return { summary: null }
        // Only the display summary crosses the bridge; snapshot ids stay with Harness.
        const { turn, cwd, files, total, added, deleted } = summary
        return { summary: { turn, cwd, files, total, added, deleted } }
      }
      case 'session/diff':
        return (async () => {
          const agent = agentFor(params.sessionId)
          const seq = requireInteger('seq', params.seq, 0)
          const index = requireInteger('index', params.index, 0)
          const diff = await seam('workspaceChanges').diff(agent.session.id, seq, index, readSignal(15_000))
          if (ctx.agents.get(agent.session.id) !== agent) {
            throw new Error(`session ${JSON.stringify(agent.session.id)} is no longer attached to this runtime`)
          }
          return { diff: diff ?? null }
        })()
      case 'session/older': {
        const agent = agentFor(params.sessionId, params.allowUnmaterialized)
        const before = requireInteger('beforeSeq', params.beforeSeq, 0)
        const limit = pageLimit(params.limit, 200, MAX_OLDER_EVENTS)
        const query = seam('sessionQuery')
        if (agent === undefined) {
          if (before !== Number.MAX_SAFE_INTEGER && before !== 0) throw new Error('beforeSeq is beyond this session log')
          return { events: [], hasMore: false, cursor: null, logEnd: 0 }
        }
        return readAttached(query, agent, observation => {
          const logEnd = observation.cursor + 1
          const beforeSeq = before === Number.MAX_SAFE_INTEGER ? logEnd : before
          if (beforeSeq > logEnd) throw new Error('beforeSeq is beyond this session log')
          const start = Math.max(0, beforeSeq - limit)
          const events = beforeSeq === 0 ? [] : observation.events.slice(start, beforeSeq)
          return { events, hasMore: start > 0, cursor: events[0]?.seq ?? null, logEnd }
        })
      }
      case 'sessions/search':
        return (async () => {
          const { query, cursor } = params
          if (typeof query !== 'string' || query.trim() === '') throw new Error('query must not be empty')
          if (cursor !== undefined && typeof cursor !== 'string') throw new Error('cursor must be a string')
          const limit = pageLimit(params.limit, undefined, MAX_SEARCH_HITS)
          const service = seam('sessionQuery')
          const page = await service.searchSessions({
            query, cursor, limit, sessionFilters: [{ kind: 'parent', values: [null] }],
          }, { signal: readSignal(6000) })
          const titles = new Map()
          if (page.items.length > 0) {
            try {
              const ids = [...new Set(page.items.map(({ header }) => header.id))]
              const snapshots = await service.readTitleSnapshots(ids, readSignal(1500))
              for (const entry of snapshots) {
                if (entry.status === 'fulfilled') titles.set(entry.sessionId, entry.value.title?.title)
              }
            } catch {
              // Optional metadata must not discard an otherwise valid search page.
            }
          }
          return {
            hits: page.items.map(({ header, live, bestMatch }) => ({
              id: header.id, title: titles.get(header.id), createdAt: header.createdAt,
              cwd: header.cwd, live, seq: bestMatch.seq, snippet: bestMatch.snippet,
            })),
            nextCursor: page.nextCursor ?? null,
          }
        })()
      case 'session/history':
        return (async () => {
          // Read only the newest page through Harness's supported range reader:
          // seq equals log position (fork-inherited prefix included), so the
          // page is [end - limit, end) and older events are never copied.
          const session = agentFor(params.sessionId).session
          const end = Number.isInteger(params.throughSeq)
            ? Math.min(Math.max(params.throughSeq + 1, 0), session.seq)
            : session.seq
          const limit = Math.min(Math.max(Number(params.maxEvents) || MAX_EVENTS, 1), MAX_EVENTS)
          const from = Math.max(0, end - limit)
          const readStarted = PHASE_FD === undefined ? 0 : performance.now()
          const page = end === 0 ? [] : await session.readEvents(from, end)
          if (PHASE_FD !== undefined) {
            phase('plugin_history', `all=${session.seq} eligible=${end} page=${page.length} has_more=${from > 0 ? 1 : 0} read_us=${Math.round((performance.now() - readStarted) * 1000)} slice_us=0`)
          }
          void replaySubagentModels(params.sessionId, page)
          return { events: page, hasMore: from > 0, cursor: page.at(-1)?.seq ?? null }
        })()
      case 'work/watch':
        return workWatch(params)
      case 'work/snapshot': {
        const work = watchedWork(params)
        if (params.since !== undefined) requireInteger('since', params.since, 0)
        const whole = params.wholeWorkflows ?? []
        if (!Array.isArray(whole) || whole.some(id => typeof id !== 'string')) {
          throw new Error('wholeWorkflows must be a list of workflow ids')
        }
        return work.snapshot(params.since, params.costs === true, whole)
      }
      case 'work/detail': {
        const work = watchedWork(params)
        if (!['workflow', 'subagent', 'job'].includes(params.kind)) {
          throw new Error("kind must be 'workflow', 'subagent', or 'job'")
        }
        return work.detail(params.kind, requireString('id', params.id))
      }
      case 'work/job-output': {
        const work = watchedWork(params)
        const jobId = requireString('jobId', params.jobId)
        if (typeof params.active !== 'boolean') throw new Error('active must be a boolean')
        return work.jobOutput(jobId, params.active)
      }
      case 'work/conversation': {
        const work = watchedWork(params)
        const childId = requireString('childId', params.childId)
        if (typeof params.active !== 'boolean') throw new Error('active must be a boolean')
        return params.active ? work.openConversation(childId) : work.closeConversation(childId)
      }
      case 'work/interrupt': {
        const work = watchedWork(params)
        return work.interrupt(requireString('runId', params.runId))
      }
      case 'work/message': {
        const work = watchedWork(params)
        if (!['steer', 'queue'].includes(params.delivery)) throw new Error("delivery must be 'steer' or 'queue'")
        return work.message(requireString('childId', params.childId), requireString('text', params.text), params.delivery)
      }
      case 'work/facts': {
        const work = watchedWork(params)
        return work.facts(requireString('childId', params.childId), params.includeModel !== false)
      }
      case 'work/select-model': {
        const work = watchedWork(params)
        return work.selectModel(requireString('childId', params.childId), {
          provider: requireString('provider', params.provider),
          model: requireString('model', params.model),
          ...params.reasoningEffort === undefined ? {} : { reasoningEffort: requireString('reasoningEffort', params.reasoningEffort) },
        })
      }
      case 'work/stop-workflow': {
        const work = watchedWork(params)
        return work.stopWorkflow(requireString('runId', params.runId))
      }
      case 'work/stop-job': {
        const work = watchedWork(params)
        return work.stopJob(requireString('jobId', params.jobId))
      }
      case 'work/schedule': {
        const work = watchedWork(params)
        if (!['pause', 'resume', 'delete'].includes(params.action)) {
          throw new Error("action must be 'pause', 'resume' or 'delete'")
        }
        const { expectedUpdatedAt } = params
        if (expectedUpdatedAt !== null && typeof expectedUpdatedAt !== 'string') {
          throw new Error('expectedUpdatedAt must be a string or null')
        }
        return work.changeSchedule(requireString('id', params.id), params.action, expectedUpdatedAt)
      }
      default:
        throw new Error(`unknown dshrs bridge method ${method}`)
    }
  }
}
