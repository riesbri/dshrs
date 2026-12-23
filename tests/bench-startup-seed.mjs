// Seeds real pinned-Harness sessions for tests/bench-startup-resume.py by
// submitting ordinary SDK prompts to a loopback endpoint (no persistence
// edits). Each --session spec is `id:targetEvents:kind`, where kind is
// `plain` (short replies) or `bytes` (32 KiB Markdown replies per turn).
// The final turn of every session asks for a unique deterministic token so
// the PTY can recognize the restored tail.
//
//   DSHRS_PINNED_RUNTIME=target/pinned \
//     node tests/bench-startup-seed.mjs --root DIR --url URL --key KEY \
//       --session bench-small:100:plain --session bench-long:5000:plain
//
// The prepared root's `dsh/` is the template DSH_HOME for resume runs.
import fs from 'node:fs'
import path from 'node:path'
import { openHarness, seedProfile, skip, turn } from './pinned-harness.mjs'

if (skip) throw new Error(skip)

function option(name, fallback) {
  const index = process.argv.indexOf(`--${name}`)
  return index < 0 ? fallback : process.argv[index + 1]
}
function options(name) {
  const values = []
  for (let index = 0; index < process.argv.length; index += 1) {
    if (process.argv[index] === `--${name}`) values.push(process.argv[index + 1])
  }
  return values
}

const root = path.resolve(option('root', ''))
const url = option('url', '')
const key = option('key', 'sk-synthetic-bench-0001')
if (!root || !url) throw new Error('usage: bench-startup-seed.mjs --root DIR --url URL --session ID:EVENTS:KIND')

for (const dir of ['home', 'dsh', 'work', 'run', 'tmp']) fs.mkdirSync(path.join(root, dir), { recursive: true })
seedProfile(root, {
  'mock-gw': {
    displayName: 'Mock Gateway',
    api: 'openai-completions',
    baseURL: `${url}/v1`,
    apiKeyEnv: 'MOCK_GW_API_KEY',
    // Large enough that no automatic compaction rewrites seeded sessions.
    models: [{ id: 'big', contextWindow: 100_000_000, maxTokens: 4096 }],
  },
})

const sessions = []
let harness
try {
  harness = await openHarness(root, { provider: 'mock-gw', model: 'big', env: { MOCK_GW_API_KEY: key } })
  for (const spec of options('session')) {
    const [id, eventsText, kind = 'plain'] = spec.split(':')
    const target = Number(eventsText)
    if (!id || !Number.isFinite(target) || target <= 0 || !['plain', 'bytes'].includes(kind)) {
      throw new Error(`invalid --session ${spec}`)
    }
    let count = 0
    let turns = 0
    while (count < target) {
      const prompt = kind === 'bytes'
        ? `BENCH_LONG_KB=32 BENCH_TAG=${id}_${turns} turn ${turns}`
        : `turn ${turns}`
      const events = await turn(harness, id, prompt)
      count += events.length
      turns += 1
    }
    const token = `TOKEN_${id.replaceAll(/[^A-Za-z0-9_.-]/g, '_')}_FINAL`
    const finalPrompt = `SEED_LAST ${id} BENCH_ECHO=${token}`
    const finalEvents = await turn(harness, id, finalPrompt)
    count += finalEvents.length
    turns += 1
    sessions.push({
      id,
      kind,
      target_events: target,
      events: count,
      turns,
      last_prompt: `SEED_LAST ${id}`,
      last_reply: `BENCH_REPLY ${token}`,
      final_token: token,
    })
    harness.sdk.notes.length = 0
  }
  // Let Harness flush the final durable turn before shutdown; its turn/end
  // notification reaches the SDK just ahead of the journal commit.
  await new Promise(resolve => setTimeout(resolve, 500))
} finally {
  await harness?.close()
}
process.stdout.write(JSON.stringify({ sessions }) + '\n')
