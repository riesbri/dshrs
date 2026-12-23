// Deterministic loopback model endpoint for the startup/reopen benchmark.
// It wraps tests/mock-llm-endpoint.mjs and adds scripted replies keyed
// by synthetic prompt markers, so seeding and validation need no provider:
//
//   BENCH_ECHO=TOKEN_X     -> "BENCH_REPLY TOKEN_X"
//   BENCH_LONG_KB=N        -> at least N KiB of deterministic Markdown
//   BENCH_FOLLOWUP         -> "FOLLOWUP_REPLY TOKEN_X", taking TOKEN_X from a
//                            previous assistant BENCH_REPLY in the conversation
//   MOCK_TOOL              -> the existing todo_write tool step
//
// CLI (prints one JSON line {"url":...,"node":...}, stays until SIGTERM):
//
//   node tests/bench-startup-llm.mjs --key KEY [--requests-out FILE]
//     [--probes TOKEN,TOKEN,...]
//
// `--requests-out` writes a summary with no conversation content: per request
// its path, JSON body byte length and occurrence counts of the named probes.
// The benchmark uses synthetic prompts and keys only.
import fs from 'node:fs'
import { pathToFileURL } from 'node:url'
import { startMockLlm } from './mock-llm-endpoint.mjs'

function textOf(content) {
  if (typeof content === 'string') return content
  if (Array.isArray(content)) return content.map(part => part?.text ?? '').join('')
  return ''
}

function longMarkdown(kilobytes, tag) {
  const target = kilobytes * 1024
  let text = `LONG_MARKDOWN ${tag}\n\n`
  let section = 0
  while (Buffer.byteLength(text, 'utf8') < target) {
    text += `## Section ${section}\n\n`
      + `Paragraph ${section} explains the module layout with enough words to wrap across `
      + `more than one terminal row at common widths, like a real reply does.\n\n`
      + `- item one for ${section}\n- item two with \`inline code\`\n\n`
      + `\`\`\`rust\nfn handler_${section}(input: &str) -> usize {\n    input.len() + ${section}\n}\n\`\`\`\n\n`
    section += 1
  }
  return `${text}LONG_REPLY_END ${tag}`
}

/** The scripted reply for `tests/mock-llm-endpoint.mjs`'s `reply` option. */
export function benchReply(record) {
  const messages = record.body?.messages ?? []
  if (!Array.isArray(messages) || messages.length === 0) return undefined
  const users = messages.filter(message => message.role === 'user')
  const userTexts = users.map(message => textOf(message.content))
  // Harness appends reminder user messages after a prompt; compare the last
  // real prompt, not a reminder.
  const prompts = userTexts.filter(text =>
    !text.startsWith('<system-reminder>') && !text.startsWith('Time sampled'))
  const last = prompts.at(-1) ?? userTexts.at(-1) ?? ''
  const hasToolResult = messages.some(message => message.role === 'tool')
  if (userTexts.some(text => /\bMOCK_TOOL\b/.test(text)) && !hasToolResult) return undefined
  if (/Repeat only the exact word/.test(last)) {
    const all = messages.map(message => textOf(message.content)).join('\n')
    const found = [...all.matchAll(/\bREADY_[A-Za-z0-9_]+\b/g)].at(-1)
    return found ? found[0] : 'READY_MISSING'
  }
  const ready = /\bREADY_[A-Za-z0-9_]+\b/.exec(last)
  if (ready !== null) return ready[0]
  if (/\bBENCH_FOLLOWUP\b/.test(last)) {
    const all = messages.map(message => textOf(message.content)).join('\n')
    const found = [...all.matchAll(/BENCH_REPLY\s+(TOKEN_[A-Za-z0-9_.-]+)/g)].at(-1)
    return found ? `FOLLOWUP_REPLY ${found[1]}` : 'FOLLOWUP_REPLY_MISSING'
  }
  const long = /BENCH_LONG_KB=(\d+)/.exec(last)
  if (long !== null) {
    const kilobytes = Math.min(Math.max(Number(long[1]) || 1, 1), 1024)
    const tag = /BENCH_TAG=([A-Za-z0-9_.-]+)/.exec(last)?.[1] ?? `L${kilobytes}K`
    return longMarkdown(kilobytes, tag)
  }
  const token = [...userTexts.join('\n').matchAll(/BENCH_ECHO=([A-Za-z0-9_.-]+)/g)].at(-1)
  if (token !== undefined) return `BENCH_REPLY ${token[1]}`
  return 'BENCH_REPLY_OK'
}

function option(name, fallback) {
  const index = process.argv.indexOf(`--${name}`)
  return index < 0 ? fallback : process.argv[index + 1]
}

function requestSummary(record, probes) {
  const body = JSON.stringify(record.body ?? '')
  return {
    method: record.method,
    path: record.path,
    bytes: body.length,
    probes: Object.fromEntries(probes.map(probe => [probe, body.split(probe).length - 1])),
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const key = option('key', undefined)
  const probes = option('probes', '').split(',').filter(Boolean)
  const requestsOut = option('requests-out', undefined)
  const mock = await startMockLlm({ key, reply: benchReply })
  if (requestsOut !== undefined) {
    const flush = () => {
      try {
        fs.writeFileSync(requestsOut, JSON.stringify({
          count: mock.requests.length,
          requests: mock.requests.map(record => requestSummary(record, probes)),
        }) + '\n')
      } catch {}
    }
    process.once('SIGTERM', () => { flush(); process.exit(0) })
    process.once('SIGINT', () => { flush(); process.exit(0) })
  } else if (probes.length === 0) {
    // Seeding can produce thousands of requests; keep only recent records.
    setInterval(() => { if (mock.requests.length > 32) mock.requests.splice(0, mock.requests.length - 32) }, 1000).unref()
  }
  process.stdout.write(JSON.stringify({ url: mock.url, node: process.version }) + '\n')
}
