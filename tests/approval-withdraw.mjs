// Harness test-only fixture: withdraw an unanswered approval after the PTY
// driver confirms it rendered. No tool runs and no permission is granted.
import { existsSync } from 'node:fs'

export const name = 'pty-approval-withdraw'
export const inject = ['approval']

export function apply(ctx, config) {
  let first = true
  ctx.on('agent/pre-step', async ({ agent, signal }, next) => {
    if (!first) return next()
    first = false
    const timer = setInterval(() => {
      if (existsSync(config.cancelFile)) {
        clearInterval(timer)
        agent.cancel({ kind: 'user' }, { keepInbox: true })
      }
    }, 20)
    try {
      await ctx.approval.request({ agent, signal, toolName: 'fixture-withdraw', reason: 'withdraw pending approval' })
      return next()
    } finally {
      clearInterval(timer)
    }
  })
}
