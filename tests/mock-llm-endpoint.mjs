// Deterministic local LLM endpoint for custom-provider and compaction tests (node:http only).
//
// Serves the model listings pinned Harness discovery reads and minimal
// streaming inference for the protocols its pi-ai adapter speaks:
//   openai-completions    GET {base}/models, POST {base}/chat/completions (SSE)
//   anthropic-messages    GET /v1/models, POST /v1/messages (SSE)
//   google-generative-ai  GET /v1beta/models, POST /v1beta/models/<m>:streamGenerateContent (SSE)
//   openai-responses      GET {base}/models, POST {base}/responses (SSE)
//
// Behaviour is scripted from the request, never from wall-clock or randomness:
// a user prompt containing MOCK_TOOL makes the first reply a `todo_write` call, and
// any reply after a tool result is the final text. Every reply carries usage
// and (OpenAI) reasoning deltas. All keys are synthetic; nothing leaves loopback.
import http from 'node:http'

export const TOOL_TODOS = [{ content: 'Mock gateway todo', status: 'in_progress' }]

/**
 * Start the endpoint.
 * @param {object} [options]
 * @param {string} [options.key] - required credential; absent accepts any (or no) key.
 * @param {string[]} [options.models] - model ids every listing returns.
 * @param {number} [options.listDelayMs] - delay before answering a listing (cancellation tests).
 * @param {number} [options.listStatus] - non-200 status for listings (failure tests).
 * @param {number} [options.failAfter] - inference requests at or after this 0-based
 *   count return 401 (mid-turn failure tests).
 * @param {(record: object) => boolean} [options.hold] - inference requests it matches are
 *   left unanswered until the client gives up (cancellation tests).
 * @param {(record: object) => Promise<void> | undefined} [options.gate] - an inference
 *   request it returns a promise for is answered normally once that promise settles.
 * @param {(record: object) => ({status: number, message: string} | undefined)} [options.fail] -
 *   inference requests it answers for get that HTTP error instead (failure and overflow tests).
 * @param {(record: object) => (string | undefined)} [options.reply] - replaces the OpenAI chat
 *   reply text for requests it answers for (compaction summaries).
 * @param {(record: object) => number} [options.promptTokens] - OpenAI chat prompt-side usage
 *   (default 11); size it from the request to make occupancy comparable across requests.
 * @param {(record: object) => number} [options.delayMs] - inference requests wait this long
 *   before being answered (work queued behind a running compaction).
 * @param {object[]} [options.todos] - OpenAI chat `todo_write` arguments (default TOOL_TODOS).
 * @param {(record: object, context: {messages: object[]}) => ({name: string, arguments: object, id?: string} | undefined)} [options.toolCall] -
 *   OpenAI chat tool-call override; returning undefined falls back to the ordinary reply.
 * @returns {Promise<{url: string, port: number, requests: object[], set(o: object): void, close(): Promise<void>}>}
 */
