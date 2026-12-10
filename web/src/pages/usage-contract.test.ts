import { describe, expect, it } from 'vitest'
import type { UsageReport } from '@/lib/types'

/**
 * The shapes in `lib/types.ts` are written by hand and `request<T>()` asserts
 * them rather than checking them, so a rename on the server reaches the
 * browser as a runtime crash and not a type error. That is exactly what
 * happened here: `UsageReport` declared `days: UsageDay[]`, `questions` and
 * `p50_latency_ms`, while the server sends `days` as a number and keeps the
 * series under `by_day`, the counts under `totals` and the percentiles under
 * `latency`. The Usage screen threw `data.days is not iterable` on every
 * load, and with no error boundary above it the whole app went blank —
 * navigation included, so there was no way back.
 *
 * This fixture is a verbatim response from `GET /api/usage`. Assigning it to
 * `UsageReport` is the check: if the interface drifts from the server again,
 * this file stops compiling, and `tsc` runs in CI.
 */
const RESPONSE = {
  days: 30,
  totals: {
    runs: 10,
    tokens_in: 12450,
    tokens_out: 3225,
    cost_usd: 0.0255,
    succeeded: 10,
    failed: 0,
    cache_hit_tokens: 0,
  },
  by_day: [{ day: '2026-12-01', runs: 1, tokens_in: 1290, tokens_out: 345, cost_usd: 0.0039 }],
  by_model: [
    { model: 'llama-fast', runs: 5, tokens_in: 6100, tokens_out: 1575, cost_usd: 0.012 },
  ],
  latency: { p50_ms: 1780, p95_ms: 2880, max_ms: 2880 },
} satisfies UsageReport

describe('the usage contract', () => {
  it('keeps the window length a number, not the series', () => {
    expect(typeof RESPONSE.days).toBe('number')
  })

  it('reads the series, the totals and the percentiles from their own keys', () => {
    const report: UsageReport = RESPONSE
    expect(report.by_day).toHaveLength(1)
    expect(report.by_model[0]?.model).toBe('llama-fast')
    expect(report.totals.runs).toBe(10)
    expect(report.latency.p50_ms).toBe(1780)
  })

  it('gives a day no model, because the server has already summed across them', () => {
    // The old shape had `model` on each day and the screen summed by hand.
    expect(Object.keys(RESPONSE.by_day[0]!)).not.toContain('model')
  })
})
