// Test-only Harness plugin: one or more long-running, observable background Jobs.
//
// The plugin starts when the frontend's root Agent is published, so `/work` can
// be driven in a keyless, isolated PTY without a model turn or a real provider.
// Every Job is owned by that session, exercising the ordinary owner fence and
// completion path. Cancelling it resolves the producer so Harness settles the
// record exactly as it does for a model-started Job.
//
// `DSHRS_WORK_FIXTURE_JOBS` (1..200) controls the roster size for the
// reproducible 1/5/10/25/50-agent performance runs.
export const name = 'dshrs-work-fixture'
export const inject = ['jobs']

const COUNT = Math.max(1, Math.min(Number(process.env.DSHRS_WORK_FIXTURE_JOBS) || 1, 200))

export function apply(ctx) {
  const started = new Set()
  const timers = new Set()
  ctx.effect(() => () => {
    for (const timer of timers) clearInterval(timer)
    timers.clear()
  }, 'dshrs-work-fixture.timers')

  ctx.on('agent/created', ({ agent }) => {
    const session = agent?.session
    if (session === undefined || session === null) return
    if (session.header?.origin === 'subagent') return
    const id = String(session.id)
    if (started.has(id)) return
    started.add(id)
    let startedJobs = 0
    for (let index = 1; index <= COUNT; index += 1) {
      if (startJob(session, index)) startedJobs += 1
    }
    if (startedJobs === 0) started.delete(id)
  })

  function startJob(session, index) {
    let settle
    const done = new Promise(resolve => { settle = resolve })
    let timer
    let stopped = false
    let tick = 0
    try {
      ctx.jobs.start({
        kind: 'fixture',
        label: `cargo test --work-fixture ${index}`,
        owner: session.id,
        run(job) {
          job.updateProgress('Compiling 0/10')
          job.append('Compiling dshrs v0.1.0\n', { channel: 'stdout' })
          job.append('warning: fixture line from stderr\n', { channel: 'stderr' })
          timer = setInterval(() => {
            if (stopped) return
            tick += 1
            job.updateProgress(`Compiling ${Math.min(tick, 10)}/10`)
            job.append(`fixture step ${tick}\n`, {
              channel: tick % 4 === 0 ? 'stderr' : 'stdout',
            })
          }, 300)
          timers.add(timer)
          return {
            cancel(reason) {
              if (stopped) return
              stopped = true
              clearInterval(timer)
              timers.delete(timer)
              job.append(`stopped: ${reason ?? 'by the user'}\n`, { channel: 'log' })
              settle({ status: 'killed', detail: reason })
            },
            done,
          }
        },
      })
      return true
    } catch {
      return false
    }
  }
}