export async function startMockLlm(options = {}) {
  const state = { key: undefined, models: ['mock/alpha', 'mock/beta'], listDelayMs: 0, listStatus: 200, inference: 0, toolCallSeq: 0, ...options }
  const requests = []
  const server = http.createServer((req, res) => {
    let body = ''
    req.setEncoding('utf8')
    req.on('data', chunk => { body += chunk })
    req.on('end', () => {
      const url = new URL(req.url, 'http://mock')
      const record = {
        method: req.method,
        path: url.pathname,
        authorization: req.headers.authorization,
        apiKey: req.headers['x-api-key'] ?? req.headers['x-goog-api-key'],
        headers: req.headers,
        body: body === '' ? undefined : safeJson(body),
      }
      requests.push(record)
      const gate = req.method === 'POST' ? state.gate?.(record) : undefined
      if (gate === undefined) return route(state, url, record, req, res)
      record.gated = true
      gate.finally(() => route(state, url, record, req, res))
    })
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  const { port } = server.address()
  return {
    url: `http://127.0.0.1:${port}`,
    port,
    requests,
    set: patch => Object.assign(state, patch),
    close: () => new Promise(resolve => {
      server.closeAllConnections?.()
      server.close(() => resolve())
    }),
  }
}

function safeJson(text) {
  try {
    return JSON.parse(text)
  } catch {
    return text
  }
}

function authorized(state, record) {
  if (state.key === undefined) return true
  return record.authorization === `Bearer ${state.key}` || record.apiKey === state.key
}

function route(state, url, record, req, res) {
  const path = url.pathname
  if (!authorized(state, record)) return json(res, 401, { error: { message: 'invalid api key' } })
  if (req.method === 'POST' && state.failAfter !== undefined) {
    if (state.inference >= state.failAfter) {
      return json(res, 401, { error: { message: 'scripted failure' } })
    }
    state.inference += 1
  }
  if (req.method === 'GET' && /\/models$/.test(path)) {
    const answer = () => {
      if (state.listStatus !== 200) return json(res, state.listStatus, { error: { message: 'listing failed' } })
      if (path.startsWith('/v1beta/')) {
        return json(res, 200, { models: state.models.map(id => ({
          name: `models/${id}`, displayName: `Gemini ${id}`, inputTokenLimit: 32768, outputTokenLimit: 4096,
          supportedGenerationMethods: ['generateContent'],
        })) })
      }
      if (record.headers['anthropic-version'] !== undefined) {
        return json(res, 200, { data: state.models.map(id => ({ id, display_name: `Claude ${id}`, type: 'model' })), has_more: false })
      }
      return json(res, 200, { object: 'list', data: state.models.map(id => ({ id, object: 'model', owned_by: 'mock' })) })
    }
    if (state.listDelayMs > 0) {
      const timer = setTimeout(answer, state.listDelayMs)
      req.on('close', () => clearTimeout(timer))
      return undefined
    }
    return answer()
  }
  if (req.method !== 'POST') return json(res, 404, { error: { message: `no mock route for ${req.method} ${path}` } })
  const delay = state.delayMs?.(record) ?? 0
  if (delay > 0) {
    const timer = setTimeout(() => infer(state, path, record, res), delay)
    // The response closes early only when the client aborts.
    res.on('close', () => clearTimeout(timer))
    return undefined
  }
  return infer(state, path, record, res)
}

function infer(state, path, record, res) {
  const failure = state.fail?.(record)
  if (failure !== undefined) return json(res, failure.status, { error: { message: failure.message } })
  if (state.hold?.(record)) {
    // Never answered: the client's own abort closes the connection.
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' })
    record.held = true
    return undefined
  }
  if (path.endsWith('/chat/completions')) {
    return openaiChat(record, res, state.reply?.(record), state.promptTokens?.(record) ?? 11, state.todos ?? TOOL_TODOS,
      state.toolCall, () => `call_mock_${++state.toolCallSeq}`)
  }
  if (path.endsWith('/responses')) return openaiResponses(record, res)
  if (path.endsWith('/v1/messages')) return anthropicMessages(record, res)
  if (path.includes(':streamGenerateContent')) return geminiStream(record, res)
  return json(res, 404, { error: { message: `no mock route for POST ${path}` } })
}

function json(res, status, body) {
  res.writeHead(status, { 'content-type': 'application/json' })
  res.end(JSON.stringify(body))
}

function sse(res, events) {
  res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' })
  for (const event of events) res.write(event)
  res.end()
}

function textOf(content) {
  if (typeof content === 'string') return content
  if (Array.isArray(content)) return content.map(part => part?.text ?? '').join('')
  return ''
}

/** The scripted step: `tool` when a TOOL prompt has not yet seen its result. */
function step(messages, isToolResult, userText) {
  // Harness appends its own reminder messages after the prompt, so look at
  // every user message for the marker rather than only the last one.
  const asked = messages.some(message => message.role === 'user' && /MOCK_TOOL/.test(userText(message)))
  return asked && !messages.some(isToolResult) ? 'tool' : 'text'
}

function openaiChat(record, res, reply, promptTokens, todos, toolCall, nextCallId) {
  const messages = record.body?.messages ?? []
  const model = record.body?.model ?? 'mock'
  const scripted = typeof toolCall === 'function' ? toolCall(record, { messages }) : undefined
  const kind = scripted !== undefined
    ? 'tool'
    : reply === undefined ? step(messages, message => message.role === 'tool', message => textOf(message?.content)) : 'text'
  const chunk = (delta, finish = null, extra = {}) =>
    `data: ${JSON.stringify({ id: 'mock-1', object: 'chat.completion.chunk', model, choices: [{ index: 0, delta, finish_reason: finish }], ...extra })}\n\n`
  const usage = { prompt_tokens: promptTokens, completion_tokens: 7, total_tokens: promptTokens + 7 }
  const events = [chunk({ role: 'assistant', reasoning_content: 'MOCK_REASONING ' })]
  if (kind === 'tool') {
    const call = scripted ?? { name: 'todo_write', arguments: { todos }, id: 'call_mock_1' }
    events.push(chunk({ tool_calls: [{ index: 0, id: call.id ?? nextCallId(), type: 'function',
      function: { name: call.name, arguments: JSON.stringify(call.arguments ?? {}) } }] }))
    events.push(chunk({}, 'tool_calls'))
  } else {
    events.push(chunk({ content: reply ?? `MOCK_REPLY ${model}` }))
    events.push(chunk({}, 'stop'))
  }
  events.push(`data: ${JSON.stringify({ id: 'mock-1', object: 'chat.completion.chunk', model, choices: [], usage })}\n\n`)
  events.push('data: [DONE]\n\n')
  sse(res, events)
}

function openaiResponses(record, res) {
  const input = Array.isArray(record.body?.input) ? record.body.input : []
  const model = record.body?.model ?? 'mock'
  const kind = step(input, item => item.type === 'function_call_output', item => textOf(item?.content))
  const event = (type, data) => `event: ${type}\ndata: ${JSON.stringify({ type, ...data })}\n\n`
  const reasoning = { type: 'reasoning', id: 'rs_mock', summary: [{ type: 'summary_text', text: 'MOCK_REASONING' }] }
  const events = [
    event('response.created', { response: { id: 'resp_mock', status: 'in_progress', output: [] } }),
    event('response.output_item.added', { output_index: 0, item: { ...reasoning, summary: [] } }),
    event('response.reasoning_summary_text.delta', { output_index: 0, summary_index: 0, delta: 'MOCK_REASONING' }),
    event('response.output_item.done', { output_index: 0, item: reasoning }),
  ]
  if (kind === 'tool') {
    const call = { type: 'function_call', id: 'fc_mock', call_id: 'call_mock_1', name: 'todo_write',
      arguments: JSON.stringify({ todos: TOOL_TODOS }), status: 'completed' }
    events.push(event('response.output_item.added', { output_index: 1, item: { ...call, arguments: '' } }))
    events.push(event('response.function_call_arguments.delta', { output_index: 1, item_id: call.id, delta: call.arguments }))
    events.push(event('response.output_item.done', { output_index: 1, item: call }))
  } else {
    const text = `MOCK_REPLY ${model}`
    const message = { type: 'message', id: 'msg_mock', role: 'assistant', status: 'completed',
      content: [{ type: 'output_text', text, annotations: [] }] }
    events.push(event('response.output_item.added', { output_index: 1, item: { ...message, content: [] } }))
    events.push(event('response.output_text.delta', { output_index: 1, item_id: message.id, content_index: 0, delta: text }))
    events.push(event('response.output_item.done', { output_index: 1, item: message }))
  }
  events.push(event('response.completed', { response: { id: 'resp_mock', status: 'completed', output: [],
    usage: { input_tokens: 11, output_tokens: 7, total_tokens: 18 } } }))
  sse(res, events)
}

function anthropicMessages(record, res) {
  const model = record.body?.model ?? 'mock'
  const event = (type, data) => `event: ${type}\ndata: ${JSON.stringify({ type, ...data })}\n\n`
  sse(res, [
    event('message_start', { message: { id: 'msg_mock', type: 'message', role: 'assistant', model, content: [],
      stop_reason: null, usage: { input_tokens: 11, output_tokens: 0 } } }),
    event('content_block_start', { index: 0, content_block: { type: 'text', text: '' } }),
    event('content_block_delta', { index: 0, delta: { type: 'text_delta', text: `MOCK_REPLY ${model}` } }),
    event('content_block_stop', { index: 0 }),
    event('message_delta', { delta: { stop_reason: 'end_turn' }, usage: { output_tokens: 7 } }),
    event('message_stop', {}),
  ])
}

function geminiStream(record, res) {
  const model = record.path.split('/models/')[1]?.split(':')[0] ?? 'mock'
  sse(res, [`data: ${JSON.stringify({
    candidates: [{ content: { role: 'model', parts: [{ text: `MOCK_REPLY ${model}` }] }, finishReason: 'STOP', index: 0 }],
    usageMetadata: { promptTokenCount: 11, candidatesTokenCount: 7, totalTokenCount: 18 },
  })}\n\n`])
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const mock = await startMockLlm({ key: process.env.MOCK_LLM_KEY })
  process.stdout.write(`${mock.url}\n`)
}
